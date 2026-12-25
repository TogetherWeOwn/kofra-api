"""Run the real sweep main() with --apply over HTTP against a fake Cloudflare. Counts DELETEs the server receives.
usage: sweep.py <script dir[:dir]> <label> <project> [extra args]"""
import contextlib,datetime as dt,http.server,io,json,os,sys,threading
sys.dont_write_bytecode=True
for d in sys.argv[1].split(':'): sys.path.insert(0,d)
label,project=sys.argv[2:4]; extra=sys.argv[4:]; P=f'ts-{project}-'; now=dt.datetime.now(dt.timezone.utc); iso=lambda h:(now-dt.timedelta(hours=h)).strftime('%Y-%m-%dT%H:%M:%SZ')
D=[]; BAD={}
GOOD={'workers/domains':[], 'workers/scripts':[{'id':P+'live-api','created_on':iso(40),'modified_on':iso(1)}], 'd1/database':[{'name':P+'live-db','uuid':'u1','created_at':iso(40)}],
 'r2/buckets':{'buckets':[{'name':P+'live-audio','creation_date':iso(40)}]}, 'queues':[], 'storage/kv/namespaces':[], 'hyperdrive/configs':[]}
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self,*a): pass
    def send(self,b,c=200):
        self.send_response(c); self.send_header('Content-Length',str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        p,q=self.path.split('?')[0].split('/acct/')[1],self.path
        if p in BAD:
            b=BAD[p]; self.send(b(q) if callable(b) else b); return
        self.send(json.dumps({'success':True,'result':GOOD[p]}).encode())
    def do_DELETE(self): D.append(self.path.split('/acct/')[1].split('?')[0]); self.send(b'{"success":true,"result":null}')
    def do_PUT(self): self.rfile.read(int(self.headers.get('Content-Length',0))); self.send(b'{"success":true}')
srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),H); threading.Thread(target=srv.serve_forever,daemon=True).start()
import test_site_sweep as S
S.CF=f'http://127.0.0.1:{srv.server_port}/client/v4'; os.environ.update(CLOUDFLARE_API_TOKEN='x',CLOUDFLARE_ACCOUNT_ID='acct')
def run():
    D.clear(); o=io.StringIO()
    with contextlib.redirect_stdout(o):
        try: rc=S.main(['--project',project,'--apply',*extra],pr_lookup=lambda n:None)
        except BaseException as e: rc=f'{type(e).__name__}: {e}'
    return rc,list(D),o.getvalue().strip().split('\n')[-1]
def page2(q):
    if 'page=1&' in q: return json.dumps({'success':True,'result':[{'id':f'other-{i}'} for i in range(100)]}).encode()
    return b'<html>gateway</html>'
def page2ok(q):
    return json.dumps({'success':True,'result':[{'id':f'other-{i}'} for i in range(100)] if 'page=1&' in q else []}).encode()
W='workers/scripts'
cases=[('all good, live site',{}, 'keep')]+[(f'workers {n}',{W:b},'refuse') for n,b in [('html body',b'<html>bad gateway</html>'),('empty body',b''),('{}',b'{}'),('success only',b'{"success":true}'),('duplicate key',b'{"result":[],"result":[]}'),('NaN',b'{"result":[NaN]}'),('truncated',b'{"success":true,"result":[{"id":'),('success=false',b'{"success":false,"errors":[],"result":[]}'),('result string',b'{"result":"x"}'),('result number',b'{"result":0}'),('result false',b'{"result":false}'),('result {}',b'{"result":{}}'),('row not object',b'{"result":["x"]}'),('row missing id',b'{"result":[{"name":"x"}]}'),('top-level list',b'[]'),('top-level null',b'null'),('page 2 html',page2)]]
cases+=[('r2 buckets missing',{'r2/buckets':b'{"success":true,"result":{"other":[]}}'},'refuse'),('r2 buckets string',{'r2/buckets':b'{"result":{"buckets":"x"}}'},'refuse'),('d1 html',{'d1/database':b'<html>'},'refuse'),('domains html',{'workers/domains':b'<html>'},'refuse')]
cases+=[('valid empty []',{W:b'{"success":true,"result":[]}'},'proceed'),('valid empty null',{W:b'{"success":true,"result":null}'},'proceed'),('valid no success key',{W:b'{"result":[]}'},'proceed'),('valid empty buckets []',{'r2/buckets':b'{"result":{"buckets":[]}}'},'keep'),('valid empty buckets null',{'r2/buckets':b'{"result":{"buckets":null}}'},'keep'),('valid page 2 empty',{W:page2ok},'proceed'),('success null',{W:b'{"success":null,"result":[]}'},'proceed')]
bad=0
for n,b,w in cases:
    if '--workers-and-d1' in extra and n.startswith(('r2','valid empty buckets')): continue
    BAD.clear(); BAD.update(b); rc,d,last=run()
    good={'keep':isinstance(rc,int) and not d,'refuse':not isinstance(rc,int) and not d,'proceed':isinstance(rc,int) and rc==0 and len(d)>=1}[w]; bad+=not good
    print(f'{label:5} {"ok  " if good else "WRONG"} {n:26} want={w:8} deletes={d} rc={str(rc)[:110]}')
print(label,project,'wrong',bad,'of',len(cases))
