# Public API latency readback

Run this from the repository root with `CLOUDFLARE_ACCOUNT_ID` and
`CLOUDFLARE_API_TOKEN` set for Workers Observability queries:

```sh
node tools/observability/api-latency-report.mjs "$API_WORKER" \
  2026-01-01T10:00:00Z 2026-01-01T11:00:00Z
```

Choose a retained UTC window of up to 24 hours. To compare the same operation
before and after a release, append its fixed `op` label, such as `unrouted`.
The command runs a temporary aggregate query and prints JSON with a timed
response count and p50 and p95 in milliseconds. Use the count when interpreting
a percentile, especially for low-volume operations. A window with no timed
responses returns `null` percentiles. A retained request can measure zero
milliseconds.

The report covers the public API Worker's logged time to response headers,
including logged error responses. Cloudflare weights its estimates using
event sampling intervals. The `sampled` flag reflects sampling reported by
Cloudflare for the query. Check the deployment's Logs settings for any other
coverage gaps.

S3 object downloads and console-bound requests have separate telemetry.
Use client probes for end-to-end timing and Cloudflare edge and invocation
analytics for failures that bypass the API's response logger. The report
returns aggregates only. See [Looking up a request](request-lookup.md) for
the fields on an individual response log.
