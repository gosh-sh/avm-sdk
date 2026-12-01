#!/usr/bin/env python3
"""Block Manager attribution and deploy confirmation for `avm-local-stand`.

usage: block_manager.py <avm-local-stand binary> network-call|network-deploy ... --bm-endpoint <url> ...

`scripts/avm-local-stand.sh` runs this file when a command carries
`--bm-endpoint`. It reads the Block Manager's attribution token with
`GET /v2/avm/bm_token` and runs the bundled binary through a one-shot proxy on
127.0.0.1 that adds the token to each `POST /v2/avm/messages` item as
`bm_auth_token`. For `network-deploy` it reads the account with the Block
Manager's `GET /v2/account` before the send, and does not send to an active
account, and after a consumed send until the account is active with the
deploy's code hash. The output and exit status follow the binary: 0 for
success, 2 otherwise.
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import base64
import http.client
import json
from pathlib import Path
import re
import subprocess
import sys
import threading
import time
import urllib.parse

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/wallet"))
from shellnet_read import USER_AGENT, decode_account, fetch, native_account  # noqa: E402

READ_TIMEOUT = 15  # seconds for one account read
CONFIRM_LIMIT = 600  # seconds for all reads after the send
POLL_INTERVAL = 2
REDIRECT = "/to/"  # proxy path prefix that names a redirected producer


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(2)


def get_json(url):
    status, body = fetch(url, timeout=READ_TIMEOUT)
    return status, json.loads(body or b"null") if status == 200 else None


def bm_token(bm):
    url = f"{bm.rstrip('/')}/v2/avm/bm_token"
    try:
        status, body = get_json(url)
    except (OSError, ValueError) as error:
        fail(f"GET {url}: {error}")
    token = body.get("bm_auth_token") if status == 200 and isinstance(body, dict) else None
    if not isinstance(token, str):
        fail(f"GET {url}: no BM token: HTTP {status}")
    return token


def read_account(bm, address):
    """The account at `address`: None when absent or without code, else (state, code_hash)."""
    dapp_id, account_id = address.split(":")
    query = urllib.parse.urlencode({"account_id": account_id, "dapp_id": dapp_id})
    url = f"{bm.rstrip('/')}/v2/account?{query}"
    status, body = get_json(url)
    if status == 404:
        return None
    if status != 200 or not isinstance(body, dict) or not isinstance(body.get("boc"), str):
        raise ValueError(f"GET {url}: HTTP {status}")
    payload = base64.b64decode(body["boc"], validate=True)
    if payload.startswith(b"\xb5\xee\x9c\x72"):
        if not native_account(payload):
            raise ValueError(f"GET {url}: malformed native account payload")
        return None
    account = decode_account(payload)
    if account["account_id"] != account_id:
        raise ValueError(f"GET {url}: the payload is of account {account['account_id']}")
    return account["state"], account["code_hash"]


def confirm(bm, address, code_hash):
    deadline = time.monotonic() + CONFIRM_LIMIT
    reads, error = 0, None
    while time.monotonic() < deadline:
        reads += 1
        try:
            account = read_account(bm, address)
            error = None
            if account is not None and account[0] == "active":
                if account[1] == code_hash:
                    return {"status": "desired_state_active", "reads": reads}
                return {"status": "other_code", "code_hash": account[1], "reads": reads,
                        "error": "the account is active with another code hash"}
        except (OSError, ValueError) as failure:
            error = str(failure)
        time.sleep(max(0, min(POLL_INTERVAL, deadline - time.monotonic())))
    if error is not None:
        return {"status": "read_failed", "reads": reads, "error": error}
    return {"status": "not_confirmed", "reads": reads,
            "error": "the account is not active with the code of this deploy: read it again later; "
                     "the network may also have refused the deploy, for example one that carries code "
                     "that is already published on this network (VM_CODE_ALREADY_EXISTS)"}


def proxy(endpoint, token):
    """A proxy on 127.0.0.1 to the node at `endpoint` that adds the token to sent messages."""
    node = urllib.parse.urlsplit(endpoint).netloc

    class Forward(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def forward(self):
            target, path = node, self.path
            if path.startswith(REDIRECT):
                target, _, rest = path[len(REDIRECT):].partition("/")
                path = "/" + rest
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            if self.command == "POST" and path.rstrip("/").endswith("/v2/avm/messages"):
                items = json.loads(body)
                for item in items:
                    item["bm_auth_token"] = token
                body = json.dumps(items).encode()
            headers = {key: value for key, value in self.headers.items()
                       if key.lower() not in ("host", "content-length", "connection")}
            headers.setdefault("User-Agent", USER_AGENT)
            connection = http.client.HTTPConnection(target, timeout=READ_TIMEOUT)
            try:
                connection.request(self.command, path, body=body or None, headers=headers)
                response = connection.getresponse()
                data = response.read()
                status = response.status
            except OSError as error:
                data, status = json.dumps({"error": str(error)}).encode(), 502
            finally:
                connection.close()
            # The binary follows a redirect to another producer; keep it on the
            # proxy. main() removes the proxy prefix from the final output.
            try:
                reply = json.loads(data)
                producers = reply["error"]["data"]["producers"]
                for index, producer in enumerate(producers):
                    scheme = "http://" if producer.startswith("http://") else ""
                    if scheme or "://" not in producer:
                        producers[index] = (f"{scheme}127.0.0.1:{self.server.server_port}{REDIRECT}"
                                            f"{producer[len(scheme):]}")
                data = json.dumps(reply).encode()
            except (ValueError, KeyError, TypeError, AttributeError):
                pass
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(data)

        do_GET = do_POST = forward

    server = ThreadingHTTPServer(("127.0.0.1", 0), Forward)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def main(argv):
    binary, command, arguments = argv[0], argv[1], list(argv[2:])
    at = arguments.index("--bm-endpoint")
    bm = arguments[at + 1] if at + 1 < len(arguments) else fail("--bm-endpoint needs a value")
    del arguments[at:at + 2]
    at = arguments.index("--endpoint") if "--endpoint" in arguments else None
    endpoint = arguments[at + 1] if at is not None and at + 1 < len(arguments) else ""
    if (command not in ("network-call", "network-deploy") or "--quote-address" in arguments
            or not endpoint.startswith("http://")):
        # Other commands reject the option; a quote sends nothing; the binary
        # reports a missing or unsupported endpoint itself.
        extra = [] if command in ("network-call", "network-deploy") else ["--bm-endpoint", bm]
        sys.exit(subprocess.run([binary, command, *arguments, *extra]).returncode)
    if command == "network-deploy":
        quote = subprocess.run([binary, command, *arguments, "--quote-address"], capture_output=True, text=True)
        if quote.returncode != 0:
            sys.stderr.write(quote.stderr)
            sys.exit(quote.returncode)
        value = json.loads(quote.stdout)
    token = bm_token(bm)
    if command == "network-deploy":
        try:
            account = read_account(bm, value["address"])
        except (OSError, ValueError) as error:
            fail(str(error))
        if account is not None and account[0] == "active":
            value["confirmation"] = {"status": "already_active", "code_hash": account[1],
                                     "error": "the account at this address is already active; the deploy was not sent"}
            print(json.dumps(value, indent=2, ensure_ascii=False))
            sys.exit(2)
    server = proxy(endpoint, token)
    port = server.server_port
    local = f"http://127.0.0.1:{port}" + urllib.parse.urlsplit(endpoint).path.rstrip("/")
    arguments[at + 1] = local
    try:
        sent = subprocess.run([binary, command, *arguments], capture_output=True, text=True)
    finally:
        server.shutdown()
        server.server_close()

    def unproxied(text):
        # Producer addresses and URLs as the node gave them.
        text = re.sub(rf"(http://)?127\.0\.0\.1:{port}{REDIRECT}", lambda match: match[1] or "", text)
        return re.sub(re.escape(local) + r"(?![\w.:-])", lambda _: endpoint.rstrip("/"), text)

    sys.stderr.write(unproxied(sent.stderr))
    if not sent.stdout:
        sys.exit(sent.returncode)
    result = json.loads(unproxied(sent.stdout))
    succeeded = sent.returncode == 0
    if command == "network-deploy" and result.get("outcome", {}).get("status") == "consumed":
        result["confirmation"] = confirm(bm, result["address"], result["code_hash"])
        succeeded = result["confirmation"]["status"] == "desired_state_active"
    print(json.dumps(result, indent=2, ensure_ascii=False))
    sys.exit(0 if succeeded else 2)


if __name__ == "__main__":
    main(sys.argv[1:])
