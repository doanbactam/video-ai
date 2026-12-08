#!/usr/bin/env python3
"""Prove that score.py separates a good translation from a damaged one.

1. Scores the human reference against itself: chrF++/BLEU must be 100 and
   every deterministic check must equal its own "reference_floor".
2. Damages the reference on purpose, with a fixed seed:
     numbers   - in cues whose source has a number, digits and number words are deleted
     names     - every other glossary rendering is replaced by a wrong name
     source    - 5 % of cues are left untranslated (source text copied)
     blank     - 2 % of cues are emptied, 1 % are dropped from the file
     verbose   - 5 % of cues are tripled in length (reading speed)
   and checks that each metric moves the right way.

Usage:
    python bench/selftest_score.py [--dataset bench/data/zh-vi/the-grandmaster-2013]
"""

import argparse
import json
from pathlib import Path
import random
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import score  # noqa: E402

NUMBER_WORDS = set().union(*(set(v["digit"]) | v["ten"] | v["tens"] | v["hundred"] | set(v["big"])
                             for v in score.NUMBER_VOCABULARIES))


def srt_time(ms):
    seconds, millis = divmod(ms, 1000)
    minutes, seconds = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02},{millis:03}"


def write_srt(path, cues):
    path.write_text("\n".join(
        f"{n}\n{srt_time(c['start_ms'])} --> {srt_time(c['end_ms'])}\n{c['text']}\n" for n, c in enumerate(cues, 1)
    ), encoding="utf-8")


def strip_numbers(text):
    text = re.sub(r"\d+(?:[.,:]\d+)*", "", text)
    words = [word for word in text.split() if re.sub(r"\W", "", word.lower()) not in NUMBER_WORDS]
    return " ".join(words) or "..."


def damage(source, reference, glossary, seed, source_lang):
    rng = random.Random(seed)
    order = list(range(len(reference)))
    rng.shuffle(order)
    count = len(order)
    untranslated = set(order[: count * 5 // 100])
    blank = set(order[count * 5 // 100: count * 7 // 100])
    dropped = set(order[count * 7 // 100: count * 8 // 100])
    verbose = set(order[count * 8 // 100: count * 13 // 100])
    seen = {}
    cues = []
    for index, (src, ref) in enumerate(zip(source, reference)):
        if index in dropped:
            continue
        digits, words = score.source_numbers(src["text"], source_lang)
        text = strip_numbers(ref["text"]) if digits or words else ref["text"]
        for term_source, term_target in glossary:
            if term_source in src["text"] and term_target.lower() in text.lower():
                seen[term_source] = seen.get(term_source, 0) + 1
                if seen[term_source] % 2 == 0:
                    text = re.sub(re.escape(term_target), "Tên Sai", text, flags=re.IGNORECASE)
        if index in untranslated:
            text = src["text"]
        elif index in blank:
            text = " "
        elif index in verbose:
            text = " ".join([text] * 3)
        cues.append({"start_ms": ref["start_ms"], "end_ms": ref["end_ms"], "text": text})
    return cues, dict(untranslated=len(untranslated), blank=len(blank), dropped=len(dropped), verbose=len(verbose))


def run_score(source, hypothesis, reference, glossary, comet):
    command = [sys.executable, str(HERE / "score.py"), "--source", str(source), "--hypothesis", str(hypothesis),
               "--reference", str(reference)]
    if glossary:
        command += ["--glossary", str(glossary)]
    if comet:
        command.append("--comet")
    return json.loads(subprocess.run(command, check=True, capture_output=True, text=True).stdout)


def headline(report):
    checks, metrics = report["checks"], report["metrics"]
    row = {
        "chrf_pp": metrics["chrf_pp"], "bleu": metrics["bleu"],
        "empty_or_missing_rate": checks["empty_or_missing_rate"],
        "untranslated_rate": checks["untranslated"]["any_rate"],
        "number_mismatch_rate": checks["numbers"]["mismatch_rate"],
        "glossary_compliance": checks.get("glossary", {}).get("compliance_rate"),
        "inconsistent_repeats_rate": checks["consistency"]["all"]["inconsistent_rate"],
        "over_cps_limit_rate": checks["reading_speed"]["over_limit_rate"],
        "cue_count_matches_source": report["cues"]["count_matches_source"],
    }
    if "comet" in metrics:
        row["comet"] = metrics["comet"].get("system_score")
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dataset", type=Path, default=HERE / "data/zh-vi/the-grandmaster-2013")
    parser.add_argument("--glossary", type=Path, help="default bench/glossaries/<dataset>.txt when present")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--comet", action="store_true")
    parser.add_argument("--keep", type=Path, help="write the damaged SRT here")
    args = parser.parse_args()
    source_path = args.dataset / "source.srt"
    reference_path = args.dataset / "reference.vi.srt"
    glossary_path = args.glossary or HERE / "glossaries" / f"{args.dataset.name}.txt"
    if not glossary_path.exists():
        glossary_path = None
    source, reference = score.read_srt(source_path), score.read_srt(reference_path)
    glossary = score.read_glossary(glossary_path) if glossary_path else []

    sample = " ".join(cue["text"] for cue in source[:200])
    clean_lang = next((lang for lang, pattern in score.SCRIPTS.items()
                       if len(pattern.findall(sample)) > 0.2 * len(sample.replace(" ", ""))), "en")
    with tempfile.TemporaryDirectory() as directory:
        damaged_path = args.keep or Path(directory) / "damaged.srt"
        damaged, plan = damage(source, reference, glossary, args.seed, clean_lang)
        write_srt(damaged_path, damaged)
        clean = run_score(source_path, reference_path, reference_path, glossary_path, args.comet)
        broken = run_score(source_path, damaged_path, reference_path, glossary_path, args.comet)

    good, bad = headline(clean), headline(broken)
    floor = clean["reference_floor"]
    expectations = {
        "reference scores chrF++ 100": good["chrf_pp"] == 100.0,
        "reference scores BLEU 100": good["bleu"] == 100.0,
        "reference checks equal the reference floor": clean["checks"] == floor,
        "reference has no empty or missing cue": good["empty_or_missing_rate"] == 0,
        "damaged chrF++ drops": bad["chrf_pp"] < 95,
        "damaged BLEU drops": bad["bleu"] < 95,
        "blank + dropped cues counted exactly":
            broken["checks"]["empty_cues"] == plan["blank"] and broken["checks"]["missing_cues"] == plan["dropped"],
        "untranslated cues detected": broken["checks"]["untranslated"]["any_rate"] >= 0.04,
        "number loss detected": bad["number_mismatch_rate"] > max(0.5, (good["number_mismatch_rate"] or 0) + 0.2),
        "reading speed regression detected": bad["over_cps_limit_rate"] > good["over_cps_limit_rate"] + 0.01,
        "cue count mismatch detected": bad["cue_count_matches_source"] is False,
    }
    if glossary:
        expectations["glossary violations detected"] = bad["glossary_compliance"] < good["glossary_compliance"] - 0.2
    print(json.dumps({"dataset": str(args.dataset), "damage_plan": plan, "reference_as_hypothesis": good,
                      "damaged_hypothesis": bad, "expectations": expectations,
                      "passed": all(expectations.values())}, ensure_ascii=False, indent=2))
    return 0 if all(expectations.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
