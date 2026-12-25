bash rrkit/setup.sh || exit 9; V=$HOME/v; command -v pnpm || { corepack enable --install-directory $V/bin 2>/dev/null || npm i -g --prefix $V/npm pnpm@$(node -p "require('$V/head/package.json').packageManager.split('@')[1].split('+')[0]"); export PATH=$V/bin:$V/npm/bin:$PATH; mkdir -p $V/bin; }
cd $V/head && pnpm install --frozen-lockfile 2>&1 | tail -3
(cd sdk/python && uv run --locked pytest -q 2>&1 | tail -8; exit ${PIPESTATUS[0]}); h=$?; echo "head rc $h"
node tools/sdk/generate.mjs >/tmp/g 2>&1; echo "sdk generate rc $?"; tail -3 /tmp/g; diff -rq $V/head/sdk $V/kofra-api/sdk | grep -vE 'node_modules|\.venv|__pycache__|\.pytest_cache|egg-info' ; echo "drift check done"
cd $V/base && pnpm install --frozen-lockfile 2>&1 | tail -1; cp $V/head/sdk/python/tests/*.py sdk/python/tests/
(cd sdk/python && uv run --locked pytest -q 2>&1 | tail -10); exit $h
