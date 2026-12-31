#!/usr/bin/env python3
"""Rino state-classification pipeline.

Subcommands:
  collect  Turn Rino logs into candidate pause cases (text + behavior after).
  label    Ask Claude Code CLI to label cases cut/open/done/send, then split
           them into tune/holdout and save a golden JSONL dataset.
  run      Evaluate a READ prompt against labeled suites using the OpenCode
           endpoint, reporting accuracy, confusion matrix and latency.
  review   Ask Claude Code CLI to review an uncommitted src/writer.rs change.

Data (candidates, golden labels, suites) lives in the repository under
rino/eval/ (suites/, candidates.jsonl, gold.jsonl). The transcripts come from
your personal dictation logs, so review before committing them.

Claude Code CLI is used with Opus at low effort by default:
  claude -p ... --model opus --effort low
Each invocation loads a large cached system prompt, so labeling batches cases
into one call. Pass --dry-run to inspect without spending tokens.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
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
    Path.home() / "Library/Logs/Rino.previous.log",
    Path.home() / "Library/Logs/Rino.log",
]
LLM_URL = "https://opencode.ai/inference/go/v1/chat/completions"
STATES = ("cut", "open", "done", "send")
DEFAULT_MODEL = "muse-ember-1.1"
DEFAULT_EFFORT = "minimal"
DEFAULT_CLAUDE_MODEL = "opus"
DEFAULT_CLAUDE_EFFORT = "low"

STATE_DEFINITIONS = """\
- "send": they told you, in any words, to send this message or that they are finished. It has to be said to you about this message, not be part of what the reader should do or know.
- "cut" (Incomplete): the last sentence stops in the middle, so words must still follow, or they end by telling you that they are still thinking or to wait.
- "open" (Maybe more): the last sentence is whole, but it only leads up to something they have clearly announced and not said yet.
- "done" (Complete): everything else. When in doubt, "done".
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
    p = path or ROOT / "src" / "writer.rs"
    src = p.read_text()
    m = re.search(r'const READ: &str = r#"(.*?)"#;', src, re.S)
    if not m:
        raise SystemExit(f"could not find READ prompt in {p}")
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

LINE_RE = re.compile(r"(\S+)\s+INFO (rino::wake|rino::run): (.*)")
HEARD_RE = re.compile(r'heard (?:English|Hindi) "(.*)"$')
READING_STATE_RE = re.compile(r"Reading \{.*state: (\w+).*\} after")


def parse_logs(log_paths: list[Path]):
    """Return sessions; each session is a list of ('heard'|'reading'|'sent'|'cleared', data)."""
    sessions = []
    events = []
    for p in log_paths:
        if not p.exists():
            continue
        for raw in p.read_text(errors="replace").splitlines():
            m = LINE_RE.match(raw.strip())
            if not m:
                continue
            ts, mod, msg = m.groups()
            if mod == "rino::wake":
                hm = HEARD_RE.match(msg)
                if hm:
                    text = hm.group(1)
                    if text.strip():
                        events.append(("heard", text.strip(), ts, p.name))
                    continue
                rm = READING_STATE_RE.match(msg)
                if rm:
                    events.append(("reading", rm.group(1), ts, p.name))
                    continue
                if msg.startswith("sent after"):
                    events.append(("sent", "auto", ts, p.name))
                    sessions.append(events)
                    events = []
                elif msg.startswith("sent by click"):
                    events.append(("sent", "click", ts, p.name))
                    sessions.append(events)
                    events = []
                elif msg.startswith("cleared"):
                    events.append(("cleared", "", ts, p.name))
                    sessions.append(events)
                    events = []
            else:
                if msg.startswith('message "') and events:
                    sessions.append(events)
                    events = []
    if events:
        sessions.append(events)
    return sessions


def collect_candidates(log_paths: list[Path], dedupe: bool = True) -> list[dict]:
    sessions = parse_logs(log_paths)
    out = []
    seen = set()
    for session_no, events in enumerate(sessions):
        heard = []
        for i, (kind, data, ts, source) in enumerate(events):
            if kind == "heard":
                heard.append(data)
                continue
            if kind != "reading":
                continue
            text = " ".join(heard).strip()
            if not text:
                continue
            if dedupe and text in seen:
                continue
            seen.add(text)
            # What happened after this reading?
            after = ""
            next_heard = ""
            for j in range(i + 1, len(events)):
                k2, d2, _, _ = events[j]
                if k2 == "heard":
                    next_heard = d2
                    after = f'speaker went on to say: "{d2}"'
                    break
                if k2 == "sent":
                    after = "auto-sent after silence" if d2 == "auto" else "user clicked Send"
                    break
                if k2 == "cleared":
                    after = "user clicked Clear"
                    break
            if not after:
                after = "session ended with no further speech logged"
            cid = hashlib.sha1(f"{source}:{ts}:{text}:{data}".encode()).hexdigest()[:12]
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
                }
            )
    return out


def cmd_collect(args):
    logs = [Path(p).expanduser() for p in args.logs] if args.logs else LOG_FILES
    cands = collect_candidates(logs, dedupe=not args.keep_duplicates)
    out = Path(args.out).expanduser() if args.out else data_dir() / "candidates.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w") as f:
        for c in cands:
            f.write(json.dumps(c, ensure_ascii=False) + "\n")
    print(f"wrote {len(cands)} candidate cases from {len(logs)} log file(s) to {out}")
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


def build_label_prompt(batch: list[dict]) -> str:
    cases = [
        {"id": c["id"], "text": c["text"], "after_this_pause": c.get("after", "")}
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

Cases:
{json.dumps(cases, ensure_ascii=False, indent=1)}

Return ONLY a JSON array, one object per case in the same order:
[{{"id": "...", "state": "cut|open|done|send", "confidence": 0.0, "reason": "short"}}]"""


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
        }
    return labels, meta


def stable_split(cid: str, holdout: float) -> str:
    n = int(hashlib.sha1(cid.encode()).hexdigest()[:8], 16) / 0xFFFFFFFF
    return "holdout" if n < holdout else "tune"


def cmd_label(args):
    inp = Path(args.inp).expanduser() if args.inp else data_dir() / "candidates.jsonl"
    out = Path(args.out).expanduser() if args.out else data_dir() / "gold.jsonl"
    if not inp.exists():
        raise SystemExit(f"no candidates file at {inp}; run collect first")
    cands = [json.loads(l) for l in inp.read_text().splitlines() if l.strip()]
    existing = []
    if out.exists() and args.only_missing:
        existing = [json.loads(l) for l in out.read_text().splitlines() if l.strip()]
    have = {c["id"] for c in existing}
    todo = [c for c in cands if c["id"] not in have]
    if args.limit:
        todo = todo[: args.limit]
    if not todo:
        print("nothing new to label")
        return
    if args.dry_run:
        print(build_label_prompt(todo[: args.batch_size]))
        print(f"\n[dry run] {len(todo)} case(s), {args.model}/{args.effort}")
        return
    # Annotate all cases; Claude gets them in batches (fewer CLI calls = less cost).
    labels = {}
    total_cost = 0.0
    waited = 0.0
    for start in range(0, len(todo), args.batch_size):
        batch = todo[start : start + args.batch_size]
        print(f"labeling {start + 1}-{start + len(batch)} of {len(todo)} ...", flush=True)
        got, meta = label_batch(batch, args.model, args.effort)
        labels.update(got)
        if isinstance(meta.get("cost_usd"), (int, float)):
            total_cost += meta["cost_usd"]
        print(
            f"  done ({len(got)} cases, cost {meta.get('cost_usd')})",
            flush=True,
        )
    by_id = {c["id"]: c for c in cands}
    records = list(existing)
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
                "labeler": f"claude:{args.model}/{args.effort}",
                "split": stable_split(c["id"], args.holdout),
            }
        )
        records.append(r)
        done_ids.add(c["id"])
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w") as f:
        for r in records:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    counts = {}
    for r in records:
        counts[r["state"]] = counts.get(r["state"], 0) + 1
    splits = {}
    for r in records:
        splits[r.get("split", "tune")] = splits.get(r.get("split", "tune"), 0) + 1
    print(f"wrote {len(records)} labeled cases to {out}")
    print("states:", counts, "splits:", splits, f"claude cost this run: ${total_cost:.3f}")


# --------------------------------------------------------------------------
# run (OpenCode endpoint)
# --------------------------------------------------------------------------


def reading_schema() -> dict:
    return {
        "type": "object",
        "additionalProperties": False,
        "required": ["kind", "what", "ending", "state", "leave_out", "side", "box", "text", "begun"],
        "properties": {
            "kind": {
                "enum": ["message", "open", "click", "write", "steps", "language", "hello"],
                "type": "string",
            },
            "what": {"type": ["string", "null"]},
            "ending": {"type": "string"},
            "state": {"enum": ["cut", "open", "done", "send"], "type": "string"},
            "leave_out": {"type": "array", "items": {"type": "string"}},
            "side": {"type": ["string", "null"]},
            "box": {"type": ["integer", "null"]},
            "text": {"type": ["string", "null"]},
            "begun": {"type": ["string", "null"]},
        },
    }


def ask_open_code(prompt: str, text: str, model: str, effort: str, timeout: int = 30):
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
                    "content": json.dumps(
                        {
                            "said": text,
                            "boxes": {"1": "Ask anything"},
                            "app": "OpenCode",
                            "window": "OpenCode",
                            "apps": ["OpenCode", "Safari"],
                        }
                    ),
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
    suites = sorted((d / "suites").glob("*.jsonl")) if (d / "suites").exists() else []
    if suites:
        return suites
    gold = d / "gold.jsonl"
    if gold.exists():
        return [gold]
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
        if args.split:
            cases = [c for c in cases if c.get("split") == args.split]
        if args.limit:
            cases = cases[: args.limit]
        suite_name = suite_path.stem
        for rnd in range(1, args.rounds + 1):
            with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
                results = list(
                    ex.map(
                        lambda c: ask_open_code(prompt, c["text"], args.model, args.effort),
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
            correct = len(cases) - len(wrong) - errs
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
    l.add_argument("--holdout", type=float, default=0.3)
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
    r.add_argument("--split", choices=("tune", "holdout"), help="only run cases with this split")
    r.add_argument("--limit", type=int)
    r.add_argument("--show-confusion", action="store_true")
    r.add_argument("--json-out")
    r.add_argument("--require-perfect", action="store_true")
    r.set_defaults(fn=cmd_run)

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
