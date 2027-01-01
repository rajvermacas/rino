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
2026-01-01T10:00:10.000000Z  INFO rino::wake: Reading { kind: Message, state: Cut, text: None } after 1s
2026-01-01T10:00:15.000000Z  INFO rino::wake: sent by click
2026-01-01T10:09:00.000000Z  INFO rino::wake: speech began in Notes
2026-01-01T10:09:01.000000Z  INFO rino::wake: heard English "Hello."
"""


def row(part, cases, old, new):
    return {"part": part, "cases": cases, "old": old, "new": new}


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
        self.assertIsNone(e.label_by_click(sent))
        self.assertEqual(e.label_by_click(clicked)["state"], "done")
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

    def test_only_a_clear_win_on_new_cases_counts(self):
        suite = row("suite", 100, 95, 95)
        self.assertTrue(e.verdict([suite, row("newest", 60, 50, 53)])[0])
        self.assertFalse(e.verdict([suite, row("newest", 60, 50, 51)])[0])
        self.assertFalse(e.verdict([suite, row("newest", 20, 10, 20)])[0])
        self.assertFalse(e.verdict([suite])[0])
        self.assertFalse(e.verdict([row("suite", 100, 95, 92), row("newest", 60, 50, 58)])[0])


if __name__ == "__main__":
    unittest.main()
