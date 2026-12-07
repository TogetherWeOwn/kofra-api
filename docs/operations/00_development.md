# Development

## First checkout

Install Rust with rustup (`rust-toolchain.toml` pins the version and the wasm32 target), Node 24 with pnpm, and, for the SDKs, Go, uv and Python. Then:

```sh
make setup            # cargo fetch, pnpm install, git hooks
pnpm run build        # regenerate generated/ from openapi/ and errors/
pnpm run lint         # prettier, eslint, redocly lint
pnpm test             # contract, catalogue, registry, mock, deny-list, release-script tests
pnpm run f7           # deny-list over every tracked file
pnpm run mock         # mock server on 127.0.0.1:4010
cargo run -p xtask -- gen    # regenerate the Rust types after a contract change
cargo test --workspace
```

`make check` runs what CI's Lint, Build and Test jobs run, except the SDK suites.

## The Worker locally

Build the Worker with `workers/kofra-api/build.sh` (it needs `cargo install --locked worker-build@0.9.0 wasm-bindgen-cli@0.2.130`, matching `Cargo.lock`) and run its end-to-end tests on the local Workers runtime and a fresh local D1 with `node --test e2e/run.mjs` in `workers/kofra-api`. Local settings go in `workers/kofra-api/.dev.vars`; [workers/kofra-api/README.md](../../workers/kofra-api/README.md) lists every setting.

## The SDKs

`node tools/sdk/generate.mjs` regenerates the SDKs' generated layers and the CLI table. Test each SDK against the mock: `pnpm run check && pnpm test` in `sdk/typescript`, `uv run --locked pytest` in `sdk/python`, and `go vet ./... && go test ./...` in `sdk/go`.
