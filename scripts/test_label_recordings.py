"""Tests for label_recordings.py, with made-up messages."""

import unittest

from label_recordings import label


def pause(at, fate, state, message=1, **more):
    return {"message": message, "pause": at, "fate": fate, "state": state, "after_ms": 2000,
            "seconds": 1.0, "file": f"{message}-{at}", "text": "a", "heard": "a", "only_closing": False, **more}


class Labels(unittest.TestCase):
    def rows(self, *pauses, decisions=None):
        messages = {}
        for p in pauses:
            messages.setdefault(p["message"], []).append(p)
        return [(r["meant"], r["rino"], bool(r["check"])) for r in label(messages, decisions or {})]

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


if __name__ == "__main__":
    unittest.main()
