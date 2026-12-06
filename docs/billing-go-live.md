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

## Staging dunning notice probe

The `Billing dunning probe` workflow checks in Stripe test mode that one subscription
dunning episode yields one actionable payment-failure notice on staging. Stripe retries,
manual retries and a replayed webhook must not add a second notice.

The probe seeds a synthetic owner, workspace and paid prepaid subscription. The owner
address is synthetic and outside `MAIL_ALLOW`, so staging keeps the notice in its outbox.
The subscription runs on a Stripe test clock that starts one term before the wall clock.
Every Stripe event is therefore dated no later than the wall clock, whichever time Stripe
stamps on it. The probe then runs two dunning episodes:

1. The renewal invoice fails. The clock advances through Stripe's retry schedule, and
   manual retries with the failing test card bring the count to at least three
   `invoice.payment_failed` events. The probe also resends one event, signed with the
   staging webhook secret. It then checks that staging processed every event, queued
   one notice dated at the first failure, and ignored the resent event.
2. A good card pays the invoice before the hourly notice run. The account returns to
   active and the first notice is no longer deliverable.
3. A new billing period fails at least twice and queues one new notice.
4. After the next hourly notice run, the probe expects one delivered notice and one
   `Kofra payment failed` outbox message. The first notice is retired undelivered.

The run starts right after an hourly notice run if fewer than 30 minutes remain, so the
episodes finish before the next run. The cleanup job runs even after a failure. It cancels
the subscription, then deletes the customer and test clock. It deletes the seeded rows and
the rows staging derived from them, and reads back zero for each. To erase an interrupted
run, dispatch the workflow with `recover` set to that `run-id:attempt`; every earlier attempt of the
dispatched run is erased too, but a recovered run erases only the attempt named. Staging keeps its
processed-event records, which are not tied to a workspace. The log and step summary carry
counts, step names and UTC times only.

### Run the probe

Workflows with the `staging` environment run only from `main`. Before changing staging,
check that no release or probe is in flight. Keep the billing-on window short, because
the settings and the release are shared:

```sh
gh run list -R TogetherWeOwn/kofra-api --workflow release.yml --limit 5
gh run list -R TogetherWeOwn/kofra-api --workflow billing-dunning-probe.yml --limit 5
```

1. Note the staging variables you will change, so step 5 can put them back, and check that
   staging has no storage secrets of its own (the script refuses to replace them):

   ```sh
   gh variable list --env staging -R TogetherWeOwn/kofra-api
   gh secret list --env staging -R TogetherWeOwn/kofra-api
   ```

   Deploy the temporary storage fixture with `CLOUDFLARE_API_TOKEN` and
   `CLOUDFLARE_ACCOUNT_ID` in the operator process. It is a `workers.dev` test site with
   no routes. The script generates new service tokens and sets the four staging storage
   secrets through stdin: `STORAGE_SERVICE`, `STORAGE_ENTRYPOINT`, `STORAGE_MGMT_TOKEN` and
   `STORAGE_MGMT_TOKEN_CONFIRMED`. It stops if any of them already exists.

   ```sh
   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --deploy
   ```

2. Set the staging variables through stdin. `BACKUP_PURGE_DAYS` is a staging test value
   only. It is not the production legal value; never copy it to production. Cost
   telemetry stays off for the window, because its scope names the real storage Worker
   and the release refuses a different `STORAGE_SERVICE`.

   ```sh
   printf true | gh variable set BILLING_ENABLED --env staging -R TogetherWeOwn/kofra-api
   printf 30 | gh variable set BACKUP_PURGE_DAYS --env staging -R TogetherWeOwn/kofra-api
   printf false | gh variable set COST_TELEMETRY_ENABLED --env staging -R TogetherWeOwn/kofra-api
   ```

3. Release staging: `gh workflow run release.yml -R TogetherWeOwn/kofra-api --ref main
-f target=staging`. The webhook boundary check must report the enforced Stripe webhook
   gate. An unsigned POST returns HTTP 400.
4. Dispatch the probe: `gh workflow run billing-dunning-probe.yml -R TogetherWeOwn/kofra-api
--ref main -f target=staging`. Run it twice, one after the other: GitHub keeps one pending
   run per workflow and cancels an older pending one. The probe refuses to start while a
   release is running or queued, and it holds no release lock, so a release can start while
   it runs. Do not release staging during the window unless rolling back. Copy the step
   summary rows into the evidence table below.
5. Restore staging to billing off with the values noted in step 1, then delete the fixture
   once no release binds it. The sketch below assumes `BACKUP_PURGE_DAYS` was unset and
   `COST_TELEMETRY_ENABLED` was `true`; use the noted values instead if they differed:

   ```sh
   printf false | gh variable set BILLING_ENABLED --env staging -R TogetherWeOwn/kofra-api
   gh variable delete BACKUP_PURGE_DAYS --env staging -R TogetherWeOwn/kofra-api
   printf true | gh variable set COST_TELEMETRY_ENABLED --env staging -R TogetherWeOwn/kofra-api
   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --unset
   gh workflow run release.yml -R TogetherWeOwn/kofra-api --ref main -f target=staging
   ```

   Wait for the restoring release to succeed. The dispatch returns before the run exists, so
   list the runs (`gh run list -R TogetherWeOwn/kofra-api --workflow release.yml --event
workflow_dispatch --limit 3 --json databaseId,createdAt,status`) until one created after
   the dispatch shows. Do not take the step 3 run. Then `gh run watch <run-id>
--exit-status -R TogetherWeOwn/kofra-api`. Only then delete the fixture, because until then
   the live staging API still binds it:

   ```sh
   node workers/kofra-api/test-site/dunning-storage/dunning-storage.mjs --delete
   ```

   The restored release must report HTTP 404 for an unsigned webhook. The delete step must
   read back the fixture as absent. `--unset` runs only while the fixture Worker exists. The
   hourly test site sweep removes a forgotten fixture Worker after 24 idle hours, but it does
   not remove the staging settings that name it. If the sweep got there first, `--unset`
   refuses. Check the four secrets were the fixture's (their updated times in `gh secret list` match the fixture deploy), then delete them by hand
   (`gh secret delete <name> --env staging -R TogetherWeOwn/kofra-api` for each of
   `STORAGE_SERVICE`, `STORAGE_ENTRYPOINT`, `STORAGE_MGMT_TOKEN` and
   `STORAGE_MGMT_TOKEN_CONFIRMED`), restore the variables and release staging, or the next
   staging release fails on the missing Worker.

The probe uses `STRIPE_SECRET_KEY` unless the staging environment also holds
`STRIPE_PROBE_KEY`. A restricted runtime key usually lacks the probe's access. In that
case, set `STRIPE_PROBE_KEY` to a test-mode key for the same Stripe account with this
access:

- Test clocks, Customers, Payment Methods, Subscriptions and Invoices: write.
- Events, Webhook Endpoints and Prices: read.

Remove it after the runs.

### Dunning probe evidence

Record each run's step summary rows here, with UTC times, and the Stripe event counts
from its summary line.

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

Start a rollout readback with a bounded count of candidate periods in the
target billing database. Use the start and end of the last seven full UTC
days in Unix seconds for `?1` and `?2`. Confirm with `EXPLAIN QUERY PLAN` that
the inner query uses the close-time index for the range lookup.

```sql
SELECT COUNT(*) AS period_rows,
       COUNT(storage_meter_id) AS payg_candidates
FROM (
  SELECT storage_meter_id
  FROM billing_usage_periods
  WHERE end_at >= ?1 AND end_at < ?2
  ORDER BY end_at
  LIMIT 101
);
```

This count uses recorded end times. The per-period check below accounts for
billing-cycle resets. If `period_rows` is 101, split the date range before
reporting coverage. With zero candidates in a complete window, record that
there were no PAYG periods with a recorded close in that window. If the billing
schema is absent or the read fails, record coverage as unavailable. Repeat the
readback once the schema and comparison route are available.

For each candidate, look up its keys in the authorized billing records. Send
`POST /operator/v1/billing/meter-reconciliation` to the API with the existing
operator bearer. Send `workspace_id` and the exact `billing_usage_periods.start_at`
as `period_start` in Unix seconds in the JSON body. The lookup is read-only and
scoped to one workspace and period, including when a later start shortened the
period after a billing-cycle reset. The billing Stripe credential needs read
access to meter event summaries.

Use the effective period close for triage. The endpoint returns
`waiting_for_summary` until 24 hours after that close to allow for delivery retries
and Stripe's asynchronous aggregation. Record the period as pending and repeat the
same lookup at or after close plus 24 hours. An authorized `404 not_found` can mean
the route is unavailable or the lookup found no supported PAYG period. Confirm
the deployed route, target environment, and exact period start before recording a
missing period. For `503 service_unavailable`, honor `Retry-After` and check the
billing database and Stripe summary access if it persists.

When the status is `compared`, triage storage and download independently. The
quantities are whole decimal MB. The inner Stripe total excludes partial boundary
minutes and the outer total includes them.

| Meter outcome                                                                  | Operator action                                                                                                                                                                                                                                                        |
| ------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `report_missing`                                                               | Check whether any full UTC billing day remained for the meter. If usage was expected, check daily usage availability and earlier billing webhook processing. Record the missing report separately from a report with quantity zero.                                    |
| `delivery_unconfirmed`, or `quantity_mismatch` with either delivery flag false | Check whether acceptance was recorded before close and whether the event was dated inside the period. Investigate a delayed or unconfirmed delivery. If the event was re-dated into the next period, check that period and its invoice. Keep the original result open. |
| `boundary_usage`                                                               | Review the partial boundary minutes before assigning usage to a period. Check the finalized invoice for the period.                                                                                                                                                    |
| `quantity_mismatch` with both delivery flags true                              | Confirm the same period and meter, then reconcile the report, Stripe summary, and finalized invoice line item. Escalate a confirmed invoice discrepancy with the aggregate quantities and close window.                                                                |
| `summary_match`                                                                | Record the matched aggregation. Check the finalized invoice line item separately for settlement.                                                                                                                                                                       |

The delivery flags are `delivery_accepted_before_close` and `event_in_period`.
A Stripe summary can include usage accepted after invoice creation. Until the
invoice is finalized, keep invoice reconciliation pending. Record the UTC
window, candidate count, outcome counts by meter, and any pending follow-up in
the rollout readback. Keep workspace and Stripe identifiers, bearer tokens, and
raw responses out of shared evidence. The comparison only reads local billing
records and Stripe summaries.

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
