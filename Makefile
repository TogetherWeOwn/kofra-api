# Task names match every repo built from this blueprint (fmt, lint, typecheck, test, check,
# check-changed, staged), so CI and AGENTS.md commands do not depend on the language.
# This repository is a Rust workspace plus a pnpm workspace (contract tools, mock server,
# TypeScript SDK, Worker shell), so most tasks run both.
SHELL := bash
.DEFAULT_GOAL := check
TEST_ARGS ?=

# sccache shares compiled crates between worktrees; the variable stays empty when it is not installed.
export RUSTC_WRAPPER ?= $(shell command -v sccache 2>/dev/null)

.PHONY: setup fmt fmt-check lint typecheck test deny build check check-changed staged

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

# -D warnings turns every lint into an error; a warning nobody fixes is noise.
# The Workers crates are linted for wasm32 as well, as CI does.
lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo clippy --locked -p kofra-api-types -p kofra-api-core -p kofra-account --all-targets --target wasm32-unknown-unknown -- -D warnings
	cargo clippy --locked -p kofra-store --lib --target wasm32-unknown-unknown -- -D warnings
	cargo clippy --locked -p kofra-api-worker --lib --target wasm32-unknown-unknown -- -D warnings
	pnpm run lint
	pnpm run f7

# Also checks that the Rust types and generated/ match the contract.
typecheck:
	cargo check --workspace --all-targets --locked
	cargo run --locked -q -p xtask -- check
	pnpm run build:check

# Cargo never retries a test. A flaky test is fixed, not rerun.
test:
	cargo test --workspace --locked $(TEST_ARGS)
	pnpm test

# Licenses, banned crates, sources and advisories (see deny.toml).
deny:
	cargo deny check

build:
	cargo build --workspace --release --locked
	pnpm run build

check: fmt-check lint typecheck test deny

check-changed:
	bash scripts/check-changed.sh

# What the pre-commit hook runs: fast checks only.
staged: fmt-check
	cargo clippy --workspace --all-targets --locked -- -D warnings
