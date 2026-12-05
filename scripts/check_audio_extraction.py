#!/usr/bin/env python3
"""Compare the local ASR WAV input with the equivalent FFmpeg extraction."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
import wave


SPEECH_PROBE = '''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import runpy
import sys

inspect = runpy.run_path(os.environ["OPENCREATOR_BENCHMARK_SCRIPT"])["inspect_pcm"]
args = sys.argv[1:]
input_path = Path(args[args.index("--file") + 1])
Path(os.environ["OPENCREATOR_BENCHMARK_CAPTURE"]).write_text(json.dumps(inspect(input_path)))
output = Path(args[args.index("--output-file") + 1] + ".srt")
output.write_text("1\\n00:00:00,000 --> 00:00:00,500\\nBenchmark transcript stub.\\n\\n")
'''


def inspect_pcm(path):
    digest = hashlib.sha256()
    with wave.open(str(path), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (1, 2, 16_000):
            raise ValueError(f"expected mono PCM S16LE at 16 kHz: {path.name}")
        frames = audio.getnframes()
        payload_bytes = 0
        for chunk in iter(lambda: audio.readframes(262_144), b""):
            digest.update(chunk)
            payload_bytes += len(chunk)
        if frames < 8_000 or payload_bytes != frames * 2:
            raise ValueError(f"expected at least 0.5 seconds of complete PCM: {path.name}")
    return {"frames": frames, "sha256": digest.hexdigest()}


def run(command, timeout, env=None):
    start = time.perf_counter_ns()
    process = subprocess.run(command, timeout=timeout, env=env, capture_output=True, text=True)
    duration_ms = (time.perf_counter_ns() - start) / 1_000_000
    if process.returncode:
        raise RuntimeError(f"{Path(command[0]).name}: {process.stderr.strip()[-1200:]}")
    return duration_ms, process.stdout


def summarize(times):
    repeated = times[1:]
    return {
        "first_ms": round(times[0], 3),
        "repeat_median_ms": round(statistics.median(repeated), 3),
        "repeat_min_ms": round(min(repeated), 3),
        "repeat_max_ms": round(max(repeated), 3),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=Path, required=True, help="a 16 kHz mono S16LE WAV file")
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    parser.add_argument("--runs", type=int, default=8)
    parser.add_argument("--timeout", type=int, default=90, help="seconds allowed per CLI invocation")
    args = parser.parse_args()
    if args.runs < 2 or args.timeout < 1:
        parser.error("use at least two runs and a positive timeout")
    source, binary = args.input.resolve(), args.binary.resolve()
    try:
        expected = inspect_pcm(source)
        times = {"rust_extracting": [], "ffmpeg_reference": []}
        with tempfile.TemporaryDirectory(prefix="opencreator-extract-") as directory:
            root = Path(directory)
            whisper = root / "whisper-probe"
            whisper.write_text(SPEECH_PROBE)
            whisper.chmod(0o700)
            model = root / "fixture-model"
            model.touch()
            capture = root / "captured-audio.json"
            env = os.environ.copy()
            env.update(
                ASR_ENGINE="whisper-cli",
                ASR_WHISPER_BIN=str(whisper),
                ASR_WHISPER_MODEL=str(model),
                OPENCREATOR_BENCHMARK_SCRIPT=str(Path(__file__).resolve()),
                OPENCREATOR_BENCHMARK_CAPTURE=str(capture),
            )
            for index in range(args.runs):
                engines = list(times) if index % 2 == 0 else list(reversed(times))
                for engine in engines:
                    if engine == "rust_extracting":
                        if capture.exists():
                            capture.unlink()
                        _, body = run([
                            binary, "run", "--input", source, "--caption-source", "whisper",
                            "--source", "en", "--output", root / f"rust-{index}",
                        ], args.timeout, env)
                        result = json.loads(body)
                        duration_ms = result["timings_ms"]["extracting"]
                        actual = json.loads(capture.read_text())
                    else:
                        output = root / f"reference-{index}.wav"
                        duration_ms, _ = run([
                            "ffmpeg", "-hide_banner", "-nostdin", "-loglevel", "error",
                            "-protocol_whitelist", "file", "-f", "wav", "-i", source,
                            "-map", "0:a:0", "-af", "aresample=async=1:first_pts=0",
                            "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "wav", output,
                        ], args.timeout)
                        actual = inspect_pcm(output)
                        output.unlink()
                    if actual != expected:
                        raise RuntimeError(f"{engine} changed the PCM samples or frame count")
                    times[engine].append(duration_ms)
    except (OSError, RuntimeError, ValueError, wave.Error, subprocess.TimeoutExpired) as error:
        print(f"Audio extraction check failed: {error}", file=sys.stderr)
        return 1
    print(json.dumps({
        "duration_seconds": expected["frames"] / 16_000,
        "matched_pcm": expected,
        "runs_per_path": args.runs,
        **{engine: summarize(samples) for engine, samples in times.items()},
    }, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
