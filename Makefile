SHELL := bash
.DEFAULT_GOAL := check
TEST_ARGS ?=

export RUSTC_WRAPPER ?= $(shell command -v sccache 2>/dev/null)

.PHONY: setup fmt fmt-check lint typecheck test deny build check check-changed staged python-check

setup:
	cargo fetch --locked
	pnpm install --frozen-lockfile
	git config core.hooksPath .githooks

fmt:
	cargo fmt --all
	pnpm run format

fmt-check:
	cargo fmt --all --check
	pnpm exec prettier --check .

lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo clippy --locked -p kofra-api-types -p kofra-api-core -p kofra-account --all-targets --target wasm32-unknown-unknown -- -D warnings
	cargo clippy --locked -p kofra-store --lib --target wasm32-unknown-unknown -- -D warnings
	cargo clippy --locked -p kofra-api-worker --lib --target wasm32-unknown-unknown -- -D warnings
	pnpm run lint
	pnpm run f7

typecheck:
	cargo check --workspace --all-targets --locked
	cargo run --locked -q -p xtask -- check
	pnpm run build:check

test:
	cargo test --workspace --locked $(TEST_ARGS)
	pnpm test

deny:
	cargo deny check

build:
	cargo build --workspace --release --locked
	pnpm run build

check: fmt-check lint typecheck test deny

check-changed:
	bash scripts/check-changed.sh

python-check:
	bash scripts/lint-python.sh
	PYTHONPATH=.github/scripts python3 -B -m unittest discover -s .github/scripts/tests -p 'test_*.py'
	uv run --directory sdk/python --locked pytest

staged:
	bash scripts/lint-workflows.sh --staged
	bash scripts/lint-python.sh --staged
	$(MAKE) fmt-check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo run --locked -q -p xtask -- check
