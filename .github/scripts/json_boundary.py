"""Typed access to outside JSON. Written by the shared Python check, do not edit."""

from __future__ import annotations

from collections.abc import Mapping
import json
import math
from typing import IO, Any, TypeAlias, TypeVar, final

T = TypeVar("T")


@final
class JsonObject:
    """A decoded JSON object. Its fields are only readable through the functions below."""

    __slots__ = ("_data",)

    def __init__(self, data: Mapping[str, Any]) -> None:
        if not all(isinstance(key, str) for key in data):
            raise ValueError("JSON object keys must be strings")
        self._data: dict[str, JsonValue] = {key: _wrap(value) for key, value in data.items()}

    def __eq__(self, other: object) -> bool:
        return self._data == other._data if isinstance(other, JsonObject) else NotImplemented

    def __repr__(self) -> str:
        return f"JsonObject({self._data!r})"


JsonValue: TypeAlias = None | bool | int | float | str | JsonObject | list["JsonValue"]


def _wrap(value: Any) -> JsonValue:
    if isinstance(value, dict):
        return JsonObject(value)
    if isinstance(value, list):
        return [_wrap(item) for item in value]
    if isinstance(value, float) and not math.isfinite(value):
        raise ValueError("non-finite JSON number")
    if value is None or isinstance(value, (str, bool, int, float, JsonObject)):
        return value
    raise ValueError(f"not a JSON value: {type(value).__name__}")


def _unique_object(pairs: list[tuple[str, object]]) -> JsonObject:
    data: dict[str, object] = {}
    for key, value in pairs:
        if key in data:
            raise ValueError(f"duplicate JSON object key {key!r}")
        data[key] = value
    return JsonObject(data)


def _reject_constant(token: str) -> object:
    raise ValueError(f"non-finite JSON constant {token!r}")


def decode_json(
    raw: str | bytes | bytearray,
    *,
    label: str = "JSON payload",
    error: type[Exception] = ValueError,
) -> JsonValue:
    try:
        text = raw if isinstance(raw, str) else bytes(raw).decode("utf-8")
        return _wrap(
            json.loads(text, object_pairs_hook=_unique_object, parse_constant=_reject_constant)
        )
    except (ValueError, RecursionError) as exc:
        raise error(f"{label} is not valid JSON: {exc}") from exc


def load_json_stream(
    stream: IO[str] | IO[bytes],
    *,
    label: str = "JSON payload",
    error: type[Exception] = ValueError,
) -> JsonValue:
    return decode_json(stream.read(), label=label, error=error)


def _plain(value: object) -> object:
    if isinstance(value, JsonObject):
        return value._data
    raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")


def dump_json(value: object, *, indent: int | None = None, sort_keys: bool = False) -> str:
    return json.dumps(value, indent=indent, sort_keys=sort_keys, default=_plain, allow_nan=False)


def canonical_json(obj: JsonObject) -> str:
    return dump_json(obj, sort_keys=True)


def expect_object(
    value: object, *, label: str = "JSON payload", error: type[Exception] = ValueError
) -> JsonObject:
    if isinstance(value, JsonObject):
        return value
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise error(f"{label} must be a JSON object")
    try:
        return JsonObject(value)
    except (ValueError, RecursionError) as exc:
        raise error(f"{label} is not valid JSON: {exc}") from exc


def expect_list(
    value: object, *, label: str = "JSON payload", error: type[Exception] = ValueError
) -> list[JsonValue]:
    if not isinstance(value, list):
        raise error(f"{label} must be a JSON array")
    try:
        return [_wrap(item) for item in value]
    except (ValueError, RecursionError) as exc:
        raise error(f"{label} is not valid JSON: {exc}") from exc


def has_field(obj: JsonObject, key: str) -> bool:
    return key in obj._data


def object_keys(obj: JsonObject) -> tuple[str, ...]:
    return tuple(obj._data)


def optional_value(obj: JsonObject, key: str) -> JsonValue:
    return obj._data.get(key)


def require_field(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    error: type[Exception] = ValueError,
) -> JsonValue:
    if key not in obj._data:
        raise error(f"{label} missing required field {key!r}")
    return obj._data[key]


def _typed(value: JsonValue, kind: type[T], name: str, expected: str, error: type[Exception]) -> T:
    if not isinstance(value, kind) or (isinstance(value, bool) and kind is not bool):
        raise error(f"{name} must be {expected}")
    return value


def _in_range(
    value: float, low: float | None, high: float | None, name: str, error: type[Exception]
) -> None:
    if low is not None and value < low:
        raise error(f"{name} must be >= {low}")
    if high is not None and value > high:
        raise error(f"{name} must be <= {high}")


def require_str(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
    error: type[Exception] = ValueError,
) -> str:
    kind = "a non-empty string" if non_empty else "a string"
    value = _typed(require_field(obj, key, label=label, error=error), str, f"{label}.{key}", kind, error)
    if non_empty and not value:
        raise error(f"{label}.{key} must be {kind}")
    return value


def require_bool(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> bool:
    value = require_field(obj, key, label=label, error=error)
    return _typed(value, bool, f"{label}.{key}", "a boolean", error)


def require_int(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
    high: int | None = None,
    error: type[Exception] = ValueError,
) -> int:
    name = f"{label}.{key}"
    value = _typed(require_field(obj, key, label=label, error=error), int, name, "an integer", error)
    _in_range(value, low, high, name, error)
    return value


def require_number(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: float | None = None,
    high: float | None = None,
    error: type[Exception] = ValueError,
) -> float:
    name = f"{label}.{key}"
    value = require_field(obj, key, label=label, error=error)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise error(f"{name} must be a number")
    try:
        number = float(value)
    except OverflowError as exc:
        raise error(f"{name} must be a finite number") from exc
    _in_range(number, low, high, name, error)
    return number


def require_object(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> JsonObject:
    value = require_field(obj, key, label=label, error=error)
    return expect_object(value, label=f"{label}.{key}", error=error)


def require_list(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> list[JsonValue]:
    value = require_field(obj, key, label=label, error=error)
    return expect_list(value, label=f"{label}.{key}", error=error)


# A nullable field must be present and may be null. An optional field may also be missing.


def require_nullable_str(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
    error: type[Exception] = ValueError,
) -> str | None:
    if require_field(obj, key, label=label, error=error) is None:
        return None
    return require_str(obj, key, label=label, non_empty=non_empty, error=error)


def require_nullable_int(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
    high: int | None = None,
    error: type[Exception] = ValueError,
) -> int | None:
    if require_field(obj, key, label=label, error=error) is None:
        return None
    return require_int(obj, key, label=label, low=low, high=high, error=error)


def optional_str(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    non_empty: bool = False,
    error: type[Exception] = ValueError,
) -> str | None:
    if optional_value(obj, key) is None:
        return None
    return require_str(obj, key, label=label, non_empty=non_empty, error=error)


def optional_bool(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> bool | None:
    if optional_value(obj, key) is None:
        return None
    return require_bool(obj, key, label=label, error=error)


def optional_int(
    obj: JsonObject,
    key: str,
    *,
    label: str = "JSON object",
    low: int | None = None,
    high: int | None = None,
    error: type[Exception] = ValueError,
) -> int | None:
    if optional_value(obj, key) is None:
        return None
    return require_int(obj, key, label=label, low=low, high=high, error=error)


def optional_object(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> JsonObject | None:
    if optional_value(obj, key) is None:
        return None
    return require_object(obj, key, label=label, error=error)


def optional_list(
    obj: JsonObject, key: str, *, label: str = "JSON object", error: type[Exception] = ValueError
) -> list[JsonValue] | None:
    if optional_value(obj, key) is None:
        return None
    return require_list(obj, key, label=label, error=error)
