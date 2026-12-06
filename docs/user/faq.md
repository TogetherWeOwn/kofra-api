# FAQ

## Is there a free tier?

No. Every account needs a paid plan before it can upload. Pay-as-you-go is billed at the end of the month for what you used; prepaid plans cover 1, 2 or 3 years.

## Do I use this API to upload files?

No. Upload and download objects over the S3-compatible endpoint with any S3 client. This API manages the workspace: buckets, access keys, tokens, usage and the audit log. `POST /v1/objects/presign` issues presigned links.

## Will my integration break when the API changes?

Not within `/v1`. Changes there are additive only, and error codes are never renamed or removed.

## Something failed. What do I send support?

The request ID from the error answer, sent to support@kofra.app.
