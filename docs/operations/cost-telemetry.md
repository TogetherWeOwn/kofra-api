# Internal cost telemetry

The API Worker uses its existing minute cron to collect Cloudflare usage into D1.
The collector and report require the string `COST_TELEMETRY_ENABLED=true`. The
protected release reads the flag from the target GitHub environment and defaults
to off. The report has its own named service entry point, `CostTelemetry`, with
no route or deployed caller.

## Inputs

- API, console and storage Worker requests and CPU by script and event type. The report identifies cron
  invocations and their CPU separately. The API's service-binding fetches
  contribute CPU. The request estimate counts storage Worker fetch invocations,
  which include internal traffic that analytics cannot split out.
- D1 rows read and written and peak database size for the API's database.
- Class A and B operations and daily peak storage for both R2 buckets, Queues
  billable operations, and PermitGate invocations, duration and SQLite usage.
- Analytics Engine data points and Hyperdrive queries. Analytics Engine
  currently has no usage charge and Hyperdrive is included in Workers Paid.
- The Workers Paid subscription and the configured monthly PlanetScale plan.

The collector retries missing results for the last three UTC days and refreshes
the previous two each morning. Each successful dataset replaces its own daily
snapshot. A failed refresh or empty replacement preserves earlier observations. A new install can
build daily coverage from the most recent three days. The report distinguishes
unobserved days and measured zeros, and reports available sampling intervals.
The collector stores resource roles and quantities. It keeps provider names,
resource IDs, tokens and raw responses out of D1.

The [price table](../../workers/kofra-api/cost-telemetry/prices.json) records public USD
rates and source URLs. The report uses decimal
GB, a 30-day conversion for daily storage snapshots and calendar months for
allowances. It calculates two estimates from observed usage.

- List cost uses linear public rates before account-wide allowances and billing
  rounding. Use it as an input to pricing.
- Marginal cost estimates how much the Kofra usage adds to observed account
  overage, with account-wide allowances and documented rounding. An incomplete
  source or a range that starts after the first of the month leaves the marginal
  cost unset. Actual bills may use a different renewal date or contract.

The fixed monthly costs are prorated over calendar days at the configured plan
price. The report holds these costs outside the storage and activity pools.
For launch margin analysis, use `listUsd.infrastructureWithStorageBackend`,
which adds the prorated `listUsd.storageBackend` fee to the infrastructure
subtotal. The combined estimate is `null` if the fee is unconfigured or the
subtotal is unavailable. An explicitly configured zero fee counts as known.
The estimate covers the listed infrastructure. A price that recovers total
operating cost must also include AI spend and any other vendor charges.

For month-to-date or closed-month operating estimates, `marginalUsd.storage`
and `marginalUsd.activity` sum the project's estimated contribution to account
overage. `marginalUsd.infrastructure` adds the same prorated Workers and
PlanetScale fees used in `listUsd`. `marginalUsd.infrastructureWithStorageBackend`
also adds the configured recurring storage backend fee. The pools require
complete coverage of their billed sources from the first UTC day of the month.
A month-to-date report applies the full monthly allowances to usage through
the last closed UTC day.
An unpriced account-wide R2 operation or storage class can leave the affected
pool and both marginal infrastructure estimates unset. The estimate with the
backend fee also requires that fee to be known. A `day` report leaves all
marginal totals unset.

`unitCosts.activityUsdPerMillionStorageFetchesBySource` breaks the activity
estimate into Workers requests and CPU (`workers`), D1 rows read and written
(`d1`), R2 operations and retrieval (`r2`), and Queues and Durable Object
activity (`other`). Each component uses the same covered storage Worker fetch
count and includes background activity for its scoped resources. This is a
project-level activity rate, with storage and subscriptions reported separately.
A component is `null` when its activity coverage is incomplete or when the
fetch count is missing, partial or zero. The combined rate is available when
all four components are available.

`managementPlane.listUsd` breaks out the API and console Workers, D1 row
activity and D1 storage. `apiCron` prices scheduled invocations and CPU as
a subset of `apiWorker`. `total` adds the two Workers and two D1 components
already included in the infrastructure estimate. Shared subscriptions and
storage-plane resources are outside this subtotal. Each component requires
coverage of its source on every day of the selected period. A covered zero
remains zero. `total` is `null` if any of its four components is unavailable.
The Worker estimate assigns the request charge for service-binding calls to the
calling Worker and CPU to the Worker that used it. The daily snapshots record API
fetch totals by script and event type, leaving direct public API ingress request
charges unpriced in this estimate.

## Read the report

Bind an operator or pricing backend to `CostTelemetry`. Call
`GET /internal/cost/v1/report?month=2026-11`, or use `day=2026-11-01` to read one
observed day. Omit both for the current month through the last closed UTC day.
An optional `workspace=ws_example` adds that workspace's logical usage and
eligible storage allocation. Responses are private and non-cacheable. The
caller must authorize access because the binding grants platform-wide visibility.

Workspace logical bytes come from the existing storage usage request, sampled
during the first two hours after midnight UTC. These are point-in-time readings.
The sampler processes up to 960 workspaces per day. Incomplete coverage leaves
the workspace allocation unset.
R2 storage dollars can be allocated by the share of logical GB-months when
sampling completed and the configured workspace population covers the measured
buckets. The estimate keeps storage from untracked workspaces outside the
allocation by default. Request metrics have no workspace dimension, so tenant
request cost is unset. Unknown R2 operations or a billed Infrequent Access
minimum duration can leave a unit cost unset.

## Unit rates

The report shows fixed monthly costs for the PlanetScale plan, Workers
subscription and configured recurring storage backend fees. Hyperdrive is
included in the subscription. Variable R2 storage is split between hot cache
and SAFETY, then divided by covered logical TB-months at list rates. A dated
catalogue snapshot can supply the denominator when workspace coverage is
incomplete. Both the physical R2 and logical storage totals use 30 days per
month for this ratio. The 1, 10, 50 and 100 TB views allocate the fixed total over each
capacity and retain the observed R2-to-logical storage ratio. Cache occupancy,
pinned copies and database plan changes can change the actual rates. Other
provider storage charges remain visible as separate report lines.

The modeled Standard R2 read rate is about $0.00002146 per decimal GB at one
Class B `GetObject` per 16 MiB of payload and zero internet egress cost. Smaller
responses raise the operation cost per GB. The confidence range is unmeasured.
Once covered R2 analytics have positive `GetObject` response bytes, the same
collector reports the list-rate cost per GB returned by R2 from observed
operation and response totals. It includes Infrequent Access retrieval charges
where applicable. Provider reads may include internal traffic.

`downloads.streamedObjectGb` is the weighted total of plaintext bytes streamed
by external S3 object GETs, including ranges and partial responses. The
collector uses `get.body.v1` points with the provider's sampling weight. It
excludes listings and internal fan-out responses. A day without body points
has unknown coverage because absence can also mean missing instrumentation.
The report returns `null` for the total when any day in the range is missing.
The existing `sampledResponseGb` field still reports declared GET response
lengths, which can include listings or bytes promised before a disconnect.
Coverage for the two sources is tracked independently.

`downloads.r2BucketGetUsdPerStreamedGb` divides the list-price cost of provider
GET operations and applicable retrieval fees by the streamed object volume for
the same UTC range. It requires positive streamed volume and covered R2 GET
analytics. Its numerator includes background GETs in the configured buckets.
GET attempts remain priced when R2 returns no payload. The per-R2-response-GB
rate in `r2ReadRates` requires positive R2 volume.

A download Worker price requires paired observations of completed object GETs
from production or isolated staging. Each sample must contain measured body bytes,
total GET CPU milliseconds (including read fan-out CPU) and billed GET requests.
Exclude PUT, multipart, queue and scheduled handlers. At least 30 independent
samples from within the report period are required. The ratio uses paired list
cost and body-byte totals and reports an approximate 95% confidence range.
The Worker estimate covers GET requests and CPU. R2 operations and Worker
observations describe different parts of the request path.

### Compare complete UTC periods

1. Pick a nonempty interval `[from, until)` with both bounds at midnight UTC
   and `until` at or before today's UTC date. Use `day` for one closed day,
   `month` for a closed calendar month, or the report's returned `from` and
   `until` for month to date. Compare days to days, closed months to closed
   months, or matching elapsed days for month-to-date comparisons. For the
   latest closed day, check after the collector's 02:15 UTC refresh and check
   again if a required source is missing.
2. Read the report without `workspace`. Where there is no authorized report
   caller, use a bounded, read-only lookup of the existing daily cost
   aggregates by UTC date. For each required `analyticsCoverage` source, check
   that `observedDays` equals the expected day count and `missingDays` is
   empty. Check the relevant `problems` and the rate itself. A source may
   record zero after a successful query. A missing row is a gap, including a
   day with no streamed-body points. Keep the missing dates and any sampling
   interval or change in instrumentation with the baseline.
3. Use the same numerator, denominator, resource scope and price basis in
   both periods. Record `priceAsOf` for list rates and recalculate at a common
   price basis if rates changed. Use period totals divided by period GB
   (`1 GB = 10^9 bytes`). A zero denominator or an unavailable required input
   leaves the rate unavailable. Keep modeled rates, list rates and account
   marginal estimates labeled with their own basis.

| Rate or cost input                      | Evidence needed for the selected period                                                                                                                                                                           |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Bucket GET USD per streamed object GB   | `r2Operations` and `streamedDownloads` each cover every day. Every R2 snapshot includes GET volumes, with classified operations and no missing GET volume. Weighted streamed bytes must sum to more than zero.    |
| Provider GET USD per R2 response GB     | The same R2 operation and volume checks apply. The R2 payload total must be positive. Use `downloads.r2ReadRates.measured` for this denominator.                                                                  |
| Worker GET USD per streamed object GB   | Use `downloads.readWorkerRate` with at least 30 valid paired GET samples dated inside the period. Compare the sample source, workload and confidence range. Whole-Worker daily requests and CPU cover other work. |
| Infrastructure list cost for the period | Check daily Workers, D1 activity and storage, R2 operations and storage, queues, and Durable Objects requests, compute and storage. Require no R2 pricing problems and both prorated fixed plan lines.            |

The provider-only rate can be available when the streamed rate is missing.
Declared GET response bytes and a modeled 16 MiB response cannot fill that
gap. For a download margin input, record the bucket GET and paired Worker rates
with their coverage. Leave the combined input unavailable if either is missing.
At-rest rates use GB-months or TB-months with their own logical or physical
storage coverage. Keep recurring backend fees, ingest, payment fees and other
vendor charges visible when checking the wider margin model.

## Pricing calculator

Run the diagnostic with synthetic cost inputs and example rates:

```sh
node scripts/pricing-calc.mjs test/fixtures/pricing/example-catalog.json test/fixtures/pricing/example-costs.json
```

Supply the catalog and cost inputs as JSON files using the same fields as the billing release. Set
`COMPARISON_PRICES_CHECKED_ON` and `COMPARISON_LIST_PRICES` for the dated competitor
column. The list is input text, so a private scenario can add market benchmarks. The example catalog is
for diagnostics. The release requires an approved catalog supplied separately.

The margin gate uses monthly variable storage cost and the full included-download allowance.
Each downloaded GB costs `COST_DOWNLOAD_PER_GB_USD`
plus the measured Worker GET cost, `COST_WORKER_GET_PER_GB_USD`. The overage floor uses the
same per-GB total.
It includes one ingest per modeled TB in the prepaid first term and each PAYG month.
Each payment includes the Stripe percentage fee (`COST_STRIPE_FEE_PCT`) and flat fee in USD
(`COST_STRIPE_FEE_PER_PAYMENT_USD`). Supply both from the applicable fee schedule.
PAYG validation checks the point where the monthly minimum meets metered pricing, and
the marginal unit rate. Prepaid validation checks both the first payment and renewal
for each priced term. The release refuses missing variable costs, quotes that miss
`MARGIN_FLOOR_PCT` and an overage rate that misses the same floor.

Run the calculator with `--validate` before the catalog path to check the actual catalog
quotes and return a failing exit status when either gate fails. This mode needs no comparison
prices. The report shows the current stored `COST_PORTFOLIO_TB` and each quote's share of
`COST_FIXED_MONTHLY_USD`, proportional to its TB and capped at the full monthly cost, then
multiplied by the number of months. Break-even TB estimates the storage needed to cover the
monthly fixed cost if the portfolio earns that quote's contribution per TB-month. These are
finance figures and have no effect on the validation result.

Supply measured costs from a private input file. The example fixture omits ingest and
download costs to demonstrate how the calculator shows known subtotals and leaves
incomplete margins unmeasured.

## Owner spend alert

The daily refresh can email the owner when the month-to-date cost estimate exceeds collected
revenue by more than `SPEND_ALERT_USD`, which defaults to $25. Configure
`SPEND_ALERT_OWNER_EMAIL` and supply a reconciled USD revenue snapshot through
`SPEND_COLLECTED_REVENUE_MTD`. The snapshot includes `month`, the exclusive UTC date `until` and
integer `collectedCents`. The check compares revenue with
`listUsd.infrastructureWithStorageBackend` for the same date range. When the recurring
storage backend fee is unknown, `listUsd.infrastructure` can still trigger an
alert as a lower bound on spend. Missing infrastructure coverage or a missing
matching revenue snapshot skips the alert. This check runs
from the telemetry schedule and does not change sign-up, storage or billing
admission.

Set the recipient and revenue snapshot as secrets in the protected GitHub
release environment. A release with telemetry enabled passes both secrets to
the API Worker. Set the optional threshold as the environment variable
`SPEND_ALERT_USD`. To turn the alert off, remove both secrets and run the
protected release again. That release clears the previous alert settings on
the Worker. A revenue snapshot only applies to its stated UTC cutoff. A daily
alert requires refreshing that snapshot through a protected release for each
new cutoff.

## Enable through a reviewed release

1. Supply a dedicated account-scoped Analytics Read token as the target
   environment secret `COST_TELEMETRY_ANALYTICS_TOKEN`. Populate the matching
   environment secret `COST_TELEMETRY_SCOPE` with the following JSON fields.

   | Fields                                        | Value                                                                                                                                               |
   | --------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
   | `accountId`                                   | Cloudflare account for the metered resources                                                                                                        |
   | `apiWorker`, `consoleWorker`, `storageWorker` | Exact deployed script names                                                                                                                         |
   | `databaseId`                                  | API D1 database ID                                                                                                                                  |
   | `safetyBucket`, `cacheBucket`                 | Exact R2 bucket names                                                                                                                               |
   | `queues`, `permitGate`                        | Queue ID array including the dead-letter queue, and the Durable Object namespace ID                                                                 |
   | `analyticsDataset`, `hyperdrive`              | Analytics Engine dataset name and array of Hyperdrive config IDs                                                                                    |
   | `planetScaleUsdPerMonth`                      | Monthly plan price in USD                                                                                                                           |
   | `storageBackendUsdPerMonth`                   | Verified recurring storage backend cost in USD, required for at-rest projections                                                                    |
   | `portfolioStorage`                            | Optional aggregate catalogue snapshot with `storedTb` and UTC date `observedOn`                                                                     |
   | `downloadReadSample`                          | Optional GET evidence with `source` (`production` or `staging`), UTC `observedOn` and up to 64 `getSamples` as `[bodyBytes, cpuMs, billedRequests]` |
   | `managedStorageCoversScope`                   | Optional Boolean, set only with evidence that the measured buckets cover this workspace population                                                  |

2. Set the staging environment variable and run the protected staging release.
   Staging applies the telemetry migration from its own directory. Confirm
   collection for all 11 GraphQL datasets and both Analytics Engine download
   aggregates when the storage fixture emits object body points. Check report
   coverage and the plan price. Authorize any report caller
   before granting it the private binding.
3. Keep the production flag off during the reviewed schema release. Take a
   backup and verify the isolated restore and rollback rehearsal. Run the
   protected workflow with `target=production`, the reviewed `staging_run`,
   `staging_sha`, and `staging_digest`, and `telemetry_schema=true`. This action applies and verifies only the telemetry
   migration on an existing API database. Check that the action succeeds before
   enabling collection.
4. Set `COST_TELEMETRY_ENABLED=true` in the production environment and promote
   the verified staging run with `telemetry_schema=false`. The deploy verifies
   the migration and uploads the private scope and token with the enabled Worker
   version. Reconcile the first collection against provider totals.
5. For rollback, set the environment variable to `false` and rerun the protected
   production deployment using the same staged artifact. Keep the telemetry
   tables. Verify that a private report caller receives 404 and that collection
   stops.
