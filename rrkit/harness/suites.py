"""Every Python test file on the PR base and head, side by side. usage: suites.py <repo> <workdir>"""
import concurrent.futures as cf,os,re,subprocess,sys,tempfile
from pathlib import Path
repo,W=sys.argv[1:]; W=Path(W).resolve(); R={k:W/'src'/n for k,n in ({'base':'ka-base','head':'ka-head'} if repo=='kofra-api' else {'base':'nn-base','head':'nn-head'}).items()}
F=[f for f in subprocess.run(['git','ls-files','*.py'],cwd=R['head'],text=True,capture_output=True).stdout.split() if Path(f).name.startswith('test_') and Path(f).name not in('test_site_sweep.py','test_site_selftest.py') and not f.startswith(('sdk/','tools/'))]
def run(j):
    k,f=j; t=R[k]; p=t/f
    if not p.exists(): return 'absent',0,''
    with tempfile.TemporaryDirectory(dir=W/"tmp",ignore_cleanup_errors=True) as tmp:
        try: r=subprocess.run(['python3','-B','-m','unittest','discover','-s',str(p.parent),'-p',p.name],cwd=t,env={**os.environ,'TMPDIR':tmp,'HOME':str(W/'home'),'PYTHONPATH':':'.join([str(p.parent)]+[str(t/d) for d in('.github/scripts','scripts','ci') if (t/d).is_dir()])},text=True,capture_output=True,timeout=25)
        except subprocess.TimeoutExpired: return 'TIMEOUT',0,''
    o=r.stdout+r.stderr; m=re.search(r'Ran (\d+) test',o); return ('ok' if not r.returncode else 'FAIL'),int(m[1]) if m else 0,o[-600:]
J=[(k,f) for f in F for k in('base','head')]
with cf.ThreadPoolExecutor(10) as ex: X=dict(zip(J,ex.map(run,J)))
print(repo,'files',len(F),*(f'{k}: ok {sum(X[k,f][0]=="ok" for f in F)} tests {sum(X[k,f][1] for f in F)}' for k in('base','head')))
for f in F:
    b,h=X['base',f],X['head',f]
    if h[0]!='ok': print(('same as base ' if b[0]==h[0] else 'REGRESSION   '),f,b[:2],h[:2]); b[0]!=h[0] and print(h[2])
