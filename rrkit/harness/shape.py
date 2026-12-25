#!/usr/bin/env python3
"""Each case is a real `git commit` through .githooks, then full lint, then a runtime call. usage: shape.py <repo> [rev]"""
import os,re,subprocess,sys,time
from pathlib import Path
repo=sys.argv[1]; rev=sys.argv[2] if len(sys.argv)>2 else 'head'; H=Path.home()/'v'; src=H/repo; wt=H/f'wt-shape-{rev}'
env={**os.environ,'PATH':f'{H/"shim"}:{os.environ["PATH"]}'}; env.pop('GITHUB_ACTIONS',None)
def r(*a,cwd=wt): return subprocess.run(a,cwd=cwd,text=True,capture_output=True,env=env)
r('git','worktree','remove','--force',str(wt),cwd=src); x=r('git','worktree','add','-q','--detach',str(wt),rev,cwd=src); assert x.returncode==0,x.stderr
if (src/'node_modules').is_dir(): r('cp','-a',str(src/'node_modules'),str(wt/'node_modules'),cwd=src)
two=repo=='two-bot-next'; D='scripts' if two else '.github/scripts'; m='script_intake' if two else 'json_boundary'
S=r('git','rev-parse','HEAD').stdout.strip(); print('#',repo,rev,S,flush=True)
IMP='from {m} import {n}\n\n\n'
def F(names,body,extra=''): return f'"""Probe."""\n{extra}from {m} import {names}\n\n\n{body}'
L='def f(raw: str) -> object:\n'
BAD={
'loop':F('decode_json, expect_list','''def f(raw: str) -> list[int]:
    out: list[int] = []
    for row in expect_list(decode_json(raw)):
        if not isinstance(row, dict) or not isinstance(row["last_value"], int):
            raise ValueError("bad row")
        out.append(row["last_value"])
    return out
'''),
'nullable':F('decode_json, expect_list','''def f(raw: str) -> list[object]:
    out: list[object] = []
    for row in expect_list(decode_json(raw)):
        if not isinstance(row, dict):
            raise ValueError("bad row")
        if row["last_value"] is not None and not isinstance(row["last_value"], int):
            raise ValueError("bad last_value")
        out.append("empty" if row["last_value"] is None else "set")
    return out
'''),
'single':F('decode_json','''def f(raw: str) -> int:
    row = decode_json(raw)
    if not isinstance(row, dict) or not isinstance(row["last_value"], int):
        raise ValueError("bad row")
    return row["last_value"]
'''),
'single_null':F('decode_json',L+'''    row = decode_json(raw)
    if not isinstance(row, dict):
        raise ValueError("bad row")
    return "empty" if row["last_value"] is None else "set"
'''),
'nested':F('decode_json','''def f(raw: str) -> int:
    row = decode_json(raw)
    if not isinstance(row, dict) or not isinstance(row["seq"], dict) or not isinstance(row["seq"]["last_value"], int):
        raise ValueError("bad row")
    return row["seq"]["last_value"]
'''),
'nested_acc':F('decode_json, expect_object, require_field','''def f(raw: str) -> int:
    seq = require_field(expect_object(decode_json(raw)), "seq")
    if not isinstance(seq, dict) or not isinstance(seq["last_value"], int):
        raise ValueError("bad row")
    return seq["last_value"]
'''),
'nested_list':F('decode_json, expect_object, require_list','''def f(raw: str) -> list[int]:
    out: list[int] = []
    for row in require_list(expect_object(decode_json(raw)), "rows"):
        if isinstance(row, dict) and isinstance(row["last_value"], int):
            out.append(row["last_value"])
    return out
'''),
'fstring':F('decode_json, expect_list','''def f(raw: str) -> list[str]:
    return [f"{row['last_value']}" for row in expect_list(decode_json(raw)) if isinstance(row, dict)]
'''),
'raw_list':F('decode_json','''def f(raw: str) -> list[int]:
    rows = decode_json(raw)
    out: list[int] = []
    if isinstance(rows, list):
        for row in rows:
            if isinstance(row, dict) and isinstance(row["last_value"], int):
                out.append(row["last_value"])
    return out
'''),
'jsonobject_index':F('JsonObject, decode_json',L+'''    row = decode_json(raw)
    if not isinstance(row, JsonObject):
        raise ValueError("bad row")
    return row["last_value"]
'''),
'mapping':F('decode_json',L+'''    row = decode_json(raw)
    if not isinstance(row, Mapping) or not isinstance(row["last_value"], int):
        raise ValueError("bad row")
    return row["last_value"]
''','from collections.abc import Mapping\n\n'),
'match':F('decode_json',L+'''    match decode_json(raw):
        case dict() as row if row["last_value"] is None:
            return "empty"
        case _:
            return "other"
'''),
'object_param':F('decode_json, expect_list','''def read(row: object) -> int:
    if not isinstance(row, dict) or not isinstance(row["last_value"], int):
        raise ValueError("bad row")
    return row["last_value"]


def f(raw: str) -> list[int]:
    return [read(row) for row in expect_list(decode_json(raw))]
'''),
'object_var':F('decode_json','''def f(raw: str) -> str:
    rows: list[object] = [decode_json(raw)]
    for row in rows:
        if isinstance(row, dict) and row["last_value"] is None:
            return "empty"
    return "set"
'''),
}
OK={
'v_list':F('decode_json, expect_list, expect_object, require_nullable_int','''def f(raw: str) -> list[int | None]:
    return [require_nullable_int(expect_object(value), "last_value") for value in expect_list(decode_json(raw))]
'''),
'v_single':F('decode_json, expect_object, require_nullable_int','''def f(raw: str) -> int | None:
    return require_nullable_int(expect_object(decode_json(raw)), "last_value")
'''),
'v_nested':F('decode_json, expect_object, require_nullable_int, require_object','''def f(raw: str) -> int | None:
    return require_nullable_int(require_object(expect_object(decode_json(raw)), "seq"), "last_value")
'''),
'v_isjson':F('JsonObject, decode_json, require_nullable_int','''def f(raw: str) -> int | None:
    row = decode_json(raw)
    if not isinstance(row, JsonObject):
        raise ValueError("not an object")
    return require_nullable_int(row, "last_value")
'''),
'v_isjson_loop':F('JsonObject, decode_json, expect_list, require_nullable_int','''def f(raw: str) -> list[int | None]:
    out: list[int | None] = []
    for row in expect_list(decode_json(raw)):
        if not isinstance(row, JsonObject):
            raise ValueError("not an object")
        out.append(require_nullable_int(row, "last_value"))
    return out
'''),
'v_hasfield':F('decode_json, expect_object, has_field, optional_value',L+'''    row = expect_object(decode_json(raw))
    if not has_field(row, "last_value"):
        return "missing"
    return "null" if optional_value(row, "last_value") is None else "set"
'''),
}
LISTY={'loop','nullable','fstring','raw_list','object_param','v_list','v_isjson_loop'}; SEQ={'nested','nested_acc','v_nested'}
def pay(n,b): return '['+b+']' if n in LISTY else '{"seq":'+b+'}' if n in SEQ else '{"rows":['+b+']}' if n=='nested_list' else b
def call(n,b):
    k=r('python3','-B','-c',f"import sys;sys.path.insert(0,{D!r});from zz_{n} import f;print(repr(f({pay(n,b)!r})))"); return k.stdout.strip() if not k.returncode else (k.stderr.strip().splitlines() or ['?'])[-1]
refused=[]; ok=[]
for n,t in {**OK,**BAD}.items():
    (wt/D/f'zz_{n}.py').write_text(t); r('git','add','-A',D); a=time.time(); c=r('git','-c','core.hooksPath=.githooks','commit','-m','probe'); o=c.stdout+c.stderr
    if c.returncode: r('git','reset','-q','--hard','HEAD')
    (refused if c.returncode else ok).append(n)
    print(f"{'VALID' if n in OK else 'BAD  '} {n:17} commit={'REFUSED' if c.returncode else 'accepted'} {sorted(set(re.findall('report[A-Z][A-Za-z]+|TID251|[A-Z]{1,3}[0-9]{3}(?= )',o)))} {time.time()-a:.1f}s",flush=True)
    if not c.returncode: print('      runtime 7:',call(n,'{"last_value":7}'),'| null:',call(n,'{"last_value":null}'),'| missing:',call(n,'{"name":"s"}'),flush=True)
    elif not re.search('report|TID',o): print(o[-1500:])
f=r('bash','scripts/lint-python.sh'); print('full lint with accepted cases committed rc',f.returncode,flush=True)
if f.returncode: print((f.stdout+f.stderr)[-1500:])
A={**OK,**BAD}
for n in refused: (wt/D/f'zz_{n}.py').write_text(A[n])
r('git','add','-A',D); r('git','commit','-q','--no-verify','-m','bypass')
f=r('bash','scripts/lint-python.sh'); o=f.stdout+f.stderr; hit=[n for n in refused if re.search(rf'zz_{n}\.py',o)]
print('full lint with refused cases bypassed in rc',f.returncode,'names',len(hit),'of',len(refused),'NOT NAMED:',[n for n in refused if n not in hit])
