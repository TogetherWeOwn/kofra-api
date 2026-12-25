"""Record a missing pr-verdict status for a verdict comment that already exists, using pr-verdict's own rules. Posts no comment, merges nothing."""
import json,sys
from importlib.machinery import SourceFileLoader
from pathlib import Path
sys.dont_write_bytecode=True
v=SourceFileLoader('prv',str(Path.home()/'.local/bin/pr-verdict')).load_module()
for repo,pr,sha,word,cid in (('kofra-api','244','b813a21e1730a270af14fa5e690604e66c0ed948','PASS+NOTES','8041698505'),('nntunev2','3374','456657d7cdff591b3f662d2fb0bb99268537c648','FAIL','8041699210')):
    c=json.loads(v.gh('api',f'repos/{v.ORG}/{repo}/issues/comments/{cid}')); url=c['html_url']
    assert c['body'].startswith(f'**{word}** at `{sha}`') and url.endswith(f'/pull/{pr}#issuecomment-{cid}'),url
    dep=v.deploys(repo,pr); waits=word!='FAIL' and dep
    p=v.view(repo,pr); have=v.gh('api',f'repos/{v.ORG}/{repo}/commits/{sha}/statuses','--jq',f'[.[]|select(.context=="{v.CONTEXT}")]|length')
    print(repo,'deploys on merge:',dep,'| head matches:',p['headRefOid']==sha,'|',p['state'],'| auto-merge:',p['autoMergeRequest'],'| existing:',have)
    if p['headRefOid']!=sha or p['state']!='OPEN' or p['autoMergeRequest'] or have!='0': print('  NOT POSTED'); continue
    if word!='FAIL' and not waits: print('  NOT POSTED: a pass here would open the merge gate'); continue
    v.post(repo,sha,'pending' if waits else v.VERDICTS[word],f'{word}, {v.WAITS}' if waits else word,url)
