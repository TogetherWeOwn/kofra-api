"""Kofra SDK error object from an odd problem body. usage: sdkerr.py <sdk src> <label>"""
import sys; sys.dont_write_bytecode=True; sys.path.insert(0,sys.argv[1])
import inspect,httpx,json
from kofra import _core as c
src=[n for n,o in vars(c).items() if callable(o) and 'rror' in n]; print(sys.argv[2],src)
def srv(body,st): return httpx.Client(transport=httpx.MockTransport(lambda r:httpx.Response(st,json=body,headers={'Kofra-Request-Id':'req_hdr'})))
for name,body in (('normal',{'code':'rate_limited','status':503,'title':'t','request_id':'req_b','retryable':True}),('string status',{'code':'rate_limited','status':'oops','title':'t'})):
    r=srv(body,503).get('http://x/'); r.read()
    for fn in ('error_from_response','_error','to_error','problem','_problem','raise_for_problem'):
        f=getattr(c,fn,None)
        if f:
            try: e=f(r)
            except Exception as x: e=x
            print(' ',name,fn,type(e).__name__,{k:getattr(e,k,None) for k in('code','status','request_id','retryable')})
