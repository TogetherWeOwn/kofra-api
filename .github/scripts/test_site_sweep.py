#!/usr/bin/env python3
from __future__ import annotations

import argparse
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
import datetime as dt
import json
import os
import re
import sys
from typing import Protocol
import urllib.error
import urllib.parse
import urllib.request

CF = "https://api.cloudflare.com/client/v4"

JsonObject = dict[str, object]


class HttpFn(Protocol):
    def __call__(
        self,
        method: str,
        url: str,
        token: str,
        body: bytes | object | None = None,
        ctype: str = "application/json",
        /,
    ) -> tuple[int, object]: ...


class CloudflareClient(Protocol):
    @property
    def a(self) -> str: ...
    @property
    def t(self) -> str: ...
    @property
    def http(self) -> HttpFn: ...

    def get_all(self, path: str, key: str | None = None) -> list[JsonObject]: ...
    def kv_seen(self, ns_id: str, now: dt.datetime) -> dt.datetime | None: ...
    def delete(self, path: str) -> tuple[bool, int, object]: ...


@dataclass(frozen=True)
class SweepItem:
    kind: str
    name: str
    id: str
    created: dt.datetime | None
    modified: dt.datetime | None


@dataclass(frozen=True)
class DomainBreach:
    id: str
    service: str
    hostname: str


def expect_object(value: object, *, label: str = "JSON payload") -> JsonObject:
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError(f"{label} must be a JSON object")
    return value


def expect_list(value: object, *, label: str = "JSON payload") -> list[object]:
    if not isinstance(value, list):
        raise ValueError(f"{label} must be a JSON array")
    return value


def require_str(
    obj: Mapping[str, object],
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
) -> str:
    if key not in obj:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj[key]
    if not isinstance(value, str) or (non_empty and not value):
        kind = "non-empty string" if non_empty else "string"
        raise ValueError(f"{label}.{key} must be a {kind}")
    return value


def require_nullable_int(
    obj: Mapping[str, object],
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
) -> int | None:
    if key not in obj:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj[key]
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{label}.{key} must be an integer or null")
    if low is not None and value < low:
        raise ValueError(f"{label}.{key} must be >= {low}")
    return value


def optional_str(obj: Mapping[str, object], key: str, *, label: str = "JSON object") -> str | None:
    if key not in obj or obj[key] is None:
        return None
    value = obj[key]
    if not isinstance(value, str):
        raise ValueError(f"{label}.{key} must be a string or null")
    return value


def http(
    method: str,
    url: str,
    token: str,
    body: bytes | object | None = None,
    ctype: str = "application/json",
) -> tuple[int, object]:
    data = None if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data is not None:
        req.add_header("Content-Type", ctype)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            raw = r.read()
            try:
                return r.status, (json.loads(raw) if raw else {})
            except ValueError:
                return r.status, {"raw": raw[:300].decode(errors="replace")}
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw)
        except ValueError:
            return e.code, {"raw": raw[:300].decode(errors="replace")}


def ts(s: str | None) -> dt.datetime | None:
    if not s:
        return None
    s = s.replace("Z", "+00:00")
    s = re.sub(r"\.(\d{6})\d+", r".\1", s)
    d = dt.datetime.fromisoformat(s)
    return d if d.tzinfo else d.replace(tzinfo=dt.timezone.utc)


class Cloudflare:
    def __init__(self, token: str, account: str, http: HttpFn = http) -> None:
        self.t, self.a, self.http = token, account, http

    def get_all(self, path: str, key: str | None = None) -> list[JsonObject]:
        out: list[JsonObject] = []
        page = 1
        cursor: str | None = None
        seen: set[str] = set()
        while True:
            sep = "&" if "?" in path else "?"
            q = f"cursor={urllib.parse.quote(cursor)}" if cursor else f"page={page}"
            code, body = self.http("GET", f"{CF}/accounts/{self.a}/{path}{sep}{q}&per_page=100", self.t)
            if code != 200:
                raise RuntimeError(f"GET {path}: {code} {str(body)[:200]}")
            payload = expect_object(body, label=f"GET {path}")
            success = payload.get("success")
            if success is False:
                raise RuntimeError(f"GET {path}: Cloudflare returned success=false: {str(payload)[:200]}")
            if success is not None and not isinstance(success, bool):
                raise ValueError(f"GET {path}.success must be a boolean")
            raw_result = payload.get("result")
            if raw_result is None:
                raw_items: list[object] = []
            elif isinstance(raw_result, dict):
                result_obj = expect_object(raw_result, label=f"GET {path}.result")
                nested_key = key or "buckets"
                nested = result_obj.get(nested_key)
                raw_items = [] if nested is None else expect_list(nested, label=f"GET {path}.result.{nested_key}")
            else:
                raw_items = expect_list(raw_result, label=f"GET {path}.result")
            res = [expect_object(entry, label=f"GET {path} item") for entry in raw_items]
            first = json.dumps(res[0], sort_keys=True) if res else None
            if not res or first is None or first in seen:  # empty, or an endpoint that ignores paging
                return out
            seen.add(first)
            out.extend(res)
            raw_info = payload.get("result_info")
            info = {} if raw_info is None else expect_object(raw_info, label=f"GET {path}.result_info")
            cursor = optional_str(info, "cursor", label=f"GET {path}.result_info")
            if cursor:
                continue
            total_count = (
                require_nullable_int(info, "total_count", label=f"GET {path}.result_info", low=0)
                if "total_count" in info
                else None
            )
            if len(res) < 100 or (total_count is not None and len(out) >= total_count):
                return out
            page += 1

    def kv_seen(self, ns_id: str, now: dt.datetime) -> dt.datetime | None:
        url = f"{CF}/accounts/{self.a}/storage/kv/namespaces/{ns_id}/values/__ts_sweep_seen"
        code, body = self.http("GET", url, self.t)
        if code == 200:
            try:
                payload = expect_object(body, label=f"kv marker {ns_id}")
                seen = ts(require_str(payload, "seen", label=f"kv marker {ns_id}", non_empty=True))
                if seen is not None:
                    return seen
            except (KeyError, TypeError, ValueError):
                pass
        elif code != 404:
            return None
        c, _ = self.http(
            "PUT",
            url,
            self.t,
            json.dumps({"seen": now.strftime("%Y-%m-%dT%H:%M:%SZ")}).encode(),
            "text/plain",
        )
        return now if c == 200 else None

    def delete(self, path: str) -> tuple[bool, int, object]:
        code, body = self.http("DELETE", f"{CF}/accounts/{self.a}/{path}", self.t)
        return code in (200, 204, 404), code, body


def owned(name: str, prefix: str, workers_and_d1: bool) -> bool:
    if not name.startswith(prefix):
        return False
    suffix = name[len(prefix):]
    return not workers_and_d1 or re.fullmatch(r"[a-z0-9]+(?:-(?:api|console|db))?", suffix) is not None


def inventory(
    cf: CloudflareClient,
    prefix: str,
    now: dt.datetime | None = None,
    workers_and_d1: bool = False,
) -> list[SweepItem]:
    items: list[SweepItem] = []
    for entry in cf.get_all("workers/scripts"):
        w = expect_object(entry, label="worker")
        wid = require_str(w, "id", label="worker", non_empty=True)
        if owned(wid, prefix, workers_and_d1):
            items.append(
                SweepItem(
                    kind="worker",
                    name=wid,
                    id=wid,
                    created=ts(optional_str(w, "created_on", label=f"worker {wid}")),
                    modified=ts(optional_str(w, "modified_on", label=f"worker {wid}")),
                )
            )
    for entry in cf.get_all("d1/database"):
        d = expect_object(entry, label="d1 database")
        name = require_str(d, "name", label="d1 database", non_empty=True)
        if owned(name, prefix, workers_and_d1):
            items.append(
                SweepItem(
                    kind="d1",
                    name=name,
                    id=require_str(d, "uuid", label=f"d1 database {name}", non_empty=True),
                    created=ts(optional_str(d, "created_at", label=f"d1 database {name}")),
                    modified=None,
                )
            )
    if workers_and_d1:
        return items
    for entry in cf.get_all("r2/buckets"):
        b = expect_object(entry, label="r2 bucket")
        name = require_str(b, "name", label="r2 bucket", non_empty=True)
        if name.startswith(prefix):
            items.append(
                SweepItem(
                    kind="r2",
                    name=name,
                    id=name,
                    created=ts(optional_str(b, "creation_date", label=f"r2 bucket {name}")),
                    modified=None,
                )
            )
    for entry in cf.get_all("queues"):
        q = expect_object(entry, label="queue")
        name = require_str(q, "queue_name", label="queue", non_empty=True)
        if name.startswith(prefix):
            items.append(
                SweepItem(
                    kind="queue",
                    name=name,
                    id=require_str(q, "queue_id", label=f"queue {name}", non_empty=True),
                    created=ts(optional_str(q, "created_on", label=f"queue {name}")),
                    modified=ts(optional_str(q, "modified_on", label=f"queue {name}")),
                )
            )
    for entry in cf.get_all("storage/kv/namespaces"):
        k = expect_object(entry, label="kv namespace")
        title = require_str(k, "title", label="kv namespace", non_empty=True)
        if title.startswith(prefix):
            ns_id = require_str(k, "id", label=f"kv namespace {title}", non_empty=True)
            seen = cf.kv_seen(ns_id, now or dt.datetime.now(dt.timezone.utc))
            items.append(
                SweepItem(
                    kind="kv",
                    name=title,
                    id=ns_id,
                    created=seen,
                    modified=None,
                )
            )
    for entry in cf.get_all("hyperdrive/configs"):
        h = expect_object(entry, label="hyperdrive config")
        name = require_str(h, "name", label="hyperdrive config", non_empty=True)
        if name.startswith(prefix):
            items.append(
                SweepItem(
                    kind="hyperdrive",
                    name=name,
                    id=require_str(h, "id", label=f"hyperdrive config {name}", non_empty=True),
                    created=ts(optional_str(h, "created_on", label=f"hyperdrive config {name}")),
                    modified=ts(optional_str(h, "modified_on", label=f"hyperdrive config {name}")),
                )
            )
    return items


def site_key(name: str, prefix: str) -> str:
    return prefix + name[len(prefix):].split("-")[0]


def pr_state(repo: str, number: int, token: str, http: HttpFn = http) -> str | None:
    code, body = http("GET", f"https://api.github.com/repos/{repo}/pulls/{number}", token)
    if code != 200:
        return None
    payload = expect_object(body, label=f"GitHub PR #{number}")
    if optional_str(payload, "merged_at", label=f"GitHub PR #{number}"):
        return "merged"
    return optional_str(payload, "state", label=f"GitHub PR #{number}")


def decide(
    groups: Mapping[str, Sequence[SweepItem]],
    now: dt.datetime,
    idle_h: float,
    max_h: float,
    pr_lookup: Callable[[int], str | None],
    only: str | None = None,
) -> dict[str, str]:
    out: dict[str, str] = {}
    for key, items in groups.items():
        if only and key != only and not any(i.name == only for i in items):
            continue
        times_c = [i.created for i in items if i.created is not None]
        times_m = [t for i in items if (t := i.modified or i.created) is not None]
        m = re.search(r"-pr(\d+)$", key)
        state = pr_lookup(int(m.group(1))) if m else None
        if state in ("merged", "closed"):
            out[key] = f"PR {state}"
        elif times_c and now - min(times_c) > dt.timedelta(hours=max_h):
            out[key] = f"older than {max_h} h"
        elif times_m and now - max(times_m) > dt.timedelta(hours=idle_h):
            out[key] = f"idle over {idle_h} h"
    return out


ORDER = {"worker": 0, "queue": 1, "hyperdrive": 2, "kv": 3, "d1": 4, "r2": 5}


def remove(cf: CloudflareClient, item: SweepItem) -> tuple[bool, int, object]:
    k = item.kind
    if k == "worker":
        return cf.delete(f"workers/scripts/{item.id}?force=true")
    if k == "d1":
        return cf.delete(f"d1/database/{item.id}")
    if k == "queue":
        return cf.delete(f"queues/{item.id}")
    if k == "kv":
        return cf.delete(f"storage/kv/namespaces/{item.id}")
    if k == "hyperdrive":
        return cf.delete(f"hyperdrive/configs/{item.id}")
    if k == "r2":
        ok, code, body = cf.delete(f"r2/buckets/{item.id}")
        if not ok:
            cf.http(
                "PUT",
                f"{CF}/accounts/{cf.a}/r2/buckets/{item.id}/lifecycle",
                cf.t,
                {
                    "rules": [
                        {
                            "id": "ts-sweep-expire",
                            "enabled": True,
                            "conditions": {"prefix": ""},
                            "deleteObjectsTransition": {"condition": {"type": "Age", "maxAge": 86400}},
                            "abortMultipartUploadsTransition": {"condition": {"type": "Age", "maxAge": 86400}},
                        }
                    ]
                },
            )
        return ok, code, body
    raise ValueError(k)


def custom_domain_breaches(
    cf: CloudflareClient,
    prefix: str,
    workers_and_d1: bool,
) -> list[DomainBreach]:
    breaches: list[DomainBreach] = []
    for entry in cf.get_all("workers/domains"):
        d = expect_object(entry, label="worker domain")
        service = optional_str(d, "service", label="worker domain") or ""
        if not owned(service, prefix, workers_and_d1):
            continue
        breaches.append(
            DomainBreach(
                id=require_str(d, "id", label=f"worker domain ({service})", non_empty=True),
                service=service,
                hostname=optional_str(d, "hostname", label=f"worker domain ({service})") or "",
            )
        )
    return breaches


def main(
    argv: Sequence[str] | None = None,
    cf: CloudflareClient | None = None,
    now: dt.datetime | None = None,
    pr_lookup: Callable[[int], str | None] | None = None,
) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--project", required=True)
    ap.add_argument("--workers-and-d1", action="store_true", help="sweep sites using only Worker and D1 resources")
    ap.add_argument("--apply", action="store_true")
    ap.add_argument("--idle-hours", type=float, default=24)
    ap.add_argument("--max-hours", type=float, default=72)
    ap.add_argument("--only", help="limit to one site key or resource name")
    a = ap.parse_args(argv)
    if not 2 <= len(a.project) <= 20 or not re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", a.project):
        raise SystemExit("project must be 2-20 lower-case letters/digits with optional hyphens")
    prefix = f"ts-{a.project}-"
    cf = cf or Cloudflare(os.environ["CLOUDFLARE_API_TOKEN"], os.environ["CLOUDFLARE_ACCOUNT_ID"])
    now = now or dt.datetime.now(dt.timezone.utc)
    if pr_lookup is None:
        repo, gh = os.environ.get("GITHUB_REPOSITORY", ""), os.environ.get("GITHUB_TOKEN", "")
        pr_lookup = (lambda n: pr_state(repo, n, gh)) if repo and gh else (lambda _n: None)
    rc = 0
    for breach in custom_domain_breaches(cf, prefix, a.workers_and_d1):
        if a.only and site_key(breach.service, prefix) != site_key(a.only, prefix):
            continue
        print(f"BREACH workers.dev-only: {breach.service} has custom domain {breach.hostname}; detaching")
        if a.apply:
            cf.delete(f"workers/domains/{breach.id}")
        rc = 2
    items = inventory(cf, prefix, now, a.workers_and_d1)
    groups: dict[str, list[SweepItem]] = {}
    for i in items:
        groups.setdefault(site_key(i.name, prefix), []).append(i)
    doomed = decide(groups, now, a.idle_hours, a.max_hours, pr_lookup, a.only)
    for key in sorted(groups):
        print(f"{key}: {len(groups[key])} resources, " + (f"DELETE ({doomed[key]})" if key in doomed else "keep"))
    deleted = 0
    failed = 0
    for key in doomed:
        for it in sorted(groups[key], key=lambda i: ORDER[i.kind]):
            if not a.apply:
                print(f"  would delete {it.kind} {it.name}")
                continue
            ok, code, body = remove(cf, it)
            if not ok and it.kind == "r2" and code == 409:
                print(f"  pending r2 {it.name}: not empty, set to expire in 1 day; next sweep deletes it")
                continue
            if ok:
                print(f"  deleted {it.kind} {it.name} ({code})")
                deleted += 1
            else:
                print(f"  FAILED {it.kind} {it.name} ({code}): {str(body)[:200]}")
                failed += 1
    print(f"summary: {len(groups)} test sites, {len(doomed)} due, {deleted} resources deleted, {failed} failed")
    if failed:
        rc = rc or 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
