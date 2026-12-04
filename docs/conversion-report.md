# Self-serve funnel readback

Use the funnel to monitor pricing, checkout, payment and first stored objects during
the self-serve rollout. Take a baseline before enabling public checkout. Record when
public checkout became available and use complete UTC days after that time for
conversion reporting.

| Step             | What the event counts                                                   |
| ---------------- | ----------------------------------------------------------------------- |
| `pricing_view`   | A pricing page render that the marketing Worker counted                 |
| `checkout_start` | A Checkout session counted by the API                                   |
| `paid`           | A subscription first observed active with a verified payment            |
| `first_put`      | A paid workspace first observed with an object during a first-PUT check |

Query the environment's dataset with a Cloudflare Analytics Engine read-only token.
For staging use `kofra_funnel_staging`. Replace the two example timestamps with the
start and exclusive end of the report in UTC. The example spans seven complete days.
Run the query for each step in the table using the same timestamps. The query sums
Analytics Engine's sampling weights to estimate event totals.

```sql
SELECT COUNT() AS sampled_points, SUM(_sample_interval) AS estimated_events
FROM kofra_funnel_production
WHERE timestamp >= toDateTime('2026-01-01 00:00:00')
  AND timestamp < toDateTime('2026-01-08 00:00:00')
  AND blob1 = 'pricing_view'
FORMAT JSON
```

Record the UTC bounds, the checkout state during the window, and the estimated
counts. Zero sampled points on a successful query means there were no observations
of that step. A query failure means the report is unavailable. The API only emits
the three downstream events with self-serve on. Before launch, use the result to
check that the pricing signal is arriving and label downstream conversion unavailable.

For a complete window with verified event coverage and public checkout enabled,
divide the payment total by the Checkout session total. Leave the rate unavailable
when the Checkout session total is zero. Payments can arrive after the Checkout
window, so a period's ratio describes event volumes and may exceed 100%. The
dataset has no sign-up event or customer identifier. It cannot measure sign-up-to-paid
conversion, join the same customer's steps, or report revenue. Use the staging
[Stripe sandbox journey](billing-go-live.md#staging-stripe-sandbox-journey) to verify
checkout and payment if the production signal is absent.
