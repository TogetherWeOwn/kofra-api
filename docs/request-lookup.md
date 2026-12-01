# Looking up a request

Every answer from the API carries a `Kofra-Request-Id` header, such as
`req_01m8sm127aj2a4f4pehy6e45q5`. Problem documents repeat it as `request_id`.
Cloudflare also adds a `cf-ray` header, such as `a634c5475fe2fe80-CDG`. A member
can quote either value.

The S3 endpoint uses the ray ID as its request ID. Its `x-amz-request-id` and
`x-amz-id-2` headers, and the `<RequestId>` and `<HostId>` elements of an XML
error, hold the ray ID without the data center suffix (`a634c5475fe2fe80`).

## The log line

The Worker's `entry.mjs` writes one JSON line for each HTTP request through
[`request-log.mjs`](../workers/kofra-api/request-log.mjs). Workers Logs indexes
these fields:

| Field        | Value                                                                                  |
| ------------ | -------------------------------------------------------------------------------------- |
| `msg`        | `request`                                                                              |
| `requestId`  | the `Kofra-Request-Id` of the answer                                                   |
| `cfRay`      | the ray ID of the request, or `null` when none arrived                                 |
| `entry`      | `public` for the API hostname, `console` for the console's binding                     |
| `method`     | the HTTP method                                                                        |
| `op`         | the operation ID from the contract, `account`, `billing` or `unrouted`                 |
| `status`     | the HTTP status the client received                                                    |
| `durationMs` | the time from receipt to the answer's headers                                          |
| `bytesIn`    | the request's `Content-Length`, or `null`                                              |
| `bytesOut`   | the answer's `Content-Length`, or `null`                                               |
| `errorClass` | `null` below 400; otherwise the problem `code`, `http_<status>` or a thrown error type |

The line holds fixed names and numbers only. It never holds a path, query,
header value or body, because paths can contain bucket names and IDs and headers
can contain credentials. A thrown error is answered with `500 internal_error`
and a request ID. Its line names the error type, never its message.

## How to find a request

1. Take the value the member quoted. For a ray ID, drop the data center suffix
   after the hyphen.
2. In the Cloudflare dashboard, open the Worker, then **Observability** and
   **Events**. Workers Logs must be on for the Worker.
3. Choose a time range that includes the request. Add a filter on `requestId`
   for a `req_` value or `cfRay` for a ray ID, with the operator `equals`.
4. The `request` line gives the operation, status, duration and error class.
   Other log lines from the same invocation share its ray ID.

For an S3 request, run the same steps on the S3 Worker with the filter
`requestId equals <ray ID>`.
