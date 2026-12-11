#!/usr/bin/env node
"use strict";

const { execFileSync } = require("node:child_process");

const METHODS = ["get", "put", "post", "delete", "patch", "head", "options", "trace"];

function surface({ openapi = {}, errors = [], registry = [] }) {
  const names = new Map();
  const schemas = openapi.components?.schemas ?? {};
  const walk = (node, key, label, seen) => {
    if (!node || typeof node !== "object") return;
    if (node.$ref) {
      const name = node.$ref.split("/").pop();
      if (!seen.has(name)) walk(schemas[name], key, label, new Set(seen).add(name));
      return;
    }
    for (const value of node.enum ?? []) {
      names.set(`${key} enum ${JSON.stringify(value)}`, `enum value ${JSON.stringify(value)} of ${label}`);
    }
    for (const [name, child] of Object.entries(node.properties ?? {})) {
      names.set(`${key}.${name}`, `property ${label}.${name}`);
      walk(child, `${key}.${name}`, `${label}.${name}`, seen);
    }
    walk(node.items, `${key}[]`, `${label}[]`, seen);
    for (const child of [node.allOf, node.oneOf, node.anyOf].flat()) walk(child, key, label, seen);
  };

  for (const [name, node] of Object.entries(schemas)) walk(node, `schema ${name}`, name, new Set([name]));
  for (const [path, item] of Object.entries(openapi.paths ?? {})) {
    for (const method of METHODS.filter((m) => item[m])) {
      const op = item[method];
      const at = `${method.toUpperCase()} ${path}`;
      const name = op.operationId ?? at;
      names.set(`operation ${at}`, `operation ${name} (${at})`);
      for (const status of Object.keys(op.responses ?? {})) {
        names.set(`response ${at} ${status}`, `response ${status} of ${name}`);
      }
      for (const ref of [...(item.parameters ?? []), ...(op.parameters ?? [])]) {
        const param = ref.$ref ? openapi.components.parameters[ref.$ref.split("/").pop()] : ref;
        if (param.in === "path") continue;
        const label = `${param.in} parameter ${param.name} of ${name}`;
        names.set(`parameter ${at} ${param.in} ${param.name}`, label);
        walk(param.schema, `parameter ${at} ${param.in} ${param.name}`, label, new Set());
      }
    }
  }
  for (const { code } of errors) names.set(`code ${code}`, `error code ${code}`);
  for (const row of registry) {
    names.set(`operation_id ${row.operation_id}`, `operation name ${row.operation_id}`);
    for (const [sdk, call] of Object.entries(row.sdk ?? {})) names.set(`sdk ${sdk} ${call}`, `${sdk} SDK call ${call}`);
    if (row.cli) names.set(`cli ${row.cli}`, `CLI command "${row.cli}"`);
    if (row.mcp?.tool) names.set(`mcp ${row.mcp.tool}`, `MCP tool ${row.mcp.tool}`);
  }
  return names;
}

function removed(base, head) {
  const kept = surface(head);
  return [...surface(base)].filter(([key]) => !kept.has(key)).map(([, label]) => label);
}

module.exports = { removed };

if (require.main === module) {
  const [base, head = "HEAD"] = process.argv.slice(2);
  if (!/^[0-9a-f]{7,40}$/.test(base || "")) {
    console.error("usage: check-contract-additive.cjs <base-sha> [head-rev]");
    process.exit(2);
  }
  const YAML = require("yaml");
  const git = (...args) =>
    execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], maxBuffer: 64 << 20 });
  const contract = (rev) => {
    git("rev-parse", "--verify", "--quiet", `${rev}^{commit}`);
    const read = (file) => (git("ls-tree", "--name-only", rev, "--", file) ? git("show", `${rev}:${file}`) : "");
    return {
      openapi: JSON.parse(read("generated/openapi.json") || "{}"),
      errors: YAML.parse(read("errors/catalogue.yaml"))?.errors,
      registry: YAML.parse(read("registry/operations.yaml"))?.operations,
    };
  };
  const [before, after] = [contract(base), contract(head)];
  const gone = removed(before, after);
  for (const label of gone) {
    console.log(`::error::/v1 is additive: ${label} was removed or renamed since ${base.slice(0, 12)}. Restore it; add new behaviour beside it instead.`);
  }
  console.log(gone.length ? `${gone.length} /v1 name(s) removed.` : `/v1 keeps all ${surface(before).size} names it had at ${base.slice(0, 12)}.`);
  process.exit(gone.length ? 1 : 0);
}
