#!/usr/bin/env python3
"""Measure Rust subtitle and render workflows against the upstream Go CLI."""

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
            "Review subtitle coverage and translation quality before interpreting a speed ratio. "
            "Render mode verifies stream properties and reports decoded SHA-256 hashes. "
            "All runs share the host's caches."
        ),
    )
    parser.add_argument("--binary", type=Path, default=Path("target/release/opencreator"))
    parser.add_argument("--input", default=SAMPLE, help="YouTube URL or local video")
    parser.add_argument("--source", help="source language code, automatically detected by default")
    parser.add_argument("--target", default="vi", help="target language code (default vi)")
    parser.add_argument("--captions", type=Path, help="reuse this source SRT with both CLIs")
    workflow = parser.add_mutually_exclusive_group()
    workflow.add_argument("--source-only", action="store_true", help="skip translation")
    workflow.add_argument("--render", choices=("horizontal", "vertical"), help="burn a local SRT into a local video")
    parser.add_argument("--rust-preset", choices=("ultra-fast", "very-fast", "fast", "medium", "slow"), help="override the Rust render preset (default fast)")
    parser.add_argument("--rust-crf", type=int, help="override the Rust render CRF (default 23)")
    parser.add_argument("--baseline", type=Path, help="path to the upstream krillinai-cli binary")
    parser.add_argument("--baseline-cwd", type=Path, help="upstream directory containing config/config.toml")
    parser.add_argument("--require-matching-output", action="store_true", help="require identical SRT text or decoded render streams")
    parser.add_argument("--runs", type=int, default=4, help="total runs per CLI (default 4)")
    parser.add_argument("--timeout", type=int, default=1800, help="seconds allowed per run")
    args = parser.parse_args()
    if args.runs < 1 or args.timeout < 1:
        parser.error("--runs and --timeout must be positive")
    if (args.baseline is None) != (args.baseline_cwd is None):
        parser.error("--baseline and --baseline-cwd must be used together")
    if args.require_matching_output and args.baseline is None:
        parser.error("--require-matching-output requires --baseline and --baseline-cwd")
    if args.baseline_cwd and not (args.baseline_cwd / "config/config.toml").is_file():
        parser.error("--baseline-cwd must contain config/config.toml")
    if args.captions:
        args.captions = args.captions.resolve()
        if args.captions.suffix.lower() != ".srt" or not args.captions.is_file():
            parser.error("--captions must be an existing SRT file")
    args.remote = args.input.startswith(("https://", "http://"))
    if args.render and (args.remote or not args.captions):
        parser.error("--render requires a local --input and --captions")
    if not args.render and (args.rust_preset or args.rust_crf is not None):
        parser.error("--rust-preset and --rust-crf require --render")
    if args.rust_crf is not None and not 0 <= args.rust_crf <= 51:
        parser.error("--rust-crf must be between 0 and 51")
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


def run_command(command, cwd, timeout, expect_json=True):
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
    if expect_json and (not isinstance(document, dict) or not document):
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
    return {
        "cues": len(last_ends),
        "last_end": max(last_ends, key=lambda value: (len(value), value)),
        "text_sha256": hashlib.sha256(text.strip().encode()).hexdigest(),
    }


def measure(args, engine, output):
    if engine == "rust":
        command = [args.binary, "run", "--input", args.input, "--output", output]
        if not args.source_only:
            command.extend(["--target", args.target])
        if args.source:
            command.extend(["--source", args.source])
        if args.captions:
            command.extend(["--captions", args.captions])
        else:
            command.extend(["--caption-source", "whisper"])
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
        if args.source_only:
            command.append("--source-only")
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
    }
    if not args.source_only:
        result["translated_srt"] = inspect_srt(target, translated=True)
    if args.remote:
        video = next((path for path in videos if path.is_file() and path.stat().st_size), None)
        if video is None:
            raise RuntimeError(f"{engine} CLI did not produce a nonempty original video")
        result["original_video_bytes"] = video.stat().st_size
    return result


def measure_render(args, engine, output):
    if engine == "rust":
        output.mkdir()
        video = output / "rendered.mp4"
        command = [
            args.binary, "render", "--input", args.input, "--captions", args.captions,
            "--layout", args.render, "--output", video, "--preset", args.rust_preset or "fast",
            "--crf", str(23 if args.rust_crf is None else args.rust_crf),
        ]
        elapsed_ms, _ = run_command(command, None, args.timeout, expect_json=False)
        timings = {}
    else:
        command = [
            args.baseline, f"render-{args.render}", "--workdir", output, "--video", args.input,
            "--subtitle", args.captions, "--line-mode", "target-only",
        ]
        elapsed_ms, response = run_command(command, args.baseline_cwd, args.timeout)
        if response.get("ok") is not True:
            raise RuntimeError("upstream CLI did not report success")
        video = output / response["outputs"][f"{args.render}_video"]
        timings = {}

    entries = (
        "stream=codec_type,codec_name,width,height,pix_fmt,avg_frame_rate,sample_rate,channels,nb_frames"
        ":format=duration"
    )
    _, probe = run_command(["ffprobe", "-v", "error", "-show_entries", entries, "-of", "json", video], None, args.timeout)
    streams = probe.get("streams", [])
    if len(streams) not in (1, 2) or [stream["codec_name"] for stream in streams] not in (["h264"], ["h264", "aac"]):
        raise RuntimeError(f"{engine} rendered MP4 has unexpected streams")
    duration = float(probe["format"]["duration"])
    if not math.isfinite(duration) or duration <= 0:
        raise RuntimeError(f"{engine} rendered MP4 has invalid duration")
    digest = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", video, "-map", "0:v:0", "-map", "0:a:0?",
         "-f", "streamhash", "-hash", "sha256", "-"],
        capture_output=True, text=True, check=True, timeout=args.timeout,
    )
    return {
        "wall_ms": round(elapsed_ms, 3),
        "timings_ms": timings,
        "video": {
            "duration_seconds": duration,
            "streams": streams,
            "bytes": video.stat().st_size,
            "decoded_hashes": digest.stdout.splitlines(),
        },
    }


def compare_render(samples):
    videos = [sample["video"] for runs in samples.values() for sample in runs]
    reference = videos[0]
    properties_match = all(
        abs(video["duration_seconds"] - reference["duration_seconds"]) <= 0.05
        and video["streams"] == reference["streams"] for video in videos
    )
    return {
        "stream_properties_match": properties_match,
        "decoded_hashes_match": all(video["decoded_hashes"] == reference["decoded_hashes"] for video in videos),
    }


def summarize(samples):
    repeated = samples[1:]
    wall_times = [sample["wall_ms"] for sample in repeated]
    stage_names = []
    if repeated:
        stage_names = sorted(set.intersection(*(set(sample["timings_ms"]) for sample in repeated)))
    return {
        "first_wall_ms": samples[0]["wall_ms"],
        "repeated_median_wall_ms": statistics.median(wall_times) if repeated else None,
        "repeated_min_wall_ms": min(wall_times) if repeated else None,
        "repeated_max_wall_ms": max(wall_times) if repeated else None,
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
    binaries = {"rust": args.binary}
    if args.baseline:
        binaries["upstream"] = args.baseline
    samples = {engine: [] for engine in binaries}
    measure_workflow = measure_render if args.render else measure
    try:
        checksums = {engine: sha256(binary) for engine, binary in binaries.items()}
        with tempfile.TemporaryDirectory(prefix="opencreator-benchmark-") as root:
            for index in range(args.runs):
                order = list(samples) if index % 2 == 0 else list(reversed(samples))
                for engine in order:
                    print(f"{engine} run {index + 1}/{args.runs}", file=sys.stderr, flush=True)
                    output = Path(root) / f"{engine}-{index + 1}"
                    samples[engine].append(measure_workflow(args, engine, output))
        for engine, binary in binaries.items():
            if sha256(binary) != checksums[engine]:
                raise RuntimeError(f"{engine} executable changed during the benchmark")
    except (OSError, RuntimeError, subprocess.SubprocessError, UnicodeDecodeError, ValueError, KeyError) as error:
        print(f"Benchmark stopped: {error}", file=sys.stderr)
        return 1
    report = {engine: summarize(runs) for engine, runs in samples.items()}
    report["workflow"] = f"render_{args.render}" if args.render else ("import_srt" if args.captions else "transcribe")
    report["includes_download"] = args.remote
    if not args.render:
        report["source_language"] = args.source or "auto"
        report["target_language"] = None if args.source_only else args.target
    else:
        report["rust_encoder"] = {"preset": args.rust_preset or "fast", "crf": 23 if args.rust_crf is None else args.rust_crf}
        if args.baseline:
            report["upstream_encoder"] = {"preset": "fast", "crf": 23}
    for engine, checksum in checksums.items():
        report[engine]["binary_sha256"] = checksum
    if args.baseline:
        comparable = True
        if args.render:
            report["render_comparison"] = compare_render(samples)
            comparable = report["render_comparison"]["stream_properties_match"]
            output_matches = comparable and report["render_comparison"]["decoded_hashes_match"]
        else:
            tracks = ["source_srt"] if args.source_only else ["source_srt", "translated_srt"]
            all_runs = [sample for runs in samples.values() for sample in runs]
            report["subtitle_comparison"] = {
                track: len({sample[track]["text_sha256"] for sample in all_runs}) == 1 for track in tracks
            }
            output_matches = all(report["subtitle_comparison"].values())
            comparable = output_matches
        if args.require_matching_output and not output_matches:
            print("Benchmark stopped: output differs across the measured runs", file=sys.stderr)
            return 1
        if comparable:
            comparison = "repeated_median_wall_ms" if args.runs > 1 else "first_wall_ms"
            ratio = report["upstream"][comparison] / report["rust"][comparison]
            report["observed_wall_time_ratio"] = {"metric": comparison, "upstream_over_rust": round(ratio, 3)}
            if args.render:
                hashes_match = report["render_comparison"]["decoded_hashes_match"]
                report["observed_wall_time_ratio"]["output_match"] = (
                    "decoded_streams" if hashes_match else "stream_properties_only"
                )
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
