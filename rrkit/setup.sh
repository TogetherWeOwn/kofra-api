# builds ~/v/kofra-api with tags base and head from the two exact trees
set -e; KIT=$(cd $(dirname $0) && pwd); V=$HOME/v; rm -rf $V; mkdir -p $V/kofra-api $V/src $V/home $V/cache $V/tmp $V/base $V/head; cp -r $KIT/shim $V/; chmod +x $V/shim/*
tar xzf $KIT/base.tgz -C $V/base; tar xzf $KIT/head.tgz -C $V/head
export GIT_AUTHOR_NAME=V GIT_AUTHOR_EMAIL=v@example.com GIT_COMMITTER_NAME=V GIT_COMMITTER_EMAIL=v@example.com
git config --global user.name V; git config --global user.email v@example.com
cd $V/kofra-api; git init -q; cp -a $V/base/. .; git add -A -f; git commit -q --no-verify -m base; git tag base; git ls-files -z | xargs -0 rm -f; cp -a $V/head/. .; git add -A -f; git commit -q --no-verify -m head; git tag head
ln -s $V/kofra-api $V/src/kofra-api
echo "base tree $(git rev-parse base^{tree}) head tree $(git rev-parse head^{tree}) node $(node -v) $(python3 -V) uv $(uv --version 2>&1)"
