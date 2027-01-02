#!/usr/bin/env python3
"""Labels the pauses that Rino recorded: what the speaker meant, and what Rino did.

It proposes labels by rule, and lists the pauses that someone has to read. Their answers
stay in recordings-decisions.json. What the speaker said about a message in Rino's
settings (feedback.jsonl) comes first, and nothing changes where there is none. All files are private and stay next to the recordings.
How to decide is in .claude/skills/rino-recordings/SKILL.md.
"""

import argparse
import collections
import json
import os
import re
import wave
from pathlib import Path

DATA = Path.home() / "Library/Application Support/rino"
MEANT = ("finished", "more-to-come", "command", "unsure")
SENT = ("sent_by_silence", "sent_by_voice", "sent_by_click")
# A message begun this soon after one was sent may be the rest of it.
SOON_MS = 10_000


def load(folder: Path) -> dict[int, list[dict]]:
    """The pauses of each message, in order."""
    messages = collections.defaultdict(list)
    for path in folder.glob("*.json"):
        pause = json.loads(path.read_text())
        with wave.open(str(path.with_suffix(".wav"))) as sound:
            pause["seconds"] = sound.getnframes() / sound.getframerate()
        pause["file"] = path.stem
        messages[pause["message"]].append(pause)
    for pauses in messages.values():
        pauses.sort(key=lambda p: p["pause"])
    return dict(sorted(messages.items()))


def load_feedback(path: Path) -> list[dict]:
    """The newest feedback on each message, in the order of sending."""
    newest = {}
    if path.exists():
        for line in path.read_text().splitlines():
            if line.strip():
                said = json.loads(line)
                newest[said["sent_at"]] = said
    return [newest[at] for at in sorted(newest)]


def ends_with_an_order(pause: dict) -> bool:
    """Whether the last words were left out of what Rino sent. Unknown before 0.1.108."""
    words = [re.sub(r"\W", "", w.lower()) for w in pause["heard"].split()]
    sent = re.sub(r"\W", "", (pause.get("would_send") or "").lower())
    return bool(sent) and "".join(words[-3:]) not in sent[-60:]


def propose(pause: dict, after: dict | None, after_is_closing: bool) -> tuple[str, str, str]:
    """What the speaker meant, the evidence, and why someone has to check it, if so."""
    fate = pause["fate"]
    if fate == "carried_out":
        return "command", "carried out as a command", ""
    if pause.get("only_closing"):
        return "command", "only closing words", ""
    if fate in SENT:
        check = ""
        if fate == "sent_by_voice":
            check = "is this piece only closing words, or does it end with them?"
        elif ends_with_an_order(pause):
            check = "it ends with words that were not sent: an order to Rino?"
        return "finished", "sent, and nothing more in this message", check
    if fate == "went_on" and after:
        if after_is_closing:
            return "finished", "then only closing words", "had they asked Rino to wait?"
        check = "said Complete, but they went on" if pause["state"] in ("Done", "Send") else ""
        return "more-to-come", "went on in the same message", check
    return "unsure", f"fate {fate}, with nothing after it", "what did they want?"


def verdict(meant: str, state: str | None) -> str:
    """What Rino did, next to what was meant."""
    if meant in ("command", "unsure"):
        return meant
    if state is None:
        return "no-verdict"
    if (state in ("Done", "Send")) == (meant == "finished"):
        return "correct"
    return "false-incomplete" if meant == "finished" else "false-complete"


def label(
    messages: dict[int, list[dict]], decisions: dict[str, dict], feedback: list[dict] = ()
) -> list[dict]:
    rows, sent_at = [], None
    said_about = {f["message"]: f for f in feedback if f["message"]}
    for message, pauses in messages.items():
        begun = pauses[0]["pause"] - pauses[0]["seconds"] * 1000
        if rows and sent_at and begun - sent_at < SOON_MS and not rows[-1]["decided"] and rows[-1]["liked"] is None:
            soon = "the next message began soon after: was this sent too early?"
            rows[-1]["check"] = "; ".join(c for c in (soon, rows[-1]["check"]) if c)
        for i, pause in enumerate(pauses):
            after = pauses[i + 1] if i + 1 < len(pauses) else None
            decided_after = decisions.get(str(after["pause"]), {}) if after else {}
            closing = bool(after) and (
                after.get("only_closing") or decided_after.get("meant") == "command"
            )
            meant, evidence, check = propose(pause, after, closing)
            decision = decisions.get(str(pause["pause"]))
            if decision:
                meant, evidence, check = decision["meant"], decision["because"], ""
                if meant not in MEANT:
                    raise SystemExit(f"{pause['pause']}: meant must be one of {MEANT}")
            # It was given about the whole message, once it was sent.
            said = said_about.get(message) if after is None else None
            problem = said.get("problem", "") if said and not said["liked"] else ""
            if problem == "too_early" and not decision:
                # Nothing but the speaker's word shows this.
                meant, evidence, check = "more-to-come", "they said it was sent too early", ""
            elif problem in ("text", "place"):
                pass  # Another problem, so the label stands.
            elif said and not said["liked"] and (decision or {}).get("feedback") != said["reason"]:
                check = f"DISLIKED: {problem} {said['reason'] or 'no reason given'}"
            silence = pause["after_ms"] - after["seconds"] * 1000 if after else None
            rows.append({
                "file": pause["file"],
                "message": message,
                "pause": pause["pause"],
                "prompt": pause["heard"],
                "piece": pause["text"],
                "meant": meant,
                "evidence": evidence,
                "state": pause["state"],
                "language": pause["language"],
                "why": pause.get("why"),
                "fate": pause["fate"],
                "silence_ms": round(silence) if silence is not None else None,
                "rino": verdict(meant, pause["state"]),
                "liked": said["liked"] if said else None,
                "problem": problem or None,
                "reason": said["reason"] if said else None,
                "check": check,
                "decided": bool(decision),
            })
        last = pauses[-1]
        sent_at = last["pause"] + last["after_ms"] if last["fate"] in SENT else None
    return rows


def write_private(path: Path, text: str) -> None:
    with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as file:
        file.write(text)


def audit(rows: list[dict]) -> str:
    lines, message = ["# What was meant, and what Rino did"], None
    for r in rows:
        if r["message"] != message:
            message = r["message"]
            lines += ["", f"## {message}", "", "| Pause | Piece ends | Meant | State | Fate | Rino | Evidence | Check |", "|---|" + "---|" * 7]
        cells = [r["pause"], r["piece"][-60:], r["meant"], r["state"], r["fate"], r["rino"], r["evidence"], r["check"]]
        lines.append("| " + " | ".join(str(c).replace("|", "/") for c in cells) + " |")
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, default=DATA)
    parser.add_argument("--review", action="store_true", help="show the pauses to decide, with their text")
    args = parser.parse_args()
    messages = load(args.data / "recordings")
    saved = args.data / "recordings-decisions.json"
    decisions = json.loads(saved.read_text()) if saved.exists() else {}
    feedback = load_feedback(args.data / "feedback.jsonl")
    rows = label(messages, decisions, feedback)
    write_private(args.data / "recordings-labels.json", json.dumps(rows, indent=1, ensure_ascii=False))
    write_private(args.data / "recordings-audit.md", audit(rows))
    print(f"{len(rows)} pauses in {len(messages)} messages")
    for name in ("meant", "rino"):
        print(f"{name}:", dict(collections.Counter(r[name] for r in rows).most_common()))
    usable = [r for r in rows if r["meant"] in MEANT[:2] and not r["check"]]
    print("ready to train on:", dict(collections.Counter(r["meant"] for r in usable)))
    disliked = [f for f in feedback if not f["liked"]]
    print(f"feedback: {len(feedback) - len(disliked)} liked, {len(disliked)} disliked")
    print("to check:", sum(bool(r["check"]) for r in rows))
    if args.review:
        for f in (f for f in feedback if not f["liked"] or f["reason"]):
            place = " / ".join(p for p in (f["app"], f["window"], f["text_box"]) if p)
            print(f"\n{'LIKED' if f['liked'] else 'DISLIKED'}, message {f['message']}: {f.get('problem', '')} {f['reason'] or 'no reason given'}")
            print(f"  said: {f['heard'][-400:]}\n  sent: {f['sent'][-400:]}")
            print(f"  to:   {place} ({f['place_because']})")
        for i, r in enumerate(rows):
            if r["check"]:
                print(f"\n{r['pause']} | {r['check']}\n  Rino: {r['state']} ({r['why']}), {r['fate']}; proposed: {r['meant']}")
                print(f"  said:  {r['prompt'][-400:]}")
                if i + 1 < len(rows):
                    same = "same message" if rows[i + 1]["message"] == r["message"] else "new message"
                    print(f"  next ({same}): {rows[i + 1]['piece'][:200]}")


if __name__ == "__main__":
    main()
