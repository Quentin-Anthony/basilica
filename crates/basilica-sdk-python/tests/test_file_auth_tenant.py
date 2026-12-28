"""The SDK renews a `tplr login` at the sign-in domain that issued it.

Wheels were once built with the development Auth0 tenant as their
default, so a customer's saved login could not be renewed once it expired. The
native client runs here as a customer runs it, behind a loopback proxy that
records the host it asks for and refuses every connection: nothing leaves the
machine, and the saved login is made up.
"""

import base64
import io
import json
import os
import subprocess
import sys
import tarfile
import threading
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

PRODUCTION_DOMAIN = "auth.basilica.ai"

CLIENT = """
import sys
from tplr._basilica import TemplarClient
try:
    TemplarClient(sys.argv[1]).get_balance()
except Exception as error:
    print(type(error).__name__, error)
else:
    sys.exit("the refused renewal did not fail the call")
"""


def _expired_login():
    def part(value):
        raw = json.dumps(value).encode()
        return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()

    token = f"{part({'alg': 'none'})}.{part({'iat': 1_000, 'exp': 2_000})}.c2ln"
    return {"access_token": token, "refresh_token": "made-up-refresh-token"}


@pytest.fixture
def refusing_proxy():
    """URL of a loopback proxy that refuses everything, and what it was asked for."""
    asked = []

    class Handler(BaseHTTPRequestHandler):
        def refuse(self):
            asked.append(f"{self.command} {self.path}")
            self.send_response(403)
            self.send_header("Content-Length", "0")
            self.end_headers()

        do_CONNECT = do_GET = do_POST = refuse

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_port}", asked
    server.shutdown()
    server.server_close()


def test_expired_login_is_renewed_at_the_production_domain(tmp_path, refusing_proxy):
    proxy, asked = refusing_proxy
    login = tmp_path / "data" / "tplr" / "auth.json"
    login.parent.mkdir(parents=True)
    login.write_text(json.dumps(_expired_login()))

    env = {
        name: value
        for name, value in os.environ.items()
        if not name.startswith(("TPLR_", "BASILICA_"))
        and not name.lower().endswith("_proxy")
    }
    env.update(HOME=str(tmp_path), XDG_DATA_HOME=str(tmp_path / "data"))
    env.update({name: proxy for name in ("HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY")})
    result = subprocess.run(
        [sys.executable, "-c", CLIENT, "http://api.invalid"],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert asked == [f"CONNECT {PRODUCTION_DOMAIN}:443"], result.stdout + result.stderr


RELEASE_CHECK = Path(__file__).parents[1] / "check-sign-in-domain.py"


@pytest.mark.parametrize("kind", ["wheel", "sdist"])
@pytest.mark.parametrize(
    "content, accepted",
    [
        (b"..auth.basilica.ai..", True),
        (b"..tenant.us.auth0.com..", False),
        (b"..auth.basilica.ai..tenant.us.auth0.com..", False),
        (b"..", False),
        (None, False),
    ],
)
def test_release_check_accepts_only_production(tmp_path, kind, content, accepted):
    if kind == "wheel":
        path = tmp_path / "tplr_sdk-1-cp310-abi3-any.whl"
        with zipfile.ZipFile(path, "w") as wheel:
            wheel.writestr("tplr/__init__.py", "")
            if content is not None:
                wheel.writestr("tplr/_basilica.abi3.so", content)
    else:
        path = tmp_path / "tplr_sdk-1.tar.gz"
        with tarfile.open(path, "w:gz") as sdist:
            if content is not None:
                source = "tplr_sdk-1/crates/basilica-common/src/auth_build.rs"
                member = tarfile.TarInfo(source)
                member.size = len(content)
                sdist.addfile(member, io.BytesIO(content))
    result = subprocess.run(
        [sys.executable, str(RELEASE_CHECK), str(path)], capture_output=True, text=True
    )
    assert (result.returncode == 0) is accepted, result.stdout + result.stderr
