#!/usr/bin/env python3
"""Check Block Manager attribution and deploy confirmation of the network commands.

A local HTTP server plays the node and the Block Manager. The bundled
avm-local-stand must send the Block Manager's token with each message and
confirm a deploy through the Block Manager's account read.
"""
import argparse
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlparse

import blake3

TOKEN = base64.b64encode(bytes([0x5A]) * 64).decode()


def option(payload, value):
    payload += b"\x01" + value if value is not None else b"\x00"


def active_account(account_id, code_hash):
    """An active AVM account payload of `GET /v2/account` (one SHELL balance, empty data)."""
    payload = bytearray(b"\x02\x00\x00\x00") + bytes([0x61]) * 32 + account_id
    payload += (91).to_bytes(4, "little") + (1_795_872_724).to_bytes(4, "little") + b"\x00"
    payload += (328_681).to_bytes(8, "little") + (1).to_bytes(8, "little")
    payload += (2).to_bytes(4, "little") + (9_797_714).to_bytes(16, "little")
    option(payload, code_hash)
    payload += (1).to_bytes(4, "little")
    option(payload, code_hash)
    option(payload, blake3.blake3(b"").digest())
    payload += b"\x01" + (0).to_bytes(8, "little")
    return base64.b64encode(bytes(payload)).decode()


class Network:
    def __init__(self, account_id, code_hash, message_hash, active_before, redirect):
        self.account_id, self.code_hash, self.message_hash = account_id, code_hash, message_hash
        self.active = active_before
        self.redirect = redirect  # the producer address of one WRONG_PRODUCER answer, or None
        self.refuse = None  # the producer address of a QUEUE_OVERFLOW refusal, or None
        self.requests = []

    def handler(self):
        network = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def reply(self, status, body):
                data = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                url = urlparse(self.path)
                network.requests.append(("GET", url.path, None))
                # shellnet's front answers 403 to the default Python user agent;
                # every SDK request names the SDK.
                if not (self.headers.get("User-Agent") or "").startswith("avm-sdk/"):
                    self.reply(403, {"error": "forbidden"})
                    return
                if url.path == "/v2/readiness":
                    # Each of several Block Managers must say that its blocks are fresh.
                    self.reply(200, "ready = true, diff = 300, now = 1")
                elif url.path == "/v2/avm/bm_token":
                    # The Block Manager response of both the current and the next shellnet node.
                    self.reply(200, {"bm_auth_token": TOKEN, "bm_id": "5a" * 32,
                                     "valid_from": 1, "valid_until": 4_000_000_000})
                elif url.path == "/v2/account":
                    assert parse_qs(url.query)["account_id"] == [network.account_id.hex()]
                    if network.active:
                        self.reply(200, {"boc": active_account(network.account_id, network.code_hash)})
                    else:
                        self.reply(404, {"error": "account not found"})
                elif url.path == "/v2/avm/messages/" + network.message_hash:
                    network.active = True
                    self.reply(200, {"result": {"message_hash": network.message_hash, "status": "consumed"}})
                else:
                    self.reply(404, {"error": "unknown path"})

            def do_POST(self):
                if not (self.headers.get("User-Agent") or "").startswith("avm-sdk/"):
                    self.reply(403, {"error": "forbidden"})
                    return
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                network.requests.append(("POST", self.path, body))
                if network.refuse == "lost":
                    self.close_connection = True
                    return
                if network.refuse == "unnamed":
                    self.reply(200, {})
                    return
                if network.refuse:
                    self.reply(429, {"result": None, "error": {"code": "QUEUE_OVERFLOW", "message": "full",
                                                               "data": {"producers": [network.refuse]}}})
                    return
                if network.redirect:
                    producer, network.redirect = network.redirect, None
                    self.reply(400, {"result": None, "error": {"code": "WRONG_PRODUCER", "message": "resend",
                                                               "data": {"producers": [producer]}}})
                    return
                self.reply(200, {"result": {"message_hash": network.message_hash, "status": "queued"}})

        return Handler


def deploy(sdk, stand, key, salt, active_before=False, redirect=False, refuse=False, scheme="http", transport=None):
    artifacts = sdk / "examples/wallet/target/avm"
    created = int(time.time())
    command = ["network-deploy", "--wasmtime-profile", str(sdk / "profiles/wasmtime-release-profile.v1"),
               "--key", str(key), "--wasm", str(artifacts / "contract.wasm"),
               "--acab", str(artifacts / "contract.acab"), "--descriptor", str(artifacts / "contract.descriptor"),
               "--committed", "--salt-hex", salt, "--init-json", "null", "--fuel-fee-shells", "100000",
               "--created-at", str(created), "--expire-at", str(created + 300)]
    quote = json.loads(subprocess.run([stand, *command[:1], "--endpoint", "http://127.0.0.1:9", *command[1:],
                                       "--quote-address"], check=True, capture_output=True, text=True).stdout)
    account_id = bytes.fromhex(quote["address"].split(":")[1])
    network = Network(account_id, bytes.fromhex(quote["code_hash"]), quote["message_hash"], active_before, None)
    server = ThreadingHTTPServer(("127.0.0.1", 0), network.handler())
    threading.Thread(target=server.serve_forever, daemon=True).start()
    address = f"127.0.0.1:{server.server_port}"
    network.redirect = address if redirect else None
    network.refuse = "10.0.0.3:8600" if refuse else transport
    try:
        manager = f"http://{address}"
        if redirect:
            manager = f"http://127.0.0.1:9,{manager}"
        endpoint = "127.0.0.1:9" if transport == "offline" else address
        process = subprocess.run([stand, command[0], "--endpoint", f"{scheme}://{endpoint}",
                                  "--bm-endpoint", manager, *command[1:]],
                                 capture_output=True, text=True, timeout=120)
    finally:
        server.shutdown()
    if scheme != "http" or transport in ("lost", "offline"):
        return process.returncode, process.stderr, network.requests
    assert process.stdout, process.stderr
    assert "/to/" not in process.stdout, process.stdout
    return process.returncode, json.loads(process.stdout), network.requests, address


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--stand", type=Path, help="the avm-local-stand command (default: the SDK's)")
    args = parser.parse_args()
    sdk = args.sdk.resolve()
    stand = args.stand or sdk / "scripts/avm-local-stand.sh"
    subprocess.run([sdk / "bin/avm-contract-build", "build", "--manifest-path",
                    sdk / "examples/wallet/Cargo.toml"], check=True)
    with tempfile.TemporaryDirectory() as work:
        key = Path(work) / "deployer.key"
        key.write_text(secrets.token_hex(32) + "\n")
        key.chmod(0o600)
        status, value, requests, _ = deploy(sdk, stand, key, "0b")
        assert status == 0, value
        assert value["outcome"]["status"] == "consumed", value
        assert value["confirmation"]["status"] == "desired_state_active", value
        methods = [(method, path) for method, path, _ in requests]
        assert methods[:2] == [("GET", "/v2/avm/bm_token"), ("GET", "/v2/account")], methods
        posts = [body for method, _, body in requests if method == "POST"]
        assert len(posts) == 1 and posts[0][0]["bm_auth_token"] == TOKEN, posts
        assert ("GET", "/v2/avm/ticket") in methods, methods
        assert methods[-1] == ("GET", "/v2/account"), methods
        status, value, requests, _ = deploy(sdk, stand, key, "0c", active_before=True)
        assert status == 2 and value["confirmation"]["status"] == "already_active", value
        assert "outcome" not in value and all(method == "GET" for method, _, _ in requests), requests
        # A redirect to another producer keeps the token and reports the producer's address.
        status, value, requests, address = deploy(sdk, stand, key, "0d", redirect=True)
        assert status == 0 and value["confirmation"]["status"] == "desired_state_active", value
        assert value["outcome"]["posts"] == 2, value
        assert value["outcome"]["url"] == f"http://{address}/v2/avm/messages", value
        posts = [body for method, _, body in requests if method == "POST"]
        assert len(posts) == 2 and all(post[0]["bm_auth_token"] == TOKEN for post in posts), posts
        # A refusal keeps the producer addresses that the node gave.
        status, value, _, _ = deploy(sdk, stand, key, "0f", refuse=True)
        assert status == 2 and value["outcome"]["status"] == "refused", value
        assert value["outcome"]["error"]["data"]["producers"] == ["10.0.0.3:8600"], value
        status, value, requests, _ = deploy(sdk, stand, key, "10", transport="unnamed")
        assert status == 3 and value["outcome"]["status"] == "unknown", value
        assert sum(method == "POST" for method, _, _ in requests) == 1
        status, stderr, requests = deploy(sdk, stand, key, "11", transport="lost")
        assert status == 2 and "The outcome of the message is not known" in stderr
        assert sum(method == "POST" for method, _, _ in requests) == 1
        status, stderr, requests = deploy(sdk, stand, key, "12", transport="offline")
        assert status == 2 and "Connection refused" in stderr and "not known" not in stderr
        assert all(method == "GET" for method, _, _ in requests), requests
        # An https:// endpoint is opened over TLS: a plain HTTP server fails the
        # handshake, and nothing is posted. The Block Manager is read before.
        status, stderr, requests = deploy(sdk, stand, key, "0e", scheme="https")
        assert [path for _, path, _ in requests] == ["/v2/avm/bm_token", "/v2/account", "/v2/avm/ticket"], (requests, stderr)
        assert status == 2 and "POST https://" in stderr, stderr
        assert not any(method == "POST" for method, _, _ in requests), requests
    result = {"passed": True, "cases": ["confirmed-deploy", "already-active", "producer-redirect", "refusal", "https-endpoint",
                                        "bm-failover", "ticket-request", "unknown", "lost-post", "offline"]}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
