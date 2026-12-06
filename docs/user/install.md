# Install the Kofra SDKs and CLI

The TypeScript (`@kofra/sdk`), Python (`kofra`) and Go (`github.com/TogetherWeOwn/kofra-api/sdk/go`) SDKs and the `kofra` CLI live in `sdk/`.

The SDKs are not on package registries yet; install them from this repository.

## CLI (Linux, macOS, Windows)

With Go installed:

```sh
go install github.com/TogetherWeOwn/kofra-api/sdk/go/cmd/kofra@latest
```

Set `KOFRA_API_TOKEN` to an API token from the console. `KOFRA_API_URL` overrides the default `https://api.kofra.app`.

## Go

```sh
go get github.com/TogetherWeOwn/kofra-api/sdk/go
```

## Python

```sh
pip install "git+https://github.com/TogetherWeOwn/kofra-api#subdirectory=sdk/python"
```

## TypeScript

Clone the repository, then run `pnpm install` and `pnpm run build` in `sdk/typescript`, and depend on that folder.
