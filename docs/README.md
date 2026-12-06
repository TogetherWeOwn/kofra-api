# Kofra API docs

- [Kofra API User Guide](./user/README.md)
- [Install the SDKs and CLI](./user/install.md)
- [FAQ](./user/faq.md)

---

## Working on Kofra API

Start with the [development runbook](./operations/00_development.md),
[contribution policy](../CONTRIBUTING.md), and [trademark policy](../TRADEMARK.md).

Internal docs preserve architectural decisions, trust boundaries, conventions, and cross-cutting
traps that the source alone does not explain. Most code changes do not need an internal
documentation update. Follow the [documentation rules](../AGENTS.md#documentation) before adding
anything.

### Internals (in reading order)

- [00 · Glossary](./internals/00_glossary.md)
- [01 · Architecture](./internals/01_architecture.md)
- [15 · Testing](./internals/15_testing.md)
- [17 · Scripts](./internals/17_scripts.md)

### Runbooks

- [00 · Development and local builds](./operations/00_development.md)
- [03 · Release](./operations/03_release.md)
- [04 · Paired console and API deploy](./operations/04_console_api_deploy.md)
- [05 · Probes](./operations/05_probes.md)
- [Billing go-live](./operations/billing-go-live.md)
- [Looking up a request](./operations/request-lookup.md)
- [Public API latency readback](./operations/api-latency-report.md)
- [Self-serve funnel readback](./operations/conversion-report.md)
- [Internal cost telemetry](./operations/cost-telemetry.md)
- [Stripe metering rollout report](./operations/meter-rollout-report.md)
