# kofra-api

The Kofra management API: its OpenAPI 3.1 contract, error catalogue, naming registry, mock server, the Rust
types generated from the contract, and the API's request pipeline and handlers (`kofra-api-core`).

## Deny-list

Public material must not name how or where data is stored, internal project names, people or private paths.
`tools/f7/check.mjs` fails CI on the known terms. They are kept as SHA-256 hashes so that this repository
does not publish the very words it guards.

Working on the code: the [development runbook](./docs/operations/00_development.md). Releasing and deploying: the [release runbook](./docs/operations/03_release.md) and the [paired console and API deploy](./docs/operations/04_console_api_deploy.md).

## Documentation

- [API reference](https://kofra.app/docs/api)
- [Install the SDKs and CLI](./docs/user/install.md)
- [Worker settings and entry points](./workers/kofra-api/README.md)

[All docs](./docs/README.md) has the full list.

## Contributing

We have limited review capacity. Small, focused fixes are the most likely to be merged.

- Read [CONTRIBUTING.md](./CONTRIBUTING.md) before you report a bug or open a pull request.
- Put feature requests in [Ideas](https://github.com/TogetherWeOwn/kofra-api/discussions/categories/ideas).
- Build from source with the [development runbook](./docs/operations/00_development.md#first-checkout). The [architecture overview](./docs/internals/01_architecture.md) explains how it works.

## License

The source code in this repository is licensed under the [MIT License](./LICENSE).

## Trademarks and forks

The MIT license applies **only to the source code**. It does not grant any rights to TWO Gaming LLC's trademarks, branding, or trade dress, including the **Kofra API** name, wordmark, logos, and application icons.

If you fork, redistribute, or build on Kofra API's source code:

- **Use your own branding.** Replace the Kofra API name, wordmark, logos, and application icons in any public fork, redistributed build, website, package, or app store listing.
- **Be explicitly clear that your project is unofficial.** Do not use the Kofra API name, wordmark, logo, or branding in your own projects without making it unmistakably clear that your project is unofficial and not affiliated with or endorsed by TWO Gaming LLC

Using our name, wordmark, logo, or branding in a way that suggests official status or affiliation is trademark infringement and unlawful. **Any project indicating or implying that it is an official version of Kofra API when it is not will be pursued to the full extent of the law.**

See [TRADEMARK.md](./TRADEMARK.md) for the full trademark and branding policy.
