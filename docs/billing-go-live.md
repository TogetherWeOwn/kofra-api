# Billing go-live

Billing defaults to off in production. Keep it off for the first production release.
The console renders the seller details and retention period from the API's versioned terms.

## Publish the prepaid catalog

The public plans endpoint can show verified prepaid rates while checkout stays gated.
Store the approved inputs in the target environment's `KOFRA_PREPAID_CATALOG` secret.
The JSON has `prepaid_monthly_cents` in one-, two-, three-year order, plus
`founders_monthly_cents`, `founders_minimum_tb`, `founders_limit`,
`download_multiple` and `extra_per_gb_cents`. Rates use cents per decimal TB-month.
Each Stripe price charges one whole TB for its full term. The response gives the
price per TB and the total at the offer's minimum size. Founders eligibility uses
the three-year term, the configured minimum and a total account cap. Stripe stores
the eligibility as product metadata. A future checkout must enforce that eligibility
before it creates a session. Introductory discounts are off.

Set `STRIPE_ACCOUNT_ID` and a restricted `STRIPE_PREPAID_CATALOG_READ_KEY` with
Accounts, Products and Prices read access. For the provisioning and rollback runs,
also supply `STRIPE_PREPAID_CATALOG_WRITE_KEY` with Accounts read and Products and
Prices write access.
Keep `SELF_SERVE_ENABLED` off. With `PREPAID_PLANS_ENABLED=true`, dispatch the
protected release with `prepaid_catalog=provision` on staging. Use the same action
when promoting that run to production through the release gate. The release reads back both products
and all four prices before publishing and checks the public response afterwards.
Ordinary releases with publication enabled repeat the read-only verification.

For rollback, turn `PREPAID_PLANS_ENABLED` off and rehearse the protected release
with `prepaid_catalog=archive` on staging. Use the same action when promoting the
rehearsed run to production. It withdraws the list, verifies HTTP 404, and then
archives the matching Stripe prices and products. Reprovisioning identical terms
restores the same objects. Keep the write key scoped to these operations and
remove it from the release environment after the watch closes.

## Provision Stripe

Use the reviewed `KOFRA_BILLING_CATALOG` and the Stripe Tax product classification
approved for the service in `STRIPE_PRODUCT_TAX_CODE`. The catalog supplies
`DOWNLOAD_MULTIPLE`, the capacity of each fixed block and its term. Set exact
`monthly_cents` for each one-term block to the rate in cents times its capacity in TB.
A Founders product can declare its locked price directly and set `FOUNDERS_LIMIT`.
All terms on that product draw from the same cap.

From the Kofra API checkout, set `KOFRA_SELLER_CONFIG_DIR` to the absolute path of
`packages/billing-policy` in the exact Kofra Web checkout used for the release.
Stripe provisioning and billing-enabled releases require the seller legal name to fit the
subscription statement descriptor. Run
`node tools/release/stripe-provision.mjs --plan` to see the intervals and
Stripe billing units without calling Stripe. Compare the output to the approved
PAYG, fixed-term, Founders and overage prices, including any first-term amount,
before provisioning.
Set `STRIPE_ACCOUNT_ID` and `STRIPE_PROVISIONING_KEY` in the operator process.
For staging, set `STRIPE_WEBHOOK_ORIGIN` to the staging public API HTTPS origin.
The provisioner appends `/webhooks/stripe`. The public API serves the endpoint
when billing is enabled and verifies the signature and Stripe mode before processing events.

With the sandbox key, run the following command using a private path outside every
checkout.

```sh
node tools/release/stripe-provision.mjs --apply test "$billing_receipt"
```

The provisioner reads back matching products, prices, summed meters, Portal
configuration and webhook endpoint. A rerun with a receipt uses read-only requests
and fails on drift. If the webhook was created before the receipt could be written, recover its
signing secret in Stripe Workbench. Set `STRIPE_WEBHOOK_ID` and
`STRIPE_WEBHOOK_SECRET` in the process and rerun with a fresh receipt path. The
provisioner writes the receipt with owner-only permissions.

If an existing product predates the descriptor, review its ID and current descriptor in the
matching Stripe mode. Through the protected release gate, update only `statement_descriptor`
on the existing product to the value shown by `--plan`. Rerun verification with the original
receipt. Keep the existing product, price and subscription IDs.

For any approved first-term discount, provision the product and price first.
Create the coupon with the catalog's `coupon_id`, a duration of `once`, and
eligibility limited to the exact product shown in the plan. Set the USD amount
off to the renewal `cents` minus `firstTermCents`. Verify it in Checkout before
enabling the offer.

Wire these values into the matching protected release environment as GitHub
environment secrets. Pass secret values through stdin. Keep the receipt private.
Use a separate restricted runtime key and keep the provisioning key in the
operator process.

| Secret                        | Source                               |
| ----------------------------- | ------------------------------------ |
| `STRIPE_SECRET_KEY`           | Mode-specific restricted runtime key |
| `STRIPE_WEBHOOK_SECRET`       | Provisioner receipt                  |
| `STRIPE_PRICE_IDS`            | Receipt object serialized as JSON    |
| `STRIPE_METER_DOWNLOAD`       | Provisioner receipt                  |
| `STRIPE_PORTAL_CONFIGURATION` | Provisioner receipt                  |
| `KOFRA_BILLING_CATALOG`       | Approved catalog JSON                |

Stripe Tax needs an active live account configuration with the seller's tax origin
and applicable registrations. Verify the registration inventory and tax outcomes in
the jurisdictions served. Checkout enables automatic tax and uses tax-inclusive
prices for EU and UK consumers. Verify that the billing address and displayed tax
treatment agree before enabling purchases. Set subscription payment retries to a
two-week window in Stripe Revenue Recovery. Verify the retry schedule in the
isolated test account.

## Staging Stripe sandbox journey

On 2026-12-02, the staging console used a synthetic workspace, an isolated
storage fixture, and Stripe test mode for a one-year prepaid plan.

| Observed at (UTC) | Step                          | Result | Evidence                                                                                                                                       |
| ----------------- | ----------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| 19:53:35          | Checkout before the fix       | Fail   | Stripe rejected the retired `payment_method_types` field.                                                                                      |
| 19:56:16          | Console redirect before fix   | Fail   | Stripe created a session. The console returned HTTP 500 because the redirect lacked an explicit external origin.                               |
| 20:00:40          | Hosted Checkout               | Pass   | The staging console returned HTTP 303 to Stripe Checkout in sandbox mode.                                                                      |
| 20:03:12          | Payment and subscription      | Pass   | A Stripe test card completed Checkout and Stripe reported the subscription active and the invoice paid.                                        |
| 20:03:42          | Signed webhook and invoice    | Pass   | Staging processed `checkout.session.completed` and `invoice.paid` and recorded verified payment.                                               |
| 20:04:16          | Customer Portal               | Pass   | The Stripe-hosted Portal showed the test subscription and invoice history.                                                                     |
| 20:05:50          | Declined subscription invoice | Pass   | A Stripe decline test card returned `card_declined` and Stripe emitted `invoice.payment_failed`.                                               |
| 20:05:53          | Full refund                   | Pass   | Stripe reported a successful refund for the full paid invoice amount.                                                                          |
| 20:09:14          | Signed failed invoice webhook | Pass   | After a Stripe resend, staging marked `invoice.payment_failed` processed, stored the failure timestamp, and queued the payment-failure notice. |

## Metered usage

Pay-as-you-go storage and extra downloads are billed through Stripe meter events.
Stripe sets an invoice's metered lines when it creates the invoice. An event dated in a
period that has already ended is accepted but never invoiced, even while the draft is
held. The Worker therefore reports a period once its last full UTC day has ended,
normally hours before the period ends.

- A subscription's first period starts billing at the first UTC midnight after
  Checkout. Later periods cover the UTC days from the day they start up to, but not including, the day they end. On renewal the next period bills that day, so each day is billed once. When a subscription ends, its last partial day is not billed.
- Nothing is sent in the last five minutes of a period. A late event is dated when
  it is sent and billed on the subscription's next invoice.
- Before sending, the Worker reads the metered subscription item from Stripe.
  If the candidate timestamp falls outside the current Stripe period, or the
  read fails, the event stays pending within the existing retry window.
- An event for an ended or replaced subscription is logged and left for
  reconciliation.
- When Stripe identifies a retry as a duplicate of the same meter event,
  the Worker stops retrying and leaves the delivery unconfirmed for
  reconciliation. The duplicate response gives no invoice or acceptance time.
- A report never covers a day an earlier report covered, even after a billing cycle
  reset.
- The meter queue retires a period once its recorded bounds prove that no UTC
  day is left for that period to bill. Periods awaiting daily usage or an earlier
  webhook can still be retried.

Staging may set `BILLING_METER_EVENTS_ENABLED=true`. Production meter delivery stays
off until the live invoice reconciliation and activation review are complete.

### Compare a closed period with Stripe

Send `POST /operator/v1/billing/meter-reconciliation` to the API with the existing
operator bearer. Set `workspace_id` to the workspace and `period_start` to the
exact `billing_usage_periods.start_at` in Unix seconds. Send both in the JSON
body. The lookup is read-only and scoped to one workspace and period, including
when a later start shortened the period after a billing-cycle reset.
The billing Stripe credential needs read access to meter event summaries.

The endpoint returns `waiting_for_summary` until a day after the period closes,
allowing time for delivery retries and Stripe's asynchronous aggregation. After
that it returns storage and download quantities in decimal MB. An absent local
report returns `report_missing`, distinct from a recorded zero. If a Stripe
minute straddles the period boundary, the response gives the totals with and
without the partial boundary minutes. A difference returns `boundary_usage` for
manual review. Otherwise a difference from the report returns
`quantity_mismatch`. Equal quantities with unconfirmed or re-dated delivery
return `delivery_unconfirmed`.

Run the comparison for each recently closed PAYG period during the rollout.
Investigate any result other than `summary_match`, or a failed lookup, before
using the quantities. Check the finalized invoice line items separately. Stripe's
event summary can include an event accepted after invoice creation, and the
endpoint never retries delivery or edits an invoice.

## Production release with billing off

Release the exact staging artifact with `BILLING_ENABLED=false`. Apply the billing
schema in a separate protected `release.yml` run with `target=production`, the
reviewed `staging_run`, `staging_sha`, and `staging_digest`, and `billing_schema=true`. Follow the production backup
and restore rehearsal before the schema run. It snapshots D1, applies
`0006_billing.sql` and `0010_funnel_first_put.sql`, and verifies both migrations
without deploying either Worker. The staging migration names carry forward, so
an already migrated database skips those files. For a code rollback, restore
the previous Worker versions with billing off and retain the additive schema.

## Future live activation

For a separately reviewed live launch, compare the provisioner's `--plan`
output with the approved live catalog. The apply command requires live charges
and payouts to be enabled and active Stripe Tax settings.

```sh
STRIPE_WEBHOOK_ORIGIN=https://api.kofra.app \
  node tools/release/stripe-provision.mjs --apply live "$billing_receipt"
```

Use the private receipt to set the production secrets in the table above.
Set the production `BILLING_ALLOWED_ACCOUNTS` secret to the approved workspace
IDs, comma-separated. A billing-enabled production release requires
`SELF_SERVE_ENABLED=false` and only offers prepaid plans that match the tenant's
verified storage limit. An enrolled workspace needs a verified payment to issue
upload keys. Removing an unpaid workspace from the list restores its ordinary
write policy. An open Stripe Checkout session remains payable until it expires.
To stop it earlier, expire it in Stripe. Keep meter delivery and automatic
billing data deletion off. Public self-serve requires a separate release change.

Use separate account-level restricted keys. Grant the following resource access
in the Stripe Dashboard. Write access includes the reads on that resource.

| Runtime resource             | Access                                  | Calls                                                                                                              |
| ---------------------------- | --------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| Customers                    | Write                                   | Search, create, and update the invoice footer on `/customers`                                                      |
| Checkout Sessions            | Write                                   | List, retrieve, and create `/checkout/sessions`                                                                    |
| Prices                       | Read                                    | Retrieve `/prices/{id}` and check its amount, recurrence and tax behavior                                          |
| Coupons                      | Read, if a first-term coupon is offered | Retrieve `/coupons/{id}` with the eligible products expanded                                                       |
| Customer Portal              | Write                                   | Retrieve `/billing_portal/configurations/{id}` and create `/billing_portal/sessions`                               |
| Subscriptions                | Write                                   | Retrieve and update `/subscriptions/{id}` and attach the prepaid plan's overage item through `/subscription_items` |
| Invoices and Payment Methods | Read                                    | Read the expanded latest invoice, its payments, and the default payment method in the subscription response        |

Meter Events Write is needed only for `POST /billing/meter_events` when meter
delivery is released. The runtime verifies webhooks with `STRIPE_WEBHOOK_SECRET`.

| Provisioning resource          | Access | Calls                                               |
| ------------------------------ | ------ | --------------------------------------------------- |
| Accounts                       | Read   | `GET /account` to verify the account and activation |
| Tax Settings and Registrations | Read   | `GET /tax/settings`                                 |
| Checkout Sessions              | Read   | Includes Tax Codes access for `GET /tax_codes/{id}` |
| Billing Meters                 | Write  | List and create `/billing/meters`                   |
| Products                       | Write  | Retrieve and create `/products`                     |
| Prices                         | Write  | Find and create `/prices`                           |
| Customer Portal                | Write  | List and create `/billing_portal/configurations`    |
| Webhook Endpoints              | Write  | List and create `/webhook_endpoints`                |

Coupon creation, Tax registration, and refunds are separate operations. The
provisioning key stays outside the release environment.
[Stripe permission reference](https://docs.stripe.com/stripe-apps/reference/permissions)

## Release evidence

1. Prove a finite retention bound for every recoverable copy of erased member data,
   including database restores, retained object versions, recovery and key copies,
   and logs. Verify a scoped synthetic erasure and that restoring a backup cannot
   resurrect access. Set the proved `BACKUP_PURGE_DAYS` in the release environment
   and check that the rendered terms show that value.
2. Verify a real storage tenant with an authoritative limit and a final previous
   UTC day of traffic. In staging, run the production build against Stripe test
   mode. Sign in as a synthetic owner, confirm `checkout_ready`, accept current
   terms, and complete hosted Checkout. Check the signed webhook, paid capacity,
   the Customer Portal and a declined payment. Exercise PAYG first-payment admission,
   full-day meter reconciliation and tax-inclusive and exclusive invoices.
   Before allowing purchases, pause new Checkout links and record the Stripe cutover start.
   Inventory Kofra subscriptions and open sessions for the affected prices. Save the previous
   product descriptors and customer footers privately before the first Stripe write. Through
   the protected release gate, set and read back the approved footer for each customer with an
   affected subscription or open Checkout session. Expire any open session whose customer
   footer cannot be verified. Keep purchases paused while any affected subscriber's footer
   remains unverified. Account for all sessions that completed and all invoices finalized during
   the cutover, including renewal invoices. Check the first
   finalized test-mode invoice, resolve any mismatch through the reviewed billing correction
   path, and record the final inventory and cutover end before resuming purchases. Restore the
   recorded Stripe settings separately if rolling back the Worker requires undoing those changes.
3. Verify that a failed payment retries for 14 days. Confirm read-only access on day
   14, subscription end on day 44, warnings on days 67 and 73, and scoped erasure on
   day 74. Verify that recovery restores writes and cancels pending deletion. The
   existing timeline test verifies job dates. The storage and email effects require
   an end-to-end staging run.
4. Verify refunds, withdrawal, and renewal disclosures. Apply the billing schema
   through the reviewed migration release. Stage the exact production artifact
   with billing off, pass its smoke checks, and use the protected production
   promotion. Keep the previous artifact available for rollback.

## Human inputs

- The Kofra Web release bundle supplies the legal name and support address. The protected
  release environment supplies `SELLER_ADDRESS` and `SELLER_JURISDICTION`. A billing-enabled
  release must also set `SELLER_LEGAL_NAME` to the bundled legal name. Stripe's public
  business profile supplies the branding and contact details for Stripe receipts.
- The release validates `PRIVACY_EMAIL` and `DMCA_AGENT` from protected settings when supplied.
  The legal site uses the corresponding values in its protected configuration.
- For Stripe activation, the legal entity and business information Stripe requests
  for its country and business type. This includes the entity name, business address,
  entity type, tax or registration number where required, and website or description
  of what is sold.
- Stripe's identity verification for the authorized representative and any required
  owners, directors, or controllers. This can include legal name, date of birth,
  residential address, government identification and ownership information.
- Payout bank details in Stripe, including account holder, routing or bank identifier
  and account number or IBAN as applicable. Enter any existing tax registrations
  and complete tax registration where required.

Enter account activation, identity and bank details in Stripe's verified onboarding
flow. Product, price, meter, Portal and webhook IDs come from provisioning. An
authorized operator issues the runtime API key and wires the receipt into the
protected release environment.
