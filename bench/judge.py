#!/usr/bin/env python3
"""Blind pairwise judging of two subtitle translations by a stronger model (claude -p)."""
import argparse, json, random, re, subprocess, tempfile
from concurrent.futures import ThreadPoolExecutor
from math import comb
from pathlib import Path

SYSTEM = """You are a senior Vietnamese subtitle editor fluent in Chinese. You compare two Vietnamese translations (A and B) of the same consecutive stretch of Chinese subtitles from one video. The preceding source lines are given for context.
Judge only what is on the page. Criteria, each scored 1-5 per system:
- accuracy: meaning, facts, numbers, negation, who does what to whom
- fluency: natural, idiomatic spoken Vietnamese that fits the genre
- consistency: names, titles and terms rendered the same way; forms of address (xưng hô) fitting the relationships and stable within the stretch
- concision: short enough to read as a subtitle without losing content
Then choose the overall better translation for a viewer. Use "tie" only when they are truly equivalent.
Return only JSON: {"A":{"accuracy":n,"fluency":n,"consistency":n,"concision":n},"B":{...},"winner":"A"|"B"|"tie","errors_A":<count of real mistranslations>,"errors_B":<count>,"reason":"one sentence"}"""

def read_srt(path):
    out = []
    for block in re.split(r"\n\s*\n", Path(path).read_text(encoding="utf-8-sig").strip()):
        lines = block.splitlines()
        i = next(k for k, l in enumerate(lines) if "-->" in l)
        out.append(" / ".join(lines[i + 1:]))
    return out

def judge(job):
    src, a, b, start, size, model, ctx = job
    lines = ["Context before (source only):"] + src[max(0, start - ctx):start] + ["", "Stretch to judge:"]
    for i in range(start, start + size):
        lines += [f"[{i}] {src[i]}", f"  A: {a[i]}", f"  B: {b[i]}"]
    for attempt in range(4):
        try:
            r = subprocess.run(["claude", "-p", "--output-format", "json", "--model", model, "--system-prompt", SYSTEM, "--tools", "",
                                "--strict-mcp-config", "--setting-sources", "", "--disable-slash-commands", "--no-session-persistence"],
                               input="\n".join(lines), capture_output=True, text=True, timeout=900, cwd=tempfile.gettempdir())
            text = json.loads(r.stdout)["result"]
            v, _ = json.JSONDecoder().raw_decode(text[text.index("{"):])
            assert v["winner"] in ("A", "B", "tie") and isinstance(v["A"], dict) and isinstance(v["B"], dict)
            return v
        except Exception as error:
            last = error
    raise last

if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("data"); p.add_argument("sys1"); p.add_argument("sys2"); p.add_argument("--out")
    p.add_argument("--windows", type=int, default=12); p.add_argument("--size", type=int, default=20)
    p.add_argument("--model", default="sonnet"); p.add_argument("--seed", type=int, default=7)
    p.add_argument("--concurrency", type=int, default=6)
    args = p.parse_args()
    src = read_srt(Path(args.data, "source.srt"))
    one = read_srt(Path(args.sys1, "translated.srt")) if Path(args.sys1).is_dir() else read_srt(args.sys1)
    two = read_srt(Path(args.sys2, "translated.srt")) if Path(args.sys2).is_dir() else read_srt(args.sys2)
    assert len(src) == len(one) == len(two), (len(src), len(one), len(two))
    rng = random.Random(args.seed)
    step = (len(src) - args.size) // args.windows
    starts = [k * step + rng.randrange(max(1, step - args.size + 1)) for k in range(args.windows)]
    flips = [rng.random() < 0.5 for _ in starts]
    jobs = [(src, two if f else one, one if f else two, s, args.size, args.model, 8) for s, f in zip(starts, flips)]
    with ThreadPoolExecutor(args.concurrency) as pool:
        verdicts = list(pool.map(judge, jobs))
    wins = {"sys1": 0, "sys2": 0, "tie": 0}; scores = {"sys1": {}, "sys2": {}}; errors = {"sys1": 0, "sys2": 0}; rows = []
    for s, f, v in zip(starts, flips, verdicts):
        m = {"A": "sys2" if f else "sys1", "B": "sys1" if f else "sys2"}
        w = m.get(v["winner"], "tie"); wins[w] += 1
        for letter in "AB":
            for k, x in v[letter].items():
                if isinstance(x, (int, float)): scores[m[letter]][k] = scores[m[letter]].get(k, 0) + x
            errors[m[letter]] += v.get(f"errors_{letter}") or 0
        rows.append({"start": s, "winner": w, "reason": v.get("reason")})
    n = len(starts); decided = wins["sys1"] + wins["sys2"]; k = max(wins["sys1"], wins["sys2"])
    pval = min(1.0, 2 * sum(comb(decided, i) for i in range(k, decided + 1)) / 2 ** decided) if decided else 1.0
    summary = {"sys1": args.sys1, "sys2": args.sys2, "judge": args.model, "windows": n, "cues_judged": n * args.size, "wins": wins,
               "sign_test_p": round(pval, 4), "mean_scores": {s: {k: round(x / n, 2) for k, x in d.items()} for s, d in scores.items()},
               "errors": errors, "rows": rows}
    if args.out: Path(args.out).write_text(json.dumps(summary, ensure_ascii=False, indent=1))
    print(json.dumps({k: v for k, v in summary.items() if k != "rows"}, ensure_ascii=False))
