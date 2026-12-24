"""Typed JSON boundary helpers for CI and release scripts."""

from __future__ import annotations

from collections.abc import Mapping
import json
import math
from typing import IO, Any, TypeAlias, final


def _wrap_json_value(value: Any) -> JsonValue:
    if isinstance(value, JsonObject):
        return value
    if isinstance(value, dict):
        return JsonObject(value)
    if isinstance(value, list):
        return [_wrap_json_value(item) for item in value]
    return value


@final
class JsonObject:
    """Opaque validated JSON object; fields must be read through typed accessors."""

    __slots__ = ("_data",)

    def __init__(self, data: Mapping[str, Any]) -> None:
        self._data: dict[str, JsonValue] = {
            str(key): _wrap_json_value(value) for key, value in data.items()
        }

    def __eq__(self, other: object) -> bool:
        if isinstance(other, JsonObject):
            return self._data == other._data
        return NotImplemented

    def __repr__(self) -> str:
        return f"JsonObject({self._data!r})"


JsonValue: TypeAlias = None | bool | int | float | str | JsonObject | list["JsonValue"]


def _unique_object(pairs: list[tuple[str, object]]) -> JsonObject:
    out: dict[str, object] = {}
    for key, value in pairs:
        if key in out:
            raise ValueError(f"duplicate JSON object key {key!r}")
        out[key] = value
    return JsonObject(out)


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
        elif isinstance(current, JsonObject):
            stack.extend(current._data.values())
        elif isinstance(current, dict):
            stack.extend(current.values())


def decode_json(raw: str | bytes | bytearray) -> JsonValue:
    if isinstance(raw, (bytes, bytearray)):
        text = bytes(raw).decode("utf-8")
    else:
        text = raw
    value = json.loads(
        text,
        object_pairs_hook=_unique_object,
        parse_constant=_reject_constant,
    )
    _check_finite(value)
    return value


def load_json_stream(stream: IO[str] | IO[bytes]) -> JsonValue:
    return decode_json(stream.read())


def _json_default(value: object) -> object:
    if isinstance(value, JsonObject):
        return value._data
    raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")


def canonical_json(obj: JsonObject) -> str:
    return json.dumps(obj._data, sort_keys=True, default=_json_default)


def expect_object(value: object, *, label: str = "JSON payload") -> JsonObject:
    if isinstance(value, JsonObject):
        return value
    if not isinstance(value, dict) or not all(isinstance(k, str) for k in value):
        raise ValueError(f"{label} must be a JSON object")
    return JsonObject(value)


def expect_list(value: object, *, label: str = "JSON payload") -> list[JsonValue]:
    if not isinstance(value, list):
        raise ValueError(f"{label} must be a JSON array")
    return [_wrap_json_value(item) for item in value]


def require_field(obj: JsonObject, key: str, *, label: str = "JSON object") -> JsonValue:
    if key not in obj._data:
        raise ValueError(f"{label} missing required field {key!r}")
    return obj._data[key]


def has_field(obj: JsonObject, key: str) -> bool:
    return key in obj._data


def optional_value(obj: JsonObject, key: str) -> JsonValue:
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
) -> list[JsonValue] | None:
    if key not in obj._data or obj._data[key] is None:
        return None
    return expect_list(obj._data[key], label=f"{label}.{key}")
