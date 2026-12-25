"""Overlapping staged checks with separate and shared indexes. Forced: run A pauses at a git step until B has finished. Then real commits: a bad and a good commit from two linked worktrees at once. usage: overlap.py <repo>"""
import os,random,re,shutil,subprocess,sys,time
from pathlib import Path
repo=sys.argv[1]; H=Path.home()/'v'; src=H/repo; two=repo=='two-bot-next'; D='scripts' if two else '.github/scripts'; m='script_intake' if two else 'json_boundary'
T=H/'ov'; shutil.rmtree(T,ignore_errors=True); T.mkdir(); (T/'tmp').mkdir(); GIT=shutil.which('git'); random.seed(3)
env={**os.environ,'PATH':f'{H/"shim"}:{os.environ["PATH"]}','TMPDIR':str(T/'tmp')}
for k in list(env):
    if k.startswith('GIT_') or k in('GITHUB_ACTIONS','MAKEFLAGS'): env.pop(k)
def run(*a,cwd,**e): return subprocess.run(a,cwd=cwd,text=True,capture_output=True,env={**env,**e})
def wt(n):
    w=H/f'wt-ov-{n}'; run('git','worktree','remove','--force',str(w),cwd=src); run('git','worktree','prune',cwd=src); r=run('git','worktree','add','-q','--detach',str(w),'head',cwd=src); assert not r.returncode,r.stderr
    if (src/'node_modules').is_dir(): run('cp','-a',str(src/'node_modules'),str(w/'node_modules'),cwd=src)
    return w
B={'bad':f'"""P."""\nfrom {m} import decode_json, expect_list\n\n\ndef f(raw: str) -> list[int]:\n    out: list[int] = []\n    for row in expect_list(decode_json(raw)):\n        if not isinstance(row, dict) or not isinstance(row["last_value"], int):\n            raise ValueError("bad row")\n        out.append(row["last_value"])\n    return out\n',
'good':f'"""P."""\nfrom {m} import decode_json, expect_list, expect_object, require_nullable_int\n\n\ndef f(raw: str) -> list[int | None]:\n    return [require_nullable_int(expect_object(v), "last_value") for v in expect_list(decode_json(raw))]\n'}
w=wt('a'); gd=Path(run('git','rev-parse','--absolute-git-dir',cwd=w).stdout.strip())
def idx(n,k):
    i=T/f'{n}.index'; shutil.copy2(gd/'index',i); b=subprocess.run([GIT,'hash-object','-w','--stdin'],input=B[k],cwd=w,text=True,capture_output=True,env=env).stdout.strip()
    r=run('git','update-index','--add','--cacheinfo',f'100644,{b},{D}/zz_p.py',cwd=w,GIT_INDEX_FILE=str(i)); assert not r.returncode,r.stderr; return str(i)
sh=T/'shim'; sh.mkdir(); g=lambda n:f'if [ "$GATE" = {n} ]; then : > "$GD/at"; while [ ! -e "$GD/go" ]; do sleep .01; done; fi\n'
(sh/'git').write_text(f'#!/bin/bash\na=" $* "\nif [[ $a == *" write-tree "* ]]; then {g("pre-write-tree")}fi\n{GIT} "$@"; rc=$?\nif [[ $a == *" write-tree "* ]]; then {g("post-write-tree")}fi\nif [[ $a == *" read-tree "* ]]; then {g("post-read-tree")}fi\nexit $rc\n'); (sh/'git').chmod(0o755)
def lint(i,**e): return subprocess.Popen(['bash','scripts/lint-python.sh','--staged'],cwd=w,text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env={**env,'GIT_INDEX_FILE':i,**e})
def ok(k,rc,o): return (rc==0) if k=='good' else (rc!=0 and 'zz_p.py' in o and 'report' in o)
right=n=0; wrong=[]
for gate in ('pre-write-tree','post-write-tree','post-read-tree'):
    for ka,kb in (('bad','good'),('good','bad')):
        d=T/f'{gate}-{ka}'; d.mkdir(); a=lint(idx('a',ka),GATE=gate,GD=str(d),PATH=f'{sh}:{env["PATH"]}'); t=time.time()
        while not (d/'at').exists() and a.poll() is None and time.time()-t<30: time.sleep(.01)
        hit=(d/'at').exists(); b=lint(idx('b',kb)); ob=b.communicate()[0]; (d/'go').touch(); oa=a.communicate()[0]
        for k,p,o in ((ka,a,oa),(kb,b,ob)):
            n+=1; x=hit and ok(k,p.returncode,o); right+=x
            if not x: wrong.append((gate,k,p.returncode,hit,o[-300:]))
print(repo,'forced overlaps right',right,'of',n,wrong,flush=True)
ia,ib=idx('a','bad'),idx('b','good'); right=n=0; t0=time.time(); wrong=[]
while time.time()-t0<25:
    pr=[('bad',ia),('good',ib)] if n%4 else [('bad',ia),('bad',ia)]; random.shuffle(pr); ps=[]
    for k,i in pr: ps.append((k,lint(i))); time.sleep(random.uniform(0,.06))
    for k,p in ps:
        o=p.communicate()[0]; n+=1; x=ok(k,p.returncode,o); right+=x
        if not x: wrong.append((k,p.returncode,o[-300:]))
print(repo,'unpaused overlaps right',right,'of',n,wrong[:3],'leftovers',[p.name for p in (T/'tmp').iterdir() if 'python-lint' in p.name],flush=True)
v=wt('b'); res=[]
for rnd in range(3):
    ps=[]
    for x,k in ((w,'bad'),(v,'good')):
        run('git','reset','-q','--hard','head',cwd=x); (x/D/'zz_p.py').write_text(B[k]); run('git','add','-A',D,cwd=x)
        ps.append((k,subprocess.Popen(['git','-c','core.hooksPath=.githooks','commit','-q','-m','p'],cwd=x,text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env)))
    for k,p in ps: o=p.communicate()[0]; res.append(ok(k,p.returncode,o)); (not res[-1]) and print(k,p.returncode,o[-400:])
print(repo,'parallel real commits right',sum(res),'of',len(res))
