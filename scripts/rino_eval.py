#!/usr/bin/env python3
"""Rino state-classification pipeline.

Subcommands:
  collect  Turn Rino logs into candidate pause cases (text + behavior after).
  label    Ask Claude Code CLI to label cases cut/open/done/send. A click on Send
           labels its case without Claude.
  run      Evaluate a READ prompt against labeled suites using the OpenCode
           endpoint, reporting accuracy, confusion matrix and latency.
  status   Say how many cases there are, and what is worth doing next. Free.
  compare  Test a new prompt against the old one, on cases it was never tuned on.
  review   Ask Claude Code CLI to review an uncommitted src/writer.rs change.

Data (candidates, golden labels, suites) lives in the repository under
rino/eval/ (suites/, candidates.jsonl, gold.jsonl). The transcripts come from
your personal dictation logs, so those stay on this Mac.

Claude Code CLI is used with Opus at low effort by default:
  claude -p ... --model opus --effort low
Each invocation loads a large cached system prompt, so labeling batches cases
into one call. Pass --dry-run to inspect without spending tokens.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime
import hashlib
import json
import os
import random
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA_DIR = ROOT / "eval"
LOG_FILES = [
    Path.home() / "Library/Logs/Rino.older.log",
    Path.home() / "Library/Logs/Rino.previous.log",
    Path.home() / "Library/Logs/Rino.log",
]
LLM_URL = "https://opencode.ai/inference/go/v1/chat/completions"
STATES = ("cut", "open", "done", "send")
CLICKED = "user clicked Send"
# The part of the labelled cases that is never tuned on: the newest ones of the first
# labels, and then every new message with this chance.
HOLDOUT = 0.3
HOLDOUT_NEW = 0.5
# What Rino logs about the end of a pause.
FATES = {
    "went_on": "the speaker went on",
    "sent_by_silence": "auto-sent after silence",
    "sent_by_voice": "the speaker told Rino to send it",
    "sent_by_click": CLICKED,
    "carried_out": "Rino did what it was asked to do",
    "cleared": "user clicked Clear",
    "canceled": "user canceled the message",
}
DEFAULT_MODEL = "muse-ember-1.1"
DEFAULT_EFFORT = "minimal"
DEFAULT_CLAUDE_MODEL = "opus"
DEFAULT_CLAUDE_EFFORT = "low"

STATE_DEFINITIONS = """\
- "send": they told you, in any words, to send this message or that they are finished. It has to be said to you about this message, not be part of what the reader should do or know.
- "cut" (Incomplete): the last sentence stops in the middle, so words must still follow, or they end by telling you that they are still thinking or to wait, or the whole, with misheard words put right, makes no sense to anyone: loose remarks that have nothing to do with each other, or only the way into a point that is still missing, such as what it is not about or what they are going to talk about.
- "open" (Maybe more): the last sentence is whole, but it only leads up to something they have clearly announced and not said yet.
- "done" (Complete): everything else. When in doubt, "done". An answer, a choice, a yes, or a no to something the reader did or said is whole, however short. You don't see the conversation, so the reader may well know what "it" or "the other one" is.
"""


def data_dir() -> Path:
    d = DATA_DIR
    d.mkdir(parents=True, exist_ok=True)
    return d


def read_env() -> dict:
    env = {}
    for p in (ROOT.parent / ".env", ROOT / ".env"):
        if not p.exists():
            continue
        for line in p.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            env[k.strip()] = v.strip().strip('"').strip("'")
    env.update(os.environ)
    return env


def api_key() -> str:
    key = read_env().get("OPENCODE_API_KEY")
    if not key:
        raise SystemExit("OPENCODE_API_KEY not found in environment or ../.env")
    return key


def read_prompt_from_writer(path: Path | None = None) -> str:
    return prompt_in((path or ROOT / "src" / "writer.rs").read_text())


def prompt_in(source: str) -> str:
    m = re.search(r'const READ: &str = r#"(.*?)"#;', source, re.S)
    if not m:
        raise SystemExit("could not find the READ prompt")
    return m.group(1)


def extract_json_value(text: str):
    """Parse a JSON value from Claude's text, tolerating code fences."""
    text = text.strip()
    if text.startswith("```"):
        text = re.sub(r"^```[a-zA-Z0-9_-]*\s*", "", text)
        text = re.sub(r"\s*```$", "", text)
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    for opener, closer in (("[", "]"), ("{", "}")):
        start, end = text.find(opener), text.rfind(closer)
        if start != -1 and end > start:
            try:
                return json.loads(text[start : end + 1])
            except json.JSONDecodeError:
                continue
    raise ValueError(f"no JSON found in: {text[:200]!r}")


# --------------------------------------------------------------------------
# collect
# --------------------------------------------------------------------------

# Speech this soon after a message was sent may be the rest of it.
SOON_S = 8.0

LINE_RE = re.compile(r"(\S+)\s+INFO (rino::wake|rino::check|rino::run|rino::writer): (.*)")
HEARD_RE = re.compile(r'heard (?:English|Hindi) "(.*)"$')
READING_STATE_RE = re.compile(r"Reading \{.*state: (\w+).*\} after")


def read_request(message: str) -> dict | None:
    """What Rino asked the LLM about a pause, and its answer. Not for steps of a request."""
    if not message.startswith("asked {"):
        return None
    try:
        asked = json.loads(message.removeprefix("asked "))
    except ValueError:
        return None
    is_reading = asked.get("task") == "read" and isinstance(asked.get("input"), dict)
    return asked if is_reading and not asked["input"].get("step") else None


def parse_logs(log_paths: list[Path]):
    """Return sessions; each session is a list of events: kind, data, time, log, request.

    The kind is heard, reading, sent, resumed or cleared. Only a reading has a request,
    and only from Rino versions that log what they ask the LLM.
    """
    sessions = []
    events = []
    request = None
    for p in log_paths:
        if not p.exists():
            continue
        began = None
        for raw in p.read_text(errors="replace").splitlines():
            m = LINE_RE.match(raw.strip())
            if not m:
                continue
            ts, mod, msg = m.groups()
            if mod == "rino::writer":
                asked = read_request(msg)
                request = asked or request
            elif mod in ("rino::wake", "rino::check"):
                if msg.startswith("speech began"):
                    began = ts
                    continue
                hm = HEARD_RE.match(msg)
                if hm:
                    text = hm.group(1)
                    if text.strip():
                        events.append(("heard", text.strip(), began or ts, p.name, None))
                    began = None
                    continue
                rm = READING_STATE_RE.match(msg)
                if rm:
                    events.append(("reading", rm.group(1), ts, p.name, request))
                    request = None
                    continue
                if msg.startswith("sent after"):
                    events.append(("sent", "auto", ts, p.name, None))
                    sessions.append(events)
                    events = []
                elif msg.startswith("sent by click"):
                    events.append(("sent", "click", ts, p.name, None))
                    sessions.append(events)
                    events = []
                elif msg.startswith("cleared"):
                    events.append(("cleared", "", ts, p.name, None))
                    sessions.append(events)
                    events = []
            else:
                if msg.startswith('message "') and events:
                    sessions.append(events)
                    events = []
                elif msg.startswith("not finished") and sessions:
                    # Sent too early, and the speaker stopped it by going on.
                    sessions[-1].append(("resumed", "", ts, p.name, None))
    if events:
        sessions.append(events)
    return sessions


def parse_fates(log_paths: list[Path]) -> dict:
    """What became of the message after each pause, by the number of the pause."""
    fates = {}
    for path in log_paths:
        for line in path.read_text(errors="replace").splitlines() if path.exists() else []:
            m = LINE_RE.match(line.strip())
            if m and m[3].startswith("pause {"):
                try:
                    end = json.loads(m[3].removeprefix("pause "))
                except ValueError:
                    continue
                fates[end.get("pause")] = end
    return fates


def seconds_between(a: str, b: str) -> float:
    at = lambda t: datetime.datetime.fromisoformat(t.replace("Z", "+00:00"))
    return (at(b) - at(a)).total_seconds()


def message_soon_after(sessions: list[list], sent: str) -> dict | None:
    """What the speaker said right after a message went off by itself."""
    for events in sessions:
        heard = [(data, ts) for kind, data, ts, *_ in events if kind == "heard"]
        if heard:
            gap = seconds_between(sent, heard[0][1])
            text = " ".join(data for data, _ in heard)
            return {"after_s": round(gap, 1), "text": text} if 0 <= gap <= SOON_S else None
    return None


def merge_cases(old: list[dict], new: list[dict]) -> list[dict]:
    """Keeps the old cases: the logs they came from may be gone. They only get what was
    not known yet, such as the end of a message that was still being spoken."""
    key = lambda c: (c.get("time"), c["text"])
    found = {key(c): c for c in new}
    known = {key(c) for c in old}
    filled = []
    for case in old:
        now = found.get(key(case), {})
        missing = {k: now[k] for k in ("request", "fate") if now.get(k) and not case.get(k)}
        if missing.get("fate"):
            missing["after"] = now["after"]
        filled.append({**case, **missing})
    return sorted(filled + [c for c in new if key(c) not in known], key=lambda c: c["time"])


def read_jsonl(path: Path) -> list[dict]:
    if not path.exists():
        return []
    return [json.loads(l) for l in path.read_text().splitlines() if l.strip()]


def write_jsonl(path: Path, rows: list[dict]):
    """Replaces the file at once, so a stop in between loses nothing."""
    path.parent.mkdir(parents=True, exist_ok=True)
    new = path.with_suffix(".new")
    new.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows))
    new.replace(path)


def letters(text: str) -> str:
    return " ".join(re.findall(r"\w+", text.lower()))


def is_only_closed(later: list, text: str) -> bool:
    """Whether the speaker only added that it should be sent. The LLM's own answer says
    which of the words were for Rino."""
    for kind, state, _, _, request in later:
        if kind != "reading":
            continue
        if state != "Send" or not request or not isinstance(request.get("answer"), dict):
            return False
        said = letters(request["input"].get("said", ""))
        added = said.removeprefix(letters(text)).strip()
        for_rino = letters(" ".join(request["answer"].get("leave_out") or []))
        return bool(added) and said != added and added in for_rino
    return False


def collect_candidates(log_paths: list[Path], dedupe: bool = True) -> list[dict]:
    sessions = parse_logs(log_paths)
    fates = parse_fates(log_paths)
    out = []
    seen = set()
    for session_no, events in enumerate(sessions):
        heard = []
        for i, (kind, data, ts, source, request) in enumerate(events):
            if kind == "heard":
                heard.append(data)
                continue
            if kind != "reading":
                continue
            text = " ".join(heard).strip()
            if request:
                # Also what was said before Rino began to send it and was stopped.
                text = request["input"].get("said") or text
            if not text:
                continue
            if dedupe and text in seen:
                continue
            seen.add(text)
            # What happened after this reading?
            after = ""
            next_message = None
            next_heard = ""
            for j in range(i + 1, len(events)):
                k2, d2, *_ = events[j]
                if k2 == "heard":
                    next_heard = d2
                    after = f'speaker went on to say: "{d2}"'
                    break
                if k2 == "sent":
                    after = "auto-sent after silence" if d2 == "auto" else CLICKED
                    if d2 == "auto":
                        next_message = message_soon_after(sessions[session_no + 1 :], events[j][2])
                    break
                if k2 == "cleared":
                    after = "user clicked Clear"
                    break
            if not after:
                after = "session ended with no further speech logged"
            if any(kind == "resumed" for kind, *_ in events[i + 1 :]) and next_message:
                after = "Rino began to send it after silence, but the speaker went on"
            fate = fates.get((request or {}).get("pause"))
            if fate and fate.get("fate") in FATES:
                went_on = fate["fate"] == "went_on" and next_heard
                after = after if went_on or "began to send" in after else FATES[fate["fate"]]
            # A log changes its name, so that is no part of the id.
            cid = hashlib.sha1(f"{ts}:{text}:{data}".encode()).hexdigest()[:12]
            out.append(
                {
                    "id": cid,
                    "text": text,
                    "time": ts,
                    "source": source,
                    "session": session_no,
                    "rino_predicted": data,
                    "after": after,
                    "next_heard": next_heard,
                    "next_message": next_message,
                    "request": request,
                    "fate": fate,
                    "only_closed": is_only_closed(events[i + 1 :], text),
                }
            )
    return out


def cmd_collect(args):
    logs = [Path(p).expanduser() for p in args.logs] if args.logs else LOG_FILES
    cands = collect_candidates(logs, dedupe=not args.keep_duplicates)
    out = Path(args.out).expanduser() if args.out else data_dir() / "candidates.jsonl"
    old = read_jsonl(out)
    cands = merge_cases(old, cands)
    write_jsonl(out, cands)
    print(f"{len(cands)} candidate cases in {out}, {len(cands) - len(old)} of them new")
    by_state = {}
    for c in cands:
        by_state[c["rino_predicted"]] = by_state.get(c["rino_predicted"], 0) + 1
    print("Rino's previous states:", by_state)


# --------------------------------------------------------------------------
# label with Claude Code CLI
# --------------------------------------------------------------------------


def find_claude() -> str:
    exe = shutil.which("claude")
    if not exe:
        for p in (Path.home() / ".local/bin/claude", Path("/opt/homebrew/bin/claude")):
            if p.exists():
                return str(p)
        raise SystemExit("claude CLI not found in PATH")
    return exe


def claude_prompt(prompt: str, model: str, effort: str, timeout: int = 300) -> tuple[str, dict]:
    env = os.environ.copy()
    env["PATH"] = f"{Path.home()}/.local/bin:{Path.home()}/.cargo/bin:" + env.get("PATH", "")
    cmd = [
        find_claude(),
        "-p",
        prompt,
        "--model",
        model,
        "--effort",
        effort,
        "--no-session-persistence",
        "--tools",
        "",
        "--output-format",
        "json",
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, env=env)
    if res.returncode != 0:
        raise SystemExit(f"claude CLI failed ({res.returncode}): {res.stderr[:1000]}")
    try:
        wrapper = json.loads(res.stdout)
    except json.JSONDecodeError as e:
        raise SystemExit(f"claude CLI returned non-JSON: {res.stdout[:500]} ({e})")
    if wrapper.get("is_error"):
        raise SystemExit(f"claude CLI error: {wrapper.get('result') or wrapper}")
    result = wrapper.get("result", "")
    meta = {
        "model_usage": wrapper.get("modelUsage"),
        "cost_usd": wrapper.get("total_cost_usd"),
    }
    return result, meta


def label_by_behaviour(case: dict) -> dict | None:
    """What the speaker did can say that a message was finished, whatever Rino thought."""
    if case.get("rino_predicted") == "Send":
        return None
    if case.get("after") == CLICKED:
        why = "the speaker clicked Send"
    elif case.get("only_closed"):
        why = "the speaker only added that it should be sent"
    else:
        return None
    return {"state": "done", "confidence": 1.0, "reason": why}


def build_label_prompt(batch: list[dict]) -> str:
    cases = [
        {
            "id": c["id"],
            "text": c["text"],
            "after_this_pause": c.get("after", ""),
            "next_message": c.get("next_message"),
        }
        for c in batch
    ]
    return f"""You label transcripts from Rino, a voice dictation app. Rino decides at each pause whether the speaker is finished, so it can show Complete, Maybe more or Incomplete.

The app's four states:
{STATE_DEFINITIONS}
Important:
- The text comes from a weak speech recogniser. It mishears words and names. Ellipses ("..."), question marks and capitals only show where it paused, never whether the speaker is finished.
- Judge by the meaning of the last sentence as the speaker intended it. Earlier rambling, repetitions, self-corrections and broken earlier sentences do not make a message unfinished.
- "after_this_pause" says what happened next in the app (the speaker went on to say something, or it auto-sent after silence). Use it only as context: speakers also pause after a complete sentence and then resume. Decide mainly from the text.
- Be strict: "cut" only when the last words clearly need words to follow (dangling article/preposition/conjunction/ordinal/verb/announcement), or when the speaker says they are still thinking or to wait. "open" only when the last sentence is whole but clearly announces something not said yet (including an announced list not finished). Otherwise "done". "send" only when they tell Rino to send this message or say they are finished.
- "next_message", if it is there, is what they said within seconds after this one had gone off by itself. "sent_early" is true only if it carries on the same thought, so the two belonged in one message. A new request, an answer or a reaction to what came back is false. This must not change "state", which is about the text alone.

Cases:
{json.dumps(cases, ensure_ascii=False, indent=1)}

Return ONLY a JSON array, one object per case in the same order:
[{{"id": "...", "state": "cut|open|done|send", "confidence": 0.0, "sent_early": false, "reason": "short"}}]"""


def label_batch(batch: list[dict], model: str, effort: str) -> tuple[dict, dict]:
    prompt = build_label_prompt(batch)
    result, meta = claude_prompt(prompt, model, effort)
    parsed = extract_json_value(result)
    if isinstance(parsed, dict):
        for key in ("labels", "cases", "results", "items"):
            if isinstance(parsed.get(key), list):
                parsed = parsed[key]
                break
    if not isinstance(parsed, list):
        raise SystemExit(f"Claude labels were not a list: {str(parsed)[:400]}")
    by_id = {item.get("id"): item for item in parsed if isinstance(item, dict)}
    missing = [c["id"] for c in batch if c["id"] not in by_id]
    if missing:
        raise SystemExit(f"Claude omitted labels for: {missing}")
    labels = {}
    for c in batch:
        item = by_id[c["id"]]
        state = str(item.get("state", "")).strip().lower()
        if state not in STATES:
            raise SystemExit(f"bad state {state!r} for {c['id']}")
        labels[c["id"]] = {
            "state": state,
            "confidence": item.get("confidence"),
            "reason": item.get("reason", ""),
            "sent_early": bool(c.get("next_message")) and item.get("sent_early") is True,
        }
    return labels, meta


def split_by_time(cases: list[dict], holdout: float = HOLDOUT) -> tuple[list[dict], list[dict]]:
    """The older cases to tune on, and the newest to check with. A message that grew
    from pause to pause stays in one part."""
    cases = sorted(cases, key=lambda c: c["time"])
    at = round(len(cases) * (1 - holdout))
    while 0 < at < len(cases) and cases[at]["text"].startswith(cases[at - 1]["text"]):
        at += 1
    return cases[:at], cases[at:]


def is_picked(case: dict) -> bool:
    """A coin flip that comes out the same every time."""
    return int(hashlib.sha1(f"part:{case['id']}".encode()).hexdigest()[:8], 16) < HOLDOUT_NEW * 2**32


def with_parts(cases: list[dict]) -> list[dict]:
    """Gives every case its part, "tune" or "test", which it keeps forever."""
    cases = sorted(cases, key=lambda c: c["time"])
    if not any(c.get("part") for c in cases):
        tune, _ = split_by_time(cases)
        return [{**c, "part": "tune" if i < len(tune) else "test"} for i, c in enumerate(cases)]
    done = []
    for case in cases:
        part = case.get("part")
        if not part and done and case["text"].startswith(done[-1]["text"]):
            # A message that grew from pause to pause stays in one part.
            part = done[-1]["part"]
        done.append({**case, "part": part or ("test" if is_picked(case) else "tune")})
    return done


def cmd_label(args):
    inp = Path(args.inp).expanduser() if args.inp else data_dir() / "candidates.jsonl"
    out = Path(args.out).expanduser() if args.out else data_dir() / "gold.jsonl"
    if not inp.exists():
        raise SystemExit(f"no candidates file at {inp}; run collect first")
    cands = read_jsonl(inp)
    existing = read_jsonl(out) if args.only_missing else []
    have = {(c.get("time"), c["text"]) for c in existing}
    todo = [c for c in cands if (c.get("time"), c["text"]) not in have]
    if args.limit:
        todo = todo[: args.limit]
    if not todo:
        print("nothing new to label")
        return
    if args.dry_run:
        print(build_label_prompt([c for c in todo if not label_by_behaviour(c)][: args.batch_size]))
        print(f"\n[dry run] {len(todo)} case(s), {args.model}/{args.effort}")
        return
    # Annotate all cases; Claude gets them in batches (fewer CLI calls = less cost).
    labels = {c["id"]: label for c in todo if (label := label_by_behaviour(c))}
    clicked = set(labels)
    unclear = [c for c in todo if c["id"] not in clicked]
    total_cost = 0.0
    for start in range(0, len(unclear), args.batch_size):
        batch = unclear[start : start + args.batch_size]
        print(f"labeling {start + 1}-{start + len(batch)} of {len(unclear)} ...", flush=True)
        got, meta = label_batch(batch, args.model, args.effort)
        labels.update(got)
        if isinstance(meta.get("cost_usd"), (int, float)):
            total_cost += meta["cost_usd"]
        print(
            f"  done ({len(got)} cases, cost {meta.get('cost_usd')})",
            flush=True,
        )
    records = with_parts(existing)
    done_ids = {r["id"] for r in records}
    for c in todo:
        if c["id"] in done_ids:
            continue
        lab = labels[c["id"]]
        r = dict(c)
        r.update(
            {
                "state": lab["state"],
                "label_confidence": lab["confidence"],
                "label_reason": lab["reason"],
                "sent_early": lab.get("sent_early", False),
                "labeler": "speaker" if c["id"] in clicked else f"claude:{args.model}/{args.effort}",
            }
        )
        records.append(r)
        done_ids.add(c["id"])
    records = with_parts(records)
    write_jsonl(out, records)
    counts = {}
    for r in records:
        counts[r["state"]] = counts.get(r["state"], 0) + 1
    print(f"wrote {len(records)} labeled cases to {out}")
    held = sum(r.get("labeler") == "speaker" and r["rino_predicted"] != "Done" for r in records)
    early = sum(bool(r.get("sent_early")) for r in records)
    print(f"wrongly held back: {held}, sent too early: {early}")
    print("states:", counts, f"claude cost this run: ${total_cost:.3f}")


# --------------------------------------------------------------------------
# run (OpenCode endpoint)
# --------------------------------------------------------------------------


def reading_schema() -> dict:
    return {
        "type": "object",
        "additionalProperties": False,
        "required": ["kind", "what", "ending", "state", "why", "leave_out", "side", "box", "text", "begun"],
        "properties": {
            "kind": {
                "enum": ["message", "open", "click", "write", "steps", "escape", "language", "hello", "note"],
                "type": "string",
            },
            "what": {"type": ["string", "null"]},
            "ending": {"type": "string"},
            "state": {"enum": ["cut", "open", "done", "send"], "type": "string"},
            "why": {"type": ["string", "null"]},
            "leave_out": {"type": "array", "items": {"type": "string"}},
            "side": {"type": ["string", "null"]},
            "box": {"type": ["integer", "null"]},
            "text": {"type": ["string", "null"]},
            "begun": {"type": ["string", "null"]},
        },
    }


def without_last_mark(said: str) -> str:
    """As `without_last_mark` in src/writer.rs does for English."""
    words = said.rstrip(" \n\t.?!…,।")
    return words + ("?" if "?" in said[len(words):] else "")


def input_of(case: dict) -> dict:
    """What the LLM gets for a case: what Rino really sent, or a plain window without that."""
    if case.get("request"):
        return case["request"]["input"]
    return {
        "said": without_last_mark(case["text"]),
        "boxes": {"1": "Ask anything"},
        "app": "OpenCode",
        "window": "OpenCode",
        "apps": ["OpenCode", "Safari"],
    }


def ask_open_code(prompt: str, case: dict, model: str, effort: str, timeout: int = 30):
    body = json.dumps(
        {
            "model": model,
            "reasoning_effort": effort,
            "max_tokens": 4000,
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "answer", "strict": True, "schema": reading_schema()},
            },
            "messages": [
                {"role": "system", "content": prompt},
                {
                    "role": "user",
                    "content": json.dumps(input_of(case)),
                },
            ],
        }
    ).encode()
    req = urllib.request.Request(
        LLM_URL,
        data=body,
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {api_key()}",
            "User-Agent": "rino-eval/1",
            "x-opencode-session": "rino-eval",
        },
    )
    t0 = time.time()
    for attempt in range(4):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                data = json.load(r)
            content = data["choices"][0]["message"]["content"]
            obj = extract_json_value(content)
            return obj["state"], time.time() - t0, None
        except urllib.error.HTTPError as e:
            if e.code in (429, 500, 502, 503) and attempt < 3:
                time.sleep(1.5 * (attempt + 1))
                continue
            return None, time.time() - t0, f"HTTP {e.code}"
        except Exception as e:  # noqa: BLE001
            if attempt < 3:
                time.sleep(1.0)
                continue
            return None, time.time() - t0, str(e)


def load_suite(path: Path) -> list[dict]:
    cases = []
    for line in path.read_text().splitlines():
        if not line.strip():
            continue
        r = json.loads(line)
        if "text" not in r:
            if "said" in r:
                r["text"] = r["said"]
            else:
                raise SystemExit(f"case without text in {path}: {r}")
        state = r.get("state")
        if state not in STATES:
            raise SystemExit(f"case without valid state in {path}: {r}")
        cases.append(r)
    return cases


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    v = sorted(values)
    idx = min(len(v) - 1, int(round((len(v) - 1) * p)))
    return v[idx]


def default_suites() -> list[Path]:
    d = data_dir()
    # Cases from logs are in the gold file, so a suite of them would count twice.
    suites = [p for p in sorted((d / "suites").glob("*.jsonl")) if not p.name.startswith("log_")]
    gold = d / "gold.jsonl"
    if gold.exists():
        suites.append(gold)
    if suites:
        return suites
    raise SystemExit(f"no suites found under {d}; seed {d}/suites/*.jsonl or pass --suite")


def cmd_run(args):
    suites = [Path(p).expanduser() for p in args.suite] if args.suite else default_suites()
    prompt = Path(args.prompt).expanduser().read_text() if args.prompt else read_prompt_from_writer()
    if args.block:
        block = Path(args.block).expanduser().read_text()
        if not block.startswith("\n"):
            block = "\n" + block
        prompt = prompt + block
    all_results = []
    failures_total = 0
    errors_total = 0
    for suite_path in suites:
        cases = load_suite(suite_path)
        if suite_path.stem == "gold":
            part = "test" if args.split == "holdout" else "tune"
            cases = [c for c in with_parts(cases) if c["part"] == part]
        elif args.split == "holdout":
            continue
        if args.limit:
            cases = cases[: args.limit]
        suite_name = suite_path.stem
        for rnd in range(1, args.rounds + 1):
            with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
                results = list(
                    ex.map(
                        lambda c: ask_open_code(prompt, c, args.model, args.effort),
                        cases,
                    )
                )
            wrong = []
            lat = []
            errs = 0
            conf = {(a, b): 0 for a in STATES for b in STATES}
            for c, (got, dt, err) in zip(cases, results):
                want = c["state"]
                if err:
                    errs += 1
                    wrong.append((c, want, got, err))
                    continue
                lat.append(dt)
                conf[(want, got)] += 1
                if got != want:
                    wrong.append((c, want, got, None))
            correct = len(cases) - len(wrong)
            failures_total += len(wrong) - errs
            errors_total += errs
            acc = 100.0 * correct / len(cases) if cases else 0.0
            print(
                f"{suite_name} round {rnd}: {correct}/{len(cases)} ({acc:.1f}%), "
                f"median {percentile(lat, 0.5):.2f}s, p95 {percentile(lat, 0.95):.2f}s, errors {errs}"
            )
            for c, want, got, err in wrong:
                tag = "ERR" if err else got
                print(f"   want {want:4} got {str(tag):4} | {c['text'][:110]}")
            if len(cases) <= 40 or args.show_confusion:
                print("   confusion (rows expected, cols predicted):")
                print("            " + " ".join(f"{s:>6}" for s in STATES))
                for a in STATES:
                    row = " ".join(f"{conf[(a, b)]:6}" for b in STATES)
                    print(f"   {a:8} {row}")
            all_results.append(
                {
                    "suite": suite_name,
                    "round": rnd,
                    "cases": len(cases),
                    "correct": correct,
                    "error": errs,
                    "accuracy": acc,
                    "median_s": percentile(lat, 0.5),
                    "p95_s": percentile(lat, 0.95),
                    "confusion": {f"{a}->{b}": n for (a, b), n in conf.items() if n},
                    "misses": [
                        {"text": c["text"], "want": want, "got": got, "error": err}
                        for c, want, got, err in wrong
                    ],
                }
            )
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(all_results, indent=2, ensure_ascii=False))
        print(f"results written to {args.json_out}")
    if errors_total:
        raise SystemExit(1)
    if args.require_perfect and failures_total:
        raise SystemExit(1)


# --------------------------------------------------------------------------
# compare a new prompt with the old one
# --------------------------------------------------------------------------

# Fewer test cases than this prove nothing, and some must be unfinished messages.
ENOUGH_CASES = 50
ENOUGH_UNFINISHED = 10
# As many new cases as Claude labels in one call.
ENOUGH_TO_LABEL = 25
# A win must be less likely than this to be chance.
CHANCE = 0.05
# On cases that may have been tuned on, a smaller loss than this is chance.
NOISE = 1.0
UNFINISHED = ("cut", "open")


def what_is_missing(test: list[dict]) -> str:
    """Why the test cases can't prove anything yet, or nothing."""
    unfinished = sum(c["state"] in UNFINISHED for c in test)
    missing = []
    if len(test) < ENOUGH_CASES:
        missing.append(f"{len(test)} of {ENOUGH_CASES} test cases")
    if unfinished < ENOUGH_UNFINISHED:
        missing.append(f"{unfinished} of {ENOUGH_UNFINISHED} unfinished ones among them")
    return " and ".join(missing)


def messages_of(cases: list[dict]) -> list[int]:
    """The number of the message that each case belongs to. The pauses of one message are
    much alike, so they count as one piece of evidence."""
    numbers, last, number = {}, None, -1
    for i in sorted(range(len(cases)), key=lambda i: cases[i].get("time") or ""):
        if last is None or not cases[i]["text"].startswith(last):
            number += 1
        last = cases[i]["text"]
        numbers[i] = number
    return [numbers[i] for i in range(len(cases))]


def chance_of(gains: list[float], tries: int = 20000) -> float:
    """How often two equally good prompts would differ at least this much: each message
    could then just as well have gone the other way."""
    gains = [g for g in gains if g]
    total = sum(gains)
    if total <= 0:
        return 1.0
    flip = random.Random(1)
    as_good = sum(sum(g if flip.random() < 0.5 else -g for g in gains) >= total - 1e-9 for _ in range(tries))
    return (as_good + 1) / (tries + 1)


def verdict(rows: list[dict], gains: list[float], limit: float) -> tuple[bool, str]:
    """Whether to take the new prompt. `rows` has the average of right answers and of
    unfinished messages sent, per part. `gains` has what each test message gained."""
    sent = {v: sum(r[f"{v}_sent"] for r in rows) for v in ("old", "new")}
    if sent["new"] > sent["old"] + 1e-9:
        return False, (
            "keep the old prompt: the new one sends more unfinished messages "
            f"({sent['new']:.1f} instead of {sent['old']:.1f})"
        )
    worse = [r["part"] for r in rows if r["new"] < r["old"] - NOISE]
    if worse:
        return False, f"keep the old prompt: worse on {', '.join(worse)}"
    chance = chance_of(gains)
    if chance >= limit:
        return False, (
            f"not proven: a prompt that is no better does this well in {chance:.0%} of tries, "
            f"and it must be under {limit:.1%}"
        )
    return True, f"take the new prompt: better on cases it was never tuned on ({chance:.1%} chance of luck)"


def without_copies(cases: list[dict], *prompts: str) -> list[dict]:
    """Leaves out cases that a prompt has as an example: it knows their answer."""
    known = [f" {letters(p)} " for p in prompts]
    is_copy = lambda c: len(c["text"].split()) > 2 and any(f" {letters(c['text'])} " in p for p in known)
    return [c for c in cases if not is_copy(c)]


def count_try(path: Path, prompt: str, test: int) -> int:
    """Notes that this prompt is tested, and returns how many were on mostly the same test
    cases. Of many prompts that are no better, one wins by luck."""
    tries = read_jsonl(path)
    name = hashlib.sha1(prompt.encode()).hexdigest()[:12]
    now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    write_jsonl(path, tries + [{"time": now, "prompt": name, "test_cases": test}])
    return len({t["prompt"] for t in tries if t["test_cases"] * 2 >= test} | {name})


def cmd_status(args):
    cands = read_jsonl(data_dir() / "candidates.jsonl")
    gold = with_parts(read_jsonl(data_dir() / "gold.jsonl"))
    have = {(c.get("time"), c["text"]) for c in gold}
    new = sum((c.get("time"), c["text"]) not in have for c in cands)
    test = [c for c in gold if c["part"] == "test" and not c.get("sent_early")]
    print(f"{len(cands)} cases collected, {len(gold)} labeled, {new} not labeled yet")
    for part in ("tune", "test"):
        states = [c["state"] for c in gold if c["part"] == part]
        print(f"{part}: {len(states)} cases,", ", ".join(f"{states.count(s)} {s}" for s in STATES))
    if new >= ENOUGH_TO_LABEL:
        print("label: worth it")
    else:
        print(f"label: wait, {new} of {ENOUGH_TO_LABEL} new cases")
    missing = what_is_missing(test)
    print(f"compare: wait, {missing}" if missing else "compare: ready")


def cmd_compare(args):
    old_source = subprocess.run(
        ["git", "show", f"{args.base}:src/writer.rs"], cwd=ROOT, capture_output=True, text=True
    )
    if old_source.returncode != 0:
        raise SystemExit(old_source.stderr.strip())
    old = prompt_in(old_source.stdout)
    new = Path(args.prompt).expanduser().read_text() if args.prompt else read_prompt_from_writer()
    if args.block:
        new += "\n" + Path(args.block).expanduser().read_text()
    if old == new:
        raise SystemExit("both prompts are the same")
    parts = {}
    for path in default_suites():
        cases = load_suite(path)
        if path.stem == "gold":
            cases = with_parts(cases)
            for part in ("tune", "test"):
                parts[part] = [c for c in cases if c["part"] == part]
        else:
            parts[path.stem] = cases
    known = sum(len(c) for c in parts.values())
    parts = {k: without_copies(v, old, new) for k, v in parts.items()}
    if copies := known - sum(len(c) for c in parts.values()):
        print(f"{copies} cases left out: a prompt has them as examples")
    # What was sent early looks finished in the text, so it counts by itself.
    early = [c for name in ("tune", "test") for c in parts.get(name, []) if c.get("sent_early")]
    parts = {k: [c for c in v if not c.get("sent_early")] for k, v in parts.items()}
    test = parts.get("test", [])
    missing = what_is_missing(test)
    if missing and not args.anyway:
        raise SystemExit(f"not proven: only {missing}. Nothing was asked")
    if early:
        parts["early"] = early
    jobs = [(n, i, v) for n, c in parts.items() for i in range(len(c)) for v in ("old", "new")]
    jobs *= args.rounds
    prompts = {"old": old, "new": new}
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        answers = list(
            ex.map(
                lambda j: ask_open_code(prompts[j[2]], parts[j[0]][j[1]], args.model, args.effort),
                jobs,
            )
        )
    failed = sum(bool(err) for _, _, err in answers)
    if failed:
        raise SystemExit(f"{failed} of {len(jobs)} calls failed, so there is no fair result")

    # The share of rounds in which each case was right, and was sent though unfinished.
    good, sent = {}, {}
    for job, (state, _, _) in zip(jobs, answers):
        want = parts[job[0]][job[1]]["state"]
        # An early one is better held a little longer.
        is_right = state in UNFINISHED if job[0] == "early" else state == want
        is_sent = job[0] != "early" and want in UNFINISHED and state in ("done", "send")
        good[job] = good.get(job, 0) + is_right / args.rounds
        sent[job] = sent.get(job, 0) + is_sent / args.rounds
    total = lambda of, n, v: sum(of[n, i, v] for i in range(len(parts[n])))
    rows = [
        {
            "part": n,
            "cases": len(c),
            **{v: total(good, n, v) for v in ("old", "new")},
            **{f"{v}_sent": total(sent, n, v) for v in ("old", "new")},
        }
        for n, c in parts.items()
    ]
    print(f"{'part':16} {'cases':>5} {'old':>7} {'new':>7}   unfinished but sent, old and new")
    for r in rows:
        print(
            f"{r['part']:16} {r['cases']:5} {r['old']:7.1f} {r['new']:7.1f}"
            f"   {r['old_sent']:.1f} {r['new_sent']:.1f}"
        )
    for state in STATES:
        of = [i for i, c in enumerate(test) if c["state"] == state]
        by = [sum(good["test", i, v] for i in of) for v in ("old", "new")]
        print(f"  test, {state:10} {len(of):5} {by[0]:7.1f} {by[1]:7.1f}")
    for v in ("old", "new"):
        times = [t for (_, _, w), (_, t, _) in zip(jobs, answers) if w == v]
        print(f"median time {v}: {percentile(times, 0.5):.2f}s")
    if missing:
        raise SystemExit(f"not proven: only {missing}")
    gains = {}
    for i, message in enumerate(messages_of(test)):
        gain = good["test", i, "new"] - good["test", i, "old"]
        gains[message] = gains.get(message, 0) + gain
    tries = count_try(data_dir() / "compared.jsonl", new, len(test))
    if tries > 1:
        print(f"{tries} prompts were tested on these cases, so the win must be clearer")
    is_better, why = verdict(rows, [round(g, 6) for g in gains.values()], CHANCE / tries)
    print(why)
    if not is_better:
        raise SystemExit(1)


# --------------------------------------------------------------------------
# review with Claude Code CLI
# --------------------------------------------------------------------------


def build_review_prompt(diff: str, test_output: str) -> str:
    return f"""You are reviewing an uncommitted prompt change for Rino, a macOS voice dictation app (Rust).

The change should only add few-shot state examples/rules to the end of the READ system prompt in src/writer.rs. That prompt makes an LLM answer with a JSON `Reading` whose `state` is one of cut/open/done/send, shown to the speaker as Incomplete / Maybe more / Complete.

Review the diff below. Check:
1. Only prompt text in READ changed; schema, state parsing and other logic are untouched.
2. The state examples are internally consistent with the definitions:
   - send: tells Rino to send this message or says they are finished
   - cut: last sentence stops mid-way, or says still thinking/to wait
   - open: last sentence is whole but only announces something not said yet
   - done: everything else; ASR noise, ellipses and later self-corrections do not make it cut
   Flag any example whose label looks wrong or any rule that contradicts another rule or would cause dangerous mislabeling (e.g. marking incomplete prompts done or stripping content).
3. The block sits at the end of the READ raw string and the Rust raw string still compiles (no `"#` terminator issue).
4. Tests passed (output below).

Do NOT edit any files. Return ONLY strict JSON:
{{"verdict": "approve" | "revise", "issues": ["..."], "summary": "..."}}
Approve if there are no substantive problems; minor wording suggestions may be listed in issues but should not block approval.

DIFF:
```
{diff}
```

TEST OUTPUT:
```
{test_output}
```"""


def cmd_review(args):
    diff = subprocess.run(
        ["git", "diff", "HEAD", "--", "src/writer.rs"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    ).stdout
    if args.diff_file:
        diff = Path(args.diff_file).expanduser().read_text()
    if not diff.strip():
        raise SystemExit("no diff found for src/writer.rs")
    if args.test_output:
        test_output = Path(args.test_output).expanduser().read_text()
    else:
        env = os.environ.copy()
        env["PATH"] = f"{Path.home()}/.cargo/bin:" + env.get("PATH", "")
        r = subprocess.run(
            ["cargo", "test", "--quiet"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            env=env,
        )
        test_output = (r.stdout + "\n" + r.stderr).strip()[-4000:]
        if r.returncode != 0:
            print(test_output)
            raise SystemExit("cargo test failed; not reviewing")
    prompt = build_review_prompt(diff, test_output)
    if args.dry_run:
        print(prompt)
        print(f"\n[dry run] {args.model}/{args.effort}")
        return
    result, meta = claude_prompt(prompt, args.model, args.effort)
    parsed = extract_json_value(result)
    if not isinstance(parsed, dict) or "verdict" not in parsed:
        raise SystemExit(f"unexpected review JSON: {str(parsed)[:500]}")
    print(f"verdict: {parsed['verdict']}")
    if parsed.get("summary"):
        print(parsed["summary"])
    for issue in parsed.get("issues", []):
        print(" -", issue)
    print(f"cost: ${meta.get('cost_usd')}")
    raise SystemExit(0 if parsed["verdict"] == "approve" else 1)


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    c = sub.add_parser("collect", help="parse logs into candidate pause cases")
    c.add_argument("--logs", action="append", help="log file(s); default Rino.previous.log + Rino.log")
    c.add_argument("--out", help="output JSONL (default: <data-dir>/candidates.jsonl)")
    c.add_argument("--keep-duplicates", action="store_true")
    c.set_defaults(fn=cmd_collect)

    l = sub.add_parser("label", help="label candidates with Claude Code CLI and make gold.jsonl")
    l.add_argument("--in", dest="inp", help="candidates JSONL (default <data-dir>/candidates.jsonl)")
    l.add_argument("--out", help="gold JSONL (default <data-dir>/gold.jsonl)")
    l.add_argument("--model", default=DEFAULT_CLAUDE_MODEL)
    l.add_argument("--effort", default=DEFAULT_CLAUDE_EFFORT)
    l.add_argument("--batch-size", type=int, default=25, help="cases per Claude CLI call")
    l.add_argument("--limit", type=int, help="label at most N new cases")
    l.add_argument("--only-missing", action="store_true", default=True)
    l.add_argument("--no-only-missing", dest="only_missing", action="store_false")
    l.add_argument("--dry-run", action="store_true")
    l.set_defaults(fn=cmd_label)

    r = sub.add_parser("run", help="evaluate a prompt against labeled JSONL suites")
    r.add_argument("--suite", action="append", help="dataset JSONL; repeatable (default <data-dir>/suites/*.jsonl)")
    r.add_argument("--prompt", help="full system prompt file (default READ from src/writer.rs)")
    r.add_argument("--block", help="append this text file to the prompt (candidate examples/rules)")
    r.add_argument("--model", default=DEFAULT_MODEL)
    r.add_argument("--effort", default=DEFAULT_EFFORT)
    r.add_argument("--rounds", type=int, default=1)
    r.add_argument("--workers", type=int, default=8)
    r.add_argument("--split", choices=("tune", "holdout"), help="of the cases from logs: those to tune on (default) or the test cases")
    r.add_argument("--limit", type=int)
    r.add_argument("--show-confusion", action="store_true")
    r.add_argument("--json-out")
    r.add_argument("--require-perfect", action="store_true")
    r.set_defaults(fn=cmd_run)

    s = sub.add_parser("status", help="what is there, and what is worth doing next")
    s.set_defaults(fn=cmd_status)

    m = sub.add_parser("compare", help="is a new prompt better than the old one, on unseen cases too?")
    m.add_argument("--anyway", action="store_true", help="also with too few cases, without a verdict")
    m.add_argument("--base", default="main", help="git revision with the old prompt (default main)")
    m.add_argument("--prompt", help="new prompt file (default READ from src/writer.rs)")
    m.add_argument("--block", help="add this text file to the new prompt")
    m.add_argument("--model", default=DEFAULT_MODEL)
    m.add_argument("--effort", default=DEFAULT_EFFORT)
    m.add_argument("--rounds", type=int, default=3)
    m.add_argument("--workers", type=int, default=8)
    m.set_defaults(fn=cmd_compare)

    v = sub.add_parser("review", help="review uncommitted writer.rs change with Claude Code CLI")
    v.add_argument("--diff-file", help="use this diff instead of git diff HEAD -- src/writer.rs")
    v.add_argument("--test-output", help="file with cargo test output (default runs cargo test)")
    v.add_argument("--model", default=DEFAULT_CLAUDE_MODEL)
    v.add_argument("--effort", default=DEFAULT_CLAUDE_EFFORT)
    v.add_argument("--dry-run", action="store_true")
    v.set_defaults(fn=cmd_review)

    args = ap.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
