---
name: verify-usage-totals
description: Check every combination of missing, repeated and unfinished days, to prove that a billed usage total never counts a missing measurement as zero. Use before and after any change to how workers/kofra-api/src/billing/usage.rs reads daily usage or storage samples, or to the UsageDay type.
---

**The promise:** a period gets a billed total only when every UTC day in it has one `final` traffic row and one storage sample. If it breaks, a day that nobody measured counts as zero, and the customer's bill is wrong.

`workers/kofra-api/src/billing/usage/tests/totals.rs` runs the real billing functions on every case up to the [bounds](#bounds-and-assumptions). It holds no second copy of the billing arithmetic: to see whether a row is in a total, it changes the row and looks whether the total moves.

**This covers bills, not the daily usage API.** `GET /v1/usage/days` breaks the same promise today, see [the open finding](#open-finding-the-daily-usage-api). A pass here says nothing about it.

## Check a change

Your change matters here if it touches a row of the [coverage table](#coverage).

```sh
cargo test --locked -p kofra-api-worker --lib billing::usage::tests::totals   # the check, also part of CI
node .agents/skills/verify-usage-totals/self-test.mjs                         # breaks a copy in five ways, about 80 seconds
```

A failure names the case: the length of the period and the rows as `(day, status)`. Day 1 is the first day of the period, and day 0 is the day before it.

Run `self-test.mjs` when you change the check or a guard. It works on a copy in `target/verify-usage-totals`, your uncommitted changes included, and never edits the checkout.

| Line | What to do |
| --- | --- |
| `ok` | The check passes on your code. |
| `BROKEN` | The check fails on your code. The case follows. |
| `caught` | A copy with this break fails the check, as it must. The case follows. |
| `MISSED` | A copy with this break passes. The check lost its teeth. Fix `totals.rs`. |
| `GONE` | A guard was removed or rewritten. If you only rewrote it, put the new text in `BREAKS` in `self-test.mjs`. |

It exits with 0 when the check passes and every break is caught, 1 when your code breaks the promise, and 2 when the check needs work.

**A real bug or a wrong check?** The check calls the real functions, so a total for the printed rows is what the bill would use. It is a wrong check only if the storage plane or the database cannot return those rows. Then exclude them in `totals.rs` and say why. Never weaken an assertion to make a run pass.

## Coverage

Sync commit: `0c7a294568b5b0a3f65ff721eff424e950ad2352`.

| Test | Code it runs | What it shows |
| --- | --- | --- |
| `a_total_needs_one_final_row_for_every_day` | `Days::traffic`, `full_days`, `utc_day` in `usage.rs`, `UsageDay` in `crates/kofra-api-types/src/generated.rs` | Each day is in a total once, through a `final` row. Setting `peak_stored_bytes` or `uploaded_bytes` to 0 does not move the total |
| `one_bad_day_in_a_month_leaves_no_total` | The same | One missing, repeated or unfinished day in a whole month leaves no total |
| `a_measured_period_needs_a_storage_sample_for_every_day` | `measure`, `full_days` in `usage.rs` | A period is measured exactly when each day has a storage sample |

These steps were read, not checked. Read them again when they change:

- `enqueue` writes a report only after `traffic` and `measure` both return a value.
- `quantities` takes a `Measured`, and only `measure` makes one.
- `sample` writes a storage sample only when `GET /v1/usage` answered.
- `billing_storage_daily` in `migrations/0006_billing.sql` holds at most one sample per workspace and day.

To see what changed since the last confirmation:

```sh
git diff 0c7a294568b5b0a3f65ff721eff424e950ad2352 -- workers/kofra-api/src/billing/usage.rs crates/kofra-api-types/src/generated.rs migrations/
```

## Bounds and assumptions

- **Traffic, every case:** periods of 1 to 3 days with 0 to 4 rows, in any order, with gaps and repeats. A row can fall on the day before the period, on each day in it, or on the day after, with each of the three statuses.
- **Traffic, one bad day:** periods of 28 to 31 days, with each day in turn missing, repeated, `provisional` or `under_review`.
- **Storage samples:** every set of sampled days for periods of 1 to 8 days, and each single missing day for 28 to 31 days.
- **Counts:** downloads and requests are 0, 1 or 2. `peak_stored_bytes` is 0 or 7,000,000,000, and `uploaded_bytes` is 0 or 5,000,000,000. The check fails if a bill adds either one to downloads in bytes, whole MB or whole GB. It passes for whole TB, because both values round down to 0. The code decides whether there is a total from days and statuses, and from counts only by refusing negative or too large ones. This check does not try every number.
- **Database:** a stand-in returns the samples inside the window that `measure` asks for. The SQL itself does not run.
- **Storage plane:** `final` is taken at its word. If the plane marks a day `final` with a `downloaded_bytes` that it did not measure, the bill counts it.

**Not covered:** prices, allowances and rounding, which days a period bills (`report_window`), delivery to Stripe, and every API response.

Kani 0.69.0, a model checker for Rust, compiles this code but did not finish one 2-day case in 5 minutes, because of the standard library's map and the date parser. That is why the check lists the cases instead.

## Open finding: the daily usage API

`GET /v1/usage/days` reports `peak_stored_bytes: 0` and `uploaded_bytes: 0` on `final` days, although nobody measured them ([#216](https://github.com/TogetherWeOwn/kofra-api/issues/216)):

1. A workspace stores 52,428,800 bytes, and `GET /v1/usage` reports them.
2. The storage plane, which is not in this repository, sends the constant 0 for both fields and marks the closed day `final`.
3. `usage_day` in `crates/kofra-storage-mgmt/src/shape.rs` copies both zeros. It also copies `peak_stored_bytes_measured` and `uploaded_bytes_measured`, but only when the plane sends them.
4. Without the flags, the client reads a final day with no stored bytes.

The finding stays open until the storage plane sends `false` for each value it did not measure. Do not add a check that accepts 0 without a flag. Bills do not read either field, so this finding does not change a bill.

## Update the check

1. Compare the changed code with the [coverage table](#coverage), and correct `totals.rs` where it no longer fits the code.
2. For a new guard, add the code without it to `BREAKS` in `self-test.mjs`.
3. Run both commands. Every break must be `caught`.
4. Move the sync commit to the commit you compared, only after steps 1 to 3.

The pstack `/maintain-formal-verification-skill` skill covers changes that nobody rechecked.
