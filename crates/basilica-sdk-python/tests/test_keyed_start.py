"""Exercise the compiled transport against a private loopback HTTP server."""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

tplr = pytest.importorskip("tplr")
pytest.importorskip("tplr._basilica")

OFFER = "sc1-" + "a" * 64
KEY = "caller-saved-key"
RENTAL = {
    "name": "gpu",
    "rental_id": "r1",
    "deployment_id": "d1",
    "provider": "cyan",
    "status": "running",
    "ssh_command": "ssh -p 2222 ubuntu@192.0.2.1",
    "hourly_cost": 1.0,
}


@pytest.fixture()
def api():
    requests, responses = [], []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(length)) if length else None
            requests.append((self.path, self.headers.get_all("Idempotency-Key"), body))
            status, response = responses.pop(0)
            if status is None:
                self.close_connection = True
                return
            payload = json.dumps(response).encode() if response else b""
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def do_GET(self):
            requests.append((self.path, None, None))
            self.send_error(500)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as httpd:
        thread = threading.Thread(target=httpd.serve_forever, daemon=True)
        thread.start()
        try:
            yield tplr.TemplarClient(
                base_url=f"http://127.0.0.1:{httpd.server_address[1]}", api_key="test-key"
            ), requests, responses
        finally:
            httpd.shutdown()
            thread.join()


def test_local_validation_precedes_ssh_discovery(api):
    client, requests, _ = api
    for key in (None, "", " ", "x y", "é", "x\r\n", "k" * 129):
        with pytest.raises(tplr.ValidationError):
            client.start_secure_cloud_rental(OFFER, idempotency_key=key)
        with pytest.raises(tplr.ValidationError):
            client.cancel_secure_cloud_rental_start(key)
    assert requests == []


def test_same_request_after_disconnect_and_legacy_compatibility(api):
    client, requests, responses = api
    responses.extend([(None, None), (200, RENTAL), (201, RENTAL)])
    with pytest.raises(ConnectionError):
        client.start_secure_cloud_rental(OFFER, "ssh1", "gpu", idempotency_key=KEY)
    assert len(requests) == 1
    result = client.start_secure_cloud_rental(OFFER, "ssh1", "gpu", idempotency_key=KEY)
    assert result.ssh_command == RENTAL["ssh_command"]
    assert requests == [
        (
            "/v2/secure-cloud/rentals/start",
            [KEY],
            {"name": "gpu", "offering_id": OFFER, "ssh_public_key_id": "ssh1"},
        )
    ] * 2
    client.start_secure_cloud_rental("legacy", "ssh1", "gpu")
    assert requests[-1][1] is None


def test_cancel_by_key_has_no_body_and_404_is_not_settlement(api):
    client, requests, responses = api
    responses.extend([(404, None), (503, None), (202, None), (204, None)])
    with pytest.raises(KeyError):
        client.cancel_secure_cloud_rental_start(KEY)
    with pytest.raises(RuntimeError):
        client.cancel_secure_cloud_rental_start(KEY)
    assert client.cancel_secure_cloud_rental_start(KEY) == "pending"
    assert client.cancel_secure_cloud_rental_start(KEY) == "settled"
    assert requests == [("/v2/secure-cloud/rentals/cancel-start", [KEY], None)] * 4


def test_example_handles_nonstandard_port_on_either_side_of_host():
    import runpy
    from pathlib import Path

    example = Path(__file__).resolve().parents[1] / "examples" / "rental_utils.py"
    parse = runpy.run_path(str(example))["parse_ssh_credentials"]
    expected = ("ubuntu", "192.0.2.1", 2222)
    assert parse(RENTAL["ssh_command"]) == expected
    assert parse("ssh ubuntu@192.0.2.1 -p 2222") == expected
