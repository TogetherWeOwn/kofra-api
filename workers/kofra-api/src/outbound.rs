use std::{future::Future, pin::pin};

use futures_util::future::{Either, select};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    Breach,
    Turnstile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    Timeout,
    Failed,
    Invalid,
}

impl Check {
    const fn diagnostic(self, miss: Miss) -> &'static str {
        match (self, miss) {
            (Self::Breach, Miss::Timeout) => {
                "breach check: unavailable (timeout); password accepted"
            }
            (Self::Breach, Miss::Failed) => {
                "breach check: unavailable (request failed); password accepted"
            }
            (Self::Breach, Miss::Invalid) => {
                "breach check: unavailable (invalid answer); password accepted"
            }
            (Self::Turnstile, Miss::Timeout) => {
                "turnstile: check unavailable (timeout); sign-up refused"
            }
            (Self::Turnstile, Miss::Failed) => {
                "turnstile: check unavailable (request failed); sign-up refused"
            }
            (Self::Turnstile, Miss::Invalid) => {
                "turnstile: check unavailable (invalid answer); sign-up refused"
            }
        }
    }
}

const fn same_str(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = {
    let lines = [
        Check::Breach.diagnostic(Miss::Timeout),
        Check::Breach.diagnostic(Miss::Failed),
        Check::Breach.diagnostic(Miss::Invalid),
        Check::Turnstile.diagnostic(Miss::Timeout),
        Check::Turnstile.diagnostic(Miss::Failed),
        Check::Turnstile.diagnostic(Miss::Invalid),
    ];
    let mut i = 0;
    while i < lines.len() {
        assert!(!lines[i].is_empty());
        let mut j = i + 1;
        while j < lines.len() {
            assert!(!same_str(lines[i], lines[j]));
            j += 1;
        }
        i += 1;
    }
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Transport(TransportKind);

#[derive(Debug, PartialEq, Eq)]
enum TransportKind {
    Response { status: u16, body: Option<String> },
    Error,
}

impl Transport {
    pub(crate) fn response(status: u16, body: Option<String>) -> Self {
        Self(TransportKind::Response { status, body })
    }

    pub(crate) fn error() -> Self {
        Self(TransportKind::Error)
    }

    fn ok_text(self) -> Option<String> {
        match self.0 {
            TransportKind::Response { status: 200, body } => body,
            TransportKind::Response { .. } | TransportKind::Error => None,
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

pub(crate) trait Sink: sealed::Sealed {
    fn emit(&mut self, line: &'static str);
}

pub(crate) struct Console;

impl sealed::Sealed for Console {}

impl Sink for Console {
    fn emit(&mut self, line: &'static str) {
        worker::console_error!("{line}");
    }
}

pub(crate) async fn fetch(
    env: &worker::Env,
    request: worker::Result<worker::Request>,
) -> Transport {
    let Ok(request) = request else {
        return Transport::error();
    };
    let Ok(mut response) = crate::private_fetch::send(env, &request).await else {
        return Transport::error();
    };
    let status = response.status_code();
    let body = if status == 200 {
        response.text().await.ok()
    } else {
        None
    };
    Transport::response(status, body)
}

pub(crate) async fn run<T>(
    check: Check,
    fetch: impl Future<Output = Transport>,
    timer: impl Future<Output = ()>,
    parse: impl FnOnce(&str) -> Option<T>,
    sink: &mut impl Sink,
) -> Result<T, Miss> {
    let result = match select(pin!(fetch), pin!(timer)).await {
        Either::Left((transport, _)) => match transport.ok_text() {
            Some(body) => parse(&body).ok_or(Miss::Invalid),
            None => Err(Miss::Failed),
        },
        Either::Right(_) => Err(Miss::Timeout),
    };
    if let Err(miss) = result {
        sink.emit(check.diagnostic(miss));
    }
    result
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        future::{pending, ready},
    };

    use super::*;

    impl sealed::Sealed for Vec<&'static str> {}

    impl Sink for Vec<&'static str> {
        fn emit(&mut self, line: &'static str) {
            self.push(line);
        }
    }

    #[test]
    fn usable_answers_emit_no_diagnostic_and_beat_a_ready_timer() {
        for check in [Check::Breach, Check::Turnstile] {
            for timer_ready in [false, true] {
                let mut logs = Vec::new();
                let res = if timer_ready {
                    pollster::block_on(run(
                        check,
                        ready(Transport::response(200, Some("ok".to_owned()))),
                        ready(()),
                        |body| Some(body.to_owned()),
                        &mut logs,
                    ))
                } else {
                    pollster::block_on(run(
                        check,
                        ready(Transport::response(200, Some("ok".to_owned()))),
                        pending(),
                        |body| Some(body.to_owned()),
                        &mut logs,
                    ))
                };
                assert_eq!(res, Ok("ok".to_owned()));
                assert!(logs.is_empty(), "{check:?} logged on usable answer");
            }
        }
    }

    #[test]
    fn timeout_transport_failure_and_invalid_body_emit_distinct_diagnostics() {
        let marker = "synthetic-outbound-body-marker-9041";
        let expected = [
            (
                Check::Breach,
                "breach check: unavailable (timeout); password accepted",
                "breach check: unavailable (request failed); password accepted",
                "breach check: unavailable (invalid answer); password accepted",
            ),
            (
                Check::Turnstile,
                "turnstile: check unavailable (timeout); sign-up refused",
                "turnstile: check unavailable (request failed); sign-up refused",
                "turnstile: check unavailable (invalid answer); sign-up refused",
            ),
        ];

        for (check, timeout_line, failed_line, invalid_line) in expected {
            let mut parsed = false;
            let mut timeout_logs = Vec::new();
            let timeout = pollster::block_on(run(
                check,
                pending(),
                ready(()),
                |_| {
                    parsed = true;
                    Some(())
                },
                &mut timeout_logs,
            ));
            assert_eq!(timeout, Err(Miss::Timeout));
            assert!(!parsed);
            assert_eq!(timeout_logs, vec![timeout_line]);

            let mut transport_lines = BTreeSet::new();
            for transport in [
                Transport::error(),
                Transport::response(503, Some(marker.to_owned())),
                Transport::response(302, Some(marker.to_owned())),
                Transport::response(200, None),
            ] {
                let mut parsed = false;
                let mut failed_logs = Vec::new();
                let failed = pollster::block_on(run(
                    check,
                    ready(transport),
                    pending(),
                    |_| {
                        parsed = true;
                        Some(())
                    },
                    &mut failed_logs,
                ));
                assert_eq!(failed, Err(Miss::Failed));
                assert!(!parsed);
                assert_eq!(failed_logs, vec![failed_line]);
                transport_lines.insert(failed_logs[0]);
            }

            let mut invalid_logs = Vec::new();
            let invalid = pollster::block_on(run(
                check,
                ready(Transport::response(200, Some(marker.to_owned()))),
                pending(),
                |_| Option::<()>::None,
                &mut invalid_logs,
            ));
            assert_eq!(invalid, Err(Miss::Invalid));
            assert_eq!(invalid_logs, vec![invalid_line]);

            let distinct: BTreeSet<&str> = [
                timeout_logs[0],
                *transport_lines.iter().next().unwrap(),
                invalid_logs[0],
            ]
            .into_iter()
            .collect();
            assert_eq!(distinct.len(), 3);
            for line in distinct {
                assert!(
                    !line
                        .to_ascii_lowercase()
                        .contains(&marker.to_ascii_lowercase())
                );
            }
        }
    }
}
