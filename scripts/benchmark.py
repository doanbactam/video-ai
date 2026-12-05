#!/usr/bin/env python3
"""Measure the Rust subtitle pipeline and optionally compare the upstream Go CLI."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile
import time


SAMPLE = "https://www.youtube.com/watch?v=g-bepPPPNE8"
SRT_TIMESTAMP = r"\d{2,}:\d{2}:\d{2},\d{3}"
SRT_TIMING = re.compile(rf"^{SRT_TIMESTAMP}\s+-->\s+({SRT_TIMESTAMP})\s*$")
UNTRANSLATED = ("[Untranslated] ", "[待翻译] ", "[待翻譯] ", "[未翻訳] ")


def arguments():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog=(
            "Use the same provider endpoints, models, media dependencies and host for both CLIs. "
            "Both must produce valid source and translated SRTs. Review subtitle coverage and "
            "translation quality before interpreting the workflow speedup. Upstream also produces "
            "bilingual and portrait-oriented tracks. The first run and repeated runs share the host's caches."
        ),
    )
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    parser.add_argument("--input", default=SAMPLE, help="YouTube URL or local video")
    parser.add_argument("--source", help="source language code, automatically detected by default")
    parser.add_argument("--target", default="vi", help="target language code (default vi)")
    parser.add_argument("--captions", type=Path, help="reuse this source SRT with both CLIs")
    parser.add_argument("--baseline", type=Path, help="path to the upstream krillinai-cli binary")
    parser.add_argument("--baseline-cwd", type=Path, help="upstream directory containing config/config.toml")
    parser.add_argument("--runs", type=int, default=4, help="total runs per CLI (default 4)")
    parser.add_argument("--timeout", type=int, default=1800, help="seconds allowed per run")
    args = parser.parse_args()
    if args.runs < 1 or args.timeout < 1:
        parser.error("--runs and --timeout must be positive")
    if (args.baseline is None) != (args.baseline_cwd is None):
        parser.error("--baseline and --baseline-cwd must be used together")
    if args.baseline_cwd and not (args.baseline_cwd / "config/config.toml").is_file():
        parser.error("--baseline-cwd must contain config/config.toml")
    if args.captions:
        args.captions = args.captions.resolve()
        if args.captions.suffix.lower() != ".srt" or not args.captions.is_file():
            parser.error("--captions must be an existing SRT file")
    args.remote = args.input.startswith(("https://", "http://"))
    if not args.remote:
        source_path = Path(args.input).resolve()
        if not source_path.is_file():
            parser.error("--input must be an existing local video or a YouTube URL")
        args.input = str(source_path)
    args.binary = args.binary.resolve()
    if args.baseline:
        args.baseline = args.baseline.resolve()
    for executable in (args.binary, args.baseline):
        if executable is not None and not executable.is_file():
            parser.error(f"binary does not exist: {executable}")
    return args


def run_command(command, cwd, timeout):
    start = time.perf_counter()
    result = subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    elapsed_ms = (time.perf_counter() - start) * 1000
    document = {}
    try:
        document = json.loads(result.stdout)
    except json.JSONDecodeError:
        for line in reversed(result.stdout.splitlines()):
            try:
                document = json.loads(line)
                break
            except json.JSONDecodeError:
                continue
    if result.returncode != 0:
        error = document.get("error", {}) if isinstance(document, dict) else {}
        detail = error.get("message") if isinstance(error, dict) else error
        detail = detail or result.stderr.strip()[-1200:] or "no diagnostic output"
        raise RuntimeError(f"{Path(command[0]).name} exited {result.returncode}: {detail}")
    if not isinstance(document, dict) or not document:
        raise RuntimeError(f"{Path(command[0]).name} did not return a JSON result")
    return elapsed_ms, document


def inspect_srt(path, translated=False):
    text = path.read_text(encoding="utf-8-sig")
    last_ends = []
    for block in re.split(r"\n\s*\n", text.strip()):
        lines = block.splitlines()
        timing_index = int(bool(lines and lines[0].strip().isdigit()))
        if len(lines) <= timing_index + 1 or not any(line.strip() for line in lines[timing_index + 1:]):
            raise RuntimeError(f"invalid subtitle cue in {path.name}")
        timing = SRT_TIMING.match(lines[timing_index].strip())
        if not timing:
            raise RuntimeError(f"invalid subtitle timestamp in {path.name}")
        if translated and any(line.lstrip().startswith(UNTRANSLATED) for line in lines[timing_index + 1:]):
            raise RuntimeError(f"untranslated cue in {path.name}")
        last_ends.append(timing[1])
    return {"cues": len(last_ends), "last_end": max(last_ends, key=lambda value: (len(value), value))}


def measure(args, engine, output):
    if engine == "rust":
        command = [args.binary, "run", "--input", args.input, "--target", args.target, "--output", output]
        if args.source:
            command.extend(["--source", args.source])
        if args.captions:
            command.extend(["--captions", args.captions])
        elapsed_ms, response = run_command(command, None, args.timeout)
        timings = response.get("timings_ms")
        if not isinstance(timings, dict) or not timings or any(
            type(value) not in (int, float) or not math.isfinite(value) or value < 0
            for value in timings.values()
        ):
            raise RuntimeError("invalid Rust timings_ms in CLI result")
        source, target = output / "source.srt", output / "translated.srt"
        videos = output.glob("video.*")
    else:
        command = [
            args.baseline, "subtitle", args.input, "--workdir", output, "--origin-lang",
            args.source or "auto", "--target-lang", args.target, "--caption-source", "whisper",
        ]
        if args.remote:
            command.append("--prepare-video")
        if args.captions:
            command.extend(["--input-srt", args.captions])
        elapsed_ms, response = run_command(command, args.baseline_cwd, args.timeout)
        if response.get("ok") is not True:
            raise RuntimeError("upstream CLI did not report success")
        if response.get("failed_indexes"):
            raise RuntimeError("upstream CLI reported incomplete translation")
        timings = {}
        files = response.get("outputs", {})
        source = output / files.get("origin_srt", "origin_language_srt.srt")
        target = output / files.get("target_srt", "target_language_srt.srt")
        videos = [output / files.get("origin_video", "origin_video.mp4")]
    result = {
        "wall_ms": round(elapsed_ms, 3),
        "timings_ms": timings,
        "source_srt": inspect_srt(source),
        "translated_srt": inspect_srt(target, translated=True),
    }
    if args.remote:
        video = next((path for path in videos if path.is_file() and path.stat().st_size), None)
        if video is None:
            raise RuntimeError(f"{engine} CLI did not produce a nonempty original video")
        result["original_video_bytes"] = video.stat().st_size
    return result


def summarize(samples):
    repeated = samples[1:]
    stage_names = []
    if repeated:
        stage_names = sorted(set.intersection(*(set(sample["timings_ms"]) for sample in repeated)))
    return {
        "first_wall_ms": samples[0]["wall_ms"],
        "repeated_median_wall_ms": statistics.median(sample["wall_ms"] for sample in repeated) if repeated else None,
        "repeated_median_timings_ms": {
            stage: statistics.median(sample["timings_ms"][stage] for sample in repeated) for stage in stage_names
        },
        "runs": samples,
    }


def sha256(path):
    with path.open("rb") as source:
        digest = hashlib.sha256()
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
        return digest.hexdigest()


def main():
    args = arguments()
    samples = {"rust": []}
    if args.baseline:
        samples["upstream"] = []
    try:
        with tempfile.TemporaryDirectory(prefix="opencreator-benchmark-") as root:
            for index in range(args.runs):
                order = list(samples) if index % 2 == 0 else list(reversed(samples))
                for engine in order:
                    print(f"{engine} run {index + 1}/{args.runs}", file=sys.stderr, flush=True)
                    output = Path(root) / f"{engine}-{index + 1}"
                    samples[engine].append(measure(args, engine, output))
    except (OSError, RuntimeError, subprocess.TimeoutExpired, UnicodeDecodeError) as error:
        print(f"Benchmark stopped: {error}", file=sys.stderr)
        return 1
    report = {engine: summarize(runs) for engine, runs in samples.items()}
    report["workflow"] = "import_srt" if args.captions else "transcribe"
    report["includes_download"] = args.remote
    report["source_language"] = args.source or "auto"
    report["target_language"] = args.target
    report["rust"]["binary_sha256"] = sha256(args.binary)
    if args.baseline:
        report["upstream"]["binary_sha256"] = sha256(args.baseline)
        comparison = "repeated_median_wall_ms" if args.runs > 1 else "first_wall_ms"
        ratio = report["upstream"][comparison] / report["rust"][comparison]
        report["observed_wall_time_ratio"] = {"metric": comparison, "upstream_over_rust": round(ratio, 3)}
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
