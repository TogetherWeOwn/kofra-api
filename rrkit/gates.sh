bash rrkit/setup.sh || exit 9; V=$HOME/v; K=$PWD/rrkit; f=0
s(){ echo "=== $1"; shift; "$@"; x=$?; echo "--- rc $x"; [ $x = 0 ] || f=1; }
cd $V/kofra-api
s "full lint" bash scripts/lint-python.sh
s "sweep unit tests head" env PYTHONPATH=.github/scripts python3 -B -m unittest discover -s .github/scripts/tests -p 'test_*.py'
s "sdk pytest head" sh -c 'cd sdk/python && uv run --locked pytest -q 2>&1 | tail -15; cd sdk/python 2>/dev/null; true'
s "sdk pytest exit" sh -c 'cd sdk/python && uv run --locked pytest -q >/dev/null 2>&1'
echo "=== listings, head then base"; for e in "" "--workers-and-d1"; do for x in head base; do python3 $K/harness/sweep.py $V/$x/.github/scripts $x kofra-api $e 2>&1 | cut -c1-230; done; done
echo "=== controls: PR tests against main's source"
cp -a $V/base $V/nc; cp -a $V/head/.github/scripts/tests/. $V/nc/.github/scripts/tests/; cp $V/head/sdk/python/tests/*.py $V/nc/sdk/python/tests/
(cd $V/nc && PYTHONPATH=.github/scripts python3 -B -m unittest discover -s .github/scripts/tests -p 'test_*.py' 2>&1 | tail -25)
(cd $V/nc/sdk/python && uv run --locked pytest -q 2>&1 | tail -25)
cat > /tmp/err.py <<'P'
import sys; sys.path.insert(0,sys.argv[1])
from kofra._core import KofraError
import json
for b in ({'code':'x','status':503},{'code':'x','status':'oops'},{'code':'x','status':None},{'code':'x','status':True},{'code':'x'}):
    for h in ({'kofra-request-id':'req_hdr'},):
        try: e=KofraError.from_response(503,json.dumps(b).encode(),h)
        except Exception as x:
            e=x
        print(sys.argv[2],b,type(e).__name__,[repr(getattr(e,k,None)) for k in('status','code','request_id','retryable')])
P
grep -n 'def from_' $V/head/sdk/python/src/kofra/_core.py
for x in head base; do (cd $V/$x/sdk/python && uv run --locked python /tmp/err.py $V/$x/sdk/python/src $x); done
exit $f
