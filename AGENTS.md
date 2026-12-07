# Kofra API

Kofra API is the Kofra management API: its OpenAPI 3.1 contract (`openapi/`), error catalogue (`errors/`), naming registry (`registry/`), the published artefacts built from them (`generated/`), a mock server, the SDKs and CLI generated from the contract (`sdk/`), and the API itself in Rust (`crates/`), served by one Cloudflare Worker on D1 (`workers/kofra-api`). The contract is the source of truth; the Rust types, SDKs and CLI are generated from it.


## What makes Kofra API special?

Customers trust Kofra with their data and build on this API. Here's what we can never compromise on, in order.

### 1. Customer data is safe

A request never loses, corrupts or leaks a customer's data, and never lets one workspace see another's. When safety and anything else disagree, safety wins.

### 2. The contract is the promise

SDKs, the CLI, the console and the MCP server all depend on `/v1`. Changes are additive, error codes are stable, and the contract changes first.

### 3. Cheap to run, fast to answer

Every request costs us money and the customer time. Keep the Worker small and its D1 queries few. A cost or speed improvement that is worth doing is done now, even when today's saving is small.

### 4. Measured

We can't fix what we don't measure. Every error answer carries a request ID the team can look up, and new paths log enough for an agent to find the cause without reproducing it.

## A note from Ricky

I like ambitious ideas, simple systems, and software that feels obvious. Do not preserve complexity just because it already exists. Do not introduce machinery because it looks architecturally impressive. Understand the real constraint, then fight for the smallest model that makes the correct behavior unsurprising.

Channel both "measure twice, cut once" and "yagni". Fight scope creep. Try to honor the dev's intent in both a minimal and realistic fashion.

The rest of this document is meant to help you navigate the codebase and make changes effectively. Think of these instructions less as "hard rules", more as "good defaults". The developer's preferences should be able to override anything here.

Of note: Most Kofra API changes come from AI agents running in T3 Code on a shared machine that also runs other projects' dev servers and agents. Be careful with processes, ports and data that are not yours. When you find a problem, fix its cause instead of working around it, and write code the next agent can read and change safely.

## Terminology

- **you** = the agent reading this file. **we / us / maintainers** = Ricky and the agents building Kofra. **member** = a person in a Kofra workspace. **caller** = whatever sends an API request (SDK, CLI, MCP server, console).
- Domain terms (workspace, member, role, scope, API token, problem, contract): [00_glossary.md](docs/internals/00_glossary.md).

## The ways to hurt yourself

1. **Killing by pattern.** Never `pkill -f`, `pgrep | kill`, or `kill` a PID you found by matching a name, path, or worktree string. Your own agent process has this worktree's path in its argv, and this machine runs several other dev servers at once. Kill only a PID you captured at spawn, or the owner of your port from `ss -H -ltnp` after confirming `/proc/<pid>/cwd` is your worktree.
2. **Editing generated files.** `generated/`, `crates/kofra-api-types` and the SDKs' generated layers come from the contract. Edit `openapi/openapi.src.yaml` or `errors/catalogue.yaml`, then run `pnpm run build`, `cargo run --locked -p xtask -- gen` and, when the SDKs or CLI are affected, `node tools/sdk/generate.mjs`. Commit the regenerated files with their sources; CI fails on drift.
3. **Breaking `/v1`.** Changes inside `/v1` are additive only. Never rename or remove an error `code`.
4. **Publishing private facts.** This repository is public, and `tools/f7/check.mjs` checks every tracked file against a hashed deny-list. Use synthetic data in examples and tests. Keep credentials, production configuration values, personal data, private paths, internal identifiers and nonpublic storage details out of files, commits and PRs.


## Hit every surface

The most common defect in this repo is a change that works on the path you tested and is missing everywhere else. Before calling API work done, walk this list and say which entries applied:

- **Contract.** `openapi/openapi.src.yaml`, `errors/catalogue.yaml` and a `registry/operations.yaml` row for a new operation, then the regenerated `generated/`, Rust types and SDK layers.
- **Clients.** The TypeScript, Python and Go SDKs, the `kofra` CLI, and the mock server all follow the contract. The console (kofra-web) and the MCP server consume the same names.
- **Entry points.** The public default entry point (API tokens) and the console's `Console` entry point (session assertions) behave differently; check both.
- **Runtimes.** Code in `kofra-api-core`, `kofra-account` and `kofra-store` builds natively for tests and for `wasm32-unknown-unknown` in the Worker.
- **Schema.** A table change is a new file in `migrations/`; it deploys with the merge, so it may only expand the schema: never drop or rename a table or column in the release that stops using it, and give every new NOT NULL column a default (`Migrations` in CI checks this; see [04_console_api_deploy.md](docs/operations/04_console_api_deploy.md)).

- **Docs.** Check whether the change makes existing guidance inaccurate. Follow [Documentation](#documentation).

## Dev servers and test data

See [00_development.md](docs/operations/00_development.md) for setup, the mock server, the local Worker and the SDKs. Agent-specific rules:

- **Ports:** the mock server listens on 127.0.0.1:4010. Other projects' dev servers share this machine: check a port is free with `ss -H -ltnp` before you bind it, and never take one another process holds.
- **Process lifecycle:** Start dev servers, and builds from your own shell so they exit with your session—never detach with `systemd-run`, `nohup`, `setsid`, or `tmux` unless asked. Stop background tasks with your harness's own stop.
- **Production:** never deploy or call staging or production from a dev session; a merge to `main` deploys production through `deploy-production.yml`, and a PR labeled `preview` deploys to staging through `deploy-preview.yml`.
- **Extra checkouts:** Put `git worktree add` next to this worktree, not in `/tmp`, and remove it when done.

## Verifying

- Before you push, run `cargo fmt --check`, `cargo clippy -p <crate> --all-targets -- -D warnings`, and `cargo test -p <crate>` for each crate you touched. **Do not run workspace-wide checks** (`cargo clippy --workspace`, `cargo test --workspace`) unless asked—CI owns the full suite.
- Iterate with `cargo test -p <crate> <name>` for one test and `cargo check -p <crate>` for the type check.
- Proof of a fix is not automatically a permanent test: commit a new test only when it clears the keep bar in [15_testing.md](docs/internals/15_testing.md) (zero new tests is valid, and almost never add a new standalone test file for a single bug fix). Follow [15_testing.md](docs/internals/15_testing.md).
- Give user-visible API changes one integrated pass in a real client: `test-api` (primary agent only; subagents do not launch dev servers). Inspect the rendered result and walk the flow as a user using the feature—checking layout, visual hierarchy, and ergonomics—and fix anything rough until you are satisfied before handing back. For a change only the deployed Worker can show, say so and leave it to the staging smoke checks.

## Pull requests

- Never make a PR unless the developer explicitly asks you to do so.
- Conventional commit titles, plain language: `feat(contract): add bucket usage`.
- Body: the problem in a sentence or two, then how you fixed it. In Verification, list your proof (including ephemeral repro output or captures); `Tests kept: none` is normal when a fix does not clear the keep bar. End with the model and harness that did the work.
- UI changes need before/after images; motion or timing needs a short video. Upload PR evidence to GitHub—never commit PR-only screenshots or assets.
- One request is one PR. Split only when asked. Outside contributions follow [CONTRIBUTING.md](CONTRIBUTING.md#one-problem).
- When babysitting: watch the PR with your forge tooling and end your turn. Do not poll or sleep. Verify each bot finding against the source, fix real ones, dismiss false positives with a written reason. Stay quiet when nothing is new; stop when bots are green on the latest commit.

## Documentation

Most code changes do not need an internal documentation change. Agents can read the code.

- `docs/internals/` is for architectural decisions and their reasons, constraints that span components, and implementation traps that are hard to discover from the source. Before adding a paragraph, ask what a maintainer would get wrong without it. If reading the relevant code answers the question, leave it out.
- Do not document every feature, enumerate fields, methods, constants, timeouts, or migration numbers, narrate control flow, maintain file catalogs, or append PR summaries. Anything that can drift will drift; types, tests, and code already record the implementation. The glossary defines shared vocabulary; it is not a feature index.
- A local reason the code can't show goes in a short nearby code comment. Use an internal doc when the reasoning crosses boundaries or needs context the code cannot carry well. Link to the relevant source instead of copying it.
- When a documented decision or constraint changes, rewrite or remove the affected text. Do not append another account of the new behavior. A new internal page needs a distinct, durable reason to exist.
- `docs/user/` helps users accomplish tasks in the shipped product's voice, without implementation details or contributor tooling. Focus on what a feature does, how to start, and anything unintuitive—not descriptions of buttons, layouts, or UI tweaks.
- `docs/operations/` holds maintainer setup, release, and debugging runbooks. Keep end-user server instructions in `docs/user/`.

## Plans and work artifacts

- Do not commit implementation plans, research notes, or agent scratch files (keep temporary material outside the worktree).
- Track active maintainer work in its GitHub issue or project item; external proposals belong in Ideas discussions. A merged PR is the implementation record.

## Where code lives

- `openapi/openapi.src.yaml`, `errors/catalogue.yaml`, `registry/operations.yaml`: the hand-written contract, every error code, and one name per operation across SDK, CLI, MCP and console. Start here for any API change.
- `generated/`: published artefacts built by `pnpm run build` and committed. Never edit by hand.
- `crates/kofra-api-core`: the API itself, independent of the runtime (pipeline, auth, scopes and roles, handlers) on ports with in-memory implementations.
- `crates/kofra-account`: the account service behind `/account/v1/*` (sign-up, sessions, credentials).
- `crates/kofra-store`: the ports of `kofra-api-core` and `kofra-account` on SQLite (D1).
- `crates/kofra-api-types`: Rust types generated from the contract (`cargo run -p xtask -- gen`); `xtask/` is the generator and its drift check.
- `crates/kofra-storage-mgmt`, `crates/mgmt-types`: the client and wire types of the storage management plane.
- `workers/kofra-api`: the Cloudflare Worker shell (JS entry, Rust compiled to wasm), its local e2e and test-site tooling.
- `migrations/`: D1 migrations for the API's and the account service's tables.
- `sdk/typescript`, `sdk/python`, `sdk/go`: the SDKs, and the `kofra` CLI under `sdk/go/cmd/kofra`; their generated layers come from `tools/sdk/generate.mjs`.
- `tools/`: the contract build (`build.mjs`), mock server, F7 deny-list, release and deploy scripts (`tools/release`), observability readbacks.
- `test/`: Node tests of the contract, catalogue, registry, mock, deny-list and release scripts.


### Internal docs by area

Read the matching doc before changing code in that area; code review enforces them.

| Area                                    | Read first                                                                                                   |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Architecture, contract and API pipeline | [00_glossary.md](docs/internals/00_glossary.md), [01_architecture.md](docs/internals/01_architecture.md)     |
| Worker settings and entry points        | [workers/kofra-api/README.md](workers/kofra-api/README.md)                                                   |
| Auth, roles, credentials, security      | [01_architecture.md](docs/internals/01_architecture.md), [SECURITY.md](SECURITY.md)                          |
| Deploys, schema and billing releases    | [03_release.md](docs/operations/03_release.md), [04_console_api_deploy.md](docs/operations/04_console_api_deploy.md), [billing-go-live.md](docs/operations/billing-go-live.md) |
| Writing & reviewing tests               | [15_testing.md](docs/internals/15_testing.md)                                                                |
| Repo & package scripts                  | [17_scripts.md](docs/internals/17_scripts.md)                                                                |


## Taste

- The contract is the source; code is generated from it, never the other way round.
- `kofra-api-core` stays independent of the runtime: everything outside the process goes through the traits in `ports.rs`.
- Inferred types over annotations. `unwrap()` and `unsafe` are the enemy.
- Default to no comment. Write one only for a constraint, external quirk, or invariant the code can't show (1–4 lines max; reviewers enforce this).
- Security matters, but do not over-index on dev-mode or maintainer-only features. Read [SECURITY.md](SECURITY.md) before auditing or triaging reports.
- If a rule here fights the task in front of you, say so loudly and get a human sign-off before breaking it.
