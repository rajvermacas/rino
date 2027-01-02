---
name: rino-recordings
description: Turn Rino's saved recordings into a correctly labelled dataset of finished and unfinished pauses. Works out what the speaker meant at each pause, what Rino did, and for which prompt. Use when asked to check, audit or label Rino's recordings, count the pauses collected, find where Rino misjudged Complete or Incomplete, or prepare data to train or test a finished/unfinished model. Also use it to improve Rino from its recordings: to find out why Muse, or whichever LLM runs on OpenCode, misjudges pauses, and to fix and test that. Also use it to go through the feedback (likes, dislikes and reasons) given on sent messages.
---

# Label Rino's recordings

One question only: **at this pause, had the speaker finished, or was there more to come?**
For each pause, find three things:

1. **Expected**: what the speaker meant. Their own feedback says it best. Without any, it
   shows in what they did next, never in Rino's state.
2. **Observed**: what Rino decided (`state`, `why`) and what happened (`fate`).
3. **Prompt**: what had been said by then (`heard`).

The gap between 1 and 2 is Rino's mistake. 1 is the training label.

Most messages have no feedback. Label those by the rules below, as if the feature did not
exist: no feedback is no sign that Rino was right.

## Steps

Run from the Rino repository root.

1. `python3 scripts/label_recordings.py --review` proposes labels and shows the pauses to check.
2. Read each of those, with the whole message and what came next. Decide with the rules below.
3. Save each decision in `~/Library/Application Support/rino/recordings-decisions.json`:
   `{"<pause>": {"meant": "finished", "because": "then only closing words"}}`.
   `meant` is `finished`, `more-to-come`, `command` or `unsure`. Keep what is already there.
   For a disliked message that the script can't settle, add `"feedback": "<their reason, word
   for word>"`. Until then, it stays in the list to check.
4. Run it again until only the pauses that need the speaker are left. Mark those `unsure`
   and ask them, quoting the words and what came next. Their answer wins over every rule.
5. Before any training, read every label in its message, not only the flagged ones.
6. Report the counts, the feedback by `problem`, the mistakes with their evidence, and what stays unsure.

It writes `recordings-labels.json` (the dataset) and `recordings-audit.md` (to read) beside it.

## Feedback

The speaker gives it only if they want to: Settings, **Show messages…**, lists the last 50
messages with a thumb up and a thumb down, and an optional reason for either.
`feedback.jsonl`, beside `recordings/`, has a line per click; the newest one with the same
`sent_at` counts. (`sent.jsonl` is only that list, with no opinions.) `message` is that of the recordings, or null if there are none.
It holds `liked`, `reason`, `heard` (what was said), `sent` (what Rino typed), and where it
went: `app`, `window`, `text_box`, `place_because`. `pauses` are its pauses
with what Muse said (`state`, empty if it had no time, and `why`) and the voice classifier
(`voice`, `sounds_unfinished`). Older feedback has `doubts` instead: only the pauses at which
Rino waited.

- **Liked**: unless the reason says otherwise, the last pause was finished, and the place and the text were right. It says
  nothing about the earlier pauses, so a false Incomplete before it still counts.
- **Disliked**: `problem` is what they chose from a list, or empty. Only the first two change
  labels:

| `problem` | They mean | Label |
|---|---|---|
| `too_early` | sent while they had more to say | last pause `more-to-come`; the script does it |
| `too_late` | Rino waited though they had finished | you decide which pause in `pauses` (or `doubts`) was `finished` |
| `text` | words changed or misheard | unchanged; an example for the text |
| `place` | wrong app, window or section | unchanged; an example for choosing the place |
| `other`, or empty | see `reason` | read it, and decide which of the above it is |

`too_early` matters most: such a send looks correct in the recordings, so their word is the
best proof. The next message is often the rest of it; if so, quote it as evidence.

`place` and `text` are other problems than finished or unfinished: never mix them into that
training set. Report them in a list of their own, with expected, observed and prompt.
Where the reason and the rules disagree, the reason wins. If it can't be understood, ask.

## Fields of a recording

`recordings/<message>-<pause>.wav` and `.json`: 16 kHz mono, the piece before the pause.

- `message`, `pause`: times in ms. Pauses with the same `message` belong together.
- `text`: this piece. `heard`: the whole message so far, as spoken. It includes spoken
  destinations such as "send it to the terminal", which the sent text leaves out.
- `state`: Cut (Incomplete), Open (Maybe more), Done (Complete), Send (told to send), or null.
- `fate`: `went_on`, `sent_by_silence`, `sent_by_voice`, `sent_by_click`, `carried_out`, …
- `after_ms`: from the pause to that fate. After `went_on` it includes the next piece's
  length, so the real silence is `after_ms` minus that; the script gives it as `silence_ms`.
- Since 0.1.108 also `why`, `kind`, `would_send`, `only_closing`, `answered_after_ms`,
  `version`, `model` and `effort`. `only_closing` is about the whole message, not this piece:
  it is false for "send it now" after other pieces. For older ones, the reason may still be in
  `~/Library/Logs/Rino*.log`, in the `Reading {` line after the pause.

## Rules

| What happened | Meant | Rino |
|---|---|---|
| Sent, and nothing more belonged to it | finished | correct |
| Went on with more content, state Cut or Open | more-to-come | correct |
| Went on with more content, state Done | more-to-come | false-complete |
| Cut or Open, then only closing words ("send it now") | finished | **false-incomplete** |
| State null, then more content | more-to-come | no-verdict: they spoke before the answer |
| State null, then only closing words | finished | no-verdict |
| Only closing words, or an order to Rino that was carried out | command | left out of training |

## Where the rules mislead

- **Closing words do not always mean that Rino was wrong.** If the speaker had asked it to
  wait ("let me complete") and then had nothing to add, Cut was right: `more-to-come`.
- **Going on does not always mean more to come.** They may have waited in vain and then said
  so ("that was incomplete, I'll start again"), or added a new thought after a long silence.
  Look at `silence_ms`: over about 3 s after a whole sentence, read it with care.
- **A message sent too early looks correct**, as its rest becomes the next message. Check
  whether the next message, begun soon after, continues the same thought.
- **A piece that ends with an order to send it** ("…what do you think? Send it to the chat")
  has content, but its sound ends with the order. Mark it `unsure`, so it isn't trained on.
- **Closing words within about a second** of a whole message: the speaker never stopped, so
  how that piece ended shows little. Mark it `unsure`, too.
- **Words are often misheard.** Judge the meaning, not the spelling.
- Never label from `state`: a model trained on it would learn Rino's own mistakes.

## Improving the LLM (Muse, or another one on OpenCode)

Only when asked. The goal: **fewer finished messages held back, without more sent too early.**

The LLM runs on a server, so it can't be trained here. What can change is what Rino sends it,
its prompt, its model or its effort. The labels show where it fails, and whether a change helps.

Each step below is a goal, not a command. Write the scripts for it when you need them, for the
problem at hand, in a temporary folder outside the repository, and don't commit them. Read
`src/writer.rs` first, as the prompt and what the LLM is given change over time.

1. **Have labels to trust.** Label the new recordings as above, and leave out what is `unsure`
   or still to check.
2. **Set the final test aside.** Split by whole messages, and keep the later ones for step 7.
   Don't look at their mistakes before. Messages from after the last fix are the best ones.
3. **Tell causes from chance.** Ask the LLM about each known mistake about ten times, with
   exactly what today's Rino would send (the log has the requests), and have it give its reason.
   - Wrong every time, or often: there is a cause. Go on.
   - Seldom wrong: leave it. A fix for a slip tends to break something else.
4. **Find the cause.** Compare what was heard, what the LLM was given, and its reason.

   | What you see | Cause | Where to fix it |
   |---|---|---|
   | It was given less, or something else, than was heard | Rino's code | where the request is made |
   | The words themselves were misheard | speech recognition | not in the prompt |
   | It was given all, and its reason contradicts a rule | an unclear prompt | reword that rule |
   | It was given all, and no rule covers the case | a gap in the prompt | a short rule about the goal, or one or two examples |
   | The words are whole, and only the voice shows that more comes | the LLM can't know | the voice classifier, below |

   It is a guess until a test could have proved it wrong, and didn't.
5. **Try several fixes** on the earlier messages, one change at a time, next to today's way, and
   each several times. No fixed phrases or word lists in Rino's code, and no quotes of the
   speaker in the prompt: make up examples like them.
6. **Choose by what the speaker would notice**, not by the LLM's states alone: work out from the
   state and the waiting times in the code when Rino would have sent, and compare that with
   `silence_ms`. Count two things:
   - **held back**: finished, but Rino waits for ever. It costs them a "send it now".
   - **sent too early**: Rino sends before they went on. This is worse, as it can't be undone.

   Take the smallest change that works. A difference of about one pause is chance.
7. **Final test**, once, with the chosen fix only, on the messages set aside. If it fails there,
   say so. Trying more fixes on them would make the test worthless.
8. **Check that nothing else broke**: the made-up cases of `scripts/rino_eval.py`, and the
   ignored tests in `src/writer.rs` that ask the real LLM. What was asked for, the text and the
   place must stay right, not only the state.
9. **Put it in** with a test that fails without it. Report the cause, the numbers before and
   after, what got worse, and which mistakes are left. Ask before installing.

Example, 2 January 2027: short questions at the end were held back every time. The reason was
"waiting for what follows", and the LLM was given no question mark, as Rino cut off the last
mark. Clearer rules and examples helped a little, keeping the question mark solved it. The
prompt stayed as it was.

## Training the voice classifier

Only when asked, and after labelling: `target/release/rino learn-endings`. It trains a logistic
regression on the last second of the voice in every `finished` and `more-to-come` pause without
a `check`, joins it with Smart Turn (`assets/smart_turn.onnx`, not trained on them), which hears
the last 8 seconds of the whole message, tests both on messages it hasn't seen, and prints the result. It saves
`voice-finish.json` beside the recordings only if it is good enough. Restart Rino to use it. To
go back to Muse alone, delete that file and restart.

Each new recording has its score in `voice`, and `waits_for_voice` if it made Rino wait 5 s
although Muse said Complete. Compare those with what the speaker did next.

## Privacy and fair tests

- Asking the LLM about a pause sends its text to OpenCode, as Rino does all day. Never send the sound.
- Never give a model `evidence`, `state`, `fate`, `check` or feedback as input: they tell the
  answer. Only what is known at the pause may go in.
- The silence at the end of a WAV differs between finished and unfinished ones, as Rino, not
  the speaker, decides where it is cut. Cut each at the end of the voice first, and check
  that silence or loudness alone can't tell the two apart.

- Everything stays on this Mac. Never commit recordings, labels, decisions, feedback or quotes from
  them: this repository is public. Ask before any upload.
- Cleared and cancelled messages are not kept, so nothing can be learned from them.
- Keep all pauses of a message together, and test on later days than those trained on.
- Labelling is not training. Train or change Rino only when asked.
