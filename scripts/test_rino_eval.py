"""Run with: python3 -m unittest discover scripts"""

import tempfile
import unittest
from pathlib import Path

import re
import json
import rino_eval as e

LOG = """\
2026-01-01T10:00:00.000000Z  INFO rino::wake: speech began in Notes
2026-01-01T10:00:02.000000Z  INFO rino::wake: heard English "The header is too big."
2026-01-01T10:00:03.000000Z  INFO rino::wake: Reading { kind: Message, state: Done, text: None } after 1s
2026-01-01T10:00:04.000000Z  INFO rino::wake: sent after a pause of 2s
2026-01-01T10:00:06.000000Z  INFO rino::wake: speech began in Notes
2026-01-01T10:00:09.000000Z  INFO rino::wake: heard English "And so is the footer."
2026-01-01T10:00:10.000000Z  INFO rino::check: Reading { kind: Message, state: Cut, text: None } after 1s
2026-01-01T10:00:15.000000Z  INFO rino::wake: sent by click
2026-01-01T10:09:00.000000Z  INFO rino::wake: speech began in Notes
2026-01-01T10:09:01.000000Z  INFO rino::wake: heard English "Hello."
"""


def row(part, old, new, old_sent=0, new_sent=0):
    return {"part": part, "cases": 100, "old": old, "new": new, "old_sent": old_sent, "new_sent": new_sent}


def log_of(*lines):
    """A log with a line each second. A dict is a request to the LLM."""
    log = ""
    for i, line in enumerate(lines):
        module = "wake"
        if isinstance(line, dict):
            module, line = "writer", "asked " + json.dumps(line)
        log += f"2026-01-01T10:00:{i:02}.000000Z  INFO rino::{module}: {line}\n"
    return log


def cases_in(log):
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "Rino.log"
        path.write_text(log)
        return e.collect_candidates([path])


def asked(said, pause, **answer):
    return {"task": "read", "pause": pause, "input": {"said": said}, "answer": answer}


class Tests(unittest.TestCase):
    def collect(self, name="Rino.log"):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / name
            path.write_text(LOG)
            return e.collect_candidates([path])

    def test_kinds_are_the_same_as_in_rino(self):
        source = (Path(__file__).parent.parent / "src/writer.rs").read_text()
        kinds = re.search(r'"kind": (\{"enum": \[[^]]*\])', source)[1] + "}"
        ours = e.reading_schema()["properties"]["kind"]["enum"]
        self.assertEqual(ours, json.loads(kinds)["enum"])

    def test_behaviour_after_a_pause(self):
        sent, clicked = self.collect()
        self.assertEqual(sent["next_message"], {"after_s": 2.0, "text": "And so is the footer."})
        self.assertIsNone(e.label_by_behaviour(sent))
        self.assertEqual(e.label_by_behaviour(clicked)["state"], "done")
        self.assertIsNone(clicked["next_message"])

    def test_a_case_keeps_what_rino_asked(self):
        given = {"said": "Hello.", "boxes": {"1": "Note"}, "app": "Notes", "window": "Work", "apps": []}
        lines = [
            'heard English "Hello."',
            {"task": "read", "model": "m", "input": given, "answer": {"state": "done"}},
            "Reading { kind: Message, state: Done, text: None } after 1s",
            'heard English "Open it."',
            {"task": "read", "input": given | {"said": "open it", "step": True}},
            "Reading { kind: Open, state: Done, text: None } after 1s",
        ]
        log = ""
        for i, line in enumerate(lines):
            module = "wake"
            if isinstance(line, dict):
                module, line = "writer", "asked " + e.json.dumps(line)
            log += f"2026-01-01T10:00:0{i}.000000Z  INFO rino::{module}: {line}\n"
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "Rino.log"
            path.write_text(log)
            case, step = e.collect_candidates([path])
        self.assertEqual(case["request"]["answer"], {"state": "done"})
        self.assertEqual(e.input_of(case), given)
        self.assertIsNone(step["request"])
        self.assertEqual(e.input_of(step)["said"], "Hello. Open it.")

    def test_a_renamed_log_gives_no_new_cases(self):
        first, again = self.collect(), self.collect("Rino.previous.log")
        self.assertEqual(e.merge_cases(first, again), first)
        self.assertEqual(e.merge_cases(first, []), first)

    def test_the_newest_cases_are_held_out(self):
        texts = ["One.", "Two.", "Three.", "Three. Four.", "Three. Four. Five."]
        cases = [{"time": f"2026-01-0{i + 1}", "text": t} for i, t in enumerate(texts)]
        tune, holdout = e.split_by_time(cases[::-1] + [{"time": "2026-01-09", "text": "New."}], 0.5)
        # A growing message isn't in both parts.
        self.assertEqual([c["text"] for c in tune], texts)
        self.assertEqual([c["text"] for c in holdout], ["New."])

    def test_the_end_of_a_pause_is_known_by_its_number(self):
        reading = "Reading { kind: Message, state: %s, text: None } after 1s"
        first, second = cases_in(
            log_of(
                'heard English "Fix the header."',
                asked("Fix the header.", 1, state="cut"),
                reading % "Cut",
                'heard English "Send it now."',
                'pause {"pause":1,"fate":"went_on","after_ms":900}',
                asked("Fix the header. Send it now.", 2, state="send", leave_out=["Send it now."]),
                reading % "Send",
                'pause {"pause":2,"fate":"sent_by_voice","after_ms":900}',
            )
        )
        self.assertEqual(first["fate"]["fate"], "went_on")
        self.assertEqual(second["after"], e.FATES["sent_by_voice"])
        # Nothing was added to the message, so it was finished.
        self.assertEqual(e.label_by_behaviour(first)["state"], "done")
        self.assertIsNone(e.label_by_behaviour(second))

    def test_going_on_with_the_message_is_no_sign_that_it_was_finished(self):
        reading = "Reading { kind: Message, state: %s, text: None } after 1s"
        first, _ = cases_in(
            log_of(
                'heard English "Fix the header."',
                asked("Fix the header.", 1, state="cut"),
                reading % "Cut",
                'heard English "And the footer. Send it now."',
                asked("Fix the header. And the footer. Send it now.", 2, state="send", leave_out=["Send it now."]),
                reading % "Send",
            )
        )
        self.assertIsNone(e.label_by_behaviour(first))

    def test_a_case_keeps_its_part(self):
        case = lambda i, text: {"id": str(i), "time": f"2026-01-{i:02}", "text": text}
        first = e.with_parts([case(i, f"Number {i}.") for i in range(1, 11)])
        self.assertEqual([c["part"] for c in first], ["tune"] * 7 + ["test"] * 3)
        more = e.with_parts(first + [case(i, f"Number {i}.") for i in range(11, 29)])
        self.assertEqual(more[:10], first)
        self.assertEqual({c["part"] for c in more[10:]}, {"tune", "test"})
        grown = e.with_parts(first + [case(11, "Number 10. And"), case(12, "Number 10. And more.")])
        self.assertEqual([c["part"] for c in grown[-3:]], ["test"] * 3)

    def test_only_a_win_that_is_no_luck_counts(self):
        rows = [row("suite", 95, 95), row("test", 50, 58)]
        clear, lucky = [1.0] * 8, [1.0] * 5 + [-1.0] * 3
        self.assertTrue(e.verdict(rows, clear, e.CHANCE)[0])
        self.assertFalse(e.verdict(rows, lucky, e.CHANCE)[0])
        self.assertFalse(e.verdict(rows, [], e.CHANCE)[0])
        # After many tries, the same win is less of a proof.
        self.assertFalse(e.verdict(rows, clear, e.CHANCE / 50)[0])
        self.assertFalse(e.verdict([row("suite", 95, 92), rows[1]], clear, e.CHANCE)[0])
        # Sending unfinished messages is never worth it.
        self.assertFalse(e.verdict([row("suite", 95, 95, 0, 1), rows[1]], clear, e.CHANCE)[0])

    def test_examples_in_a_prompt_are_no_test(self):
        cases = [{"text": "Move the button left."}, {"text": "Move the header."}, {"text": "Yes."}]
        left = e.without_copies(cases, 'Yes. "Move the button, left" is done')
        self.assertEqual(left, cases[1:])

    def test_every_new_prompt_counts_as_a_try(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "compared.jsonl"
            self.assertEqual(e.count_try(path, "a", 50), 1)
            self.assertEqual(e.count_try(path, "a", 50), 1)
            self.assertEqual(e.count_try(path, "b", 60), 2)
            # By now most of the cases are new.
            self.assertEqual(e.count_try(path, "c", 200), 1)


if __name__ == "__main__":
    unittest.main()
