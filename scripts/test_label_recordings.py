"""Tests for label_recordings.py, with made-up messages."""

import unittest

import json
import tempfile
from pathlib import Path

from label_recordings import label, load_feedback


def pause(at, fate, state, message=1, **more):
    return {"message": message, "pause": at, "fate": fate, "state": state, "after_ms": 2000,
            "seconds": 1.0, "file": f"{message}-{at}", "text": "a", "heard": "a", "language": "English", "only_closing": False, **more}


class Labels(unittest.TestCase):
    def rows(self, *pauses, decisions=None, feedback=()):
        messages = {}
        for p in pauses:
            messages.setdefault(p["message"], []).append(p)
        return [(r["meant"], r["rino"], bool(r["check"])) for r in label(messages, decisions or {}, feedback)]

    def test_going_on_means_more_to_come(self):
        rows = self.rows(pause(1, "went_on", "Cut"), pause(3000, "went_on", None), pause(6000, "sent_by_silence", "Done"))
        self.assertEqual(rows, [("more-to-come", "correct", False), ("more-to-come", "no-verdict", False), ("finished", "correct", False)])

    def test_only_closing_words_after_cut_mean_it_was_finished(self):
        rows = self.rows(pause(1, "went_on", "Cut"), pause(3000, "sent_by_voice", "Send", only_closing=True))
        self.assertEqual(rows, [("finished", "false-incomplete", True), ("command", "command", False)])

    def test_going_on_after_complete_is_checked(self):
        rows = self.rows(pause(1, "went_on", "Done"), pause(3000, "sent_by_silence", "Done"))
        self.assertEqual(rows[0], ("more-to-come", "false-complete", True))

    def test_closing_words_after_content_are_checked(self):
        # only_closing is about the whole message, so it is false here.
        rows = self.rows(pause(1, "went_on", "Cut"), pause(3000, "sent_by_voice", "Send"))
        self.assertTrue(rows[1][2])
        rows = self.rows(pause(1, "went_on", "Cut"), pause(3000, "sent_by_voice", "Send"),
                         decisions={"3000": {"meant": "command", "because": "only closing words"}})
        self.assertEqual(rows[0], ("finished", "false-incomplete", True))

    def test_an_order_at_the_end_is_checked(self):
        said = {"heard": "Is this right? Put it in the chat.", "would_send": "Is this right?"}
        self.assertTrue(self.rows(pause(1, "sent_by_silence", "Done", **said))[0][2])
        said["would_send"] = said["heard"]
        self.assertFalse(self.rows(pause(1, "sent_by_silence", "Done", **said))[0][2])

    def test_a_decision_wins(self):
        decisions = {"1": {"meant": "more-to-come", "because": "asked Rino to wait"}}
        rows = self.rows(pause(1, "went_on", "Cut"), pause(3000, "sent_by_voice", "Send", only_closing=True), decisions=decisions)
        self.assertEqual(rows[0], ("more-to-come", "correct", False))

    def test_a_message_soon_after_one_was_sent_is_checked(self):
        rows = self.rows(pause(1, "sent_by_silence", "Done"), pause(5000, "sent_by_silence", "Done", message=2))
        self.assertEqual([r[2] for r in rows], [True, False])

    def test_an_early_send_is_asked_about_even_with_another_question(self):
        messages = {1: [pause(1, "sent_by_voice", "Send")], 2: [pause(5000, "sent_by_silence", "Done", message=2)]}
        self.assertIn("too early", label(messages, {})[0]["check"])

    def test_dislike_is_checked_until_a_decision_takes_it_in(self):
        said = [{"message": 1, "liked": False, "reason": "sent too early"}]
        pauses = (pause(1, "went_on", "Cut"), pause(3000, "sent_by_silence", "Done"))
        self.assertEqual([r[2] for r in self.rows(*pauses, feedback=said)], [False, True])
        decided = {"3000": {"meant": "more-to-come", "because": "they said so"}}
        self.assertTrue(self.rows(*pauses, feedback=said, decisions=decided)[1][2])
        decided["3000"]["feedback"] = "sent too early"
        self.assertEqual(self.rows(*pauses, feedback=said, decisions=decided)[1], ("more-to-come", "false-complete", False))

    def test_sent_too_early_makes_the_last_pause_unfinished(self):
        said = [{"message": 1, "liked": False, "problem": "too_early", "reason": ""}]
        rows = self.rows(pause(1, "sent_by_silence", "Done"), feedback=said)
        self.assertEqual(rows, [("more-to-come", "false-complete", False)])

    def test_a_wrong_place_says_nothing_about_being_finished(self):
        said = [{"message": 1, "liked": False, "problem": "place", "reason": "wrong box"}]
        rows = self.rows(pause(1, "sent_by_silence", "Done"), feedback=said)
        self.assertEqual(rows, [("finished", "correct", False)])

    def test_like_settles_whether_it_was_sent_too_early(self):
        said = [{"message": 1, "liked": True, "reason": ""}]
        rows = self.rows(pause(1, "sent_by_silence", "Done"), pause(5000, "sent_by_silence", "Done", message=2), feedback=said)
        self.assertEqual(rows[0], ("finished", "correct", False))

    def test_the_newest_feedback_on_a_message_counts(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "feedback.jsonl"
            self.assertEqual(load_feedback(path), [])
            lines = [{"sent_at": 5, "liked": False, "reason": ""}, {"sent_at": 5, "liked": False, "reason": "wrong box"}]
            path.write_text("".join(json.dumps(line) + "\n" for line in lines))
            self.assertEqual(load_feedback(path), lines[1:])


if __name__ == "__main__":
    unittest.main()
