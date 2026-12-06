#!/usr/bin/env python3
"""Check the MCP flow with the official Python MCP client and real FFmpeg."""
import argparse
import asyncio
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
from threading import Thread
from urllib.request import urlopen
import wave

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client


class ModelHandler(BaseHTTPRequestHandler):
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
        prompt = json.loads(request["messages"][-1]["content"])
        assert prompt["target_language"] == "vi"
        if "subtitle_excerpts" in prompt:
            assert prompt["source_language"] == "zh"
            assert prompt["user_glossary"] == [{"source": "陆灵", "target": "Lục Linh"}]
            payload = {"terms": [{"source": "陆灵", "target": "Wrong proposed name"}]}
        elif "before" in prompt:
            assert prompt["source_language"] == "zh"
            assert prompt["glossary"] == [{"source": "陆灵", "target": "Lục Linh"}]
            assert prompt["before"] or prompt["after"]
            assert all(cue["duration_ms"] == 500 for cue in prompt["cues"])
            if "draft" in prompt:
                assert [entry["text"] for entry in prompt["draft"]] == ["Bản nháp."] * len(prompt["cues"])
                translated = "Lục Linh."
            else:
                translated = "Bản nháp."
            payload = {"translations": [
                {"id": cue["id"], "text": translated} for cue in reversed(prompt["cues"])
            ]}
        else:
            payload = {"translations": [
                {"id": cue["id"], "text": "Bản dịch thử."} for cue in prompt["cues"]
            ]}
        response = json.dumps({"choices": [{"message": {"content": json.dumps(payload)}, "finish_reason": "stop"}]}).encode()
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
def service(binary, data, downloader, cookies):
    with ThreadingHTTPServer(("127.0.0.1", 0), ModelHandler) as model:
        Thread(target=model.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{model.server_port}/v1"
        env = dict(os.environ, TRANSLATION_BASE_URL=url, TTS_BASE_URL=url,
                   TRANSLATION_API_KEY="", TTS_API_KEY="", ASR_ENGINE="openai",
                   OPENCREATOR_YTDLP_PATH=str(downloader), OPENCREATOR_YTDLP_COOKIES_DOUYIN=str(cookies))
        env["NO_PROXY"] = ",".join(filter(None, [env.get("NO_PROXY"), "127.0.0.1"]))
        env["no_proxy"] = env["NO_PROXY"]
        with subprocess.Popen(
            [binary, "serve", "--bind", "127.0.0.1:0", "--data", data],
            env=env, stderr=subprocess.PIPE, text=True,
        ) as process:
            try:
                for line in process.stderr:
                    if match := re.fullmatch(r"Listening on http://(127\.0\.0\.1:\d+)\n", line):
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


async def exercise(binary, work, address):
    params = StdioServerParameters(command=str(binary), args=[
        "mcp", "--server", address, "--input-dir", str(work),
    ])
    async with stdio_client(params) as (reader, writer):
        async with ClientSession(reader, writer) as session:
            init = await session.initialize()
            assert init.serverInfo.name == "opencreator"
            tools = {tool.name for tool in (await session.list_tools()).tools}
            assert tools == {"start_job", "inspect_video", "get_job", "get_cues", "save_revision", "export_video"}

            async def call(name, args, rejected=False):
                result = await session.call_tool(name, args)
                assert bool(result.isError) == rejected, result
                text = result.content[0].text
                return text if rejected else json.loads(text)

            async def wait(job):
                for _ in range(100):
                    result = await call("get_job", {"job_id": job})
                    if result["stage"] in ("done", "failed", "cancelled"):
                        assert result["stage"] == "done", result
                        return result
                    await asyncio.sleep(0.05)
                raise TimeoutError(job)

            for path in ("../outside.srt", "outside-link.srt"):
                await call("start_job", {"caption_path": path}, rejected=True)

            for fields in (
                {"translation_agent": True},
                {"target": "vi", "glossary": "陆灵 = Lục Linh"},
                {"target": "vi", "translation_agent": True, "glossary": "陆灵"},
            ):
                await call("start_job", {"caption_path": "source.srt", **fields}, rejected=True)

            # Twenty-five cues force a second batch with preceding context.
            (work / "agent.srt").write_text("\n".join(
                f"{index + 1}\n00:00:{index:02d},000 --> 00:00:{index:02d},500\n陆灵\n"
                for index in range(25)
            ), encoding="utf-8")
            queued = await call("start_job", {
                "caption_path": "agent.srt", "source": "zh", "target": "vi",
                "translation_agent": True, "glossary": "陆灵 = Lục Linh",
            })
            reviewed_job = await wait(queued["id"])
            reviewed = await call("get_cues", {"job_id": reviewed_job["id"]})
            assert len(reviewed["cues"]) == 25
            for index, cue in enumerate(reviewed["cues"]):
                assert cue["translated"] == {
                    "start_ms": index * 1000, "end_ms": index * 1000 + 500, "text": "Lục Linh.",
                }

            for platform, url in (
                ("youtube", "Xem thử https://youtu.be/BaW_jenozKc?si=share"),
                ("bilibili", "https://m.bilibili.com/video/BV1bK411W797?p=2"),
                ("douyin", "复制链接 https://www.iesdouyin.com/share/video/123456789/"),
            ):
                found = await call("inspect_video", {"url": url})
                assert found["platform"] == platform
                assert found["options"][0]["id"] == "video-18"
                queued = await call("start_job", {
                    "url": url, "download_only": True, "download_option": found["options"][0]["id"],
                })
                download = await wait(queued["id"])
                attachment = next(item for item in download["artifacts"] if item["name"] == "video.mp4")
                with urlopen(attachment["download_url"], timeout=6) as response:
                    assert response.read() == (work / "clip.mp4").read_bytes()

            denied = await call("inspect_video", {"url": "https://youtu.be/g-bepPPPNE8"}, rejected=True)
            assert "502" in denied and "proxy" in denied.lower() and "PRIVATE-FIXTURE" not in denied

            initial = await call("start_job", {
                "media_path": "clip.mp4", "caption_path": "source.srt", "source": "zh", "target": "vi",
            })
            original = initial["id"]
            await wait(original)
            result = await call("get_cues", {"job_id": original, "limit": 1})
            first = result["cues"][0]
            assert first["source"]["text"] == "你好。" and first["translated"]["text"] == "Bản dịch thử."
            assert result["next_offset"] == 1
            assert (await call("get_cues", {"job_id": original, "offset": 1}))["next_offset"] is None
            await call("save_revision", {"job_id": original, "edits": [{"index": 200, "translated": "Lỗi."}]}, rejected=True)
            revision = await call("save_revision", {
                "job_id": original, "edits": [{"index": 0, "translated": "Xin chào."}],
            })
            assert revision["parent_id"] == original
            edited = (await call("get_cues", {"job_id": revision["id"]}))["cues"][0]
            assert edited["translated"]["start_ms"] == first["translated"]["start_ms"]
            assert edited["translated"]["end_ms"] == first["translated"]["end_ms"]
            assert edited["translated"]["text"] == "Xin chào."
            assert (await call("get_cues", {"job_id": original}))["cues"][0] == first
            for mode, name in (("soft", "subtitled.mkv"), ("horizontal", "rendered.mp4")):
                queued = await call("export_video", {"job_id": revision["id"], "mode": mode})
                export = await wait(queued["id"])
                assert export["parent_id"] == revision["id"]
                artifact = next(item for item in export["artifacts"] if item["name"] == name)
                with urlopen(artifact["download_url"], timeout=6) as response:
                    (work / name).write_bytes(response.read())
            srt = subprocess.check_output([
                "ffmpeg", "-v", "error", "-i", work / "subtitled.mkv", "-map", "0:s:0", "-f", "srt", "-",
            ]).decode()
            assert "Xin chào." in srt and "00:00:00,100" in srt
            subprocess.run(["ffprobe", "-v", "error", work / "rendered.mp4"], check=True)

            for audio in ({"dub": True}, {"keep_background": True}):
                queued = await call("export_video", {"job_id": revision["id"], "mode": "soft", **audio})
                export = await wait(queued["id"])
                artifacts = {item["name"]: item for item in export["artifacts"]}
                assert "dubbed.mp3" in artifacts and "dubbed-mix.m4a" not in artifacts
                with urlopen(artifacts["subtitled.mkv"]["download_url"], timeout=6) as response:
                    (work / "dubbed.mkv").write_bytes(response.read())
                codec = subprocess.check_output([
                    "ffprobe", "-v", "error", "-select_streams", "a:0", "-show_entries",
                    "stream=codec_name", "-of", "default=nw=1:nk=1", work / "dubbed.mkv",
                ]).decode().strip()
                assert codec == "mp3", codec

            queued = await call("export_video", {
                "job_id": revision["id"], "mode": "horizontal",
                "segment": {"start_ms": 1500, "end_ms": 2500},
            })
            export = await wait(queued["id"])
            exported_cue = (await call("get_cues", {"job_id": export["id"]}))["cues"][0]["source"]
            assert exported_cue["start_ms"] == 0 and exported_cue["end_ms"] == 500, exported_cue

            for mode, crop in (("soft", 11), ("horizontal", 31)):
                await call("export_video", {
                    "job_id": revision["id"], "mode": mode, "cut_bottom_percent": crop,
                }, rejected=True)
            queued = await call("export_video", {
                "job_id": revision["id"], "mode": "horizontal", "cut_bottom_percent": 11,
            })
            cropped = await wait(queued["id"])
            artifact = next(item for item in cropped["artifacts"] if item["name"] == "rendered.mp4")
            cropped_path = work / "cropped.mp4"
            with urlopen(artifact["download_url"], timeout=6) as response:
                cropped_path.write_bytes(response.read())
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="opencreator-mcp-") as directory:
        root = Path(directory)
        uploads = root / "uploads"
        uploads.mkdir()
        (uploads / "source.srt").write_text(
            "1\n00:00:00,100 --> 00:00:00,900\n你好。\n\n"
            "2\n00:00:01,000 --> 00:00:02,800\n再见。\n", encoding="utf-8",
        )
        outside = root / "outside.srt"
        outside.write_text("outside upload scope", encoding="utf-8")
        (uploads / "outside-link.srt").symlink_to(outside)
        subprocess.run([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=320x180:d=2",
            "-vf", "drawbox=x=0:y=162:w=iw:h=18:color=red:t=fill",
            "-c:v", "libx264", uploads / "clip.mp4",
        ], check=True)
        downloader = root / "mock-yt-dlp"
        downloader.write_text(f"#!{sys.executable}\n" + """import json, pathlib, shutil, sys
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
    dest = pathlib.Path(args[args.index("--paths") + 1]) / "source.mp4"
    shutil.copyfile(pathlib.Path(__file__).parent / "uploads" / "clip.mp4", dest)
    print(dest)
""")
        downloader.chmod(0o700)
        cookies = root / "cookies.txt"
        cookies.write_text("# Netscape HTTP Cookie File\n")
        with service(binary, root / "data", downloader, cookies) as address:
            asyncio.run(asyncio.wait_for(exercise(binary, uploads, address), timeout=45))
    print("MCP download inspection and exact-format downloads on three platforms, upload, translation, revision, dubbing and video exports passed.")


if __name__ == "__main__":
    main()
