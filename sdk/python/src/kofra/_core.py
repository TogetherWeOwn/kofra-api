from __future__ import annotations

import enum
import inspect
import ipaddress
import json
import os
import time
import typing
import uuid
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from typing import Any
from urllib.parse import urlsplit

import httpx2

from ._generated.client import Client
from ._generated.errors import UnexpectedStatus

DEFAULT_BASE_URL = "https://api.kofra.app"


class KofraError(Exception):
    """Any non-2xx answer. Branch on `code`; `hint` says what to do next."""

    def __init__(self, problem: dict[str, Any], *, status: int = 0) -> None:
        super().__init__(f"{problem.get('code')}: {problem.get('detail')}")
        self.problem = problem
        raw_status = problem.get("status")
        if isinstance(raw_status, int) and not isinstance(raw_status, bool):
            self.status: int = raw_status
        else:
            self.status = status
        self.code: str = str(problem.get("code", ""))
        self.hint: str = str(problem.get("hint", ""))
        self.docs_url: str = str(problem.get("docs_url", ""))
        self.request_id: str = str(problem.get("request_id", ""))
        self.retryable: bool = bool(problem.get("retryable", False))

    @classmethod
    def from_response(cls, status: int, content: bytes, headers: Any) -> KofraError:
        try:
            body = json.loads(content or b"null")
            if isinstance(body, dict) and isinstance(body.get("code"), str):
                return cls(body, status=status)
        except ValueError:
            pass
        return cls(
            {
                "type": "about:blank",
                "title": "HTTP error",
                "status": status,
                "code": f"http_{status}",
                "detail": f"The API answered HTTP {status} without a problem body.",
                "hint": "Retry later; if it persists, contact support with the Kofra-Request-Id header.",
                "docs_url": "https://github.com/TogetherWeOwn/kofra-api/blob/main/generated/docs/errors/index.md",
                "request_id": headers.get("kofra-request-id", "") if headers else "",
                "retryable": status in (429, 503),
            },
            status=status,
        )


def _refuse_unknown_keys(sent: Any, kept: Any, path: str) -> None:
    """The generated models silently drop keys they do not know. A typo such
    as `nmae` would then vanish without an error, so refuse it here: any key
    of the caller's dict that does not survive the model round trip."""
    if isinstance(sent, dict) and isinstance(kept, dict):
        for key, value in sent.items():
            if key not in kept:
                raise ValueError(f"Kofra: unknown field {path}.{key}; check the spelling against the API reference.")
            _refuse_unknown_keys(value, kept[key], f"{path}.{key}")
    elif isinstance(sent, list) and isinstance(kept, list):
        for i, (a, b) in enumerate(zip(sent, kept, strict=True)):
            _refuse_unknown_keys(a, b, f"{path}[{i}]")


def _operation_name(module: Any) -> str:
    leaf = getattr(module, "__name__", "").rsplit(".", 1)[-1]
    return leaf.replace("_", ".", 1) if leaf else "unknown"


def _is_loopback(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def _check_base_url(url: str, allow_insecure_http: bool) -> None:
    parts = urlsplit(url)
    if parts.scheme == "https" and parts.hostname:
        return
    if parts.scheme == "http" and parts.hostname and (allow_insecure_http or _is_loopback(parts.hostname)):
        return
    raise ValueError(
        f"Kofra: the base URL {url!r} must use https (plain http only for localhost, 127.0.0.0/8 or ::1, "
        "or with allow_insecure_http=True)."
    )


def _coerce_enum_kwargs(module: Any, kwargs: dict[str, Any]) -> None:
    hints = typing.get_type_hints(module._get_kwargs)
    for name, value in kwargs.items():
        if name == "body" or not isinstance(value, str):
            continue
        hint = hints.get(name)
        for candidate in (hint, *typing.get_args(hint)):
            if isinstance(candidate, type) and issubclass(candidate, enum.Enum):
                if not isinstance(value, candidate):
                    kwargs[name] = candidate(value)
                break


def _check_path_args(args: tuple[Any, ...]) -> None:
    for value in args:
        if str(value) in ("", ".", ".."):
            raise ValueError(f"Kofra: {str(value)!r} is not a valid path argument.")


def _retry_after_seconds(value: str | None) -> float | None:
    if not value:
        return None
    value = value.strip()
    if value.isdigit():
        return float(value)
    try:
        when = parsedate_to_datetime(value)
    except (TypeError, ValueError):
        return None
    if when.tzinfo is None:
        when = when.replace(tzinfo=timezone.utc)
    return max((when - datetime.now(timezone.utc)).total_seconds(), 0.0)


def _is_retryable(response: httpx2.Response) -> bool:
    if response.status_code in (429, 503):
        return True
    if response.status_code == 409:
        try:
            body = json.loads(response.content or b"null")
        except ValueError:
            return False
        return isinstance(body, dict) and body.get("code") == "idempotency_key_in_use"
    return False


class Core:
    def __init__(
        self,
        token: str | None = None,
        base_url: str | None = None,
        max_retries: int = 2,
        max_retry_wait: float = 30.0,
        timeout: float = 30.0,
        allow_insecure_http: bool = False,
        transport: httpx2.BaseTransport | None = None,
    ) -> None:
        token = token or os.environ.get("KOFRA_API_TOKEN")
        if not token:
            raise ValueError("Kofra: no API token; pass token= or set KOFRA_API_TOKEN.")
        url = (base_url or os.environ.get("KOFRA_API_URL") or DEFAULT_BASE_URL).rstrip("/")
        _check_base_url(url, allow_insecure_http)
        self.base_url = url
        self.max_retries = max(0, max_retries)
        self.max_retry_wait = max_retry_wait
        self._client = httpx2.Client(
            base_url=url,
            headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
            timeout=httpx2.Timeout(timeout),
            transport=transport,
        )
        self._parse_client = Client(base_url=url, raise_on_unexpected_status=True)

    def __repr__(self) -> str:
        return f"Core(base_url={self.base_url!r}, token=<redacted>)"

    def _backoff(self, attempt: int, retry_after: str | None) -> float | None:
        asked = _retry_after_seconds(retry_after)
        if asked is not None:
            return asked if asked <= self.max_retry_wait else None
        return min(0.5 * 2**attempt, self.max_retry_wait)

    def call(self, module: Any, *args: Any, **kwargs: Any) -> Any:
        _check_path_args(args)
        params = inspect.signature(module._get_kwargs).parameters
        if "idempotency_key" in params and kwargs.get("idempotency_key") is None:
            kwargs["idempotency_key"] = str(uuid.uuid4())
        if "body" in kwargs and isinstance(kwargs["body"], dict):
            body_type = typing.get_type_hints(module._get_kwargs).get("body")
            if hasattr(body_type, "from_dict"):
                raw = kwargs["body"]
                try:
                    model = body_type.from_dict(raw)
                except KeyError as missing:
                    raise ValueError(f"Kofra: body is missing the required field {missing}.") from None
                _refuse_unknown_keys(raw, model.to_dict(), "body")
                kwargs["body"] = model
        _coerce_enum_kwargs(module, kwargs)
        request = module._get_kwargs(*args, **kwargs)
        for attempt in range(self.max_retries + 1):
            last = attempt >= self.max_retries
            try:
                response = self._client.request(**request)
            except httpx2.TransportError:
                if last:
                    raise
                time.sleep(min(0.5 * 2**attempt, self.max_retry_wait))
                continue
            status = response.status_code
            if 200 <= status < 300:
                operation = _operation_name(module)
                try:
                    return module._parse_response(client=self._parse_client, response=response)
                except UnexpectedStatus as err:
                    raise ValueError(
                        f"Kofra: {operation} returned unexpected HTTP {err.status_code} response."
                    ) from None
                except json.JSONDecodeError as err:
                    raise ValueError(
                        f"Kofra: {operation} returned invalid JSON (HTTP {status}): {err.msg}."
                    ) from None
                except KeyError as missing:
                    field = missing.args[0] if missing.args else missing
                    raise ValueError(
                        f"Kofra: {operation} response missing required field {field!r}."
                    ) from None
                except (TypeError, ValueError) as err:
                    raise ValueError(
                        f"Kofra: {operation} returned malformed response (HTTP {status}): {err}."
                    ) from None
            if not last and _is_retryable(response):
                wait = self._backoff(attempt, response.headers.get("retry-after"))
                if wait is not None:
                    time.sleep(wait)
                    continue
            raise KofraError.from_response(status, response.content, response.headers)
        raise AssertionError("unreachable")
