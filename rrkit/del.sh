bash rrkit/setup.sh || exit 9; python3 rrkit/harness/deletions.py kofra-api base head $HOME/v 2>&1 | tee /tmp/o; ! grep -qE 'WRONG|Traceback' /tmp/o
