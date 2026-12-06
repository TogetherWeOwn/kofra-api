# Glossary

- **Contract**: `openapi/openapi.src.yaml` plus `errors/catalogue.yaml`; the source of truth for the API, the Rust types, the SDKs and the CLI.
- **Operation**: one method and path in the contract, with one name everywhere (`registry/operations.yaml`).
- **Workspace**: the tenant every bucket, key, token and audit row belongs to.
- **Member** and **role**: a person in a workspace with one of Owner, Admin, Billing, Member or Viewer.
- **Scope**: a permission an API token carries; effective permission is the token's scopes limited by the member's role.
- **API token**: `kofra_tok_<id>_<secret><checksum>`, used on the public hostname; only its SHA-256 is stored.
- **Console session assertion**: the console's signed, short-lived statement of which member is signed in, accepted only on the `Console` entry point.
- **Access key**: an S3 key with grants on buckets.
- **Problem**: an RFC 9457 `application/problem+json` error with a stable `code` and a `hint`.
- **Storage management plane**: the separate service the API calls through the `STORAGE_MGMT` binding.
- **F7**: the hashed deny-list check over every tracked file (`tools/f7/check.mjs`).
