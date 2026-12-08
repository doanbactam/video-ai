#!/usr/bin/env python3
"""A latency-faithful stand-in for an OpenAI-compatible /v1/chat/completions.

Unlike a stub that answers one fixed sentence instantly, this server
  * waits a time-to-first-token and then "generates" at a tokens/second rate,
    so a request costs what its OUTPUT SIZE would cost at a real provider;
  * answers the app's real prompts (src/provider.rs) with the right JSON shape
    and realistic text: the human reference translation of each cue when a
    dataset is loaded, otherwise a deterministic pseudo-translation of similar
    length (digits and punctuation preserved);
  * enforces requests/minute and tokens/minute with HTTP 429, `retry-after`
    and OpenAI-style `x-ratelimit-*` headers;
  * can inject 5xx errors and malformed JSON at a given rate;
  * supports `stream: true` (SSE) and `response_format` (json_schema /
    json_object => the body is always valid JSON, never fenced or damaged);
  * enforces the model's context window and max output tokens
    (finish_reason "length");
  * logs every request to JSONL (start/end time, token estimates, concurrency).

Default latency numbers are the published ones for gpt-4o-mini on OpenAI's API
(see DEFAULTS / bench/README.md for sources); everything is a flag.

Prompt kinds recognised in the last user message:
  plain    {"target_language", "cues":[{"id","text"}]}
  plan     {"subtitle_excerpts":[[...]], "user_glossary":[...]}  -> {"terms":[...]}
  draft    {"before","after","cues":[{"id","duration_ms","text"}], "glossary"}
  review   same as draft plus "draft":[{"id","text"}]
  lines    non-JSON text whose lines look like "<id><sep><text>" (for future
           compact prompt formats): answered line by line in the same form
  other    anything else: a filler answer about half as long as the prompt
To teach the mock a new prompt format, extend classify() and build_reply().
"""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
from pathlib import Path
import random
import re
import sys
import threading
import time
import unicodedata

DEFAULTS = {
    # artificialanalysis.ai/models/gpt-4o-mini, OpenAI API, read 2026-12-08:
    # "time to first answer token 1.59s", "output speed 65 tok/s".
    "ttft_ms": 1590.0,
    "tokens_per_sec": 65.0,
    # Assumption (not published): spread of both numbers, log-normal sigma.
    "jitter": 0.25,
    # platform.openai.com/docs/models/gpt-4o-mini, read 2026-12-08: lowest paid
    # tier ("Build") 5,000 RPM / 2,000,000 TPM; 128,000 context; 16,384 output.
    "rpm": 5000,
    "tpm": 2_000_000,
    "context_window": 128_000,
    "max_output_tokens": 16_384,
}

HAN = re.compile(r"[㐀-䶿一-鿿豈-﫿]")
SYLLABLES = ("an bình cao chí dân đông gia hoa hải kim lâm minh nam ngọc phong quang sơn tâm thanh "
             "thiên trung văn xuân yên đức hòa khánh long mai nhân phúc quốc sinh thành tín vũ").split()

try:  # exact GPT-4o tokenizer when available, otherwise a calibrated estimate
    import tiktoken

    _ENCODING = tiktoken.get_encoding("o200k_base")
    TOKENIZER = "tiktoken o200k_base"

    def count_tokens(text):
        return len(_ENCODING.encode(text))
except Exception:  # noqa: BLE001 - optional dependency or blocked download
    TOKENIZER = "estimate (0.86 tok/Han char, 3.1 chars/tok Vietnamese, 4.2 chars/tok other Latin)"

    def count_tokens(text):
        han = len(HAN.findall(text))
        rest = len(text) - han
        accented = sum(1 for ch in text if ord(ch) > 0x7f and not HAN.match(ch))
        per_token = 3.1 if accented > 0.03 * max(rest, 1) else 4.2
        return max(1, math.ceil(han * 0.86 + rest / per_token))


def loose(text):
    text = unicodedata.normalize("NFC", text).lower()
    text = "".join(" " if unicodedata.category(ch)[0] in "PSZC" else ch for ch in text)
    return " ".join(text.split())


def stable_int(*parts):
    digest = hashlib.sha256("\x1f".join(map(str, parts)).encode("utf-8")).digest()
    return int.from_bytes(digest[:8], "big")


def pseudo_translate(text):
    """Deterministic Vietnamese-looking text of realistic length.

    One syllable per Han character, about 1.3 per Latin word; digits and
    punctuation are kept so number checks still mean something.
    """
    out = []
    for token in re.findall(r"\d+(?:[.,:]\d+)*|[㐀-鿿豈-﫿]|[^\W\d_]+|\S", text):
        if token[0].isdigit():
            out.append(token)
        elif HAN.match(token) or token[0].isalpha():
            pick = stable_int("syllable", token.lower())
            out.append(SYLLABLES[pick % len(SYLLABLES)])
            if not HAN.match(token) and pick % 10 < 3:
                out.append(SYLLABLES[(pick >> 8) % len(SYLLABLES)])
        elif out:
            out[-1] += token
        else:
            out.append(token)
    return " ".join(out) or "..."


class References:
    """Source text -> human translation, loaded from bench datasets."""

    def __init__(self):
        self.by_source = {}
        self.glossary = []

    def load(self, path):
        path = Path(path)
        if path.is_dir():
            path = path / "pairs.jsonl"
        with open(path, encoding="utf-8") as lines:
            for line in lines:
                row = json.loads(line)
                self.by_source.setdefault(loose(row["source"]), row["reference"])

    def load_glossary(self, path):
        for line in Path(path).read_text(encoding="utf-8").splitlines():
            source, _, target = line.partition("=")
            if source.strip() and target.strip() and not line.lstrip().startswith("#"):
                self.glossary.append((source.strip(), target.strip()))

    def translate(self, text):
        hit = self.by_source.get(loose(text))
        return (hit, True) if hit else (pseudo_translate(text), False)


# ------------------------------------------------------------------ prompt logic
def classify(content):
    try:
        prompt = json.loads(content)
    except ValueError:
        prompt = None
    if isinstance(prompt, dict):
        if "subtitle_excerpts" in prompt:
            return "plan", prompt
        if isinstance(prompt.get("cues"), list):
            if "draft" in prompt:
                return "review", prompt
            if "before" in prompt or "after" in prompt:
                return "draft", prompt
            return "plain", prompt
    lines = [line for line in content.splitlines() if line.strip()]
    if lines and all(re.match(r"^\s*\[?\d+\]?[\t|:.)]\s*\S", line) for line in lines):
        return "lines", lines
    return "other", content


def schema_keys(response_format):
    """Names for the array / id / text fields, taken from a json_schema if given."""
    keys = {"array": "translations", "id": "id", "text": "text"}
    try:
        schema = response_format["json_schema"]["schema"]
        for name, spec in schema["properties"].items():
            if spec.get("type") == "array":
                keys["array"] = name
                for field, field_spec in spec["items"]["properties"].items():
                    if field_spec.get("type") == "integer":
                        keys["id"] = field
                    elif field_spec.get("type") == "string":
                        keys["text"] = field
                break
    except (KeyError, TypeError, AttributeError):
        pass
    return keys


def plan_terms(prompt, references, limit):
    excerpts = [text for group in prompt.get("subtitle_excerpts", []) for text in (group if isinstance(group, list) else [group])]
    joined = "\n".join(map(str, excerpts))
    known = {term.get("source") for term in prompt.get("user_glossary") or [] if isinstance(term, dict)}
    terms = [(s, t) for s, t in references.glossary if s in joined and s not in known]
    if not terms:
        counts = {}
        if HAN.search(joined):
            for text in excerpts:
                for size in (2, 3):
                    for start in range(len(text) - size + 1):
                        gram = text[start:start + size]
                        if all(HAN.match(ch) for ch in gram):
                            counts[gram] = counts.get(gram, 0) + 1
        else:
            for text in excerpts:
                for word in re.findall(r"(?<=[a-z,] )[A-Z][a-z]{2,}", text):
                    counts[word] = counts.get(word, 0) + 1
        ranked = sorted((gram for gram, count in counts.items() if count >= 2), key=lambda g: (-counts[g], g))
        terms = [(gram, pseudo_translate(gram).title()) for gram in ranked]
    return [{"source": s, "target": t} for s, t in terms[:limit]]


def build_reply(kind, prompt, references, response_format, plan_limit):
    """Return (content text, cue count, cues answered from the reference)."""
    if kind == "plan":
        terms = plan_terms(prompt, references, plan_limit)
        return json.dumps({"terms": terms}, ensure_ascii=False), 0, 0
    if kind in ("plain", "draft", "review"):
        keys = schema_keys(response_format)
        entries, from_reference = [], 0
        for position, cue in enumerate(prompt["cues"]):
            if isinstance(cue, dict):
                cue_id, text = cue.get("id", position), str(cue.get("text", ""))
            else:
                cue_id, text = position, str(cue)
            translation, hit = references.translate(text)
            from_reference += hit
            entries.append({keys["id"]: cue_id, keys["text"]: translation})
        return json.dumps({keys["array"]: entries}, ensure_ascii=False), len(entries), from_reference
    if kind == "lines":
        out, from_reference = [], 0
        for line in prompt:
            prefix, text = re.match(r"^(\s*\[?\d+\]?[\t|:.)]\s*)(.*)$", line).groups()
            translation, hit = references.translate(text)
            from_reference += hit
            out.append(prefix + translation)
        return "\n".join(out), len(out), from_reference
    words = max(8, count_tokens(prompt) // 2)
    return " ".join(SYLLABLES[stable_int("filler", prompt, i) % len(SYLLABLES)] for i in range(words)), 0, 0


def damage(content, kind, rng):
    """Malformed answers of the kinds real models produce without structured output."""
    mode = rng.choice(["truncated", "missing_id", "prose"])
    if mode == "truncated":
        return content[: max(1, int(len(content) * rng.uniform(0.4, 0.9)))], mode
    if mode == "missing_id" and kind != "plan":
        try:
            data = json.loads(content)
            key = next(iter(data))
            if len(data[key]) > 1:
                del data[key][rng.randrange(len(data[key]))]
                return json.dumps(data, ensure_ascii=False), mode
        except (ValueError, TypeError, StopIteration):
            pass
    return "Here is the translation you asked for:\n" + content + "\nLet me know if you need anything else.", "prose"


# ------------------------------------------------------------------- rate limits
class Bucket:
    def __init__(self, per_minute, burst_seconds):
        self.limit = per_minute
        self.rate = per_minute / 60.0
        self.capacity = max(1.0, per_minute * burst_seconds / 60.0)
        self.level = self.capacity
        self.stamp = time.monotonic()

    def refill(self, now):
        self.level = min(self.capacity, self.level + (now - self.stamp) * self.rate)
        self.stamp = now

    def wait_for(self, amount):
        return max(0.0, (min(amount, self.capacity) - self.level) / self.rate)

    def reset_after(self):
        return (self.capacity - self.level) / self.rate


def go_duration(seconds):
    if seconds < 1:
        return f"{int(round(seconds * 1000))}ms"
    minutes, rest = divmod(seconds, 60)
    return f"{int(minutes)}m{rest:.0f}s" if minutes else f"{rest:.3f}".rstrip("0").rstrip(".") + "s"


class State:
    def __init__(self, args, references):
        self.args = args
        self.references = references
        self.lock = threading.Lock()
        self.started = time.monotonic()
        self.started_wall = time.time()
        self.in_flight = 0
        self.max_in_flight = 0
        self.sequence = 0
        self.attempts = {}
        self.requests = Bucket(args.rpm, args.burst_seconds) if args.rpm else None
        self.tokens = Bucket(args.tpm, args.burst_seconds) if args.tpm else None
        self.log = open(args.log, "a", encoding="utf-8", buffering=1) if args.log else None
        self.totals = {"requests": 0, "status": {}, "kinds": {}, "input_tokens": 0, "output_tokens": 0,
                       "malformed": 0, "from_reference_cues": 0, "pseudo_cues": 0}

    def sleep(self, seconds):
        if seconds > 0:
            time.sleep(seconds * self.args.time_scale)

    def rate_headers(self):
        headers = {}
        now = time.monotonic()
        for name, bucket in (("requests", self.requests), ("tokens", self.tokens)):
            if bucket:
                bucket.refill(now)
                headers[f"x-ratelimit-limit-{name}"] = str(bucket.limit)
                headers[f"x-ratelimit-remaining-{name}"] = str(max(0, int(bucket.level)))
                headers[f"x-ratelimit-reset-{name}"] = go_duration(bucket.reset_after())
        return headers

    def admit(self, token_cost):
        """Take from both buckets or say which limit was hit and for how long."""
        now = time.monotonic()
        waits = {}
        for name, bucket, amount in (("requests", self.requests, 1), ("tokens", self.tokens, token_cost)):
            if bucket:
                bucket.refill(now)
                if bucket.level < min(amount, bucket.capacity):
                    waits[name] = bucket.wait_for(amount)
        if waits:
            name = max(waits, key=waits.get)
            return name, waits[name]
        if self.requests:
            self.requests.level -= 1
        if self.tokens:
            self.tokens.level -= min(token_cost, self.tokens.capacity)
        return None, 0.0

    def record(self, entry):
        with self.lock:
            totals = self.totals
            totals["requests"] += 1
            totals["status"][str(entry["status"])] = totals["status"].get(str(entry["status"]), 0) + 1
            totals["kinds"][entry["kind"]] = totals["kinds"].get(entry["kind"], 0) + 1
            if entry["status"] == 200:
                totals["input_tokens"] += entry["input_tokens"]
                totals["output_tokens"] += entry["output_tokens"]
                totals["malformed"] += bool(entry.get("malformed"))
                totals["from_reference_cues"] += entry.get("from_reference", 0)
                totals["pseudo_cues"] += entry.get("cues", 0) - entry.get("from_reference", 0)
            if self.log:
                self.log.write(json.dumps(entry, ensure_ascii=False) + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    state = None

    def log_message(self, *_):
        pass

    def send_json(self, status, payload, headers=None):
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        state = self.state
        if self.path == "/__stats":
            with state.lock:
                payload = dict(state.totals, max_in_flight=state.max_in_flight, in_flight=state.in_flight,
                               uptime_s=round(time.monotonic() - state.started, 3), tokenizer=TOKENIZER,
                               config={k: str(v) if isinstance(v, Path) else v
                                       for k, v in vars(state.args).items() if k not in ("pairs", "glossary")})
            self.send_json(200, payload)
        elif self.path.rstrip("/").endswith("/models"):
            self.send_json(200, {"object": "list", "data": [{"id": state.args.model, "object": "model"}]})
        else:
            self.send_json(404, {"error": {"message": "not found", "type": "invalid_request_error"}})

    def do_POST(self):
        state = self.state
        args = state.args
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if not self.path.split("?")[0].rstrip("/").endswith("/chat/completions"):
            return self.send_json(404, {"error": {"message": "unknown route", "type": "invalid_request_error"}})

        started = time.monotonic()
        with state.lock:
            state.in_flight += 1
            state.max_in_flight = max(state.max_in_flight, state.in_flight)
            state.sequence += 1
            sequence = state.sequence
            in_flight = state.in_flight
            body_key = hashlib.sha256(raw).hexdigest()
            attempt = state.attempts[body_key] = state.attempts.get(body_key, 0) + 1
        entry = {"seq": sequence, "t_start": round(started - state.started, 4), "in_flight_at_start": in_flight,
                 "attempt": attempt, "kind": "invalid", "stream": False, "input_tokens": 0, "output_tokens": 0}
        try:
            self.respond(raw, entry, random.Random(stable_int(args.seed, body_key, attempt)))
        except (BrokenPipeError, ConnectionResetError):
            entry["status"] = entry.get("status", 499)
            entry["client_disconnected"] = True
            self.close_connection = True
        finally:
            ended = time.monotonic()
            with state.lock:
                state.in_flight -= 1
            entry["t_end"] = round(ended - state.started, 4)
            entry["duration_ms"] = round((ended - started) * 1000, 1)
            entry.setdefault("status", 500)
            state.record(entry)

    def respond(self, raw, entry, rng):
        state = self.state
        args = state.args
        try:
            request = json.loads(raw)
            messages = request["messages"]
            content = next(m["content"] for m in reversed(messages) if m.get("role") == "user")
            if not isinstance(content, str):
                content = " ".join(part.get("text", "") for part in content if isinstance(part, dict))
        except (ValueError, KeyError, StopIteration, TypeError, AttributeError):
            entry["status"] = 400
            return self.send_json(400, {"error": {"message": "invalid chat completion request",
                                                  "type": "invalid_request_error"}})

        response_format = request.get("response_format") or {}
        structured = response_format.get("type") in ("json_schema", "json_object")
        stream = bool(request.get("stream"))
        kind, prompt = classify(content)
        reply, cues, from_reference = build_reply(kind, prompt, state.references, response_format, args.plan_terms)
        input_tokens = sum(count_tokens(str(m.get("content", ""))) + 4 for m in messages) + 3
        output_tokens = count_tokens(reply)
        entry.update(kind=kind, stream=stream, structured=structured, cues=cues, from_reference=from_reference,
                     input_tokens=input_tokens, model=request.get("model"))

        if input_tokens > args.context_window:
            entry["status"] = 400
            return self.send_json(400, {"error": {
                "message": f"This model's maximum context length is {args.context_window} tokens.",
                "type": "invalid_request_error", "code": "context_length_exceeded"}})

        with state.lock:
            limited, wait = state.admit(input_tokens + output_tokens)
            headers = state.rate_headers()
        if limited:
            entry["status"] = 429
            entry["limited_by"] = limited
            headers["retry-after"] = str(max(1, math.ceil(wait)))
            headers["retry-after-ms"] = str(int(wait * 1000) + 1)
            state.sleep(0.05)
            return self.send_json(429, {"error": {
                "message": f"Rate limit reached for {request.get('model')} on {limited} per min. "
                           f"Please try again in {go_duration(wait)}.",
                "type": limited, "param": None, "code": "rate_limit_exceeded"}}, headers)

        factor = lambda: math.exp(rng.gauss(0, args.jitter)) if args.jitter else 1.0  # noqa: E731
        ttft = args.ttft_ms / 1000 * factor() + input_tokens / 1000 * args.ttft_per_1k_input_ms / 1000
        speed = args.tokens_per_sec / factor()

        if rng.random() < args.error_rate:
            entry["status"] = status = rng.choice([500, 502, 503])
            state.sleep(ttft * rng.uniform(0.1, 1.0))
            return self.send_json(status, {"error": {"message": "The server had an error while processing your request.",
                                                     "type": "server_error", "code": None}}, headers)

        if not structured:
            if rng.random() < args.malformed_rate:
                reply, entry["malformed"] = damage(reply, kind, rng)
            elif rng.random() < args.fence_rate:
                reply, entry["fenced"] = f"```json\n{reply}\n```", True
            output_tokens = count_tokens(reply)

        finish_reason = "stop"
        limit = min([args.max_output_tokens] + [request[k] for k in ("max_tokens", "max_completion_tokens")
                                                if isinstance(request.get(k), int)])
        if output_tokens > limit:
            reply = reply[: int(len(reply) * limit / output_tokens)]
            output_tokens, finish_reason = limit, "length"
        entry.update(output_tokens=output_tokens, finish_reason=finish_reason,
                     ttft_ms=round(ttft * 1000, 1), tokens_per_sec=round(speed, 1), status=200)
        usage = {"prompt_tokens": input_tokens, "completion_tokens": output_tokens,
                 "total_tokens": input_tokens + output_tokens}
        base = {"id": f"chatcmpl-mock-{entry['seq']}", "created": int(time.time()),
                "model": request.get("model") or args.model}

        if not stream:
            state.sleep(ttft + output_tokens / speed)
            return self.send_json(200, dict(base, object="chat.completion", usage=usage, choices=[{
                "index": 0, "message": {"role": "assistant", "content": reply}, "finish_reason": finish_reason,
            }]), headers)

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        for name, value in headers.items():
            self.send_header(name, value)
        self.end_headers()

        def event(payload):
            data = ("data: " + (payload if isinstance(payload, str) else json.dumps(payload, ensure_ascii=False))
                    + "\n\n").encode("utf-8")
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()

        state.sleep(ttft)
        pieces = max(1, math.ceil(output_tokens / args.stream_chunk_tokens))
        step = math.ceil(len(reply) / pieces)
        chunk = dict(base, object="chat.completion.chunk")
        event(dict(chunk, choices=[{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None}]))
        for index in range(pieces):
            state.sleep(output_tokens / pieces / speed)
            event(dict(chunk, choices=[{"index": 0, "delta": {"content": reply[index * step:(index + 1) * step]},
                                        "finish_reason": None}]))
        event(dict(chunk, choices=[{"index": 0, "delta": {}, "finish_reason": finish_reason}]))
        if (request.get("stream_options") or {}).get("include_usage"):
            event(dict(chunk, choices=[], usage=usage))
        event("[DONE]")
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


class Server(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 256


def parser():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=0, help="0 picks a free port (printed on stdout)")
    p.add_argument("--model", default="gpt-4o-mini")
    p.add_argument("--ttft-ms", type=float, default=DEFAULTS["ttft_ms"], help="mean time to first token")
    p.add_argument("--ttft-per-1k-input-ms", type=float, default=0.0, help="extra TTFT per 1000 prompt tokens")
    p.add_argument("--tokens-per-sec", type=float, default=DEFAULTS["tokens_per_sec"], help="output speed")
    p.add_argument("--jitter", type=float, default=DEFAULTS["jitter"], help="log-normal sigma of TTFT and speed (0 = none)")
    p.add_argument("--rpm", type=int, default=DEFAULTS["rpm"], help="requests per minute before HTTP 429 (0 = unlimited)")
    p.add_argument("--tpm", type=int, default=DEFAULTS["tpm"], help="tokens per minute before HTTP 429 (0 = unlimited)")
    p.add_argument("--burst-seconds", type=float, default=60.0,
                   help="bucket size as seconds of quota; 60 = a full minute may be spent at once")
    p.add_argument("--error-rate", type=float, default=0.0, help="probability of a 500/502/503")
    p.add_argument("--malformed-rate", type=float, default=0.0,
                   help="probability of broken JSON (ignored when response_format asks for JSON)")
    p.add_argument("--fence-rate", type=float, default=0.0, help="probability of a ```json fenced (still valid) answer")
    p.add_argument("--context-window", type=int, default=DEFAULTS["context_window"])
    p.add_argument("--max-output-tokens", type=int, default=DEFAULTS["max_output_tokens"])
    p.add_argument("--stream-chunk-tokens", type=int, default=4, help="tokens per SSE event")
    p.add_argument("--plan-terms", type=int, default=24, help="max terms returned to the terminology prompt")
    p.add_argument("--time-scale", type=float, default=1.0,
                   help="multiply every delay (0.1 = 10x faster smoke test; NOT for reported numbers)")
    p.add_argument("--seed", type=int, default=0)
    p.add_argument("--pairs", nargs="*", default=[], help="pairs.jsonl files or dataset directories to answer from")
    p.add_argument("--glossary", nargs="*", default=[], help="glossary files answered to the terminology prompt")
    p.add_argument("--log", type=Path, help="append one JSON line per request")
    return p


def main():
    args = parser().parse_args()
    references = References()
    for path in args.pairs:
        references.load(path)
    for path in args.glossary:
        references.load_glossary(path)
    Handler.state = State(args, references)
    server = Server((args.host, args.port), Handler)
    print(json.dumps({"listening": f"http://{args.host}:{server.server_address[1]}/v1",
                      "reference_lines": len(references.by_source), "tokenizer": TOKENIZER}), flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
