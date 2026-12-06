# Looking up a request

Every answer from the API carries a `Kofra-Request-Id` header, such as
`req_01m8sm127aj2a4f4pehy6e45q5`. Problem documents from `/v1` and the Worker's
own `internal_error` repeat it as `request_id`. An idempotent replay keeps the
first request's `request_id` in its body but has a new header ID, and its log line
has the header ID. Cloudflare also adds a `cf-ray` header, such as
`a634c5475fe2fe80-CDG`. A member can quote any of these values.

The S3 endpoint uses the ray ID as its request ID. Its `x-amz-request-id` and
`x-amz-id-2` headers, and the `<RequestId>` and `<HostId>` elements of an XML
error, hold the ray ID without the data center suffix (`a634c5475fe2fe80`).

## The log line

The Worker's loopback RPC handlers write one JSON line for each HTTP request through
[`request-log.mjs`](../../workers/kofra-api/request-log.mjs). Workers Logs indexes
these fields:

| Field        | Value                                                                       |
| ------------ | --------------------------------------------------------------------------- |
| `msg`        | `request`                                                                   |
| `requestId`  | the `Kofra-Request-Id` of the answer                                        |
| `cfRay`      | the ray ID of the request without its data center suffix, or `null`         |
| `entry`      | `public`, `console` or `cost_report` for the HTTP entry point               |
| `method`     | the HTTP method                                                             |
| `op`         | the operation ID from the contract, `account`, `billing` or `unrouted`      |
| `status`     | the HTTP status the client received                                         |
| `durationMs` | the time from receipt to the answer's headers                               |
| `bytesIn`    | the request's `Content-Length`, or `null`                                   |
| `bytesOut`   | response body bytes before transport encoding, or `null` if unknown         |
| `errorClass` | `null` below 400; otherwise the problem `code`, `http_<status>` or `thrown` |

The line holds fixed names and numbers only. It never holds a path, query,
header value or body, because paths can contain bucket names and IDs and headers
can contain credentials. The problem code, operation and serialized body length
reach the line through internal response headers that the Worker removes. For
other responses the log uses `Content-Length` when available. HEAD and bodyless
responses count as zero. A thrown error or a Rust error is answered with
`500 internal_error` and a request ID. Its line says
`thrown` or `internal_error` and holds nothing of the error.

If the loopback call fails, the HTTP entry point returns `500 internal_error`
with a new request ID and counts `rpc_failed` in Worker error metrics. It emits
no console log on the HTTP invocation.

## Workers Logs settings

When enabled, Workers Logs retains API application logs at full sampling.
The release redacts query strings and disables automatic invocation logs.
The public, console and cost report HTTP entry points pass requests to their
handlers through loopback RPC. Cloudflare gives the resulting application logs
RPC metadata, which omits the HTTP path. The `request` line carries the operation
ID and the original request's ray ID when available.

API Traces require both `WORKERS_OBSERVABILITY_ENABLED=true` and
`WORKERS_API_TRACES_ENABLED=true` in the protected release environment. The
API overwrites native HTTP root URLs, headers and client location fields before
dispatch. A Dynamic Worker handles outbound HTTP so the API retains RPC timing
without the request data. Verify the retained spans from an isolated deployment
of the merged build before opting in. Console observability requires query-string
redaction and automatic invocation logs disabled.

## How to find a request

1. Take the value the member quoted. For a ray ID, drop the data center suffix
   after the hyphen.
2. In the Cloudflare dashboard, open the Worker, then **Observability** and
   **Events**.
3. Choose a time range that includes the request. Add a filter on `requestId`
   for a `req_` value or `cfRay` for a ray ID, with the operator `equals`.
4. The `request` line gives the operation, status, duration and error class.
   If a ray ID has no `request` line, check the invocation outcome around the
   request time. A failed loopback call can leave a response without a matching
   `request` line.

For an S3 request, run the same steps on the S3 Worker with the filter
`requestId equals <ray ID>`.

## Public API HTTP error rates

Run the aggregate report with Node.js 24 and a Cloudflare Workers Observability
read token in `CLOUDFLARE_API_TOKEN`. Set `CLOUDFLARE_ACCOUNT_ID` and pass the
Worker script name and a window of up to 24 hours within Workers Logs retention.

```sh
node tools/observability/api-http-report.mjs example-api 2026-01-01T00:00:00Z 2026-01-02T00:00:00Z
```

The denominator counts public HTTP responses with a retained response log.
The report gives separate counts for HTTP 503 and other HTTP 5xx, with both rates
expressed as fractions of that denominator. It queries only aggregate status
counts. Console binding calls, scheduled invocations and errors generated before
the application can write a response log fall outside this measure. Use
Cloudflare invocation and edge analytics to check for those errors.

An empty result has null rates. Verify that Workers Logs was enabled throughout
the window before drawing conclusions. A result marked `estimated` used sampling.
The report uses [Cloudflare's sampling-weighted count calculation](https://developers.cloudflare.com/api/resources/workers/subresources/observability/subresources/telemetry/methods/query/).
A failed query exits with an error.
