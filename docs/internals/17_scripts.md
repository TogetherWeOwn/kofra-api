# Scripts

Repository scripts are Node ESM (`.mjs`) run by the pinned Node, or POSIX shell for thin wrappers. Each one does one job, exits non-zero on failure, and prints what it changed. Scripts that touch production run only from CI. No new script languages or CLI-parsing libraries.

`workers/kofra-api/build.sh` is the only way the Worker is built (local, e2e, CI, deploy).
