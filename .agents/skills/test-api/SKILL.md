---
name: test-api
description: Verify a change to the Kofra API end to end on the local Workers runtime, or a contract change against the mock.
---

For a contract change, run `pnpm run build` and `pnpm run mock`, then call the changed operation with `curl` or an SDK against 127.0.0.1:4010.

For a Worker change, build it with `workers/kofra-api/build.sh` and run `node --test e2e/run.mjs` in `workers/kofra-api` (local Workers runtime, fresh local D1).

TODO(owner): how to inspect the result and what to report.
