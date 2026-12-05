#!/bin/sh
# Entry point for t3-prereview-check (`potato.sh --prereview`) and other callers.
set -eu
cd "$(git rev-parse --show-toplevel)"
exec python3 -I .github/scripts/potato.py "$@"
