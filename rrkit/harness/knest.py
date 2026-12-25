"""Kofra has no require_object/require_field, so nested reads use optional_value or expect_object."""
import re,sys
from pathlib import Path
s=(Path(__file__).parent/'shape.py').read_text()
s=s.replace("LISTY={","""BAD={'nested_opt':F('decode_json, expect_object, optional_value','''def f(raw: str) -> int:
    seq = optional_value(expect_object(decode_json(raw)), "seq")
    if not isinstance(seq, dict) or not isinstance(seq["last_value"], int):
        raise ValueError("bad row")
    return seq["last_value"]
''')}
OK={'v_nested':F('decode_json, expect_object, optional_value, require_nullable_int','''def f(raw: str) -> int | None:
    return require_nullable_int(expect_object(optional_value(expect_object(decode_json(raw)), "seq"), label="seq"), "last_value")
''')}
LISTY={""",1).replace("'nested_acc','v_nested'}","'nested_acc','v_nested','nested_opt'}")
sys.argv=['shape.py','kofra-api','head']; exec(compile(s,'shape.py','exec'))
