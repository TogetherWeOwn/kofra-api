use std::{fmt, future::Future, pin::pin, time::Duration};

use futures_util::future::{Either, select};

/// Why an outbound check gave no usable answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    Timeout,
    Failed,
    Invalid,
}

impl fmt::Display for Miss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Timeout => "timeout",
            Self::Failed => "request failed",
            Self::Invalid => "invalid answer",
        })
    }
}

/// The body of a 200 answer that arrives in full before the deadline.
pub(crate) async fn text(
    env: &worker::Env,
    request: worker::Result<worker::Request>,
    deadline: Duration,
) -> Result<String, Miss> {
    let fetch = async {
        let mut resp = crate::private_fetch::send(env, &request.ok()?).await.ok()?;
        if resp.status_code() != 200 {
            return None;
        }
        resp.text().await.ok()
    };
    within(fetch, worker::Delay::from(deadline)).await
}

async fn within(
    fetch: impl Future<Output = Option<String>>,
    timer: impl Future<Output = ()>,
) -> Result<String, Miss> {
    match select(pin!(fetch), pin!(timer)).await {
        Either::Left((body, _)) => body.ok_or(Miss::Failed),
        Either::Right(_) => Err(Miss::Timeout),
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};

    use super::*;

    #[test]
    fn a_late_answer_is_a_timeout_and_a_refused_one_is_not() {
        let body = || ready(Some("body".to_owned()));
        let wait = |fetch| pollster::block_on(within(fetch, pending()));
        assert_eq!(wait(body()), Ok("body".to_owned()));
        assert_eq!(wait(ready(None)), Err(Miss::Failed));
        assert_eq!(
            pollster::block_on(within(pending(), ready(()))),
            Err(Miss::Timeout)
        );
        assert_eq!(
            pollster::block_on(within(body(), ready(()))),
            Ok("body".to_owned())
        );
    }

    #[test]
    fn each_miss_reads_differently_in_the_log() {
        assert_eq!(
            [Miss::Timeout, Miss::Failed, Miss::Invalid].map(|miss| miss.to_string()),
            ["timeout", "request failed", "invalid answer"]
        );
    }
}
