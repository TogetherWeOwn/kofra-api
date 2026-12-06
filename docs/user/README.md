# Kofra API User Guide

The Kofra API manages a Kofra workspace: its account, buckets, access keys, usage, events, API tokens and audit log. The reference, generated from the contract in this repository, is at [kofra.app/docs/api](https://kofra.app/docs/api).

It is for developers and tools that manage Kofra storage from code: scripts, CI jobs and your own apps. Object data itself moves over the S3-compatible endpoint.

## Quickstart

1. In the Kofra console, create an API token with the scopes you need.
2. List your buckets:

   ```sh
   curl -H "Authorization: Bearer $KOFRA_API_TOKEN" https://api.kofra.app/v1/buckets
   ```

3. Or use the CLI with `KOFRA_API_TOKEN` set: see [install](install.md).

Every error answer includes a request ID. Quote it when you contact support@kofra.app.
