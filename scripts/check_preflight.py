#!/usr/bin/env python3
"""Check published web assets and predictable service failures on loopback."""

import argparse
from html.parser import HTMLParser
from uuid import uuid4
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tempfile
from threading import Thread
import time


CAPTIONS = "1\r\n00:00:00,000 --> 00:00:00,800\r\nAsset and service fixture.\r\n"
PRIVATE_RESPONSE = "provider body must remain private"


class Assets(HTMLParser):
    def __init__(self):
        super().__init__()
        self.paths = {}

    def handle_starttag(self, tag, attrs):
        attributes = dict(attrs)
        if tag == "script" and "src" in attributes:
            self.paths[attributes["src"]] = "javascript"
        elif tag == "link" and attributes.get("rel") == "stylesheet":
            self.paths[attributes["href"]] = "text/css"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def request(port, path, expected_status, method="GET", body=None, headers=None):
    connection = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request(method, path, body, headers or {})
        response = connection.getresponse()
        content = response.read()
        require(response.status == expected_status, f"{method} {path}: HTTP {response.status}, expected {expected_status}")
        return content, response.getheader("Content-Type", "")
    finally:
        connection.close()


def wait_for_server(process):
    deadline = time.monotonic() + 10
    while (remaining := deadline - time.monotonic()) > 0:
        readable, _, _ = select.select([process.stderr], [], [], remaining)
        if not readable:
            break
        line = process.stderr.readline()
        match = re.search(r"Listening on http://127\.0\.0\.1:(\d+)", line)
        if match:
            return int(match[1])
        if not line:
            break
    raise RuntimeError("the isolated OpenCreator server did not start")


def submit(port, target=None):
    boundary = "opencreator-local-preflight"
    fields = [f'--{boundary}\r\nContent-Disposition: form-data; name="captions"; filename="fixture.srt"\r\n\r\n{CAPTIONS}\r\n']
    if target:
        fields.append(f'--{boundary}\r\nContent-Disposition: form-data; name="target"\r\n\r\n{target}\r\n')
    fields.append(f"--{boundary}--\r\n")
    response, _ = request(
        port, "/api/jobs", 202, "POST", "".join(fields).encode(),
        {"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )
    return json.loads(response)["id"]


def await_job(port, job_id):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        content, _ = request(port, f"/api/jobs/{job_id}", 200)
        status = json.loads(content)
        if status["stage"] in {"done", "failed", "cancelled"}:
            return status
        time.sleep(0.03)
    raise RuntimeError("the isolated OpenCreator job did not reach a terminal stage")


def verify(port, calls, settings, interrupted_id, parent_id, work):
    request(port, "/healthz", 204)
    interrupted = await_job(port, interrupted_id)
    require(interrupted["stage"] == "failed" and not interrupted["artifacts"],
            "an interrupted job must fail without exposing partial files")
    require(interrupted["parent_id"] == parent_id, "recovery lost the source job reference")
    require(not work.exists(), "interrupted job workspace survived recovery")
    listed = Assets()
    for page in ("/", "/workspace", "/agent", "/settings", "/schedules", "/extensions"):
        html, content_type = request(port, page, 200)
        require("text/html" in content_type, f"{page}: expected HTML")
        listed.feed(html.decode())
    require(listed.paths, "no page assets were declared")
    for path, expected_type in listed.paths.items():
        require(path.startswith("/") and not path.startswith("//"), f"unexpected remote asset: {path}")
        content, content_type = request(port, path, 200)
        require(content.strip() and expected_type in content_type, f"empty or mistyped asset: {path}")
    request(port, "/invalid-local-asset.js", 404)
    if settings:
        response, _ = request(port, "/api/settings", 200)
        require(isinstance(json.loads(response), dict), "settings response must be a JSON object")
    require(not calls, "loading pages and preflight performed a provider request")

    failed_id = submit(port, "vi")
    failed = await_job(port, failed_id)
    require(failed["stage"] == "failed", f"provider failure had unexpected job result: {failed['stage']}")
    require("503" in failed.get("error", ""), "the failure did not retain the 503 diagnostic")
    require(PRIVATE_RESPONSE not in failed["error"], "the failed job exposed the provider body")
    require(not failed["artifacts"], "a failed job published artifacts")
    request(port, f"/api/jobs/{failed_id}/artifacts/translated.srt", 404)
    require(calls and all(call == "/v1/chat/completions" for call in calls), "unexpected provider request")

    before = len(calls)
    ready_id = submit(port)
    ready = await_job(port, ready_id)
    require(ready["stage"] == "done", f"source-only job had unexpected result: {ready['stage']}")
    srt, _ = request(port, f"/api/jobs/{ready_id}/artifacts/source.srt", 200)
    require(b"Asset and service fixture." in srt, "source-only export changed the cue")
    require(len(calls) == before, "source-only export called the unavailable provider")
    return len(listed.paths)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    parser.add_argument("--settings", action="store_true", help="also check the runtime settings description")
    args = parser.parse_args()
    calls = []

    class FailingProvider(BaseHTTPRequestHandler):
        def do_POST(self):
            calls.append(self.path)
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            self.send_response(503)
            self.end_headers()
            self.wfile.write(PRIVATE_RESPONSE.encode())

        def log_message(self, *_):
            pass

    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), FailingProvider) as mock, tempfile.TemporaryDirectory() as root:
            interrupted_id, parent_id = str(uuid4()), str(uuid4())
            work = Path(root) / "export-interrupted"
            work.mkdir()
            (work / "pending.json").write_text(json.dumps({
                "id": interrupted_id, "stage": "queued", "parent_id": parent_id, "artifacts": [],
            }))
            Thread(target=mock.serve_forever, daemon=True).start()
            provider = f"http://127.0.0.1:{mock.server_port}/v1"
            env = os.environ.copy()
            env.update(OPENAI_BASE_URL=provider, TRANSLATION_BASE_URL=provider, TRANSLATION_API_KEY="loopback-fixture")
            env["NO_PROXY"] = ",".join(filter(None, (env.get("NO_PROXY"), "127.0.0.1")))
            env["no_proxy"] = env["NO_PROXY"]
            with subprocess.Popen([
                args.binary.resolve(), "serve", "--bind", "127.0.0.1:0", "--data", root,
            ], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True) as server:
                try:
                    count = verify(wait_for_server(server), calls, args.settings, interrupted_id, parent_id, work)
                finally:
                    if server.poll() is None:
                        server.send_signal(signal.SIGINT)
                        try:
                            server.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            server.kill()
                mock.shutdown()
    except (OSError, RuntimeError, ValueError) as error:
        print(f"Preflight check failed: {error}", file=sys.stderr)
        return 1
    print(f"Verified {count} web assets, interrupted-job recovery, 404 handling, provider failure and offline SRT export.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
