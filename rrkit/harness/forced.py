"""Force the good-index assertion to fail before the release file is written, in the PR's own overlap tests.
Measures time to exit and any process still alive that belongs to the run. usage: forced.py <repo> <old> <new> <workdir>"""
import concurrent.futures as cf,os,shutil,signal,subprocess,sys,time
from pathlib import Path
repo,old,new,W=sys.argv[1:]; W=Path(W).resolve(); src=W/'src'/repo; T=W/'tmp'/f'forced-{repo}'; shutil.rmtree(T,ignore_errors=True); T.mkdir(parents=True)
E={k:v for k,v in os.environ.items() if not k.startswith('GIT_') and k not in('GITHUB_ACTIONS','NODE_TEST_CONTEXT')}
E.update(HOME=str(W/'home'),PATH=f'{W/"shim"}:{E["PATH"]}',PYTHON_LINT_CACHE=str(W/'cache'),GIT_AUTHOR_NAME='V',GIT_AUTHOR_EMAIL='v@example.com',GIT_COMMITTER_NAME='V',GIT_COMMITTER_EMAIL='v@example.com')
M=[('good index, before lint','overlapping good and bad indexes','assert.equal(resB1.status, 0,','assert.equal(resB1.status, 99,'),
('good index, at snapshot','overlapping good and bad indexes','assert.equal(resB2.status, 0,','assert.equal(resB2.status, 99,'),
('cold cache pair','same bad index overlapping twice','writeFileSync(coldRelease, "go','assert.fail("forced"); writeFileSync(coldRelease, "go'),
('linked worktree commit','preserves alternate GIT_INDEX_FILE','assert.equal(wtOnlyGood.status, 0,','assert.equal(wtOnlyGood.status, 99,')]
def mine(tag):
    out=[]
    for p in Path('/proc').glob('[0-9]*'):
        try:
            if tag in (p/'environ').read_bytes(): out.append((int(p.name),(p/'cmdline').read_bytes().replace(b'\0',b' ').decode()[:90]))
        except OSError: pass
    return out
def go(j):
    k,rev,i,(n,pat,a,b)=j; w=T/f'{k}{i}'; subprocess.run(['git','worktree','add','-q','--detach',str(w),rev],cwd=src,check=True,env=E); f=w/'.github/scripts/python-lint.test.cjs'; s=f.read_text(); c=s.count(a)
    if c!=1: return f'{k} {n}: anchor count {c}, not run'
    f.write_text(s.replace(a,b)); tmp=T/f'{k}{i}.tmp'; tmp.mkdir(); tag=f'FORCED_TAG={k}{i}-{os.getpid()}'; t=time.time()
    p=subprocess.Popen(['node','--test','--test-name-pattern',pat,str(f)],cwd=w,env={**E,'TMPDIR':str(tmp),**dict([tag.split('=')])},stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,start_new_session=True)
    try: o,_=p.communicate(timeout=40); ex=f'exit {p.returncode}'
    except subprocess.TimeoutExpired: o=''; ex='STILL RUNNING at 40s'
    el=time.time()-t; left=mine(tag.encode())
    if p.poll() is None: os.killpg(p.pid,signal.SIGKILL)
    for pid,_ in left:
        try: os.kill(pid,signal.SIGKILL)
        except OSError: pass
    if p.stdout: p.stdout.close()
    forced='forced' in o or '99' in o
    return f'{k:4} {n:26} {ex}, {el:.1f}s, forced failure seen={forced}, processes left={len(left)} {left[:2]}, temp left={[x.name for x in tmp.iterdir()][:3]}'
J=[(k,r,i,m) for k,r in(('old',old),('new',new)) for i,m in enumerate(M)]
with cf.ThreadPoolExecutor(4) as ex:
    for l in ex.map(go,J): print(l,flush=True)
