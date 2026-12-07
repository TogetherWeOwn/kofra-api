# Security

Report vulnerabilities privately through GitHub:
[report a vulnerability](https://github.com/TogetherWeOwn/kofra-api/security/advisories/new). The
[security policy](.github/SECURITY.md) covers disclosure and supported versions.

The rest of this file is for agents and maintainers auditing Kofra API or triaging
reports. It defines who is trusted with what, which boundaries a real finding
crosses, and what is intended. The reasoning behind each boundary lives in
[architecture](docs/internals/01_architecture.md),
in their area.

## The model in one paragraph

The public hostname accepts only API tokens; the console reaches a separate `Console` entry point through service bindings and signs, per request and for at most 60 seconds, which member of which workspace is signed in. No variable, secret or binding can turn a public request into a console one. Effective permission is the credential's scopes limited by the member's role at every request; every change, and every attempt refused for lack of permission, is written to the audit log before the write. Only the SHA-256 of a token is stored. The public hostname also answers three gated extras: the public price list (no credentials, nothing about any workspace), one Stripe-signed billing webhook, and the operator interface `/operator/v1/*`, which exists only while `OPERATOR_TOKEN_SHA256` is set and answers `401` before reading a body without the operator's bearer token. The Cloudflare account, the GitHub environment secrets, Stripe and the operator token are trusted. Out of scope here: the storage service and the console's own pages, which live in other repositories and have their own security files.


## How to audit and triage

- Name the precondition first: an anonymous caller on the public hostname, a holder of an API token with given scopes, a member with a given role, or the console. Stripe (through the signed webhook) and the operator (through the operator token) are trusted; a report that needs their secrets is out of scope.
- Read tests and comments beside the code before calling a behaviour a defect.
  They show author intent and are evidence, not a decision: a test can pin a
  behaviour nobody chose, and a comment can be stale. Only this file and the
  docs say what is intended. If only a test or comment supports a behaviour,
  report it and say so.
- Follow the claim to its effect. A guard in a caller, a schema, or a version
  check elsewhere often means the cited lines cannot do what the report says.
- Rate severity by what the attacker gains.
- Score severity with CVSS v3.1 and report it with GitHub's advisory levels: critical (9.0–10.0),
  high (7.0–8.9), moderate (4.0–6.9) or low (0.1–3.9).
- Check the reported commit against `main`. Reports often trail fixes.
- Prove a finding with a failing test at the lowest layer that shows it, as
  [Verifying](AGENTS.md#verifying) describes. Do not run a PoC against
  a staging or production D1 database, the storage management plane, or any live environment; use a dev server on seeded data.
- Treat report attachments as untrusted. Extract them into an empty directory
  outside the worktree and read PoCs before running anything.
- Fix confirmed findings rather than filing them. Keep advisory details out of
  public PRs until the fix ships.
- When a boundary here changes, update this file and the internal doc that
  explains it in the same PR.
