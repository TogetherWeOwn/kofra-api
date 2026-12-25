"""Drive NNTune's real preview deploy over HTTP against a healthy fake Cloudflare. The database seed is the only stub.
usage: preview.py <repo> <label>"""
import http.server,json,os,sys,tempfile,threading
from pathlib import Path
repo=Path(sys.argv[1]); os.chdir(repo); sys.dont_write_bytecode=True; sys.path.insert(0,str(repo/'.github/scripts'))
seen=[]; site='ts-nntunev2-pr9'
R={'hyperdrive/configs':[], f'workers/scripts/{site}-app/settings':{'bindings':[{'name':'HYPERDRIVE','type':'hyperdrive','id':'a'*32},{'name':'TEST_AUDIO','type':'r2_bucket','bucket_name':site+'-audio'},{'name':'SESSION_SECRET_BASE64','type':'secret_text'},{'name':'VAULT_KEK_BASE64','type':'secret_text'}]},
 'r2/buckets':{'buckets':[{'name':site+'-audio'}]},'queues':[{'queue_name':site+'-jobs'}],'storage/kv/namespaces':[{'title':site+'-state'}]}
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self,*a): pass
    def do_GET(self):
        p=self.path.split('?')[0].split('/acct/')[1]; seen.append(p); b=json.dumps({'success':True,'errors':[],'result':R[p]}).encode()
        self.send_response(200); self.send_header('Content-Length',str(len(b))); self.end_headers(); self.wfile.write(b)
srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),H); threading.Thread(target=srv.serve_forever,daemon=True).start()
import deploy_test_site as P
P.sweep.CF=f'http://127.0.0.1:{srv.server_port}/client/v4'
os.environ.update(CLOUDFLARE_API_TOKEN='x',CLOUDFLARE_ACCOUNT_ID='acct',TEST_SITE_KEY_SEED='A'*43)
class Reached(BaseException): pass
def seed(site): raise Reached
P.seed_database=seed
art=Path(tempfile.mkdtemp()); (art/'bundle').mkdir(); (art/'assets').mkdir(); (art/'bundle/app.js').write_text('x')
def t(n,f):
    seen.clear()
    try: o=f'ok, returned {f()!r}'
    except Reached: o='ok, preflight passed and the database step was reached'
    except Exception as e:
        c=e.__context__; o=f'FAILS {type(e).__name__}: {e}  <- {type(c).__name__}: {c}'
    print(f'{sys.argv[2]:5} {n:22} {o}  requests={seen}')
t('new deploy',lambda:P.deploy('pr9','b'*40,'example',art))
t('redeploy inventory',lambda:P.existing_drive_id(P.NNTuneCloudflare('x','acct'),site))
