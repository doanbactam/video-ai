#!/usr/bin/env python3
"""Rebuild the benchmark subtitle sets from OPUS OpenSubtitles v2018.

For every entry in DATASETS this script
  1. downloads the OPUS sentence-alignment index for the language pair
     (20-36 MB, cached),
  2. pulls the two per-film subtitle documents out of the multi-gigabyte OPUS
     "raw" archives with HTTP Range requests (see remotezip.py; cached),
  3. joins the human-made alignment links into cues that carry the REAL
     timestamps of the source-language subtitle, and
  4. writes source.srt, reference.vi.srt, pairs.jsonl and meta.json.

Nothing here is invented: the text, the timestamps and the alignment all come
from OPUS.  The only processing is documented in bench/DATA.md.

Usage:
    python3 -I bench/fetch_data.py --cache /path/to/big/cache [--only SLUG ...]
"""

import argparse
import gzip
import json
import os
from pathlib import Path
import re
import sys
import urllib.request
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
from remotezip import open_remote_zip  # noqa: E402

OPUS = "https://object.pouta.csc.fi/OPUS-OpenSubtitles/v2018"
ALIGNMENTS = {"zh-vi": "vi-zh_cn", "en-vi": "en-vi"}
# Links whose time-overlap score (computed by OPUS) is below this are dropped
# as probable misalignments.  Links without a score are kept only when 1:1.
MIN_OVERLAP = 0.4

DATASETS = [
    # --- Chinese -> Vietnamese: Chinese-language films, simplified-Chinese
    # subtitles, Vietnamese fan subtitles (checked by eye, see DATA.md) --------
    dict(pair="zh-vi", slug="14-blades-2010", title="Cẩm Y Vệ / 锦衣卫 (2010), tt1442571",
         source="zh_cn/2010/1442571/5959089", reference="vi/2010/1442571/3771403"),
    dict(pair="zh-vi", slug="kung-fu-killer-2014", title="Kế hoạch bí ẩn / 一个人的武林 (2014), tt2952602",
         source="zh_cn/2014/2952602/5978532", reference="vi/2014/2952602/5978772"),
    dict(pair="zh-vi", slug="the-grandmaster-2013", title="Nhất Đại Tông Sư / 一代宗师 (2013), tt1462900",
         source="zh_cn/2013/1462900/5606226", reference="vi/2013/1462900/5925536"),
    dict(pair="zh-vi", slug="red-cliff-2-2009", title="Đại chiến Xích Bích 2 / 赤壁2 (2009), tt1326972",
         source="zh_cn/2009/1326972/5954311", reference="vi/2009/1326972/5556150"),
    dict(pair="zh-vi", slug="american-dreams-in-china-2013", title="中国合伙人 (2013), tt2278392",
         source="zh_cn/2013/2278392/5955726", reference="vi/2013/2278392/6230527"),
    # --- English -> Vietnamese: English-language originals ---------------------
    dict(pair="en-vi", slug="tv-episode-tt4719650-2015", title="TV episode, tt4719650 (2015)",
         source="en/2015/4719650/6373915", reference="vi/2015/4719650/6374243"),
    dict(pair="en-vi", slug="a-little-princess-1995", title="A Little Princess (1995), tt0113670",
         source="en/1995/113670/5022160", reference="vi/1995/113670/6588469"),
    dict(pair="en-vi", slug="sherlock-holmes-2009", title="Sherlock Holmes (2009), tt0988045",
         source="en/2009/988045/5808273", reference="vi/2009/988045/5026540"),
    dict(pair="en-vi", slug="rear-window-1954", title="Rear Window (1954), tt0047396",
         source="en/1954/47396/4706427", reference="vi/1954/47396/5166114"),
]


def download(url, path):
    if path.exists():
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_suffix(path.suffix + ".part")
    print(f"download {url}", file=sys.stderr)
    with urllib.request.urlopen(url, timeout=300) as response, open(partial, "wb") as out:
        while chunk := response.read(1 << 20):
            out.write(chunk)
    partial.rename(path)


class Archives:
    """Lazily opened remote OPUS raw archives, one per language."""

    def __init__(self, cache):
        self.cache = cache
        self.open = {}

    def document(self, doc):
        path = self.cache / "opus" / "raw" / f"{doc}.xml"
        if not path.exists():
            language = doc.split("/")[0]
            if language not in self.open:
                url = f"{OPUS}/raw/{language}.zip"
                print(f"open remote archive {url}", file=sys.stderr)
                self.open[language] = open_remote_zip(url)[0]
            data = self.open[language].read(f"OpenSubtitles/raw/{doc}.xml")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        return path


def timestamp_ms(value):
    match = re.fullmatch(r"(\d+):(\d+):(\d+)[,.](\d+)", value.strip())
    if not match:
        return None
    hours, minutes, seconds, millis = match.groups()
    return ((int(hours) * 60 + int(minutes)) * 60 + int(seconds)) * 1000 + int(millis.ljust(3, "0")[:3])


def read_document(path):
    """Return ({sentence id: (text, start_ms, end_ms)}, metadata dict)."""
    root = ET.parse(path).getroot()
    events = []  # ("S"|"E", ms) and ("T", sentence id)
    texts = {}
    for sentence in root.iter("s"):
        sid = sentence.get("id")
        parts = []

        def add(text):
            text = " ".join((text or "").split())
            if text:
                parts.append(text)
                events.append(("T", sid))

        add(sentence.text)
        for child in sentence:
            if child.tag == "time":
                ms = timestamp_ms(child.get("value", ""))
                kind = child.get("id", "")[-1:]
                if ms is not None and kind in "SE":
                    events.append((kind, ms))
            else:
                add("".join(child.itertext()))
            add(child.tail)
        texts[sid] = " ".join(parts)

    start, end, last_start = {}, {}, None
    for kind, value in events:
        if kind == "S":
            last_start = value
        elif kind == "T" and value not in start and last_start is not None:
            start[value] = last_start
    next_end = None
    for kind, value in reversed(events):
        if kind == "E":
            next_end = value
        elif kind == "T" and value not in end and next_end is not None:
            end[value] = next_end

    sentences = {
        sid: (text, start.get(sid), end.get(sid)) for sid, text in texts.items() if text
    }
    meta = {}
    for section in root.iter("meta"):
        for group in section:
            for item in group:
                meta[f"{group.tag}.{item.tag}"] = (item.text or "").strip()
    return sentences, meta


def read_links(index, from_doc, to_doc):
    wanted = f'fromDoc="{from_doc}.xml.gz" toDoc="{to_doc}.xml.gz"'
    links, inside = [], False
    with gzip.open(index, "rt", encoding="utf-8") as lines:
        for line in lines:
            if line.startswith("<linkGrp"):
                if inside:
                    break
                inside = wanted in line
            elif inside and line.startswith("<link "):
                targets = re.search(r'xtargets="([^"]*)"', line).group(1)
                overlap = re.search(r'overlap="([^"]+)"', line)
                left, right = (side.split() for side in targets.split(";"))
                links.append((left, right, float(overlap.group(1)) if overlap else None))
    if not links:
        raise SystemExit(f"alignment not found for {from_doc} / {to_doc}")
    return links


def srt_time(ms):
    seconds, millis = divmod(ms, 1000)
    minutes, seconds = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02},{millis:03}"


def write_srt(path, cues, field):
    blocks = [
        f"{index}\n{srt_time(cue['start_ms'])} --> {srt_time(cue['end_ms'])}\n{cue[field]}\n"
        for index, cue in enumerate(cues, 1)
    ]
    path.write_text("\n".join(blocks), encoding="utf-8")


def build(dataset, cache, output, archives):
    index = cache / "opus" / f"{ALIGNMENTS[dataset['pair']]}.xml.gz"
    download(f"{OPUS}/xml/{index.name}", index)
    source_doc, reference_doc = dataset["source"], dataset["reference"]
    from_doc, to_doc = sorted([source_doc, reference_doc])
    links = read_links(index, from_doc, to_doc)
    source_is_from = from_doc == source_doc
    source, source_meta = read_document(archives.document(source_doc))
    reference, reference_meta = read_document(archives.document(reference_doc))

    counts = dict(links=len(links), source_only=0, reference_only=0, low_overlap=0,
                  missing_text_or_time=0, one_to_one=0, merged=0, timing_split=0)
    cues = []
    for left, right, overlap in links:
        source_ids, reference_ids = (left, right) if source_is_from else (right, left)
        if not source_ids or not reference_ids:
            counts["reference_only" if not source_ids else "source_only"] += 1
            continue
        one_to_one = len(source_ids) == len(reference_ids) == 1
        if (overlap is None and not one_to_one) or (overlap is not None and overlap < MIN_OVERLAP):
            counts["low_overlap"] += 1
            continue
        source_parts = [source[i] for i in source_ids if i in source]
        reference_parts = [reference[i] for i in reference_ids if i in reference]
        starts = [part[1] for part in source_parts if part[1] is not None]
        ends = [part[2] for part in source_parts if part[2] is not None]
        if not source_parts or not reference_parts or not starts or not ends or max(ends) <= min(starts):
            counts["missing_text_or_time"] += 1
            continue
        counts["one_to_one" if one_to_one else "merged"] += 1
        cues.append(dict(
            start_ms=min(starts), end_ms=max(ends),
            source=" ".join(part[0] for part in source_parts),
            reference=" ".join(part[0] for part in reference_parts),
            source_ids=source_ids, reference_ids=reference_ids, overlap=overlap,
            timing="original",
        ))

    # Two sentences cut from one subtitle block share its interval.  Split the
    # shared time by text length so reading-speed numbers are not halved.
    cues.sort(key=lambda cue: (cue["start_ms"], cue["end_ms"]))
    for current, following in zip(cues, cues[1:]):
        if following["start_ms"] < current["end_ms"]:
            low, high = current["start_ms"], max(current["end_ms"], following["end_ms"])
            weight = len(current["source"]) / (len(current["source"]) + len(following["source"]))
            cut = min(max(low + round((high - low) * weight), low + 1), high - 1)
            if cut <= low or cut >= high:
                continue
            current["end_ms"] = cut
            following["start_ms"] = cut
            following["end_ms"] = max(following["end_ms"], cut + 1)
            current["timing"] = following["timing"] = "split-shared-block"
    counts["timing_split"] = sum(cue["timing"] != "original" for cue in cues)
    assert all(cue["start_ms"] < cue["end_ms"] for cue in cues)

    target = output / dataset["pair"] / dataset["slug"]
    target.mkdir(parents=True, exist_ok=True)
    write_srt(target / "source.srt", cues, "source")
    write_srt(target / "reference.vi.srt", cues, "reference")
    with open(target / "pairs.jsonl", "w", encoding="utf-8") as out:
        for number, cue in enumerate(cues, 1):
            out.write(json.dumps({"index": number, **cue}, ensure_ascii=False) + "\n")
    meta = dict(
        pair=dataset["pair"], slug=dataset["slug"], title=dataset["title"], cues=len(cues),
        corpus="OPUS OpenSubtitles v2018", alignment_index=f"{OPUS}/xml/{index.name}",
        source_document=f"OpenSubtitles/raw/{source_doc}.xml",
        reference_document=f"OpenSubtitles/raw/{reference_doc}.xml",
        imdb_id="tt" + source_doc.split("/")[2].zfill(7),
        timestamps="real, from the source-language subtitle file",
        min_overlap=MIN_OVERLAP, counts=counts,
        source_meta=source_meta, reference_meta=reference_meta,
    )
    (target / "meta.json").write_text(json.dumps(meta, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"{dataset['pair']}/{dataset['slug']}: {len(cues)} cues {counts}", file=sys.stderr)
    return meta


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cache", type=Path,
                        default=Path(os.environ.get("BENCH_CACHE", Path.home() / ".cache/opencreator-bench")),
                        help="directory for large downloads (default $BENCH_CACHE or ~/.cache/opencreator-bench)")
    parser.add_argument("--output", type=Path, default=Path(__file__).resolve().parent / "data")
    parser.add_argument("--only", nargs="*", help="dataset slugs to build (default all)")
    parser.add_argument("--extra", type=Path,
                        help="JSON list of extra dataset entries (same keys as DATASETS) to build instead")
    args = parser.parse_args()
    datasets = json.loads(args.extra.read_text()) if args.extra else DATASETS
    archives = Archives(args.cache)
    built = [
        build(dataset, args.cache, args.output, archives)
        for dataset in datasets
        if not args.only or dataset["slug"] in args.only
    ]
    print(json.dumps([{k: m[k] for k in ("pair", "slug", "cues")} for m in built], indent=2))


if __name__ == "__main__":
    main()
