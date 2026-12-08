#!/usr/bin/env python3
"""Time the WHOLE pipeline on a real video: extract -> transcribe -> translate -> render.

    python3 bench/run_pipeline.py --video V.mp4 --source zh \
        --whisper-bin .../whisper-cli --whisper-model .../ggml-*.bin \
        --runs 3 --mode render [--agent] --output bench/results/x.json

One command for all official numbers (run it when the machine is idle):

    python3 bench/run_pipeline.py --suite --quiet-load 1.5 --video V.mp4 \
        --whisper-bin .../whisper-cli --whisper-model .../ggml-small.bin \
        --also-model .../ggml-large-v3-turbo-q5_0.bin --keep DIR \
        --stages asr-models asr-variants asr-full render \
        --output bench/results/pipeline-baseline.json

Speech recognition runs locally (ASR_ENGINE=whisper-cli); translation uses
TRANSLATION_ENGINE=claude-code unless --translation-engine openai is given
(then TRANSLATION_BASE_URL / keys come from the environment, e.g. a mock).
Every run records the CLI's own timings_ms, wall time, load average before
the run, CPU seconds used by the run and by OTHER processes meanwhile
(other_cpu_share above ~0.1 means the wall times are inflated by contention),
and facts about the outputs (cue counts, rendered file size/fps).
"""

import argparse
import json
import os
from pathlib import Path
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent


def probe(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "stream=codec_name,width,height,nb_frames:format=duration,size", "-of", "json", str(path)],
                         capture_output=True, text=True).stdout
    try:
        data = json.loads(out)
        stream = (data.get("streams") or [{}])[0]
        return {"codec": stream.get("codec_name"), "width": stream.get("width"), "height": stream.get("height"),
                "frames": int(stream["nb_frames"]) if str(stream.get("nb_frames", "")).isdigit() else None,
                "duration_s": round(float(data["format"]["duration"]), 2), "size_mb": round(int(data["format"]["size"]) / 1e6, 2)}
    except (ValueError, KeyError):
        return {}


def busy_cpu_seconds():
    """CPU seconds the whole machine has spent not idle (from /proc/stat)."""
    fields = list(map(int, open("/proc/stat").readline().split()[1:9]))
    return (sum(fields) - fields[3] - fields[4]) / os.sysconf("SC_CLK_TCK")


def one_run(args, index):
    deadline = time.monotonic() + args.quiet_wait
    while args.quiet_load and os.getloadavg()[0] > args.quiet_load and time.monotonic() < deadline:
        time.sleep(5)
    work = Path(tempfile.mkdtemp(prefix="pipeline-", dir=args.workdir))
    output = work / "out"
    env = dict(os.environ, ASR_ENGINE="whisper-cli", ASR_WHISPER_BIN=str(args.whisper_bin),
               ASR_WHISPER_MODEL=str(args.whisper_model))
    if args.translation_engine == "claude-code":
        env["TRANSLATION_ENGINE"] = "claude-code"
    command = [str(args.binary), "run", "--input", str(args.video), "--target", args.target,
               "--caption-source", "whisper", "--output", str(output)]
    if args.source:
        command += ["--source", args.source]
    if args.agent:
        command.append("--translation-agent")
    command += {"render": ["--render", "horizontal"], "embed": ["--embed"], "subtitles": []}[args.mode]
    result = {"run": index, "load1_before": round(os.getloadavg()[0], 2), "command": " ".join(command)}
    usage, busy = resource.getrusage(resource.RUSAGE_CHILDREN), busy_cpu_seconds()
    started = time.monotonic()
    done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=args.timeout)
    result["wall_s"] = round(time.monotonic() - started, 2)
    result["load1_after"] = round(os.getloadavg()[0], 2)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    own = (after.ru_utime - usage.ru_utime) + (after.ru_stime - usage.ru_stime)
    others = max(0.0, busy_cpu_seconds() - busy - own)
    result["cpu_s"] = round(own, 1)
    result["other_cpu_s"] = round(others, 1)
    result["other_cpu_share"] = round(others / (result["wall_s"] * os.cpu_count()), 3)
    result["exit_code"] = done.returncode
    result["stages_seen"] = [line for line in done.stderr.split() if line.isalpha()][:12]
    if done.returncode == 0:
        outcome = json.loads(done.stdout.strip().splitlines()[-1])
        result["timings_ms"] = outcome["timings_ms"]
        result["artifacts"] = [a.get("name", a) if isinstance(a, dict) else a for a in outcome["artifacts"]]
        for name in ("source.srt", "translated.srt"):
            path = output / name
            if path.exists():
                result[f"{name}_cues"] = sum("-->" in line for line in open(path, encoding="utf-8"))
        for name in ("rendered.mp4", "subtitled.mkv"):
            if (output / name).exists():
                result[name] = probe(output / name)
        if args.keep:
            keep = args.keep / f"run{index}"
            keep.mkdir(parents=True, exist_ok=True)
            for name in ("source.srt", "translated.srt", "bilingual.srt"):
                if (output / name).exists():
                    shutil.copy(output / name, keep / name)
            result["kept"] = str(keep)
    else:
        result["error"] = done.stderr.strip().splitlines()[-2:]
    shutil.rmtree(work, ignore_errors=True)
    return result


def measure(args, label, mode, agent, runs, keep):
    """Run one configuration `runs` times and summarise it."""
    args.mode, args.agent = mode, agent
    args.keep = keep
    results = [one_run(args, index) for index in range(1, runs + 1)]
    good = [run for run in results if run["exit_code"] == 0]
    stages = sorted({stage for run in good for stage in run["timings_ms"]})
    return {
        "label": label, "mode": mode, "agent": agent, "whisper_model": args.whisper_model.name,
        "translation_engine": args.translation_engine,
        "runs_ok": len(good), "runs_failed": len(results) - len(good),
        "median_wall_s": round(statistics.median(run["wall_s"] for run in good), 2) if good else None,
        "median_timings_ms": {stage: statistics.median(run["timings_ms"].get(stage, 0) for run in good)
                              for stage in stages},
        "max_other_cpu_share": max((run["other_cpu_share"] for run in results), default=None),
        "clean": all(run["other_cpu_share"] <= 0.1 for run in results),
        "runs": results,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/opencreator")
    parser.add_argument("--video", type=Path, required=True)
    parser.add_argument("--source", default="zh")
    parser.add_argument("--target", default="Vietnamese")
    parser.add_argument("--whisper-bin", type=Path, required=True)
    parser.add_argument("--whisper-model", type=Path, required=True)
    parser.add_argument("--translation-engine", choices=("claude-code", "openai"), default="claude-code")
    parser.add_argument("--agent", action="store_true")
    parser.add_argument("--mode", choices=("render", "embed", "subtitles"), default="render")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--suite", action="store_true",
                        help="one command for the official numbers: --runs x render, 1 x render+agent, 1 x embed, "
                             "then (with --stages) the per-stage experiments of run_stage_experiments.sh")
    parser.add_argument("--also-model", type=Path, action="append", default=[],
                        help="suite: one extra render run with this whisper model (repeatable)")
    parser.add_argument("--stages", nargs="*", default=[],
                        help="suite: stage experiment groups to run afterwards, e.g. asr-models asr-variants asr-full render")
    parser.add_argument("--stage-results", type=Path, default=ROOT / "bench/results/stage-experiments.json")
    parser.add_argument("--timeout", type=int, default=7200)
    parser.add_argument("--workdir", type=Path, default=Path(tempfile.gettempdir()))
    parser.add_argument("--keep", type=Path, help="keep the SRT outputs of each run here")
    parser.add_argument("--quiet-load", type=float, help="before each run wait until the 1-minute load is below this")
    parser.add_argument("--quiet-wait", type=int, default=900, help="give up waiting after this many seconds")
    parser.add_argument("--label", default="")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    for name in ("binary", "video", "whisper_bin", "whisper_model"):
        setattr(args, name, getattr(args, name).resolve())
    args.workdir.mkdir(parents=True, exist_ok=True)
    keep = args.keep
    report = {
        "label": args.label, "video": str(args.video), "video_info": probe(args.video),
        "binary": str(args.binary), "cpu_count": os.cpu_count(),
        "note": "other_cpu_share = CPU burned by unrelated processes during a run, as a fraction of the machine; "
                "a configuration is 'clean' only if every run stayed at or below 0.1",
        "configs": [],
    }

    def save():
        if args.output:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    def add(label, mode, agent, runs):
        sub = keep / label.replace(" ", "-") if keep else None
        report["configs"].append(measure(args, label, mode, agent, runs, sub))
        save()

    if not args.suite:
        add(args.label or f"{args.mode}{' agent' if args.agent else ''}", args.mode, args.agent, args.runs)
    else:
        add("render", "render", False, args.runs)
        add("render agent", "render", True, 1)
        add("embed", "embed", False, 1)
        primary = args.whisper_model
        for model in args.also_model:
            args.whisper_model = model.resolve()
            add(f"render {model.stem}", "render", False, 1)
        args.whisper_model = primary
        cache = args.whisper_model.parent.parent.parent      # <cache>/whisper/models/x.bin
        captions = next(iter(sorted((keep or Path("/nonexistent")).glob("render/run*/bilingual.srt"))), None)
        env = dict(os.environ, BENCH_CACHE=str(cache), MODEL=primary.name, RESULTS=str(args.stage_results),
                   BINARY=str(args.binary), CAPTIONS=str(captions or ""))
        if args.quiet_load:
            env["QUIET_LOAD"] = str(args.quiet_load)
        report["stage_groups"] = {}
        for group in args.stages:
            done = subprocess.run(["bash", str(ROOT / "bench/run_stage_experiments.sh"), group], env=env,
                                  capture_output=True, text=True)
            report["stage_groups"][group] = {"exit_code": done.returncode, "stderr_tail": done.stderr[-300:],
                                             "results": str(args.stage_results)}
            save()
    save()
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if any(config["runs_ok"] for config in report["configs"]) else 1


if __name__ == "__main__":
    sys.exit(main())
