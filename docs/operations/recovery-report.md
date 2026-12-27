# Recovery report check

After a test restore, run this check to see whether its report proves that every version and
permission came back. It runs offline and changes nothing:

```sh
node tools/recovery/report.mjs < test/fixtures/recovery-report.json
```

The [sample report](../../test/fixtures/recovery-report.json) is synthetic and shows every field.
Keep real reports private.

| Exit | `status`   | Meaning                                                          |
| ---- | ---------- | ---------------------------------------------------------------- |
| 0    | `verified` | Every section is present and agrees with the others              |
| 2    | `wrong`    | At least one record, result or total is wrong                    |
| 2    | `unknown`  | Nothing is known to be wrong, but some evidence is missing       |
| 1    | none       | The input is not in this format, or the cutoff is not a UTC time |

`sections` gives the same status for each part. Each finding names a problem and, where it can,
the row in the report, such as `restored.versions[0]`. The output holds no workspace, bucket,
object or key names.

## What each section needs

- **`source` and `restored`**: a list of versions and one of grants, both read at or after
  `cutoff`, with the totals that the lister counted. The check compares what existed at the
  cutoff and counts later rows under `after_cutoff`. A later row that only the source lists passes.
  One that both lists hold must agree. One that only the restored list holds is `unknown`
  (`version_unaccounted` or `grant_unaccounted`), because the source list may be older than the
  write. A grant that changed after the cutoff is `unknown`, because the list no longer shows its
  earlier access. So is one whose dates the source contradicts (`grant_differs`). A revoked grant
  may be left out of the restored list. A row with a date later than its own list's `taken_at` is
  `unknown` (`version_after_listing` or `grant_after_listing`), because one of the two dates is wrong.
- **Latest version**: for each object, exactly one restored version must have `is_latest: true`: the
  latest one at the cutoff, or the newest one that came back. If the object has later versions and
  both lists hold the same versions of it, only the source's latest one passes, and the one at the
  cutoff is `wrong` (`latest_differs`). If the newest ones that came back have equal times, serving
  one of them is `unknown` (`latest_unclear`), unless it is the source's latest.
- **`isolation`**: the number of versions in the destination before the restore, which must be 0,
  and one refused read in each direction between every two workspaces. This covers every workspace
  in the restored list and in the source list at the cutoff, also one that has only grants.
- **`transfers.attempts`**: every download attempt, failed ones included, on one clock in
  milliseconds. The last completed attempt must match the size and SHA-256 in the source list.
  A version written after the cutoff needs no attempt. If both lists hold it, its attempts are
  checked like any other.
- **`transfers.reported`**: the figures that the report claims. The check recomputes them. Bytes
  and retry counts must be exact. Times and throughput may be off by 1, for rounding. It gives
  none for a partial run, and no latency unless every object's last completed attempt has `cached: false`.
- **`usage`**: requests and downloaded bytes for `restore`, `customer` and `total`. Restore usage
  must equal the attempts, retries included, and the two parts must add up to the total.

## Read the figures

- `throughput_bytes_per_second` is the restored bytes over the time from the first attempt's start
  to the last attempt's end. Bytes of failed attempts do not count.
- `first_byte_p50_ms` and `first_byte_p95_ms` come from the last completed attempt of each object
  that is not empty.
- `retry_wait_ms` adds up, for each object, the time from its first attempt to the start of its last
  completed one. Objects restored in parallel each count in full.

## A good restore can be `unknown`

If a grant was created after the cutoff, came back, and was revoked in the source after the restore
stopped, the result is `unknown` (`grant_differs` on `revoked_at`). A restore that lost the
revocation looks the same, and its key still has access. Check that grant by hand.

## Limits

The check compares the records it is given. It cannot find a version that is missing from both
lists and their totals. If a version is deleted for good after the cutoff but before the source
list is read, it shows as `version_unaccounted`. Read the source list before you allow deletes.
