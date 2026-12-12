---
name: test-api
description: Verify a change to the Kofra API end to end on the local Workers runtime, or a contract change against the mock.
---

For a contract change, run `pnpm run build` and `pnpm run mock`, then call the changed operation with `curl` or an SDK against 127.0.0.1:4010.

For a Worker change, build it with `workers/kofra-api/build.sh` and run `node --test e2e/run.mjs` in `workers/kofra-api` (local Workers runtime, fresh local D1).

For a change only the deployed Worker can show, say so and leave it to the staging smoke checks.

Check the status code, the body and the error `code` against the contract, and that an error answer carries a request ID. Report the commands you ran, the operation you called and its answer (status and the relevant part of the body), and any step that failed with its last lines.
