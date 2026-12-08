#!/usr/bin/env python3
"""Score a translated subtitle file without human judgement.

    score.py --source source.srt --hypothesis translated.srt \
             --reference reference.vi.srt [--glossary terms.txt] \
             [--source-lang zh] [--target-lang vi] [--comet]

Prints one JSON object:
  * reference metrics: chrF++ and BLEU (sacrebleu, signatures included), plus
    a case/punctuation-insensitive variant and optional COMET;
  * deterministic checks that need no reference: leftover source script,
    numbers lost, glossary compliance, consistency of repeated lines and
    proper nouns, reading speed, empty/missing cues, cue-for-cue match with
    the source file.

Every deterministic check is also run on the reference itself and reported
under "reference_floor": human subtitles drop numbers and vary wording too, so
a hypothesis should be compared with that floor, not with zero.
"""

import argparse
import json
from pathlib import Path
import re
import statistics
import sys
import unicodedata

TIMING = re.compile(r"(\d+):(\d{2}):(\d{2})[,.](\d{1,3})\s*-->\s*(\d+):(\d{2}):(\d{2})[,.](\d{1,3})")
TAG = re.compile(r"</?(?:b|i|u|font)(?:\s[^>]*)?>|\{\\[^}]*\}", re.IGNORECASE)


# --------------------------------------------------------------------------- SRT
def read_srt(path):
    text = Path(path).read_text(encoding="utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")
    cues = []
    for block in re.split(r"\n[ \t]*\n", text):
        lines = [line for line in block.split("\n") if line.strip()]
        for position, line in enumerate(lines[:2]):
            match = TIMING.search(line)
            if match:
                h1, m1, s1, f1, h2, m2, s2, f2 = match.groups()
                start = ((int(h1) * 60 + int(m1)) * 60 + int(s1)) * 1000 + int(f1.ljust(3, "0"))
                end = ((int(h2) * 60 + int(m2)) * 60 + int(s2)) * 1000 + int(f2.ljust(3, "0"))
                body = TAG.sub("", "\n".join(lines[position + 1:])).strip()
                cues.append({"start_ms": start, "end_ms": end, "text": unicodedata.normalize("NFC", body)})
                break
    return cues


def align(source, other):
    """Map every source cue to a cue of `other` (or None).

    The app keeps cue count and timestamps, so equal length means index
    alignment.  Otherwise cues are matched on start time (within 50 ms).
    """
    if len(source) == len(other):
        return list(other), 0
    by_start = {}
    for cue in other:
        by_start.setdefault(round(cue["start_ms"] / 50), cue)
    used, mapped = set(), []
    for cue in source:
        key = round(cue["start_ms"] / 50)
        hit = next((by_start[k] for k in (key, key - 1, key + 1) if k in by_start), None)
        if hit is not None and id(hit) not in used:
            used.add(id(hit))
            mapped.append(hit)
        else:
            mapped.append(None)
    return mapped, len(other) - len(used)


# ----------------------------------------------------------------------- numbers
HAN_DIGIT = {"零": 0, "〇": 0, "一": 1, "二": 2, "两": 2, "兩": 2, "三": 3, "四": 4, "五": 5,
             "六": 6, "七": 7, "八": 8, "九": 9}
HAN_UNIT = {"十": 10, "百": 100, "千": 1000}
HAN_BIG = {"万": 10_000, "萬": 10_000, "亿": 100_000_000, "億": 100_000_000}
HAN_NUMBER = re.compile("[零〇一二两兩三四五六七八九十百千万萬亿億]{2,}")
# Fixed expressions that are not quantities.
HAN_IDIOMS = ("十分", "万一", "萬一", "千万", "千萬", "万岁", "萬歲", "万分", "萬分", "一一", "万万", "十万火急",
              "百万雄", "千千万万", "三三两两", "一五一十", "万千", "千百", "百千", "十二分", "四万万", "两两", "三两")

VI_DIGIT = {"không": 0, "một": 1, "mốt": 1, "hai": 2, "ba": 3, "bốn": 4, "tư": 4, "năm": 5, "lăm": 5,
            "nhăm": 5, "sáu": 6, "bảy": 7, "bẩy": 7, "tám": 8, "chín": 9}
VI_TENS = {"mươi": 10, "chục": 10}
VI_BIG = {"nghìn": 1000, "ngàn": 1000, "vạn": 10_000, "triệu": 1_000_000, "tỷ": 1_000_000_000, "tỉ": 1_000_000_000}
VI_SKIP = {"linh", "lẻ"}

EN_DIGIT = {"zero": 0, "two": 2, "three": 3, "four": 4, "five": 5, "six": 6, "seven": 7, "eight": 8,
            "nine": 9, "ten": 10, "eleven": 11, "twelve": 12, "thirteen": 13, "fourteen": 14, "fifteen": 15,
            "sixteen": 16, "seventeen": 17, "eighteen": 18, "nineteen": 19}
EN_TENS = {"twenty": 20, "thirty": 30, "forty": 40, "fifty": 50, "sixty": 60, "seventy": 70, "eighty": 80,
           "ninety": 90}
EN_BIG = {"thousand": 1000, "million": 1_000_000, "billion": 1_000_000_000}


def arabic_numbers(text):
    """Digits in the text as canonical strings ('1,000' -> '1000', '3,5' -> '3.5')."""
    found = set()
    for token in re.findall(r"\d+(?:[.,]\d+)*", text):
        if re.fullmatch(r"\d{1,3}(?:[.,]\d{3})+", token):
            found.add(str(int(re.sub(r"[.,]", "", token))))
            continue
        for part in re.split(r"[.,]", token):
            found.add(str(int(part)))
        if re.fullmatch(r"\d+[.,]\d+", token):
            found.add(token.replace(",", "."))
    return found


def han_value(run):
    """Value of a Chinese numeral run, or None if it is not a safe quantity."""
    if all(ch in HAN_DIGIT for ch in run):
        # Bare digit strings: only years / codes ('一九四零'), never '两三' (2-3).
        if len(run) >= 3 or "零" in run or "〇" in run:
            return int("".join(str(HAN_DIGIT[ch]) for ch in run))
        return None
    total = section = digit = 0
    seen_digit = False
    for ch in run:
        if ch in HAN_DIGIT:
            digit, seen_digit = HAN_DIGIT[ch], True
        elif ch in HAN_UNIT:
            section += (digit if seen_digit else 1) * HAN_UNIT[ch]
            digit, seen_digit = 0, False
        else:
            section += digit
            total += (section or 1) * HAN_BIG[ch]
            section = digit = 0
            seen_digit = False
    return total + section + digit


def han_numbers(text):
    for idiom in HAN_IDIOMS:
        text = text.replace(idiom, " ")
    found = set()
    for run in HAN_NUMBER.findall(text):
        value = han_value(run)
        if value is not None and value >= 10:
            found.add(str(value))
    return found


def english_word_numbers(text):
    """Spelled-out English numbers >= 2 ('one' is too often a pronoun)."""
    found = set()
    total = current = 0
    active = False

    def flush():
        nonlocal total, current, active
        if active and total + current >= 2:
            found.add(str(total + current))
        total = current = 0
        active = False

    for token in re.findall(r"[a-z]+", text.lower()):
        if token in EN_DIGIT:
            if active and current % 10 != 0 and current < 100:
                flush()
            if active and current % 100 >= 10 and EN_DIGIT[token] >= 10:
                flush()
            current += EN_DIGIT[token]
            active = True
        elif token in EN_TENS:
            if active and current % 100 != 0:
                flush()
            current += EN_TENS[token]
            active = True
        elif token == "hundred" and (active or True):
            current = (current or 1) * 100
            active = True
        elif token in EN_BIG:
            total += (current or 1) * EN_BIG[token]
            current = 0
            active = True
        elif token == "and" and active:
            continue
        else:
            flush()
    flush()
    return found


# Sino-Vietnamese readings, common in period dramas ('Lục Thập Tứ Thủ' = 64 hands).
HV_DIGIT = {"nhất": 1, "nhị": 2, "tam": 3, "tứ": 4, "ngũ": 5, "lục": 6, "thất": 7, "bát": 8, "cửu": 9}
HV_BIG = {"thiên": 1000, "vạn": 10_000}
NUMBER_VOCABULARIES = (
    dict(digit=VI_DIGIT, ten={"mười"}, tens=set(VI_TENS), hundred={"trăm"}, big=VI_BIG, skip=VI_SKIP, year="năm"),
    dict(digit=HV_DIGIT, ten=set(), tens={"thập"}, hundred={"bách"}, big=HV_BIG, skip=set(), year=None),
)


def word_numbers(text, vocabulary):
    """Every value a run of Vietnamese number words can stand for.

    Prefix values are included ('năm mươi năm' -> 50 and 55) because 'năm'
    also means 'year'.  Extra readings only make the check more lenient.
    """
    digit, ten, tens = vocabulary["digit"], vocabulary["ten"], vocabulary["tens"]
    hundred, big = vocabulary["hundred"], vocabulary["big"]
    words = set(digit) | ten | tens | hundred | set(big) | vocabulary["skip"]
    found = set()
    run = []

    def emit(tokens):
        total = group = 0
        last = None
        digits = []
        for token in tokens:
            if token in digit:
                if last is not None:
                    found.add(str(total + group + last))
                    total = group = 0
                last = digit[token]
                digits.append(last)
            elif token in ten:
                if last is not None:
                    found.add(str(total + group + last))
                    total = group = 0
                    last = None
                group += 10
            elif token in tens:
                group += (1 if last is None else last) * 10
                last = None
            elif token in hundred:
                group += (1 if last is None else last) * 100
                last = None
            elif token in big:
                total += ((group + (last or 0)) or 1) * big[token]
                group, last = 0, None
            found.add(str(total + group + (last or 0)))
        if len(digits) == len(tokens) >= 3:
            found.add(str(int("".join(map(str, digits)))))

    for token in re.findall(r"[^\W\d_]+", text.lower()) + [""]:
        if token in words:
            run.append(token)
        elif run:
            emit(run)
            if run[0] == vocabulary["year"] and len(run) > 1:
                emit(run[1:])
            run = []
    return found


def vietnamese_word_numbers(text):
    return set().union(*(word_numbers(text, vocabulary) for vocabulary in NUMBER_VOCABULARIES))


def source_numbers(text, source_lang):
    digits = arabic_numbers(text)
    words = set()
    if source_lang in ("zh", "ja"):
        words = han_numbers(text)
    elif source_lang == "en":
        words = english_word_numbers(text)
    return digits, words - digits


def target_numbers(text):
    return arabic_numbers(text) | vietnamese_word_numbers(text) | han_numbers(text) | english_word_numbers(text)


# ------------------------------------------------------------------ text helpers
SCRIPTS = {
    "zh": re.compile(r"[㐀-䶿一-鿿豈-﫿]"),
    "ja": re.compile(r"[぀-ヿ㐀-䶿一-鿿]"),
    "ko": re.compile(r"[가-힯ᄀ-ᇿ]"),
    "ru": re.compile(r"[Ѐ-ӿ]"),
    "th": re.compile(r"[฀-๿]"),
}
VIETNAMESE_ONLY = re.compile(r"[ăâđêôơưàảãáạằẳẵắặầẩẫấậèẻẽéẹềểễếệìỉĩíịòỏõóọồổỗốộờởỡớợùủũúụừửữứựỳỷỹýỵ]", re.IGNORECASE)


def loose(text):
    """Lower-case, drop punctuation, collapse spaces: for 'same text' tests."""
    text = unicodedata.normalize("NFC", text).lower()
    text = "".join(" " if unicodedata.category(ch)[0] in "PSZC" else ch for ch in text)
    return " ".join(text.split())


def visible_length(text):
    return len(" ".join(text.split()))


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(fraction * len(ordered)))]


def rate(part, whole):
    return round(part / whole, 4) if whole else None


def read_glossary(path):
    terms = []
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        source, _, target = line.partition("=")
        if source.strip() and target.strip():
            terms.append((unicodedata.normalize("NFC", source.strip()), unicodedata.normalize("NFC", target.strip())))
    return terms


def proper_nouns(source_texts):
    """Capitalised words that recur and never occur in lower case (Latin-script sources)."""
    inside, lower = {}, set()
    for text in source_texts:
        tokens = re.findall(r"[^\W\d_]+(?:'[a-z]+)?", text)
        for position, token in enumerate(tokens):
            word = token.split("'")[0]
            if word.islower():
                lower.add(word)
            elif position > 0 and word[:1].isupper() and word[1:].islower() and len(word) >= 3:
                inside[word] = inside.get(word, 0) + 1
    return {word for word, count in inside.items() if count >= 3 and word.lower() not in lower}


# ------------------------------------------------------------------------ checks
def deterministic(source, texts, timing, args, glossary, names):
    """Reference-free checks.  texts[i] is the translation of source[i] or None."""
    total = len(source)
    script = SCRIPTS.get(args.source_lang)
    out = {}
    present = [(s, t, c) for s, t, c in zip(source, texts, timing) if t is not None]
    empty = sum(1 for _, t, _ in present if not t.strip())
    out["missing_cues"] = total - len(present)
    out["empty_cues"] = empty
    out["empty_or_missing_rate"] = rate(total - len(present) + empty, total)
    usable = [(s, t, c) for s, t, c in present if t.strip()]

    # 1. untranslated text
    leftover = [i for i, (s, t, _) in enumerate(usable) if script and script.search(t)]
    identical = [i for i, (s, t, _) in enumerate(usable)
                 if loose(s["text"]) == loose(t) and len(re.findall(r"[^\W\d_]{2,}", s["text"])) >= 2]
    plain_latin = []
    if args.target_lang == "vi":
        plain_latin = [i for i, (s, t, _) in enumerate(usable)
                       if len(t.split()) >= 5 and not VIETNAMESE_ONLY.search(t) and not (script and script.search(t))]
    flagged = set(leftover) | set(identical) | set(plain_latin)
    out["untranslated"] = {
        "source_script_left_rate": rate(len(leftover), len(usable)) if script else None,
        "source_script_left": len(leftover),
        "identical_to_source": len(identical),
        "no_vietnamese_letters_5plus_words": len(plain_latin),
        "any_rate": rate(len(flagged), len(usable)),
        "examples": [usable[i][1] for i in sorted(flagged)[:5]],
    }

    # 2. numbers
    with_digits = digit_miss = with_words = word_miss = with_any = any_miss = 0
    examples = []
    for s, t, _ in usable:
        digits, words = source_numbers(s["text"], args.source_lang)
        if not digits and not words:
            continue
        have = target_numbers(t)
        lost_digits, lost_words = digits - have, words - have
        with_any += 1
        with_digits += bool(digits)
        with_words += bool(words)
        digit_miss += bool(lost_digits)
        word_miss += bool(lost_words)
        if lost_digits or lost_words:
            any_miss += 1
            if len(examples) < 5:
                examples.append({"source": s["text"], "translation": t, "lost": sorted(lost_digits | lost_words)})
    out["numbers"] = {
        "cues_with_numbers": with_any,
        "mismatch_rate": rate(any_miss, with_any),
        "arabic_digit_cues": with_digits,
        "arabic_digit_mismatch_rate": rate(digit_miss, with_digits),
        "number_word_cues": with_words,
        "number_word_mismatch_rate": rate(word_miss, with_words),
        "examples": examples,
    }

    # 3. glossary
    if glossary:
        hits = occurrences = 0
        per_term = []
        for term_source, term_target in glossary:
            seen = kept = 0
            for s, t, _ in usable:
                if term_source in s["text"]:
                    seen += 1
                    kept += term_target.lower() in t.lower()
            occurrences += seen
            hits += kept
            per_term.append({"source": term_source, "target": term_target, "cues": seen, "followed": kept})
        out["glossary"] = {
            "terms": len(glossary),
            "term_occurrences": occurrences,
            "compliance_rate": rate(hits, occurrences),
            "violations": sorted((t for t in per_term if t["followed"] < t["cues"]),
                                 key=lambda t: t["followed"] - t["cues"])[:10],
        }

    # 4. consistency of repeated source lines (short ones are mostly names / forms of address)
    groups = {}
    for s, t, _ in usable:
        groups.setdefault(loose(s["text"]), []).append(loose(t))
    def summary(selected):
        repeated = [variants for variants in selected if len(variants) >= 2]
        distinct = [len(set(variants)) for variants in repeated]
        return {
            "repeated_source_strings": len(repeated),
            "mean_distinct_translations": round(statistics.mean(distinct), 3) if distinct else None,
            "inconsistent_rate": rate(sum(d > 1 for d in distinct), len(distinct)),
            "max_distinct_translations": max(distinct, default=None),
        }
    def is_short(key):
        return len(key) <= 4 if script and script.search(key) else len(key.split()) <= 2
    out["consistency"] = {
        "all": summary(groups.values()),
        "short_lines": summary(v for k, v in groups.items() if k and is_short(k)),
    }
    worst = sorted(((len(set(v)), k, sorted(set(v))[:6]) for k, v in groups.items() if len(v) >= 2 and len(set(v)) > 1),
                   reverse=True)[:5]
    out["consistency"]["most_varied"] = [{"source": k, "distinct": n, "translations": v} for n, k, v in worst]
    if names:
        seen = kept = 0
        lost = {}
        for s, t, _ in usable:
            for name in names:
                if re.search(rf"\b{re.escape(name)}\b", s["text"]):
                    seen += 1
                    if name.lower() in t.lower():
                        kept += 1
                    else:
                        lost[name] = lost.get(name, 0) + 1
        out["consistency"]["proper_nouns"] = {
            "names": len(names), "occurrences": seen, "kept_verbatim_rate": rate(kept, seen),
            "most_changed": sorted(lost.items(), key=lambda item: -item[1])[:8],
        }

    # 5. reading speed
    speeds = [visible_length(t) / ((c["end_ms"] - c["start_ms"]) / 1000)
              for _, t, c in usable if c["end_ms"] > c["start_ms"]]
    out["reading_speed"] = {
        "max_cps": args.max_cps,
        "mean_cps": round(statistics.mean(speeds), 2) if speeds else None,
        "median_cps": round(statistics.median(speeds), 2) if speeds else None,
        "p95_cps": round(percentile(speeds, 0.95), 2) if speeds else None,
        "over_limit_rate": rate(sum(v > args.max_cps for v in speeds), len(speeds)),
    }
    return out


# ----------------------------------------------------------------------- metrics
def reference_metrics(hypotheses, references):
    try:
        from sacrebleu.metrics import BLEU, CHRF
    except ImportError:
        return {"error": "sacrebleu is not installed (pip install sacrebleu)"}
    out = {}
    for label, prepare in (("", lambda text: " ".join(text.split())), ("_normalized", loose)):
        hyp = [prepare(text) for text in hypotheses]
        ref = [prepare(text) for text in references]
        chrf = CHRF(word_order=2)
        bleu = BLEU(tokenize="13a")
        out[f"chrf_pp{label}"] = round(chrf.corpus_score(hyp, [ref]).score, 2)
        out[f"bleu{label}"] = round(bleu.corpus_score(hyp, [ref]).score, 2)
        if not label:
            out["chrf_pp_signature"] = str(chrf.get_signature())
            out["bleu_signature"] = str(bleu.get_signature())
            segment = CHRF(word_order=2)
            scores = [segment.sentence_score(h, [r]).score for h, r in zip(hyp, ref)]
            out["chrf_pp_segment_mean"] = round(statistics.mean(scores), 2)
            out["segments_below_chrf_20_rate"] = rate(sum(score < 20 for score in scores), len(scores))
    out["normalized_note"] = "lower-cased, punctuation removed before scoring (fan subtitles punctuate inconsistently)"
    out["length_ratio_chars"] = rate(sum(map(len, hypotheses)), sum(map(len, references)))
    return out


def comet_score(sources, hypotheses, references, model_name, batch_size):
    try:
        from comet import download_model, load_from_checkpoint
    except ImportError:
        return {"error": "unbabel-comet is not installed (pip install unbabel-comet)"}
    model = load_from_checkpoint(download_model(model_name))
    data = [{"src": s, "mt": h, "ref": r} for s, h, r in zip(sources, hypotheses, references)]
    result = model.predict(data, batch_size=batch_size, gpus=0, progress_bar=False)
    return {"model": model_name, "system_score": round(float(result.system_score), 4)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--hypothesis", required=True, type=Path)
    parser.add_argument("--reference", type=Path, help="human translation (omit for reference-free checks only)")
    parser.add_argument("--glossary", type=Path, help='lines of "source = translation" (the app\'s --glossary format)')
    parser.add_argument("--source-lang", default="auto", help="zh, en, ja, ko, ru, th or auto (default)")
    parser.add_argument("--target-lang", default="vi")
    parser.add_argument("--max-cps", type=float, default=20.0, help="reading-speed limit in characters/second")
    parser.add_argument("--comet", action="store_true", help="also compute COMET (slow on CPU, 2.3 GB model)")
    parser.add_argument("--comet-model", default="Unbabel/wmt22-comet-da")
    parser.add_argument("--comet-batch", type=int, default=16)
    parser.add_argument("--output", type=Path, help="also write the JSON here")
    args = parser.parse_args()

    source = read_srt(args.source)
    hypothesis = read_srt(args.hypothesis)
    if not source:
        parser.error("source has no cues")
    if args.source_lang == "auto":
        sample = " ".join(cue["text"] for cue in source[:200])
        args.source_lang = next((lang for lang, pattern in SCRIPTS.items()
                                 if len(pattern.findall(sample)) > 0.2 * len(sample.replace(" ", ""))), "en")
    glossary = read_glossary(args.glossary) if args.glossary else []
    names = proper_nouns(cue["text"] for cue in source) if args.source_lang not in SCRIPTS else set()

    mapped, extra = align(source, hypothesis)
    texts = [cue["text"] if cue else None for cue in mapped]
    timing = [cue or src for cue, src in zip(mapped, source)]
    exact_timing = sum(1 for src, cue in zip(source, mapped)
                       if cue and (cue["start_ms"], cue["end_ms"]) == (src["start_ms"], src["end_ms"]))
    report = {
        "files": {"source": str(args.source), "hypothesis": str(args.hypothesis),
                  "reference": str(args.reference) if args.reference else None},
        "source_lang": args.source_lang, "target_lang": args.target_lang,
        "cues": {
            "source": len(source), "hypothesis": len(hypothesis),
            "matched_to_source": sum(cue is not None for cue in mapped),
            "matched_with_identical_timing": exact_timing,
            "extra_in_hypothesis": extra,
            "count_matches_source": len(source) == len(hypothesis),
        },
        "checks": deterministic(source, texts, timing, args, glossary, names),
    }

    if args.reference:
        reference = read_srt(args.reference)
        ref_mapped, _ = align(source, reference)
        ref_texts = [cue["text"] if cue else None for cue in ref_mapped]
        pairs = [(s["text"], h or "", r) for s, h, r in zip(source, texts, ref_texts) if r]
        report["reference_cues_used"] = len(pairs)
        report["metrics"] = reference_metrics([p[1] for p in pairs], [p[2] for p in pairs])
        if args.comet:
            report["metrics"]["comet"] = comet_score(*zip(*pairs), args.comet_model, args.comet_batch)
        report["reference_floor"] = deterministic(
            source, ref_texts, [cue or src for cue, src in zip(ref_mapped, source)], args, glossary, names)

    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.output:
        args.output.write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    sys.exit(main())
