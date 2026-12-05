//! Which service answers a request, by entry point and path. Pure, so the
//! rules are tested natively.
//!
//! - The public hostname (the default entry point) serves the API, `/v1/*`,
//!   with API tokens. It also has one Stripe-signed webhook route.
//! - The console's private service binding (the `Console` named entry point,
//!   which has no route) serves the API with console session assertions and
//!   the account interface, `/account/v1/*`. The account interface does not
//!   exist anywhere else: on the public entry point it is `404`, the same
//!   answer as any unknown path.

use kofra_api_core::http::Ingress;

/// The service for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// `kofra_api_core::Api::handle`
    Api,
    /// `kofra_account::handler::handle`
    Account,
    /// Billing interface, gated by the shell before configuration or body reads.
    Billing,
    /// The operator interface (`crate::operator`), gated by the shell before
    /// configuration or body reads.
    Operator,
    /// The public price list ([`PLANS`]), on both entry points, gated by the
    /// shell on the self-serve flag.
    Plans,
    /// `404`
    NotFound,
}

/// The public price list: no credentials, nothing about any workspace.
pub const PLANS: &str = "/public/v1/plans";

/// The service for `path` (percent-encoded, without the query) on `ingress`.
pub fn target(ingress: Ingress, path: &str) -> Target {
    if path == "/v1" || path.starts_with("/v1/") {
        return Target::Api;
    }
    if path == PLANS {
        return Target::Plans;
    }
    if ingress == Ingress::Console && path.starts_with(kofra_account::handler::PREFIX) {
        return Target::Account;
    }
    if ingress == Ingress::Console && crate::billing::routed(path) {
        return Target::Billing;
    }
    if ingress == Ingress::Public && path == crate::billing::PUBLIC_WEBHOOK {
        return Target::Billing;
    }
    if ingress == Ingress::Public && crate::operator::routed(path) {
        return Target::Operator;
    }
    Target::NotFound
}

/// Response header that carries [`operation`] to `entry.mjs`, which writes
/// it on the request's log line and removes it before the answer leaves.
pub const OPERATION_HEADER: &str = "Kofra-Operation";

/// Serialized response bytes, read and removed by the request logger.
pub const BODY_BYTES_HEADER: &str = "Kofra-Body-Bytes";

/// The name a request's log line gives its operation: the contract's
/// operation ID for the API (`buckets.list`), the service for the console's
/// private interfaces, `unrouted` for anything else. A fixed name, never
/// path data (paths hold bucket names and IDs).
pub fn operation(target: Target, method: &str, path: &str) -> &'static str {
    match target {
        Target::Api => kofra_api_core::router::route(method, path).map_or("unrouted", |m| m.op.id),
        Target::Account => "account",
        Target::Billing => "billing",
        Target::Operator => "operator",
        Target::Plans => "plans",
        Target::NotFound => "unrouted",
    }
}

/// Largest request body read. The API and the account interface each
/// refuse smaller bodies themselves; this only stops a large one from
/// being read into memory.
pub const MAX_BODY: u64 = 1024 * 1024;

/// Whether a declared `Content-Length` may be read.
pub fn body_allowed(content_length: Option<&str>) -> bool {
    match content_length {
        None => true,
        Some(v) => v.trim().parse::<u64>().is_ok_and(|n| n <= MAX_BODY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_interface_exists_only_on_the_console_binding() {
        use Ingress::{Console, Public};
        assert_eq!(target(Public, "/v1/buckets"), Target::Api);
        assert_eq!(target(Console, "/v1/buckets"), Target::Api);
        assert_eq!(target(Public, "/v1"), Target::Api);
        assert_eq!(
            target(Console, "/account/v1/session/resolve"),
            Target::Account
        );
        assert_eq!(
            target(Public, "/account/v1/session/resolve"),
            Target::NotFound
        );
        assert_eq!(target(Public, "/account/v1/"), Target::NotFound);
        assert_eq!(target(Console, "/account/v2/x"), Target::NotFound);
        assert_eq!(target(Console, "/v10/x"), Target::NotFound);
        assert_eq!(target(Public, "/"), Target::NotFound);
    }

    #[test]
    fn the_public_price_list_is_on_both_entry_points_and_nowhere_else() {
        use Ingress::{Console, Public};
        assert_eq!(target(Public, "/public/v1/plans"), Target::Plans);
        assert_eq!(target(Console, "/public/v1/plans"), Target::Plans);
        assert_eq!(target(Public, "/public/v1/plans/"), Target::NotFound);
        assert_eq!(target(Public, "/public/v1/plans/x"), Target::NotFound);
        assert_eq!(target(Public, "/public/v1"), Target::NotFound);
        assert_eq!(operation(Target::Plans, "GET", "/public/v1/plans"), "plans");
    }

    #[test]
    fn checkout_and_private_billing_routes_stay_on_the_console_binding() {
        for endpoint in [
            "state",
            "checkout",
            "portal",
            "cancel",
            "withdraw",
            "webhook",
            "first-put",
        ] {
            let path = format!("/billing/v1/{endpoint}");
            assert_eq!(target(Ingress::Public, &path), Target::NotFound);
            assert_eq!(target(Ingress::Console, &path), Target::Billing);
        }
        assert_eq!(
            target(Ingress::Console, "/billing/v1/other"),
            Target::NotFound
        );
    }

    #[test]
    fn the_operator_interface_exists_only_on_the_public_entry_point() {
        assert_eq!(
            target(Ingress::Public, "/operator/v1/invites"),
            Target::Operator
        );
        assert_eq!(
            target(Ingress::Console, "/operator/v1/invites"),
            Target::NotFound
        );
        assert_eq!(target(Ingress::Public, "/operator/v1"), Target::NotFound);
    }

    #[test]
    fn the_stripe_webhook_has_one_exact_public_path() {
        use Ingress::{Console, Public};
        assert_eq!(target(Public, "/webhooks/stripe"), Target::Billing);
        assert_eq!(target(Public, "/webhooks/stripe/"), Target::NotFound);
        assert_eq!(target(Console, "/webhooks/stripe"), Target::NotFound);
    }

    #[test]
    fn operations_are_fixed_names_never_path_data() {
        assert_eq!(operation(Target::Api, "GET", "/v1/buckets"), "buckets.list");
        assert_eq!(operation(Target::Api, "GET", "/v1/account"), "account.get");
        assert_eq!(
            operation(Target::Api, "GET", "/v1/buckets/member-photos"),
            "buckets.get"
        );
        assert_eq!(operation(Target::Api, "PUT", "/v1/buckets"), "unrouted");
        assert_eq!(operation(Target::Api, "GET", "/v1/secret-path"), "unrouted");
        assert_eq!(
            operation(Target::Account, "POST", "/account/v1/invites/abc"),
            "account"
        );
        assert_eq!(
            operation(Target::Billing, "POST", "/billing/v1/webhook"),
            "billing"
        );
        assert_eq!(
            operation(Target::Operator, "POST", "/operator/v1/invites"),
            "operator"
        );
        assert_eq!(operation(Target::NotFound, "GET", "/x"), "unrouted");
    }

    #[test]
    fn a_path_outside_v1_gets_the_api_hint_only_when_v1_would_reach_an_operation() {
        // The router never sees these paths, so the shell asks it for the
        // answer to `Target::NotFound`.
        let detail = |ingress, method, path: &str| {
            assert_eq!(target(ingress, path), Target::NotFound, "{path}");
            kofra_api_core::router::not_found(method, path).detail
        };
        assert_eq!(
            detail(Ingress::Public, "POST", "/objects/presign").as_deref(),
            Some("No such endpoint. Paths in this API start with `/v1`.")
        );
        assert_eq!(
            detail(Ingress::Public, "GET", "/objects/presign").as_deref(),
            Some("No such endpoint. Paths in this API start with `/v1`. That path takes POST.")
        );
        // The private interfaces and the closed routes are not mentioned.
        for path in [
            "/account/v1/",
            "/account/v1/workspaces",
            "/operator/v1",
            "/billing/v1/webhook",
            "/public/v1/plans/",
            "/",
        ] {
            assert_eq!(detail(Ingress::Public, "GET", path), None, "{path}");
        }
    }

    #[test]
    fn large_declared_bodies_are_not_read() {
        assert!(body_allowed(None));
        assert!(body_allowed(Some("1048576")));
        assert!(!body_allowed(Some("1048577")));
        assert!(!body_allowed(Some("-1")));
        assert!(!body_allowed(Some("lots")));
    }
}
