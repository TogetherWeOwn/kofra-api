"""Typed JSON boundary helpers for CI and release scripts."""

from __future__ import annotations

from collections.abc import Mapping
import json
import math
from typing import IO


class JsonObject:
    """Opaque validated JSON object; fields must be read through typed accessors."""

    __slots__ = ("_data",)

    def __init__(self, data: Mapping[str, object]) -> None:
        self._data: dict[str, object] = dict(data)

    def __repr__(self) -> str:
        return f"JsonObject({self._data!r})"


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    out: dict[str, object] = {}
    for key, value in pairs:
        if key in out:
            raise ValueError(f"duplicate JSON object key {key!r}")
        out[key] = value
    return out


def _reject_constant(token: str) -> object:
    raise ValueError(f"non-finite JSON constant {token!r}")


def _check_finite(value: object) -> None:
    stack: list[object] = [value]
    while stack:
        current = stack.pop()
        if isinstance(current, float) and not math.isfinite(current):
            raise ValueError("non-finite JSON number")
        if isinstance(current, list):
            stack.extend(current)
        elif isinstance(current, dict):
            stack.extend(current.values())


def decode_json(raw: str | bytes | bytearray) -> object:
    if isinstance(raw, (bytes, bytearray)):
        text = bytes(raw).decode("utf-8")
    else:
        text = raw
    value: object = json.loads(
        text,
        object_pairs_hook=_unique_object,
        parse_constant=_reject_constant,
    )
    _check_finite(value)
    return value


def load_json_stream(stream: IO[str] | IO[bytes]) -> object:
    return decode_json(stream.read())


def canonical_json(obj: JsonObject) -> str:
    return json.dumps(obj._data, sort_keys=True)


def expect_object(value: object, *, label: str = "JSON payload") -> JsonObject:
    if isinstance(value, JsonObject):
        return value
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError(f"{label} must be a JSON object")
    return JsonObject(value)


def expect_list(value: object, *, label: str = "JSON payload") -> list[object]:
    if not isinstance(value, list):
        raise ValueError(f"{label} must be a JSON array")
    return list(value)


def has_field(obj: JsonObject, key: str) -> bool:
    return key in obj._data


def optional_value(obj: JsonObject, key: str) -> object:
    return obj._data.get(key)


def require_str(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
) -> str:
    if key not in obj._data:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj._data[key]
    if not isinstance(value, str) or (non_empty and not value):
        kind = "non-empty string" if non_empty else "string"
        raise ValueError(f"{label}.{key} must be a {kind}")
    return value


def optional_str(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
) -> str | None:
    if key not in obj._data or obj._data[key] is None:
        return None
    value = obj._data[key]
    if not isinstance(value, str) or (non_empty and not value):
        kind = "non-empty string" if non_empty else "string"
        raise ValueError(f"{label}.{key} must be a {kind} or null")
    return value


def require_bool(obj: JsonObject, key: str, *, label: str = "JSON object") -> bool:
    if key not in obj._data:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj._data[key]
    if not isinstance(value, bool):
        raise ValueError(f"{label}.{key} must be a boolean")
    return value


def optional_bool(obj: JsonObject, key: str, *, label: str = "JSON object") -> bool | None:
    if key not in obj._data or obj._data[key] is None:
        return None
    value = obj._data[key]
    if not isinstance(value, bool):
        raise ValueError(f"{label}.{key} must be a boolean or null")
    return value


def require_int(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
    high: int | None = None,
) -> int:
    if key not in obj._data:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj._data[key]
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{label}.{key} must be an integer")
    if low is not None and value < low:
        raise ValueError(f"{label}.{key} must be >= {low}")
    if high is not None and value > high:
        raise ValueError(f"{label}.{key} must be <= {high}")
    return value


def require_nullable_int(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
    high: int | None = None,
) -> int | None:
    if key not in obj._data:
        raise ValueError(f"{label} missing required field {key!r}")
    value = obj._data[key]
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{label}.{key} must be an integer or null")
    if low is not None and value < low:
        raise ValueError(f"{label}.{key} must be >= {low}")
    if high is not None and value > high:
        raise ValueError(f"{label}.{key} must be <= {high}")
    return value


def optional_object(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
) -> JsonObject | None:
    if key not in obj._data or obj._data[key] is None:
        return None
    return expect_object(obj._data[key], label=f"{label}.{key}")


def optional_list(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
) -> list[object] | None:
    if key not in obj._data or obj._data[key] is None:
        return None
    return expect_list(obj._data[key], label=f"{label}.{key}")
