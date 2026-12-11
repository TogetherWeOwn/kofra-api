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

Set `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_ANALYTICS_TOKEN` in your environment
with a Cloudflare Analytics Engine read-only token. Run the report from the
repository root. Choose `production` or `staging`. Set `FROM_UTC` and `TO_UTC` to
the inclusive start and exclusive end in `YYYY-MM-DD` format within the last
31 complete UTC days.

```sh
node tools/funnel-report.mjs production "$FROM_UTC" "$TO_UTC"
```

The JSON report includes daily and whole-window totals for each step.
`sampled_points` counts observations. `estimated_events` sums their Analytics Engine
sampling weights. Zero sampled points means the query found no observations for
that step and day. A failed query exits with an error.

Record the UTC bounds, the checkout state during the window, and the estimated
counts. The API emits the three downstream events while self-serve is on.
Before launch, use the result to check that the pricing signal is arriving and
label downstream conversion unavailable.

For a complete window with verified event coverage and public checkout enabled,
divide the payment total by the Checkout session total. Leave the rate unavailable
when the Checkout session total is zero. Payments can arrive after the Checkout
window, so a period's ratio describes event volumes and may exceed 100%. The
dataset has no sign-up event or customer identifier. It cannot measure sign-up-to-paid
conversion, join the same customer's steps, or report revenue. Use the staging checkout in the
[billing release evidence](billing-go-live.md#release-evidence) to verify checkout and payment if the
production signal is absent.
