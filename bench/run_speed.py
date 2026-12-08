#!/usr/bin/env python3
"""Time `opencreator run --captions ...` (translation only) honestly.

By default a fresh bench/mock_llm.py is started for every run (so rate-limit
buckets and counters never leak between runs) and the CLI is pointed at it
with TRANSLATION_BASE_URL.  With --base-url the mock is skipped and the real
provider is used (TRANSLATION_API_KEY / OPENAI_API_KEY are taken from the
environment; never pass keys on the command line).  With
--engine claude-code the CLI translates through the local Claude Code login.

Prints JSON: per run wall time, timings_ms from the CLI, and (mock only)
request count, tokens, peak concurrency and how much of the time was spent
with 0 / 1 / N requests in flight.

    python bench/run_speed.py --captions bench/data/zh-vi/14-blades-2010/source.srt \
        --source zh --runs 3 [--agent] [--mock-arg=--tokens-per-sec=120 ...]
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def start_mock(args, log):
    command = [sys.executable, str(HERE / "mock_llm.py"), "--port", "0", "--log", str(log)]
    dataset = args.captions.parent
    if (dataset / "pairs.jsonl").exists():
        command += ["--pairs", str(dataset)]
        glossary = HERE / "glossaries" / f"{dataset.name}.txt"
        if glossary.exists():
            command += ["--glossary", str(glossary)]
    command += args.mock_arg
    process = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)
    hello = json.loads(process.stdout.readline())
    return process, hello["listening"], hello


def analyse(log):
    rows = [json.loads(line) for line in open(log, encoding="utf-8")]
    if not rows:
        return {"requests": 0}
    events = sorted([(r["t_start"], 1) for r in rows] + [(r["t_end"], -1) for r in rows])
    level, last, peak, at_level = 0, events[0][0], 0, {}
    for moment, change in events:
        at_level[level] = at_level.get(level, 0.0) + moment - last
        level, last = level + change, moment
        peak = max(peak, level)
    span = events[-1][0] - events[0][0]
    ok = [r for r in rows if r["status"] == 200]
    kinds = {}
    for r in rows:
        kind = kinds.setdefault(r["kind"], {"requests": 0, "output_tokens": 0, "busy_s": 0.0})
        kind["requests"] += 1
        kind["output_tokens"] += r["output_tokens"]
        kind["busy_s"] = round(kind["busy_s"] + r["duration_ms"] / 1000, 2)
    return {
        "requests": len(rows),
        "status": {str(s): sum(r["status"] == s for r in rows) for s in sorted({r["status"] for r in rows})},
        "kinds": kinds,
        "input_tokens": sum(r["input_tokens"] for r in ok),
        "output_tokens": sum(r["output_tokens"] for r in ok),
        "peak_concurrency": peak,
        "mean_concurrency": round(sum(r["duration_ms"] for r in rows) / 1000 / span, 2) if span else None,
        "first_to_last_request_s": round(span, 2),
        "seconds_at_concurrency": {str(k): round(v, 2) for k, v in sorted(at_level.items()) if v > 0.005},
        "mean_request_s": round(statistics.mean(r["duration_ms"] for r in ok) / 1000, 2) if ok else None,
        "cues_from_reference": sum(r.get("from_reference", 0) for r in ok),
        "cues_pseudo_translated": sum(r.get("cues", 0) - r.get("from_reference", 0) for r in ok),
    }


def one_run(args, index, keep):
    work = Path(tempfile.mkdtemp(prefix="run-speed-"))
    log = work / "requests.jsonl"
    log.touch()
    env = dict(os.environ)
    mock = None
    result = {"run": index}
    try:
        if args.engine == "claude-code":
            env["TRANSLATION_ENGINE"] = "claude-code"
        elif args.base_url:
            env["TRANSLATION_BASE_URL"] = args.base_url
        else:
            mock, url, hello = start_mock(args, log)
            env.update(TRANSLATION_BASE_URL=url, TRANSLATION_API_KEY="")
            env["NO_PROXY"] = env["no_proxy"] = "127.0.0.1,localhost," + env.get("NO_PROXY", "")
            result["mock"] = hello
        if args.model:
            env["TRANSLATION_MODEL"] = args.model
        if args.concurrency:
            env["TRANSLATION_CONCURRENCY"] = str(args.concurrency)
        output = work / "out"
        command = [str(args.binary), "run", "--captions", str(args.captions), "--target", args.target,
                   "--output", str(output)]
        if args.source:
            command += ["--source", args.source]
        if args.agent:
            command.append("--translation-agent")
            if args.glossary:
                command += ["--glossary", str(args.glossary)]
        started = time.monotonic()
        done = subprocess.run(command, env=env, capture_output=True, text=True, timeout=args.timeout)
        result["wall_s"] = round(time.monotonic() - started, 3)
        result["exit_code"] = done.returncode
        if done.returncode == 0:
            result["timings_ms"] = json.loads(done.stdout.strip().splitlines()[-1])["timings_ms"]
            if keep:
                keep.mkdir(parents=True, exist_ok=True)
                shutil.copy(output / "translated.srt", keep / f"translated-run{index}.srt")
                result["translated_srt"] = str(keep / f"translated-run{index}.srt")
        else:
            result["error"] = done.stderr.strip().splitlines()[-1:] or ["no stderr"]
        if mock:
            with urllib.request.urlopen(url.rsplit("/v1", 1)[0] + "/__stats", timeout=5) as response:
                result["mock_config"] = json.load(response)["config"]
            result["traffic"] = analyse(log)
    finally:
        if mock:
            mock.terminate()
            mock.wait()
        shutil.rmtree(work, ignore_errors=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/opencreator")
    parser.add_argument("--captions", type=Path, required=True, help="source SRT")
    parser.add_argument("--source", help="source language code, e.g. zh or en")
    parser.add_argument("--target", default="Vietnamese")
    parser.add_argument("--agent", action="store_true", help="pass --translation-agent")
    parser.add_argument("--glossary", type=Path, help="glossary for --agent")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=3600)
    parser.add_argument("--base-url", help="real OpenAI-compatible base URL (skips the mock)")
    parser.add_argument("--engine", choices=("openai", "claude-code"), default="openai")
    parser.add_argument("--model", help="TRANSLATION_MODEL override")
    parser.add_argument("--concurrency", type=int, help="TRANSLATION_CONCURRENCY override")
    parser.add_argument("--mock-arg", action="append", default=[],
                        help="extra mock_llm.py flag, repeatable, e.g. --mock-arg=--error-rate=0.02")
    parser.add_argument("--keep", type=Path, help="directory for translated-runN.srt (to score afterwards)")
    parser.add_argument("--output", type=Path, help="also write the JSON here")
    args = parser.parse_args()
    args.captions = args.captions.resolve()
    args.binary = args.binary.resolve()
    if not args.binary.is_file():
        print("building release binary (cargo build --release --locked)", file=sys.stderr)
        subprocess.run(["cargo", "build", "--release", "--locked"], cwd=ROOT, check=True)

    runs = [one_run(args, index, args.keep) for index in range(1, args.runs + 1)]
    good = [run for run in runs if run.get("exit_code") == 0]
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True).stdout.strip()
    report = {
        "commit": commit, "binary": str(args.binary), "captions": str(args.captions),
        "cues": sum(1 for line in open(args.captions, encoding="utf-8") if "-->" in line),
        "mode": "agent" if args.agent else "plain",
        "backend": args.engine if args.engine != "openai" else (args.base_url or "mock_llm.py"),
        "runs_ok": len(good), "runs_failed": len(runs) - len(good),
        "median_wall_s": round(statistics.median(run["wall_s"] for run in good), 3) if good else None,
        "median_translating_ms": statistics.median(run["timings_ms"]["translating"] for run in good) if good else None,
        "runs": runs,
    }
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
