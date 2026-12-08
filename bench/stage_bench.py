#!/usr/bin/env python3
"""Measure single pipeline stages (speech recognition, render) and variants.

Every measurement is appended to a JSON list (--results) with wall time, CPU
time of the child processes, the 1-minute load average before the run, the CPU
time OTHER processes burned meanwhile (other_cpu_share = fraction of the whole
machine; above ~0.1 the wall time is not trustworthy) and the exact command.
--quiet-load N waits (up to --quiet-wait seconds) for the load to drop first.

Sub-commands
  extract   ffmpeg audio extraction exactly as src/media.rs does it
  asr       whisper-cli with the arguments of src/local_asr.rs plus variants
            (--threads, --processors, --vad, --beam, --extra ...)
  asr-split cut the WAV into N parts, run N whisper-cli processes in parallel,
            shift and merge the SRT files
  cer       character error rate between two transcripts (SRT)
  render    ffmpeg burn-in exactly as src/render.rs (horizontal) plus variants
  grab-ass  capture the exact subtitles.ass the app generates for a render
  quality   SSIM / PSNR of a render against a reference render
"""

import argparse
import json
import os
from pathlib import Path
import re
import resource
import shlex
import subprocess
import sys
import time
import unicodedata

TIMING = re.compile(r"(\d+):(\d{2}):(\d{2})[,.](\d{3})\s*-->\s*(\d+):(\d{2}):(\d{2})[,.](\d{3})")


def busy_cpu_seconds():
    """CPU seconds the whole machine has spent not idle (from /proc/stat)."""
    fields = list(map(int, open("/proc/stat").readline().split()[1:9]))
    return (sum(fields) - fields[3] - fields[4]) / os.sysconf("SC_CLK_TCK")


def timed(commands, cwd=None):
    """Run commands concurrently; return wall seconds, child CPU seconds, stderr tails."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    load = os.getloadavg()[0]
    busy = busy_cpu_seconds()
    started = time.monotonic()
    processes = [subprocess.Popen(command, cwd=cwd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
                 for command in commands]
    errors = [process.communicate()[1] for process in processes]
    wall = time.monotonic() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    for process, error in zip(processes, errors):
        if process.returncode != 0:
            raise SystemExit(f"command failed ({process.returncode}): {error[-800:]}")
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    others = max(0.0, busy_cpu_seconds() - busy - cpu)
    return {"wall_s": round(wall, 2), "cpu_s": round(cpu, 2), "load1_before": round(load, 2),
            "load1_after": round(os.getloadavg()[0], 2),
            "other_cpu_s": round(others, 1),
            "other_cpu_share": round(others / (wall * os.cpu_count()), 3) if wall else None,
            "commands": [shlex.join(map(str, command)) for command in commands]}, errors


def record(args, entry):
    path = args.results
    rows = json.loads(path.read_text()) if path.exists() else []
    rows.append(entry)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(rows, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    print(json.dumps(entry, ensure_ascii=False))


def duration(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(path)],
                         capture_output=True, text=True, check=True).stdout
    return float(out.strip())


def read_srt(path):
    cues = []
    for block in re.split(r"\n\s*\n", Path(path).read_text(encoding="utf-8-sig").replace("\r", "")):
        lines = [line for line in block.split("\n") if line.strip()]
        for position, line in enumerate(lines[:2]):
            match = TIMING.search(line)
            if match:
                g = list(map(int, match.groups()))
                cues.append((((g[0] * 60 + g[1]) * 60 + g[2]) * 1000 + g[3],
                             ((g[4] * 60 + g[5]) * 60 + g[6]) * 1000 + g[7], " ".join(lines[position + 1:])))
                break
    return cues


def srt_time(ms):
    seconds, millis = divmod(ms, 1000)
    minutes, seconds = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02},{millis:03}"


def write_srt(path, cues):
    Path(path).write_text("\n".join(f"{n}\n{srt_time(a)} --> {srt_time(b)}\n{text}\n"
                                    for n, (a, b, text) in enumerate(cues, 1)), encoding="utf-8")


def whisper_command(args, wav, out_stem, threads=None):
    command = [str(args.whisper), "--model", str(args.model), "--file", str(wav), "--language", args.language,
               "--output-srt", "--output-file", str(out_stem), "--no-prints"]  # == src/local_asr.rs
    if threads or args.threads:
        command += ["--threads", str(threads or args.threads)]
    if args.processors:
        command += ["--processors", str(args.processors)]
    if args.beam:
        command += ["--beam-size", str(args.beam), "--best-of", str(args.beam)]
    if args.vad:
        command += ["--vad", "--vad-model", str(args.vad)]
    return command + args.extra


def transcript_stats(path, audio_seconds, timing):
    cues = read_srt(path)
    text = "".join(cue[2] for cue in cues)
    return {"cues": len(cues), "chars": len(text), "srt": str(path),
            "speed_x_realtime": round(audio_seconds / timing["wall_s"], 2)}


def command_extract(args):
    command = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i", str(args.video), "-map", "0:a:0",
               "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "wav",
               str(args.output)]
    timing, _ = timed([command])
    record(args, {"stage": "extract", "label": args.label, "media_s": round(duration(args.video), 1), **timing})


def command_asr(args):
    args.out.mkdir(parents=True, exist_ok=True)
    stem = args.out / args.label
    timing, _ = timed([whisper_command(args, args.wav, stem)])
    seconds = duration(args.wav)
    record(args, {"stage": "asr", "label": args.label, "model": args.model.name, "audio_s": round(seconds, 1),
                  **timing, **transcript_stats(f"{stem}.srt", seconds, timing)})


def command_asr_split(args):
    args.out.mkdir(parents=True, exist_ok=True)
    seconds = duration(args.wav)
    part = seconds / args.parts
    prepare_started = time.monotonic()
    pieces = []
    for index in range(args.parts):
        piece = args.out / f"{args.label}-part{index}.wav"
        subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-ss", f"{index * part:.3f}",
                        "-t", f"{part:.3f}", "-i", str(args.wav), "-c:a", "pcm_s16le", str(piece)], check=True)
        pieces.append(piece)
    prepare = time.monotonic() - prepare_started
    commands = [whisper_command(args, piece, piece.with_suffix(""), threads=args.threads_each) for piece in pieces]
    timing, _ = timed(commands)
    merged = []
    for index, piece in enumerate(pieces):
        offset = round(index * part * 1000)
        merged += [(a + offset, b + offset, text) for a, b, text in read_srt(piece.with_suffix(".srt"))]
    out = args.out / f"{args.label}.srt"
    write_srt(out, merged)
    timing["wall_s"] = round(timing["wall_s"] + prepare, 2)
    record(args, {"stage": "asr-split", "label": args.label, "model": args.model.name, "audio_s": round(seconds, 1),
                  "parts": args.parts, "threads_each": args.threads_each, "split_s": round(prepare, 2),
                  "cut": "equal length, no silence search", **timing, **transcript_stats(out, seconds, timing)})


def plain(path):
    text = "".join(cue[2] for cue in read_srt(path))
    text = unicodedata.normalize("NFKC", text).lower()
    return "".join(ch for ch in text if unicodedata.category(ch)[0] in "LN")


def edit_distance(a, b):
    previous = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        current = [i]
        for j, cb in enumerate(b, 1):
            current.append(min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + (ca != cb)))
        previous = current
    return previous[-1]


def command_cer(args):
    reference, hypothesis = plain(args.reference), plain(args.hypothesis)
    distance = edit_distance(reference, hypothesis)
    record(args, {"stage": "cer", "label": args.label, "reference": str(args.reference),
                  "hypothesis": str(args.hypothesis), "reference_chars": len(reference),
                  "hypothesis_chars": len(hypothesis), "edit_distance": distance,
                  "cer": round(distance / max(1, len(reference)), 4),
                  "note": "letters and digits only, NFKC, case-folded; the reference is another transcript, not ground truth"})


def command_render(args):
    args.output.parent.mkdir(parents=True, exist_ok=True)
    command = ["ffmpeg", "-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i", str(args.video.resolve()),
               "-map", "0:v:0", "-map", "0:a?"]
    filters = args.pre_filter + [f"ass=filename={args.ass.name}"]
    command += ["-vf", ",".join(filters), "-c:v", args.codec]
    if args.codec == "libx264":
        command += ["-preset", args.preset, "-crf", str(args.crf)]
    command += args.video_extra + ["-pix_fmt", "yuv420p"]
    command += ["-c:a", "copy"] if args.copy_audio else ["-c:a", "aac", "-b:a", "192k"]
    command += ["-movflags", "+faststart", "-f", "mp4", str(args.output.resolve())]
    timing, _ = timed([command], cwd=args.ass.resolve().parent)
    seconds = duration(args.output)
    frames = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "stream=nb_frames",
                             "-of", "csv=p=0", str(args.output)], capture_output=True, text=True).stdout.strip()
    record(args, {"stage": "render", "label": args.label, "preset": args.preset, "crf": args.crf, "codec": args.codec,
                  "media_s": round(seconds, 1), **timing, "fps": round(int(frames) / timing["wall_s"], 1) if frames.isdigit() else None,
                  "speed_x_realtime": round(seconds / timing["wall_s"], 2),
                  "size_mb": round(args.output.stat().st_size / 1e6, 2), "output": str(args.output)})


def command_grab_ass(args):
    """Copy the subtitles.ass that `opencreator render` writes into its private work directory."""
    import glob
    import shutil
    import tempfile
    args.output.parent.mkdir(parents=True, exist_ok=True)
    parent = Path(tempfile.mkdtemp(prefix="grab-ass-", dir=args.output.parent))
    process = subprocess.Popen([str(args.binary), "render", "--input", str(args.video), "--captions", str(args.captions),
                                "--preset", "ultra-fast", "--output", str(parent / "probe.mp4")],
                               stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    found = None
    while process.poll() is None and not found:
        for candidate in glob.glob(str(parent / "**" / "subtitles.ass"), recursive=True, include_hidden=True):
            if Path(candidate).stat().st_size > 0:
                time.sleep(0.3)
                shutil.copy(candidate, args.output)
                found = candidate
        time.sleep(0.05)
    process.kill()
    process.wait()
    shutil.rmtree(parent, ignore_errors=True)
    if not found:
        raise SystemExit("subtitles.ass never appeared: " + (process.stderr.read() or "")[-400:])
    print(json.dumps({"ass": str(args.output), "bytes": args.output.stat().st_size}))


def command_quality(args):
    graph = "[0:v]settb=AVTB,setpts=PTS-STARTPTS[a];[1:v]settb=AVTB,setpts=PTS-STARTPTS[b];[a][b]ssim;" \
            "[0:v]settb=AVTB,setpts=PTS-STARTPTS[c];[1:v]settb=AVTB,setpts=PTS-STARTPTS[d];[c][d]psnr"
    done = subprocess.run(["ffmpeg", "-hide_banner", "-nostdin", "-i", str(args.candidate), "-i", str(args.reference),
                           "-filter_complex", graph, "-an", "-f", "null", "-"], capture_output=True, text=True)
    ssim = re.search(r"SSIM.*All:([\d.]+)", done.stderr)
    psnr = re.search(r"PSNR.*average:([\d.inf]+)", done.stderr)
    record(args, {"stage": "quality", "label": args.label, "candidate": str(args.candidate),
                  "reference": str(args.reference), "ssim_all": float(ssim.group(1)) if ssim else None,
                  "psnr_avg_db": psnr.group(1) if psnr else None})


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--results", type=Path, default=Path(__file__).resolve().parent / "results/stage-experiments.json")
    parser.add_argument("--quiet-load", type=float, help="wait until the 1-minute load average is below this")
    parser.add_argument("--quiet-wait", type=int, default=900, help="give up waiting after this many seconds")
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("extract")
    p.add_argument("--video", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--label", default="extract-wav")
    p.set_defaults(run=command_extract)

    for name, run in (("asr", command_asr), ("asr-split", command_asr_split)):
        p = sub.add_parser(name)
        p.add_argument("--whisper", type=Path, required=True, help="whisper-cli binary")
        p.add_argument("--model", type=Path, required=True)
        p.add_argument("--wav", type=Path, required=True)
        p.add_argument("--language", default="zh")
        p.add_argument("--label", required=True)
        p.add_argument("--out", type=Path, required=True, help="directory for transcripts")
        p.add_argument("--threads", type=int)
        p.add_argument("--processors", type=int)
        p.add_argument("--beam", type=int)
        p.add_argument("--vad", type=Path, help="Silero VAD ggml model; enables --vad")
        p.add_argument("--extra", nargs=argparse.REMAINDER, default=[])
        if name == "asr-split":
            p.add_argument("--parts", type=int, required=True)
            p.add_argument("--threads-each", type=int, required=True)
        p.set_defaults(run=run)

    p = sub.add_parser("cer")
    p.add_argument("--reference", type=Path, required=True)
    p.add_argument("--hypothesis", type=Path, required=True)
    p.add_argument("--label", required=True)
    p.set_defaults(run=command_cer)

    p = sub.add_parser("render")
    p.add_argument("--video", type=Path, required=True)
    p.add_argument("--ass", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--label", required=True)
    p.add_argument("--preset", default="veryfast")
    p.add_argument("--crf", type=int, default=22)
    p.add_argument("--codec", default="libx264")
    p.add_argument("--copy-audio", action="store_true")
    p.add_argument("--pre-filter", nargs="*", default=[], help="filters placed before the ass filter")
    p.add_argument("--video-extra", nargs=argparse.REMAINDER, default=[])
    p.set_defaults(run=command_render)

    p = sub.add_parser("grab-ass")
    p.add_argument("--binary", type=Path, required=True, help="opencreator binary")
    p.add_argument("--video", type=Path, required=True)
    p.add_argument("--captions", type=Path, required=True, help="SRT to burn in (e.g. bilingual.srt)")
    p.add_argument("--output", type=Path, required=True)
    p.set_defaults(run=command_grab_ass)

    p = sub.add_parser("quality")
    p.add_argument("--candidate", type=Path, required=True)
    p.add_argument("--reference", type=Path, required=True)
    p.add_argument("--label", required=True)
    p.set_defaults(run=command_quality)

    args = parser.parse_args()
    deadline = time.monotonic() + args.quiet_wait
    while args.quiet_load and os.getloadavg()[0] > args.quiet_load and time.monotonic() < deadline:
        time.sleep(5)
    args.run(args)


if __name__ == "__main__":
    sys.exit(main())
