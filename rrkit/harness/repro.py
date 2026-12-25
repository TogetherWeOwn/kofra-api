import io, sys
from unittest.mock import patch
sys.path.insert(0, ".github/scripts")
import deploy_test_site as d

class Reply(io.BytesIO):
    status = 200

cloud = d.NNTuneCloudflare("token", "account")
with patch("urllib.request.urlopen", return_value=Reply(b'{"success": true, "result": []}')):
    with d.Stage("Cloudflare preflight") as stage:
        print(stage.api(cloud, "GET", "hyperdrive/configs"))
