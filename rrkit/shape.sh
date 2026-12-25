bash rrkit/setup.sh || exit 9; python3 rrkit/harness/shape.py kofra-api head
echo "=== control on main: same unsafe commit"; cd $HOME/v/kofra-api; git worktree add -q --detach $HOME/v/ctl base; cd $HOME/v/ctl
printf 'import json\n\n\ndef f(raw: str) -> int:\n    return json.loads(raw)["last_value"]\n' > .github/scripts/zz.py; git add -A .github; PATH=$HOME/v/shim:$PATH git -c core.hooksPath=.githooks commit -q -m p; echo "main commit rc $?"
