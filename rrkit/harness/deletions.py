"""Deletion-only commits from an isolated index with the checkout intact, on the prior head and the new head.
Each target: hook script via GIT_INDEX_FILE, --staged --tree, and a real `git commit` through .githooks. usage: deletions.py <repo> <old> <new> <workdir>"""
import concurrent.futures as cf,os,re,shutil,subprocess,sys,time
from pathlib import Path
repo,old,new,W=sys.argv[1:]; W=Path(W).resolve(); src=W/'src'/repo; T=W/'tmp'/f'del-{repo}'; shutil.rmtree(T,ignore_errors=True); T.mkdir(parents=True)
E={k:v for k,v in os.environ.items() if not k.startswith('GIT_') and k!='GITHUB_ACTIONS'}
E.update(HOME=str(W/'home'),PATH=f'{W/"shim"}:{E["PATH"]}',PYTHON_LINT_CACHE=str(W/'cache'),GIT_AUTHOR_NAME='V',GIT_AUTHOR_EMAIL='v@example.com',GIT_COMMITTER_NAME='V',GIT_COMMITTER_EMAIL='v@example.com')
def run(*a,cwd,**e): return subprocess.run(a,cwd=cwd,text=True,capture_output=True,env={**E,**e})
B='.basedpyright/'; G='.github/scripts/'
C=[('main baseline',[B+'baseline.json'],1),('scripts baseline',[B+'github-scripts-baseline.json'],1),('ruff.toml',['ruff.toml'],1),('root pyrightconfig',['pyrightconfig.json'],1),('scripts pyrightconfig',[G+'pyrightconfig.json'],1),('json_boundary.py',[G+'json_boundary.py'],1),('docs only',['README.md'],0)]
if repo=='kofra-api': C+=[('sdk uv.lock',['sdk/python/uv.lock'],1),('sdk _core.py',['sdk/python/src/kofra/_core.py'],1),('sdk pyproject',['sdk/python/pyproject.toml'],None),('sweep script',[G+'test_site_sweep.py'],1),('unused test file',[G+'tests/test_test_site_sweep.py'],None)]
else: C+=[('database_sessions.py',[G+'database_sessions.py'],1),('apply_migration.py',[G+'apply_migration.py'],1),('vendored sweep',[G+'vendor/test_site_sweep/test_site_sweep.py'],1),('service_key.py',['scripts/service_key.py'],1),('mail relay',['ci/production_mail_relay.py'],1),('unused test file',['scripts/test_service_key.py'],0)]
def case(k,rev,n,paths,want):
    w=T/f'{k}-{re.sub("[^a-z0-9]","-",n.lower())}'; r=run('git','worktree','add','-q','--detach',str(w),rev,cwd=src); assert not r.returncode,r.stderr
    tmp=T/(w.name+'.tmp'); tmp.mkdir(); real=Path(run('git','rev-parse','--absolute-git-dir',cwd=w).stdout.strip()); alt=T/(w.name+'.index'); shutil.copy2(real/'index',alt); e=dict(GIT_INDEX_FILE=str(alt),TMPDIR=str(tmp))
    r=run('git','rm','-q','--cached','--',*paths,cwd=w,**e); assert not r.returncode,r.stderr; tree=run('git','write-tree',cwd=w,**e).stdout.strip()
    diff=run('git','diff-tree','-r','--name-status','HEAD',tree,cwd=w).stdout.split(); assert diff==[x for p in sorted(paths) for x in('D',p)],diff
    t=time.time(); a=run('bash','scripts/lint-python.sh','--staged',cwd=w,**e); s=time.time()-t; b=run('bash','scripts/lint-python.sh','--staged','--tree',tree,cwd=w,TMPDIR=str(tmp))
    c=run('git','-c','core.hooksPath=.githooks','commit','-q','-m','p',cwd=w,**e); moved=run('git','rev-parse','HEAD',cwd=w).stdout.strip()!=rev
    intact=all((w/p).is_file() for p in paths) and not run('git','diff',rev,'--stat',cwd=w).stdout.strip(); left=[p.name for p in tmp.iterdir()]
    o=a.stdout+a.stderr; m=re.findall(r'report\w+|lint-python: missing \S+|\b[A-Z]{1,4}\d{3}\b',o); why=','.join(dict.fromkeys(m))[:90]; bad='No such file' in o
    refused=bool(a.returncode); ok=(want is None or refused==bool(want)) and bool(b.returncode)==refused and (not c.returncode)==moved==(not refused) and intact and not left and not bad
    return f'{k:4} {"ok   " if ok else "WRONG"} {n:22} hook={a.returncode} tree={b.returncode} commit={"landed" if moved else "refused"} checkout_intact={intact} leftovers={left} {s:.1f}s {why}'+('' if moved==(not c.returncode) and (moved or refused) else '\n   '+(c.stdout+c.stderr)[-500:])
J=[(k,run('git','rev-parse',r,cwd=src).stdout.strip(),*c) for k,r in(('new',new),) for c in C]
warm=run('bash','scripts/lint-python.sh',cwd=src); print('full lint on new head rc',warm.returncode,(warm.stdout+warm.stderr).strip().replace('\n',' | ')[-300:],flush=True)
with cf.ThreadPoolExecutor(3) as ex:
    for l in ex.map(lambda j:case(*j),J): print(l,flush=True)
