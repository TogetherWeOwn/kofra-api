# Stripe metering rollout report

During rollout, run the report after the hourly billing job to see whether it
logged preparation failures, missing daily usage, failed delivery attempts, or
events left for reconciliation. The broader `billingJobFailures` count also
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

[Workers Observability query reference](https://developers.cloudflare.com/api/resources/workers/subresources/observability/subresources/telemetry/methods/query/)
