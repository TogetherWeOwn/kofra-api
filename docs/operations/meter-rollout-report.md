# Stripe metering rollout report

During rollout, run the report after the hourly billing job to see whether it
logged preparation failures, missing daily usage, missing billing periods, failed
delivery attempts, or events left for reconciliation. The broader `billingJobFailures` count also
includes failures in the scheduled job's lifecycle, notice, and sampling work.

Use the API Worker's script name and a UTC window of up to 24 hours within the
Workers Logs retention period. Set `CLOUDFLARE_ACCOUNT_ID` and
`CLOUDFLARE_API_TOKEN` in the environment. The token needs Workers Observability
read access.

```sh
node tools/observability/meter-rollout-report.mjs api-example \
  2026-03-01T00:00:00Z 2026-03-02T00:00:00Z
```

The report returns aggregate log occurrences. A retry can add another occurrence
for the same period. `estimated: true` means Cloudflare sampled the matching
logs or used adaptive sampling for the query, even if it returned no rows.
`estimated: null` means the query returned no matches and reported no adaptive
sampling. Check the billing and meter delivery settings, scheduled invocations,
and log coverage before interpreting an empty report.

If the report shows failures or events left for reconciliation, compare the
affected closed periods with Stripe's meter summaries and check the finalized
invoice line items using the [billing go-live runbook](billing-go-live.md#compare-a-closed-period-with-stripe).
Review delivery failures even when `leftForReconciliation` is zero. Delivery
retries stop after 23 hours without a separate log entry.
The log counts alone give no evidence of delivery or of the amounts invoiced.

`missingPeriods` counts subscriptions with no billing period recorded two days after
the last one ended. Only a Stripe webhook records a period, and usage in an
unrecorded period is never billed. Run
[`missing-period.sql`](../../workers/kofra-api/src/billing/missing-period.sql) in the
billing database with `?1` set to 34 days ago and `?2` to two days ago, both in Unix
seconds, to find the workspaces. Then resend the subscription's latest
`customer.subscription.updated` event from Stripe before the current period ends. A
webhook records only the period that is current when it arrives, so an earlier missed
period can't be recovered this way.

## Verify the finalized PAYG invoice

Run the [closed-period comparison](billing-go-live.md#compare-a-closed-period-with-stripe)
first. Put its complete `compared` response in the `period` field of a private
JSON file. Find the Stripe `customer` and `subscription` on the same workspace's
stored billing period. Use the Stripe `invoice` for the renewal immediately
after that period. Set `prices.storage` and `prices.download` to the metered
price IDs that applied to that subscription for the period, including the
correct tax variant.

Set `unitCents.storage` and `unitCents.download` to the corresponding `cents`
strings in the [offline provisioning plan](billing-go-live.md#provision-stripe)
from the approved catalog for that period. These are decimal USD cents per MB.
Copy the strings directly from the plan to preserve their precision.

Set `STRIPE_INVOICE_READ_KEY` to a mode-specific restricted Stripe key with
Invoices Read permission. Use `test` for sandbox invoices and `live` for
production invoices.

```sh
node tools/observability/meter-invoice-readback.mjs test < "$invoice_check_input"
```

The command reads the invoice and its line items from Stripe. It reports the
invoice status, quantities in decimal MB, currencies, and expected and observed
unit rates without printing Stripe IDs or customer details. Review tax,
discounts, credits, and the total separately in Stripe.
`invoice_match` (exit 0) requires both metered lines to match their reports and
both meter summaries to confirm delivery. The invoice and both metered lines
must use USD, and each line must show the expected unit rate.
`review_required` (exit 2) includes quantity, currency, or rate mismatches,
missing or ambiguous evidence, and unconfirmed delivery.
A missing line is inconclusive even when the expected quantity is zero. Exit 1
means the command could not verify the inputs, the finalized renewal invoice,
or the completeness of its line list. Check the returned quantities and the
invoice in Stripe before making a billing correction.

[Workers Observability query reference](https://developers.cloudflare.com/api/resources/workers/subresources/observability/subresources/telemetry/methods/query/)
