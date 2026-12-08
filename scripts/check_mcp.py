#!/usr/bin/env python3
"""Check the MCP server end to end with the official Python MCP client, raw JSON-RPC,
real FFmpeg and, unless --mock-model is given, real translations through the Claude Code CLI."""
import argparse
import asyncio
from contextlib import asynccontextmanager, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from threading import Thread
import time
from urllib.request import urlopen
import wave

from mcp import ClientSession, MCPError, StdioServerParameters
from mcp.client.stdio import stdio_client

FILM = Path("bench/data/zh-vi/14-blades-2010/source.srt")
FILM_FALLBACK = Path("/home/user/video-ai") / FILM
FILM_CUES = 40
TARGET = "Vietnamese"
SUPPORTED = ["2024-11-05", "2025-06-18", "2025-11-25", "2026-07-28"]
TOOLS = {
    "start_job": (True, {"readOnlyHint": False, "destructiveHint": False, "idempotentHint": False, "openWorldHint": True}),
    "inspect_video": (False, {"readOnlyHint": True, "destructiveHint": False, "idempotentHint": True, "openWorldHint": True}),
    "get_job": (True, {"readOnlyHint": True, "destructiveHint": False, "idempotentHint": True, "openWorldHint": False}),
    "get_cues": (False, {"readOnlyHint": True, "destructiveHint": False, "idempotentHint": True, "openWorldHint": False}),
    "save_revision": (True, {"readOnlyHint": False, "destructiveHint": False, "idempotentHint": False, "openWorldHint": False}),
    "export_video": (True, {"readOnlyHint": False, "destructiveHint": False, "idempotentHint": False, "openWorldHint": False}),
    "cancel_job": (True, {"readOnlyHint": False, "destructiveHint": True, "idempotentHint": True, "openWorldHint": False}),
    "list_jobs": (False, {"readOnlyHint": True, "destructiveHint": False, "idempotentHint": True, "openWorldHint": False}),
}
MODERN = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientInfo": {"name": "check-mcp", "version": "1"},
    "io.modelcontextprotocol/clientCapabilities": {},
}
# A house style no translator produces unprompted, so the review always finds cues to fix.
HOUSE_NAME = "Thanh Long (Qinglong)"
HOUSE_GLOSSARY = f"青龙 = {HOUSE_NAME}"


def passed(group, detail):
    print(f"ok   {group}: {detail}", flush=True)


class ModelHandler(BaseHTTPRequestHandler):
    """Local speech synthesis, plus canned translations for --mock-model."""

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/audio/speech":
            assert request["response_format"] == "wav"
            audio = BytesIO()
            with wave.open(audio, "wb") as wav:
                wav.setparams((1, 2, 24000, 0, "NONE", "not compressed"))
                wav.writeframes(b"\x00\x00" * 12000)
            self.respond(audio.getvalue(), "audio/wav")
            return
        assert self.path == "/v1/chat/completions"
        system, prompt = (message["content"] for message in request["messages"][-2:])
        assert f"Target language: {TARGET}" in prompt

        def numbers(label):
            section = prompt.split(f"\n\n{label}\n", 1)[1].split("\n\n", 1)[0]
            return [line.split("\t", 1)[0] for line in section.splitlines() if re.match(r"\d+\t", line)]

        if "\n\nTranscript:\n" in prompt:
            assert "\n\nUser glossary:\n陆灵 = Lục Linh\n" in prompt
            reply = "陆灵 = Wrong proposed name"
        elif system.startswith("You are the reviewing editor"):
            assert "\n\nGlossary:\n陆灵 = Lục Linh\n" in prompt and "\n= Lục Linh." in prompt
            reply = "OK"
        elif "\n\nCues to repair:\n" in prompt:
            assert "rejected: Bản nháp." in prompt and "reason: " in prompt
            reply = "\n".join(f"{number}\tLục Linh." for number in numbers("Cues to repair:"))
        elif "\n\nGlossary:\n" in prompt:
            assert "\n\nGlossary:\n陆灵 = Lục Linh\n" in prompt
            assert "Context before (not to translate):" in prompt or "Context after (not to translate):" in prompt
            reply = "\n".join(f"{number}\tBản nháp." for number in reversed(numbers("Cues to translate:")))
        else:
            reply = "\n".join(f"{number}\tBản dịch thử." for number in numbers("Cues to translate:"))
        response = json.dumps({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]}).encode()
        self.respond(response, "application/json")

    def respond(self, response, content_type):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)

    def log_message(self, *_):
        pass


@contextmanager
def service(binary, data, downloader, cookies, mock_model):
    with ThreadingHTTPServer(("127.0.0.1", 0), ModelHandler) as model:
        Thread(target=model.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{model.server_port}/v1"
        env = dict(os.environ, TTS_BASE_URL=url, TTS_API_KEY="", ASR_ENGINE="openai",
                   OPENCREATOR_YTDLP_PATH=str(downloader), OPENCREATOR_YTDLP_COOKIES_DOUYIN=str(cookies))
        if mock_model:
            env.update(TRANSLATION_ENGINE="openai", TRANSLATION_BASE_URL=url, TRANSLATION_API_KEY="")
        else:
            env.update(TRANSLATION_ENGINE="claude-code")
        env["NO_PROXY"] = ",".join(filter(None, [env.get("NO_PROXY"), "127.0.0.1"]))
        env["no_proxy"] = env["NO_PROXY"]
        with subprocess.Popen(
            [binary, "serve", "--bind", "127.0.0.1:0", "--data", data],
            env=env, stderr=subprocess.PIPE, text=True,
        ) as process:
            try:
                for line in process.stderr:
                    if match := re.fullmatch(r"Listening on http://(127\.0\.0\.1:\d+)\n", line):
                        Thread(target=lambda: [None for _ in process.stderr], daemon=True).start()
                        yield match[1]
                        break
                else:
                    raise RuntimeError("OpenCreator did not start")
            finally:
                if process.poll() is None:
                    process.send_signal(signal.SIGINT)
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                model.shutdown()


class Raw:
    """One `opencreator mcp` process driven with hand-written JSON-RPC lines."""

    def __init__(self, binary, address):
        self.command = [str(binary), "mcp", "--server", address]

    async def __aenter__(self):
        self.process = await asyncio.create_subprocess_exec(
            *self.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        return self

    async def __aexit__(self, *_):
        self.process.stdin.close()
        self.log = (await self.process.stderr.read()).decode()
        assert await asyncio.wait_for(self.process.wait(), 10) == 0, self.log

    async def send(self, message):
        self.process.stdin.write(json.dumps(message).encode() + b"\n")
        await self.process.stdin.drain()

    async def call(self, id, method, params=None):
        message = {"jsonrpc": "2.0", "id": id, "method": method}
        if params is not None:
            message["params"] = params
        await self.send(message)
        while True:
            line = await asyncio.wait_for(self.process.stdout.readline(), 30)
            assert line, f"MCP server closed its output while {method} was pending"
            reply = json.loads(line)
            assert reply["jsonrpc"] == "2.0", line
            if reply.get("id") == id:
                return reply
            assert "method" in reply and "id" not in reply, line


async def check_negotiation(binary, address):
    client = {"capabilities": {}, "clientInfo": {"name": "check-mcp", "version": "1"}}
    answers = {}
    for requested in ("2025-11-25", "2025-06-18", "2024-11-05", "2025-03-26", "1999-01-01"):
        async with Raw(binary, address) as raw:
            reply = await raw.call(1, "initialize", {"protocolVersion": requested, **client})
            result = reply["result"]
            answers[requested] = result["protocolVersion"]
            assert result["serverInfo"]["name"] == "opencreator", result
            assert result["capabilities"] == {"tools": {}}, result
            assert all(name in result["instructions"] for name in ("start_job", "get_cues", "save_revision"))
            await raw.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            listed = (await raw.call(2, "tools/list"))["result"]
            assert {tool["name"] for tool in listed["tools"]} == set(TOOLS)
            unknown = await raw.call(3, "tools/call", {"name": "render_everything", "arguments": {}})
            assert unknown["error"]["code"] == -32602, unknown
            invalid = await raw.call(4, "tools/call", {"name": "get_job", "arguments": {"job_id": "x", "extra": 1}})
            assert invalid["result"]["isError"] is True and "extra" in invalid["result"]["content"][0]["text"]
        assert raw.log.startswith(f"MCP on stdio, forwarding to http://{address}\n"), raw.log
        assert "MCP unknown tool: protocol error" in raw.log and "MCP get_job: tool error" in raw.log
    # 2025-03-26 obliges servers to accept JSON-RPC batches, so it is negotiated down like an unknown version.
    assert answers == {
        "2025-11-25": "2025-11-25", "2025-06-18": "2025-06-18", "2024-11-05": "2024-11-05",
        "2025-03-26": "2025-11-25", "1999-01-01": "2025-11-25",
    }, answers
    passed("legacy initialize (raw JSON-RPC)", ", ".join(f"{asked}→{got}" for asked, got in answers.items()))

    async with Raw(binary, address) as raw:
        found = (await raw.call("d1", "server/discover", {"_meta": MODERN}))["result"]
        assert found["resultType"] == "complete" and found["supportedVersions"] == SUPPORTED, found
        assert found["capabilities"] == {"tools": {}}
        assert found["_meta"]["io.modelcontextprotocol/serverInfo"]["name"] == "opencreator"
        listed = (await raw.call("l1", "tools/list", {"_meta": MODERN}))["result"]
        assert listed["resultType"] == "complete" and len(listed["tools"]) == len(TOOLS)
        jobs = (await raw.call("c1", "tools/call", {"name": "list_jobs", "arguments": {}, "_meta": MODERN}))["result"]
        assert jobs["resultType"] == "complete" and jobs["isError"] is False
        assert jobs["content"][0]["text"].startswith("jobs ")
        invalid = (await raw.call("c2", "tools/call", {
            "name": "get_job", "arguments": {"job_id": "x"}, "_meta": MODERN,
        }))["result"]
        assert invalid["resultType"] == "complete" and invalid["isError"] is True
        unknown = await raw.call("c3", "tools/call", {"name": "render_everything", "arguments": {}, "_meta": MODERN})
        assert unknown["error"]["code"] == -32602, unknown
        future = await raw.call("v1", "tools/list", {"_meta": {**MODERN, "io.modelcontextprotocol/protocolVersion": "2030-01-01"}})
        assert future["error"]["code"] == -32022, future
        assert future["error"]["data"] == {"requested": "2030-01-01", "supported": SUPPORTED}
        batches = await raw.call("v2", "tools/list", {"_meta": {**MODERN, "io.modelcontextprotocol/protocolVersion": "2025-03-26"}})
        assert batches["error"]["code"] == -32022, batches
    passed("modern server/discover (raw JSON-RPC)",
           f"supportedVersions {SUPPORTED}, stateless tools/list and tools/call with resultType=complete, "
           "2030-01-01 → -32022")


@asynccontextmanager
async def connect(binary, work, address, log, modern):
    params = StdioServerParameters(command=str(binary), args=[
        "mcp", "--server", address, "--input-dir", str(work),
    ])
    async with stdio_client(params, errlog=log) as (reader, writer):
        async with ClientSession(reader, writer) as session:
            if modern:
                await session.discover()
            else:
                await session.initialize()
            yield Agent(session)


class Agent:
    """Calls tools like an agent would and counts the calls."""

    def __init__(self, session):
        self.session = session
        self.calls = []

    async def raw(self, name, args, rejected=False, progress=None):
        self.calls.append(name)
        result = await self.session.call_tool(name, args, progress_callback=progress)
        assert bool(result.is_error) == rejected, result
        return result

    async def status(self, name, args, progress=None):
        """A tool with an output schema: the text block repeats the structured content."""
        result = await self.raw(name, args, progress=progress)
        assert json.loads(result.content[0].text) == result.structured_content
        return result.structured_content

    async def text(self, name, args):
        result = await self.raw(name, args)
        assert result.structured_content is None
        return result.content[0].text

    async def rejected(self, name, args):
        return (await self.raw(name, args, rejected=True)).content[0].text

    async def done(self, name, args, progress=None):
        status = await self.status(name, args, progress)
        assert status["terminal"] and status["stage"] == "done", status
        return status

    async def cues(self, args):
        return parse_cues(await self.text("get_cues", args))


def parse_cues(text):
    header, *rows = text.split("\n")
    match = re.fullmatch(r"cues (none|\d+-\d+)/(\d+) next_offset=(none|\d+) flagged=(\d+)", header)
    assert match, header
    cues = []
    for row in rows:
        index, start_ms, duration_ms, source, translated, flags = row.split("\t")
        cues.append({
            "index": int(index), "start_ms": int(start_ms), "duration_ms": int(duration_ms),
            "source": source, "translated": translated, "flags": flags.split(",") if flags else [],
        })
    return {
        "range": match[1], "total": int(match[2]), "flagged": int(match[4]), "cues": cues,
        "next_offset": None if match[3] == "none" else int(match[3]),
    }


def artifact(status, name):
    return next(item for item in status["artifacts"] if item["name"] == name)["download_url"]


def download(status, name, path):
    with urlopen(artifact(status, name), timeout=10) as response:
        path.write_bytes(response.read())
    return path


def srt_ms(stamp):
    hours, minutes, seconds = stamp.replace(",", ".").split(":")
    return round((int(hours) * 3600 + int(minutes) * 60 + float(seconds)) * 1000)


def subtitle_track(path):
    return subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", path, "-map", "0:s:0", "-f", "srt", "-",
    ]).decode().replace("\r\n", "\n")


async def check_session(agent, modern):
    session = agent.session
    era = "discover" if modern else "initialize"
    assert session.protocol_version == ("2026-07-28" if modern else "2025-11-25")
    assert session.server_info.name == "opencreator" and session.server_info.title == "OpenCreator"
    assert "save_revision" in session.instructions
    tools = {tool.name: tool for tool in (await session.list_tools()).tools}
    assert set(tools) == set(TOOLS), set(tools)
    for name, (structured, annotations) in TOOLS.items():
        tool = tools[name]
        assert tool.title and tool.description, name
        assert tool.annotations.model_dump(by_alias=True, exclude_none=True) == annotations, name
        assert (tool.output_schema is not None) == structured, name
        assert tool.input_schema["additionalProperties"] is False, name
        undocumented = [key for key, value in tool.input_schema["properties"].items() if not value.get("description")]
        assert not undocumented, (name, undocumented)
    for name in ("start_job", "get_job", "export_video", "cancel_job"):
        assert set(tools[name].output_schema["required"]) == {"id", "stage", "terminal", "artifacts"}
    assert tools["start_job"].input_schema["properties"]["wait_s"] | {"description": ""} == {
        "default": 45, "description": "", "format": "uint16", "maximum": 300, "minimum": 0, "type": "integer",
    }
    assert tools["get_cues"].input_schema["properties"]["limit"]["maximum"] == 500
    passed(f"{era}: official client", f"negotiated {session.protocol_version}, {len(tools)} tools with title, "
           "annotations and documented parameters, output schema on "
           + ", ".join(name for name, (structured, _) in TOOLS.items() if structured))

    try:
        await session.call_tool("render_everything", {})
        raise AssertionError("an unknown tool must be a protocol error")
    except MCPError as error:
        assert error.code == -32602, error
    missing = "00000000-0000-4000-8000-000000000000"
    errors = {
        "unknown argument": await agent.rejected("get_job", {"job_id": missing, "follow": True}),
        "wrong type": await agent.rejected("get_cues", {"job_id": missing, "limit": "many"}),
        "out of range": await agent.rejected("get_job", {"job_id": missing, "wait_s": 301}),
        "invalid ID": await agent.rejected("get_job", {"job_id": "latest"}),
        "missing job": await agent.rejected("get_job", {"job_id": missing}),
        "bad export option": await agent.rejected("export_video", {"job_id": missing, "mode": "soft", "speed": 2}),
        "too many jobs": await agent.rejected("list_jobs", {"limit": 51}),
    }
    assert "follow" in errors["unknown argument"] and "404" in errors["missing job"], errors
    assert "0–300" in errors["out of range"] and "speed" in errors["bad export option"], errors
    passed(f"{era}: errors", f"unknown tool → protocol error -32602; {len(errors)} bad calls → is_error results "
           f"(e.g. {errors['unknown argument']!r})")


async def check_inputs(agent):
    for path in ("../outside.srt", "outside-link.srt"):
        await agent.rejected("start_job", {"caption_path": path})
    for fields in (
        {"translation_agent": True},
        {"target": TARGET, "glossary": "陆灵 = Lục Linh"},
        {"target": TARGET, "translation_agent": True, "glossary": "陆灵"},
        {"min_clip_seconds": 30},
        {"wait_s": 301},
    ):
        await agent.rejected("start_job", {"caption_path": "source.srt", **fields})
    passed("input safety", "paths outside --input-dir, symlink escape and invalid option combinations rejected")


async def check_agent_translation(agent, work):
    # Twenty-five cues force a second batch with preceding context.
    (work / "agent.srt").write_text("\n".join(
        f"{index + 1}\n00:00:{index:02d},000 --> 00:00:{index:02d},500\n陆灵\n"
        for index in range(25)
    ), encoding="utf-8")
    started = time.monotonic()
    job = await agent.done("start_job", {
        "caption_path": "agent.srt", "source": "zh", "target": TARGET,
        "translation_agent": True, "glossary": "陆灵 = Lục Linh", "wait_s": 300,
    })
    assert job["cues"]["total"] == 25, job
    page = await agent.cues({"job_id": job["id"], "glossary": "陆灵 = Lục Linh"})
    assert page["range"] == "0-24" and page["next_offset"] is None and len(page["cues"]) == 25
    assert page["flagged"] == job["cues"]["flagged"]
    for index, cue in enumerate(page["cues"]):
        assert (cue["index"], cue["start_ms"], cue["duration_ms"]) == (index, index * 1000, 500)
        assert cue["source"] == "陆灵" and "lục linh" in cue["translated"].lower(), cue
        assert "term" not in cue["flags"], cue
    other = await agent.cues({"job_id": job["id"], "only": "flagged", "glossary": "陆灵 = Lục Lăng", "limit": 10})
    assert other["flagged"] == 25 and other["range"] == "0-9" and other["next_offset"] == 10
    assert all("term" in cue["flags"] for cue in other["cues"])
    passed("translation_agent with glossary", f"25 cues follow 陆灵 = Lục Linh in {time.monotonic() - started:.1f} s; "
           "another glossary flags all 25 as term")


async def check_downloads(agent, work):
    for platform, url in (
        ("youtube", "Xem thử https://youtu.be/BaW_jenozKc?si=share"),
        ("bilibili", "https://m.bilibili.com/video/BV1bK411W797?p=2"),
        ("douyin", "复制链接 https://www.iesdouyin.com/share/video/123456789/"),
    ):
        found = json.loads(await agent.text("inspect_video", {"url": url}))
        assert found["platform"] == platform
        assert found["options"][0]["id"] == "video-18"
        finished = await agent.done("start_job", {
            "url": url, "download_only": True, "download_option": found["options"][0]["id"],
        })
        assert "cues" not in finished
        with urlopen(artifact(finished, "video.mp4"), timeout=6) as response:
            assert response.read() == (work / "clip.mp4").read_bytes()
    denied = await agent.rejected("inspect_video", {"url": "https://youtu.be/g-bepPPPNE8"})
    assert "502" in denied and "proxy" in denied.lower() and "PRIVATE-FIXTURE" not in denied
    passed("inspect_video and exact-format downloads", "YouTube, Bilibili and Douyin; upstream failure → is_error")


async def slow_download(agent, seconds, wait_s):
    url = f"https://youtu.be/sleep{seconds:02d}sec0"
    found = json.loads(await agent.text("inspect_video", {"url": url}))
    return await agent.status("start_job", {
        "url": url, "download_only": True, "download_option": found["options"][0]["id"], "wait_s": wait_s,
    })


async def check_waiting(agent, log):
    started = time.monotonic()
    pending = await slow_download(agent, 30, 1)
    elapsed = time.monotonic() - started
    assert pending["terminal"] is False and pending["stage"] == "downloading", pending
    assert pending["artifacts"] == [] and 1 <= elapsed < 5, elapsed
    passed("wait_s", f"start_job(wait_s=1) on a 30 s download returned stage={pending['stage']} terminal=false "
           f"after {elapsed:.1f} s")

    # The client abandons the call after 1 s and sends notifications/cancelled.
    started = time.monotonic()
    try:
        await asyncio.wait_for(agent.raw("get_job", {"job_id": pending["id"], "wait_s": 60}), 1)
        raise AssertionError("the job finished too early")
    except TimeoutError:
        pass
    for _ in range(50):
        if f"stopped waiting for job {pending['id']}" in Path(log.name).read_text():
            break
        await asyncio.sleep(0.1)
    else:
        raise AssertionError("the server did not log the cancelled wait")
    still = await agent.status("get_job", {"job_id": pending["id"], "wait_s": 0})
    assert still["stage"] == "downloading" and not still["terminal"], still
    passed("request cancellation", f"notifications/cancelled ended get_job(wait_s=60) after {time.monotonic() - started:.1f} s; "
           "the job kept downloading")

    cancelled = await agent.status("cancel_job", {"job_id": pending["id"]})
    assert cancelled["stage"] == "cancelled" and cancelled["terminal"] and cancelled["artifacts"] == [], cancelled
    again = await agent.status("cancel_job", {"job_id": pending["id"]})
    assert again == cancelled
    assert (await agent.status("get_job", {"job_id": pending["id"]})) == cancelled
    passed("cancel_job", "running download → stage=cancelled terminal=true; repeating the call changes nothing")

    events = []

    async def progress(value, total, message):
        events.append((value, total, message))

    queued = await slow_download(agent, 4, 0)
    assert not queued["terminal"], queued
    finished = await agent.done("get_job", {"job_id": queued["id"], "wait_s": 60}, progress)
    assert artifact(finished, "video.mp4")
    values = [value for value, _, _ in events]
    assert len(events) >= 2 and values == sorted(set(values)), events
    assert events[-1][2] == "done" and events[0][2] in ("queued", "downloading"), events
    passed("progress", "get_job(wait_s=60) reported " + " → ".join(f"{value:g}:{message}" for value, _, message in events))


def legacy_cues_json(address, job):
    """The reply of the previous get_cues tool for the same cues: one JSON object per cue."""
    with urlopen(f"http://{address}/api/jobs/{job}/cues", timeout=10) as response:
        tracks = json.load(response)
    cues = [
        {"index": index, "source": source, "translated": translated}
        for index, (source, translated) in enumerate(zip(tracks["source"], tracks["translated"]))
    ]
    reply = {"cues": cues, "job_id": job, "next_offset": None, "total": len(cues)}
    return json.dumps(reply, ensure_ascii=False, separators=(",", ":"))


async def check_three_calls(agent, work, address, mock_model):
    events = []

    async def progress(value, total, message):
        events.append(message)

    before = len(agent.calls)
    started = time.monotonic()
    # Call 1: translate and wait.
    job = await agent.done("start_job", {
        "media_path": "film.mp4", "caption_path": "film.srt", "source": "zh", "target": TARGET, "wait_s": 300,
    }, progress)
    translated_in = time.monotonic() - started
    assert job["cues"]["total"] == FILM_CUES, job
    # Call 2: read only the cues worth a second look.
    review = await agent.cues({"job_id": job["id"], "only": "flagged", "glossary": HOUSE_GLOSSARY})
    assert review["total"] == FILM_CUES and review["next_offset"] is None
    assert review["flagged"] == len(review["cues"]) >= job["cues"]["flagged"]
    wrong_name = [cue for cue in review["cues"] if "term" in cue["flags"]]
    assert [cue["index"] for cue in wrong_name] == [7, 8, 32, 38], review
    edits = []
    for cue in wrong_name:
        fixed, count = re.subn("thanh long", HOUSE_NAME, cue["translated"], flags=re.IGNORECASE)
        edits.append({"index": cue["index"], "translated": fixed if count else f"{HOUSE_NAME}: {cue['translated']}"})
    # Call 3: save the corrections and export an MKV with a selectable subtitle track.
    saved = await agent.status("save_revision", {
        "job_id": job["id"], "edits": edits, "export": {"mode": "soft"}, "wait_s": 120,
    })
    flow = agent.calls[before:]
    assert flow == ["start_job", "get_cues", "save_revision"], flow
    assert saved["parent_id"] == job["id"] and saved["applied"] == len(edits)
    export = saved["export"]
    assert export["stage"] == "done" and export["parent_id"] == saved["revision_id"], saved
    track = subtitle_track(download(export, "subtitled.mkv", work / "film.mkv"))
    # The AAC encoder delay shifts the container clock by a few milliseconds.
    start, end = (srt_ms(stamp) for stamp in re.search(r"(\S+) --> (\S+)", track).groups())
    assert track.count(" --> ") == FILM_CUES and end - start == 3310 and 0 <= start - 61480 < 50, track[:200]
    assert all(edit["translated"].replace(" ⏎ ", "\n") in track for edit in edits), track
    passed("three-call flow", f"{len(flow)} tool calls ({' → '.join(flow)}) for translate → review → fix → MKV; "
           f"translation took {translated_in:.1f} s with {'the mock model' if mock_model else 'Claude Code'}, "
           f"stages {' → '.join(events)}")

    everything = await agent.text("get_cues", {"job_id": job["id"], "glossary": HOUSE_GLOSSARY})
    page = parse_cues(everything)
    assert page["range"] == f"0-{FILM_CUES - 1}" and len(page["cues"]) == FILM_CUES and page["next_offset"] is None
    assert [cue for cue in page["cues"] if cue["flags"]] == review["cues"]
    first = page["cues"][0]
    assert (first["start_ms"], first["duration_ms"], first["source"]) == (61480, 3310, "明室开国 百废侍兴")
    if mock_model:
        assert all(cue["translated"] == "Bản dịch thử." for cue in page["cues"])
        assert all("dup" in cue["flags"] for cue in page["cues"][1:]) and not page["cues"][0]["flags"]
    else:
        untranslated = [cue for cue in page["cues"] if cue["translated"] in ("", cue["source"])]
        assert not untranslated, untranslated
    legacy = legacy_cues_json(address, job["id"])
    print(f"     get_cues for {FILM_CUES} cues: {len(everything)} characters ({len(everything.encode())} bytes) "
          f"as rows, {len(legacy)} characters ({len(legacy.encode())} bytes) as the previous JSON "
          f"→ {100 - 100 * len(everything) / len(legacy):.0f}% smaller", flush=True)
    print(f"     flagged {review['flagged']}/{FILM_CUES}: "
          + "; ".join(f"#{cue['index']} {','.join(cue['flags'])}" for cue in review["cues"]), flush=True)
    print("     sample rows:", flush=True)
    for row in everything.split("\n")[:1] + everything.split("\n")[7:10]:
        print("       " + row.replace("\t", " ⇥ "), flush=True)

    second = await agent.cues({"job_id": job["id"], "offset": 10, "limit": 5})
    assert second["range"] == "10-14" and second["next_offset"] == 15
    assert [cue["index"] for cue in second["cues"]] == [10, 11, 12, 13, 14]
    assert second["cues"] == page["cues"][10:15]
    found = await agent.cues({"job_id": job["id"], "query": "锦衣卫"})
    assert [cue["index"] for cue in found["cues"]] == [5, 6, 18, 19] and found["range"] == "5-19"
    nothing = await agent.cues({"job_id": job["id"], "query": "không có câu nào như thế"})
    assert nothing["range"] == "none" and nothing["cues"] == [] and nothing["total"] == FILM_CUES
    await agent.rejected("get_cues", {"job_id": job["id"], "limit": 501})
    await agent.rejected("get_cues", {"job_id": job["id"], "glossary": "no separator"})

    revised = await agent.cues({"job_id": saved["revision_id"], "glossary": HOUSE_GLOSSARY})
    assert not [cue for cue in revised["cues"] if "term" in cue["flags"]]
    for edit in edits:
        assert revised["cues"][edit["index"]]["translated"] == edit["translated"]
    assert parse_cues(await agent.text("get_cues", {"job_id": job["id"], "glossary": HOUSE_GLOSSARY})) == page
    passed("get_cues", "paging by offset, query filter, flagged filter and glossary; the revision clears every term "
           "flag and the original job is unchanged")

    listed = (await agent.text("list_jobs", {"limit": 50})).split("\n")
    rows = {row.split("\t")[0]: row.split("\t") for row in listed[1:]}
    assert listed[0] == f"jobs {len(rows)}" and len(rows) >= 3
    assert rows[saved["revision_id"]][2] == job["id"] and rows[job["id"]][2] == "-"
    assert rows[export["id"]][2] == saved["revision_id"] and "subtitled.mkv" in rows[export["id"]][3].split(",")
    assert 0 <= int(rows[job["id"]][1]) < 900
    newest = (await agent.text("list_jobs", {"limit": 1})).split("\n")
    assert newest[0] == "jobs 1" and len(newest) == 2
    passed("list_jobs", f"{len(rows)} finished jobs, newest first, with parent links and artifact names")
    return len(everything), len(legacy), len(flow)


async def check_exports(agent, work, mock_model):
    job = await agent.done("start_job", {
        "media_path": "clip.mp4", "caption_path": "source.srt", "source": "zh", "target": TARGET, "wait_s": 300,
    })
    original = job["id"]
    page = await agent.cues({"job_id": original, "limit": 1})
    first = page["cues"][0]
    assert (first["index"], first["start_ms"], first["duration_ms"], first["source"]) == (0, 100, 800, "你好。")
    assert first["translated"] == "Bản dịch thử." if mock_model else first["translated"]
    assert page["next_offset"] == 1 and page["total"] == 2
    assert (await agent.cues({"job_id": original, "offset": 1}))["next_offset"] is None
    await agent.rejected("save_revision", {"job_id": original, "edits": [{"index": 200, "translated": "Lỗi."}]})
    await agent.rejected("save_revision", {"job_id": original, "edits": []})
    revision = await agent.status("save_revision", {"job_id": original, "edits": [
        {"index": 0, "translated": "Xin chào\ncác bạn."}, {"index": 1, "translated": "Tạm biệt ⏎ nhé."},
    ]})
    assert revision["parent_id"] == original and revision["applied"] == 2 and "export" not in revision
    edited = (await agent.cues({"job_id": revision["revision_id"]}))["cues"]
    assert edited[0] == {**first, "translated": "Xin chào ⏎ các bạn.", "flags": edited[0]["flags"]}
    assert edited[1]["translated"] == "Tạm biệt ⏎ nhé."
    assert (await agent.cues({"job_id": original, "limit": 1}))["cues"][0] == first
    failed = await agent.rejected("save_revision", {
        "job_id": original, "edits": [{"index": 1, "translated": "Tạm biệt."}],
        "export": {"mode": "soft", "cut_bottom_percent": 11},
    })
    assert re.match(r"revision [0-9a-f-]{36} was saved, but its export failed: OpenCreator HTTP 400", failed), failed

    for mode, name in (("soft", "subtitled.mkv"), ("horizontal", "rendered.mp4")):
        export = await agent.done("export_video", {"job_id": revision["revision_id"], "mode": mode, "wait_s": 120})
        assert export["parent_id"] == revision["revision_id"]
        download(export, name, work / name)
    srt = subtitle_track(work / "subtitled.mkv")
    assert "Xin chào\ncác bạn." in srt and "Tạm biệt\nnhé." in srt and "00:00:00,100" in srt, srt
    subprocess.run(["ffprobe", "-v", "error", work / "rendered.mp4"], check=True)

    for audio in ({"dub": True}, {"keep_background": True}):
        export = await agent.done("export_video", {"job_id": revision["revision_id"], "mode": "soft", **audio})
        names = {item["name"] for item in export["artifacts"]}
        assert "dubbed.mp3" in names and "dubbed-mix.m4a" not in names
        codec = subprocess.check_output([
            "ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries",
            "stream=codec_name", "-of", "default=nw=1:nk=1", download(export, "subtitled.mkv", work / "dubbed.mkv"),
        ]).decode().strip()
        assert codec == "mp3", codec

    export = await agent.done("export_video", {
        "job_id": revision["revision_id"], "mode": "horizontal", "segment": {"start_ms": 1500, "end_ms": 2500},
    })
    exported = (await agent.cues({"job_id": export["id"]}))["cues"][0]
    assert (exported["start_ms"], exported["duration_ms"], exported["translated"]) == (0, 500, ""), exported

    for mode, crop in (("soft", 11), ("horizontal", 31)):
        await agent.rejected("export_video", {
            "job_id": revision["revision_id"], "mode": mode, "cut_bottom_percent": crop,
        })
    cropped = await agent.done("export_video", {
        "job_id": revision["revision_id"], "mode": "horizontal", "cut_bottom_percent": 11,
    })
    cropped_path = download(cropped, "rendered.mp4", work / "cropped.mp4")
    dimensions = subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=width,height", "-of", "csv=p=0:s=x", cropped_path,
    ]).decode().strip()
    assert dimensions == "284x160", dimensions
    pixels = subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", cropped_path, "-frames:v", "1",
        "-pix_fmt", "rgb24", "-f", "rawvideo", "-",
    ])
    assert len(pixels) == 284 * 160 * 3
    assert max(pixels[::3]) < 150, "red marker from the cropped strip survived"
    passed("save_revision and export_video", "revision keeps timings, soft MKV, horizontal MP4, dubbing, "
           "segment and bottom crop; a failed export still reports the saved revision")


async def exercise(binary, work, address, mock_model):
    await check_negotiation(binary, address)
    with tempfile.NamedTemporaryFile("w+", prefix="opencreator-mcp-", suffix=".log") as log:
        async with connect(binary, work, address, log, modern=False) as agent:
            await check_session(agent, modern=False)
            await check_waiting(agent, log)
        # Each session also probes one unknown tool outside the agent.
        expected = len(agent.calls) + 2
        async with connect(binary, work, address, log, modern=True) as agent:
            await check_session(agent, modern=True)
            await check_inputs(agent)
            await check_waiting(agent, log)
            await check_downloads(agent, work)
            measured = await check_three_calls(agent, work, address, mock_model)
            await check_agent_translation(agent, work)
            await check_exports(agent, work, mock_model)
        log.seek(0)
        lines = log.read().splitlines()
        assert all(line.startswith("MCP ") for line in lines), lines
        calls = [line for line in lines if re.fullmatch(r"MCP [\w ]+: (ok|tool error|protocol error) in \d+ ms", line)]
        assert len(calls) == expected + len(agent.calls), (len(calls), expected + len(agent.calls))
        passed("diagnostics", f"{len(lines)} stderr lines ({len(calls)} tool calls logged); stdout carried only JSON-RPC")
    return measured


def film_cues():
    source = FILM if FILM.exists() else FILM_FALLBACK
    blocks = source.read_text(encoding="utf-8-sig").replace("\r\n", "\n").strip().split("\n\n")
    assert len(blocks) >= FILM_CUES, source
    return "\n\n".join(blocks[:FILM_CUES]) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    parser.add_argument("--mock-model", action="store_true",
                        help="translate with a local canned model instead of the Claude Code CLI")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not args.mock_model and not shutil.which(os.environ.get("OPENCREATOR_CLAUDE_BIN", "claude")):
        parser.error("the claude CLI is not installed; pass --mock-model to check the protocol only")
    with tempfile.TemporaryDirectory(prefix="opencreator-mcp-") as directory:
        root = Path(directory)
        uploads = root / "uploads"
        uploads.mkdir()
        (uploads / "source.srt").write_text(
            "1\n00:00:00,100 --> 00:00:00,900\n你好。\n\n"
            "2\n00:00:01,000 --> 00:00:02,800\n再见。\n", encoding="utf-8",
        )
        (uploads / "film.srt").write_text(film_cues(), encoding="utf-8")
        outside = root / "outside.srt"
        outside.write_text("outside upload scope", encoding="utf-8")
        (uploads / "outside-link.srt").symlink_to(outside)
        subprocess.run([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=320x180:d=2",
            "-vf", "drawbox=x=0:y=162:w=iw:h=18:color=red:t=fill",
            "-c:v", "libx264", uploads / "clip.mp4",
        ], check=True)
        # Seven and a half minutes of test pattern and tone, enough to cover the forty film cues.
        subprocess.run([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x180:r=5:d=450",
            "-f", "lavfi", "-i", "sine=frequency=440:d=450", "-c:v", "libx264", "-preset", "ultrafast",
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "32k", "-shortest", uploads / "film.mp4",
        ], check=True)
        downloader = root / "mock-yt-dlp"
        downloader.write_text(f"#!{sys.executable}\n" + """import json, pathlib, re, shutil, sys, time
from urllib.parse import urlsplit

args = sys.argv[1:]
url = urlsplit(args[-1])
if url.hostname == "www.youtube.com" and "g-bepPPPNE8" in url.query:
    print("ERROR: ProxyError: Tunnel connection failed: 403 Forbidden PRIVATE-FIXTURE", file=sys.stderr)
    sys.exit(1)
if url.hostname == "www.bilibili.com":
    assert url.query == "p=2"
    if "--simulate" not in args:
        assert args[args.index("--http-chunk-size") + 1] == "1M"
if url.hostname == "www.douyin.com":
    assert url.path == "/video/123456789"
    cookie = pathlib.Path(args[args.index("--cookies") + 1])
    assert cookie.name != "cookies.txt" and cookie.read_text().startswith("# Netscape HTTP Cookie File")
if "--simulate" in args:
    print(json.dumps({"id": "fixture", "title": "Format fixture", "formats": [{
        "format_id": "18", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "width": 320, "height": 180
    }]}))
else:
    assert args[args.index("--format") + 1] == "18"
    if slow := re.search(r"v=sleep(\\d\\d)sec0", url.query):
        time.sleep(int(slow[1]))
    dest = pathlib.Path(args[args.index("--paths") + 1]) / "source.mp4"
    shutil.copyfile(pathlib.Path(__file__).parent / "uploads" / "clip.mp4", dest)
    print(dest)
""")
        downloader.chmod(0o700)
        cookies = root / "cookies.txt"
        cookies.write_text("# Netscape HTTP Cookie File\n")
        started = time.monotonic()
        with service(binary, root / "data", downloader, cookies, args.mock_model) as address:
            rows, legacy, calls = asyncio.run(asyncio.wait_for(
                exercise(binary, uploads, address, args.mock_model), timeout=900,
            ))
    print(f"MCP checks passed in {time.monotonic() - started:.0f} s with "
          f"{'the mock model' if args.mock_model else 'real Claude Code translations'}: "
          f"{calls} tool calls for translate → review → fix → MKV, get_cues {rows} vs {legacy} characters.")


if __name__ == "__main__":
    main()
