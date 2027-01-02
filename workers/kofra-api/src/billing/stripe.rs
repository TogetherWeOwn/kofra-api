use hmac::{Hmac, Mac};
use serde::de::DeserializeOwned;
use sha2::Sha256;
use worker::{Env, Headers, Method, Request, RequestInit, RequestRedirect, Url};

use super::{BillingResult, Fault, db};

pub(super) struct Stripe {
    pub(super) key: String,
    pub(super) webhook_secret: String,
    pub(super) live: bool,
    pub(super) env: Env,
}

pub(super) enum MeterEventDelivery {
    Acknowledged,
    Duplicate,
}

/// Proof from Stripe (`Idempotent-Replayed: true` on a non-200 response) that the
/// earlier request under a creation key finished with an error and can no longer succeed.
pub(super) struct PermanentFailure(());

impl PermanentFailure {
    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self(())
    }
}

pub(super) enum CreateResult<T> {
    Done(T),
    /// Stripe repeated the error it saved for this key, so the request under it has ended.
    Failed(PermanentFailure),
}

/// Single key source for Stripe requests that create objects.
///
/// Keys never depend on wall-clock time. Moving from one key to the next requires a
/// `PermanentFailure` proof from Stripe recorded into D1 under the workspace lease.
pub(super) struct CreateKey {
    path: &'static str,
    key: String,
}

impl CreateKey {
    pub(super) fn customer(workspace: &str, failures: db::CustomerFailures) -> Self {
        let count = failures.get();
        let key = if count == 0 {
            format!("customer-{workspace}")
        } else {
            format!("customer-{workspace}-{count}")
        };
        Self {
            path: "/customers",
            key,
        }
    }

    pub(super) fn checkout(attempt: &str) -> Self {
        Self {
            path: "/checkout/sessions",
            key: format!("checkout-{attempt}"),
        }
    }

    pub(super) fn annual_overage(subscription: &str, failures: db::OverageFailures) -> Self {
        let count = failures.get();
        let key = if count == 0 {
            format!("annual-overage-{subscription}")
        } else {
            format!("annual-overage-{subscription}-{count}")
        };
        Self {
            path: "/subscription_items",
            key,
        }
    }

    pub(super) fn meter_event(identifier: &str, event_at: i64) -> Self {
        Self {
            path: "/billing/meter_events",
            key: format!("{identifier}-{event_at}"),
        }
    }

    #[cfg(test)]
    pub(super) fn as_str(&self) -> &str {
        &self.key
    }
}

fn is_create_path(path: &str) -> bool {
    let bare = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    matches!(
        bare,
        "/customers" | "/checkout/sessions" | "/subscription_items" | "/billing/meter_events"
    )
}

pub(super) struct TestMode<'a>(&'a Stripe);

pub(super) struct ReadOnly<'a>(&'a Stripe);

impl std::ops::Deref for TestMode<'_> {
    type Target = Stripe;

    fn deref(&self) -> &Stripe {
        self.0
    }
}

impl TestMode<'_> {
    pub(super) async fn delete<T: DeserializeOwned>(&self, path: &str) -> BillingResult<T> {
        self.0
            .send(Method::Delete, path, None, None)
            .await
            .map_err(|err| match err {
                Fault::NotFound => Fault::Unavailable,
                other => other,
            })
    }
}

impl ReadOnly<'_> {
    pub(super) fn live(&self) -> bool {
        self.0.live
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, path: &str) -> BillingResult<T> {
        self.0.get(path).await
    }
}

impl Stripe {
    #[cfg(test)]
    pub(super) fn offline(live: bool) -> Self {
        use worker::wasm_bindgen::{JsCast, JsValue};

        Self {
            key: String::new(),
            webhook_secret: String::new(),
            live,
            env: JsValue::NULL.unchecked_into(),
        }
    }

    pub(super) fn test_mode(&self) -> BillingResult<TestMode<'_>> {
        if self.live {
            return Err(Fault::BadConfig("test-mode Stripe keys"));
        }
        Ok(TestMode(self))
    }

    pub(super) fn read_only(&self) -> ReadOnly<'_> {
        ReadOnly(self)
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, path: &str) -> BillingResult<T> {
        self.call(path, None, None).await
    }

    pub(super) async fn get_existing<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> BillingResult<Option<T>> {
        match self.send(Method::Get, path, None, None).await {
            Ok(value) => Ok(Some(value)),
            Err(Fault::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Updates an existing Stripe object or opens an ephemeral redirect session.
    /// Creation endpoints must go through `create`, `create_once`, or `meter_event`.
    pub(super) async fn update<T: DeserializeOwned>(
        &self,
        path: &str,
        fields: &[(&str, &str)],
    ) -> BillingResult<T> {
        if is_create_path(path) {
            return Err(Fault::Unavailable);
        }
        self.call(path, Some(fields), None).await
    }

    /// Creates a Stripe object using a centralized `CreateKey`. After an error that Stripe
    /// did not repeat from an earlier request (`Idempotent-Replayed: true`), that request may
    /// still be running; only the same key is safe then, so this returns `Err(Fault::Unavailable)`.
    pub(super) async fn create<T: DeserializeOwned>(
        &self,
        target: &CreateKey,
        fields: &[(&str, &str)],
    ) -> BillingResult<CreateResult<T>> {
        let mut response = self
            .request(Method::Post, target.path, Some(fields), Some(&target.key))
            .await?;
        if response.status_code() == 200 {
            return Ok(CreateResult::Done(response.json().await?));
        }
        if response.headers().get("Idempotent-Replayed")?.as_deref() == Some("true") {
            return Ok(CreateResult::Failed(PermanentFailure(())));
        }
        Err(Fault::Unavailable)
    }

    /// Creates a Stripe object whose key never advances within the same logical attempt.
    pub(super) async fn create_once<T: DeserializeOwned>(
        &self,
        target: &CreateKey,
        fields: &[(&str, &str)],
    ) -> BillingResult<T> {
        match self.create(target, fields).await? {
            CreateResult::Done(value) => Ok(value),
            CreateResult::Failed(_) => Err(Fault::Unavailable),
        }
    }

    pub(super) async fn meter_event(
        &self,
        identifier: &str,
        fields: &[(&str, &str)],
        target: &CreateKey,
    ) -> BillingResult<MeterEventDelivery> {
        if target.path != "/billing/meter_events" {
            return Err(Fault::Unavailable);
        }
        let mut response = self
            .request(Method::Post, target.path, Some(fields), Some(&target.key))
            .await?;
        match response.status_code() {
            200 => {
                let answer: serde_json::Value = response.json().await?;
                if answer["identifier"] != identifier || answer["livemode"] != self.live {
                    return Err(Fault::Unavailable);
                }
                Ok(MeterEventDelivery::Acknowledged)
            }
            400 => {
                let answer = response.json().await?;
                if duplicate_identifier(&answer, identifier) {
                    Ok(MeterEventDelivery::Duplicate)
                } else {
                    Err(Fault::Unavailable)
                }
            }
            _ => Err(Fault::Unavailable),
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        path: &str,
        fields: Option<&[(&str, &str)]>,
        idempotency: Option<&str>,
    ) -> BillingResult<T> {
        let method = if fields.is_some() {
            Method::Post
        } else {
            Method::Get
        };
        self.send(method, path, fields, idempotency)
            .await
            .map_err(|err| match err {
                Fault::NotFound => Fault::Unavailable,
                other => other,
            })
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        fields: Option<&[(&str, &str)]>,
        idempotency: Option<&str>,
    ) -> BillingResult<T> {
        let mut response = self.request(method, path, fields, idempotency).await?;
        if response.status_code() == 404 {
            return Err(Fault::NotFound);
        }
        if response.status_code() != 200 {
            return Err(Fault::Unavailable);
        }
        Ok(response.json().await?)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        fields: Option<&[(&str, &str)]>,
        idempotency: Option<&str>,
    ) -> BillingResult<worker::Response> {
        let headers = Headers::new();
        headers.set("Authorization", &format!("Bearer {}", self.key))?;
        headers.set("Stripe-Version", "2026-11-18.endive")?;
        if let Some(key) = idempotency {
            headers.set("Idempotency-Key", key)?;
        }
        let mut init = RequestInit::new();
        init.with_redirect(RequestRedirect::Manual)
            .with_method(method);
        if let Some(fields) = fields {
            headers.set("Content-Type", "application/x-www-form-urlencoded")?;
            let mut form = Url::parse("https://example.com").map_err(|_| Fault::Unavailable)?;
            form.query_pairs_mut().extend_pairs(fields.iter().copied());
            init.with_body(Some(form.query().unwrap_or("").into()));
        }
        init.with_headers(headers);
        let url = format!("https://api.stripe.com/v1{path}");
        let request = Request::new_with_init(&url, &init)?;
        Ok(crate::private_fetch::send(&self.env, &request).await?)
    }
}

fn duplicate_identifier(answer: &serde_json::Value, identifier: &str) -> bool {
    let error = &answer["error"];
    if error["type"] != "invalid_request_error" {
        return false;
    }
    // Stripe v1 has returned this error without a machine-readable code.
    // Require the whole submitted identifier and leave unknown errors retryable.
    error["message"]
        .as_str()
        .and_then(|message| message.strip_prefix("An event already exists with identifier "))
        .is_some_and(|value| {
            let value = value.strip_suffix('.').unwrap_or(value);
            value == identifier
                || value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) == Some(identifier)
        })
}

pub(super) fn object_id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 100
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub(super) fn secret_key(key: &str, live: bool) -> bool {
    let prefixes = if live {
        ["sk_live_", "rk_live_"]
    } else {
        ["sk_test_", "rk_test_"]
    };
    prefixes.into_iter().any(|prefix| object_id(key, prefix))
}

pub(super) fn checkout_id(value: &str, live: bool) -> bool {
    object_id(value, if live { "cs_live_" } else { "cs_test_" })
}

pub(super) fn hosted_url(value: &str, host: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some(host)
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn digest(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut value = [0; 32];
    for (slot, pair) in value.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(value)
}

/// Stripe signs the exact bytes. Check every v1 signature to support secret rotation.
pub(super) fn verify(secret: &[u8], header: &str, body: &[u8], now: i64) -> bool {
    if header.len() > 4096 {
        return false;
    }
    let fields = || header.split(',').filter_map(|field| field.split_once('='));
    let mut timestamps = fields().filter(|(name, _)| *name == "t");
    let Some((_, timestamp)) = timestamps.next() else {
        return false;
    };
    if timestamps.next().is_some()
        || timestamp.is_empty()
        || !timestamp.bytes().all(|b| b.is_ascii_digit())
        || !timestamp
            .parse::<i64>()
            .is_ok_and(|t| t.abs_diff(now) <= 300)
    {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    fields()
        .filter(|(name, _)| *name == "v1")
        .filter_map(|(_, tag)| digest(tag))
        .any(|tag| mac.clone().verify_slice(&tag).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_test_keys_open_the_client_that_can_delete() {
        assert!(Stripe::offline(false).test_mode().is_ok());
        assert!(Stripe::offline(true).test_mode().is_err());
    }

    #[test]
    fn stripe_v1_duplicate_must_name_the_exact_meter_identifier() {
        let id = "kofra-example-1796411000-storage";
        let invalid_request = |message: String| json!({"error": {"type": "invalid_request_error", "message": message}});
        assert!(duplicate_identifier(
            &invalid_request(format!("An event already exists with identifier '{id}'.")),
            id,
        ));
        assert!(duplicate_identifier(
            &invalid_request(format!("An event already exists with identifier {id}")),
            id,
        ));
        for message in [
            format!("An event already exists with identifier {id}-other"),
            format!("An event already exists with identifier {id}. Another error."),
            format!("Invalid value for {id}"),
        ] {
            assert!(!duplicate_identifier(&invalid_request(message), id));
        }
        assert!(!duplicate_identifier(
            &json!({"error": {"type": "idempotency_error", "message": format!("An event already exists with identifier {id}")}}),
            id,
        ));
        assert!(!duplicate_identifier(&json!({"error": {}}), id));
    }

    #[test]
    fn create_keys_are_deterministic_and_advance_only_on_persisted_failures() {
        assert_eq!(
            CreateKey::customer("ws_fixture", db::CustomerFailures::for_test(0)).as_str(),
            "customer-ws_fixture"
        );
        assert_eq!(
            CreateKey::customer("ws_fixture", db::CustomerFailures::for_test(1)).as_str(),
            "customer-ws_fixture-1"
        );
        assert_eq!(
            CreateKey::annual_overage("sub_fixture", db::OverageFailures::for_test(0)).as_str(),
            "annual-overage-sub_fixture"
        );
        assert_eq!(
            CreateKey::annual_overage("sub_fixture", db::OverageFailures::for_test(1)).as_str(),
            "annual-overage-sub_fixture-1"
        );
        assert_eq!(
            CreateKey::checkout("att_fixture").as_str(),
            "checkout-att_fixture"
        );
        assert_eq!(
            CreateKey::meter_event("kofra-evt-1", 1_796_411_000).as_str(),
            "kofra-evt-1-1796411000"
        );
    }

    #[test]
    fn update_refuses_stripe_create_collection_paths() {
        let offline = Stripe::offline(false);
        for path in [
            "/customers",
            "/customers/",
            "/customers?expand[]=default_source",
            "/checkout/sessions",
            "/subscription_items",
            "/billing/meter_events",
        ] {
            assert!(is_create_path(path), "{path}");
            assert!(
                matches!(
                    pollster::block_on(offline.update::<serde_json::Value>(path, &[])),
                    Err(Fault::Unavailable)
                ),
                "Stripe::update must refuse {path} before sending a request"
            );
        }
        for path in [
            "/customers/cus_123",
            "/subscriptions/sub_123",
            "/checkout/sessions/cs_test_123/expire",
            "/billing_portal/sessions",
        ] {
            assert!(!is_create_path(path), "{path}");
        }
    }
}
