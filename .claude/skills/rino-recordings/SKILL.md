---
name: rino-recordings
description: Turn Rino's saved recordings into a correctly labelled dataset of finished and unfinished pauses. Works out what the speaker meant at each pause, what Rino did, and for which prompt. Use when asked to check, audit or label Rino's recordings, count the pauses collected, find where Rino misjudged Complete or Incomplete, or prepare data to train or test a finished/unfinished model.
---

# Label Rino's recordings

One question only: **at this pause, had the speaker finished, or was there more to come?**
For each pause, find three things:

1. **Expected**: what the speaker meant. It shows in what they did next, never in Rino's state.
2. **Observed**: what Rino decided (`state`, `why`) and what happened (`fate`).
3. **Prompt**: what had been said by then (`heard`).

The gap between 1 and 2 is Rino's mistake. 1 is the training label.

## Steps

Run from the Rino repository root.

1. `python3 scripts/label_recordings.py --review` proposes labels and shows the pauses to check.
2. Read each of those, with the whole message and what came next. Decide with the rules below.
3. Save each decision in `~/Library/Application Support/rino/recordings-decisions.json`:
   `{"<pause>": {"meant": "finished", "because": "then only closing words"}}`.
   `meant` is `finished`, `more-to-come`, `command` or `unsure`. Keep what is already there.
4. Run it again until only the pauses that need the speaker are left. Mark those `unsure`
   and ask them, quoting the words and what came next. Their answer wins over every rule.
5. Before any training, read every label in its message, not only the flagged ones.
6. Report the counts, the mistakes with their evidence, and what stays unsure.

It writes `recordings-labels.json` (the dataset) and `recordings-audit.md` (to read) beside it.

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

## Privacy and fair tests

- Everything stays on this Mac. Never commit recordings, labels, decisions or quotes from
  them: this repository is public. Ask before any upload.
- Cleared and cancelled messages are not kept, so nothing can be learned from them.
- Keep all pauses of a message together, and test on later days than those trained on.
- Labelling is not training. Train or change Rino only when asked.
