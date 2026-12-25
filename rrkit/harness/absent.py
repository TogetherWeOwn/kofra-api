"""Run NNTune's real `--verify-absent` entry point against a fake Cloudflare and a stub database. usage: absent.py <repo> <label>"""
import http.server,json,os,sys,threading,traceback
from pathlib import Path
repo=Path(sys.argv[1]); sys.path.insert(0,str(repo/'.github/scripts')); sys.dont_write_bytecode=True
MODE='other'
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self,*a): pass
    def do_GET(self):
        p=self.path.split('?')[0].split('/acct/')[1]; s={'other':'ts-nntunev2-pr1','same':'ts-nntunev2-pr9','none':None}[MODE]
        rows=[] if s is None else [{'id':s+'-api','name':s+'-audio','queue_name':s+'-q','title':s+'-kv'}]
        b=json.dumps({'success':True,'result':{'buckets':rows} if p=='r2/buckets' else rows}).encode()
        self.send_response(200); self.send_header('Content-Length',str(len(b))); self.end_headers(); self.wfile.write(b)
srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),H); threading.Thread(target=srv.serve_forever,daemon=True).start()
import nntune_test_site_sweep as N
N.sweep.CF=f'http://127.0.0.1:{srv.server_port}/client/v4'
N.sweep.Cloudflare.__init__.__defaults__
os.environ.update(CLOUDFLARE_API_TOKEN='x',CLOUDFLARE_ACCOUNT_ID='acct')
N.connect=lambda: N.Databases(lambda sql:'t')
for MODE in ('none','other','same'):
    want={'none':'absent','other':'absent','same':'still present'}[MODE]
    try: rc=N.main(['--verify-absent','--only','ts-nntunev2-pr9']); out=f'exit {rc}'
    except BaseException as e: out=f'{type(e).__name__}: {e}'
    print(f'{sys.argv[2]:6} listing={MODE:5} want={want:13} got={out}',flush=True)
