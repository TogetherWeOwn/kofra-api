const assert = require("node:assert/strict");
const { test } = require("node:test");
const { removed } = require("./check-contract-additive.cjs");

const base = () => ({
  openapi: {
    paths: {
      "/v1/buckets/{bucket}": {
        parameters: [{ name: "bucket", in: "path" }],
        get: {
          operationId: "buckets.get",
          parameters: [{ $ref: "#/components/parameters/Limit" }],
          responses: { 200: {}, 404: {} },
        },
      },
    },
    components: {
      parameters: { Limit: { name: "limit", in: "query", schema: { type: "integer" } } },
      schemas: {
        Bucket: { properties: { name: { type: "string" }, state: { enum: ["active", "deleting"] } } },
      },
    },
  },
  errors: [{ code: "bucket_not_found" }],
  registry: [
    { operation_id: "buckets.get", sdk: { go: "client.Buckets.Get(ctx)" }, cli: "kofra buckets get", mcp: { tool: "buckets_get" } },
  ],
});

const change = (edit) => {
  const head = structuredClone(base());
  edit(head);
  return removed(base(), head);
};

test("adding operations, statuses, properties, enum values, codes and names passes", () => {
  assert.deepEqual(
    change(({ openapi, errors, registry }) => {
      openapi.paths["/v1/buckets/{bucket}"].delete = { operationId: "buckets.delete", responses: { 204: {} } };
      openapi.paths["/v1/buckets/{bucket}"].get.responses[409] = {};
      openapi.components.schemas.Bucket.properties.region = { type: "string" };
      openapi.components.schemas.Bucket.properties.state.enum.push("locked");
      errors.push({ code: "bucket_locked" });
      registry.push({ operation_id: "buckets.delete", cli: "kofra buckets delete" });
    }),
    [],
  );
});

test("removing or renaming a name a caller depends on fails with that name", () => {
  const op = (head) => head.openapi.paths["/v1/buckets/{bucket}"].get;
  const bucket = (head) => head.openapi.components.schemas.Bucket;
  const cases = [
    [(h) => delete op(h).responses[404], ["response 404 of buckets.get"]],
    [(h) => delete op(h).parameters, ["query parameter limit of buckets.get"]],
    [(h) => delete bucket(h).properties.name, ["property Bucket.name"]],
    [(h) => (bucket(h).properties.state.enum = ["active"]), ['enum value "deleting" of Bucket.state']],
    [(h) => (h.errors[0].code = "no_such_bucket"), ["error code bucket_not_found"]],
    [(h) => (h.registry[0].cli = "kofra buckets show"), ['CLI command "kofra buckets get"']],
    [(h) => (h.registry[0].mcp.tool = null), ["MCP tool buckets_get"]],
    [
      (h) => {
        h.openapi.paths["/v1/bucket/{bucket}"] = h.openapi.paths["/v1/buckets/{bucket}"];
        delete h.openapi.paths["/v1/buckets/{bucket}"];
      },
      [
        "operation buckets.get (GET /v1/buckets/{bucket})",
        "response 200 of buckets.get",
        "response 404 of buckets.get",
        "query parameter limit of buckets.get",
      ],
    ],
  ];
  for (const [edit, expected] of cases) assert.deepEqual(change(edit), expected);
});

test("moving properties into a referenced schema keeps their names", () => {
  assert.deepEqual(
    change(({ openapi }) => {
      const { name, state } = openapi.components.schemas.Bucket.properties;
      openapi.components.schemas.Named = { properties: { name } };
      openapi.components.schemas.Bucket = {
        allOf: [{ $ref: "#/components/schemas/Named" }, { properties: { state } }],
      };
    }),
    [],
  );
});
