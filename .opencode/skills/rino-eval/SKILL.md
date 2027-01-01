---
name: rino-eval
description: Improve Rino's pause-state categorization (cut/Incomplete, open/Maybe more, done/Complete, send) from real Rino logs. Use when asked to make Rino categorize better, mine dictation log failures, build a labeled state dataset, write or tune few-shot examples for the READ prompt, evaluate a prompt change on labeled suites, or review a writer.rs prompt change. Runs locally; uses Claude Code CLI (Opus 5.6, low effort) for labeling and review, and the OpenCode endpoint for evaluation.
---

# Rino state evaluation

A repeatable pipeline for improving only the `state` field of Rino's `READ`
prompt in `src/writer.rs` (`cut`/Incomplete, `open`/Maybe more,
`done`/Complete, `send`). Project-local; nothing global is installed.

Run commands from the Rino repository root (`rino/`).
Script: `scripts/rino_eval.py` (stdlib Python only).
Data lives in the repository under `eval/` (the transcripts come from
personal logs, so they stay on this Mac):

```
suites/*.jsonl      benchmark cases {text, state, ...}
candidates.jsonl    mined from logs, unlabeled
gold.jsonl          labeled
```

Claude Code CLI defaults: `--model opus` (resolves to Claude Opus 5.6 on this
machine) and `--effort low`. Each non-interactive call loads a large system
prompt, so label in batches (one CLI call per 25 cases) and avoid unnecessary
calls. `--dry-run` prints the prompt without calling Claude.

## "Collect, label and compare again"

```sh
python3 scripts/rino_eval.py collect
python3 scripts/rino_eval.py status
python3 scripts/rino_eval.py label
python3 scripts/rino_eval.py compare --block eval/candidate.txt
```

`collect` and `status` are free and quick. Follow what `status` says: with "label: wait",
don't label, and with "compare: wait", don't compare. Then say how many cases are
missing, and stop. Labeling waits for 25 new cases. Comparing needs 50 test cases, of
which 10 are unfinished (`cut` or `open`).

`eval/candidate.txt` holds the examples that wait to be proven. `compare` takes about 5
minutes, so give it a timeout of 15 minutes. Report its table and its verdict as they
are. "not proven" means: change nothing. Apply the examples (step 5) only if it says
"take the new prompt".

## Pipeline

### 1. Collect cases from logs

```sh
python3 scripts/rino_eval.py collect
```

Parses `~/Library/Logs/Rino.older.log`, `Rino.previous.log` and `Rino.log`, and adds
what is new to `candidates.jsonl`. One case per pause:
full transcript so far, timestamp, what Rino predicted, and what happened
after. Deduplicated by transcript text.

Rino gives each pause a number, and logs what became of the message as `pause {...}`:
`went_on`, `sent_by_silence`, `sent_by_voice`, `sent_by_click`, `cleared`, `canceled`,
`carried_out`, `nothing` or `dropped`. A case keeps it in `fate`.

Rino logs each request to the LLM as `asked {...}`: task, version, model, effort, input,
answer, error and time. A case keeps the one for its pause in `request`, and `run` and
`compare` send the same app, window, boxes and apps again. Older cases have none and get
a plain OpenCode window.

### 2. Label with Claude Code CLI (replaces human review)

```sh
python3 scripts/rino_eval.py label --dry-run          # inspect prompt
python3 scripts/rino_eval.py label --batch-size 25    # writes gold.jsonl
python3 scripts/rino_eval.py label --limit 20         # small batch first
```

Claude labels each case `cut|open|done|send` from the text (+ context of what
happened next; Rino's prediction is hidden to avoid anchoring), returning
state/confidence/reason. A case where the speaker clicked Send, or only added that
it should be sent, is `done` without asking Claude (`labeler: speaker`). `sent_early` marks a message that went off by itself
although the speaker carried on with the same thought within 8 seconds. Only
label missing ids; rerunning is incremental.

Before relying on labels: spot-check disagreements or low-confidence items —
model labels are proxies for ground truth, not ground truth. Never use
`holdout` cases when writing examples.

### 3. Evaluate the current prompt (baseline)

```sh
python3 scripts/rino_eval.py run --rounds 3
```

Reads `READ` from `src/writer.rs` and calls the OpenCode endpoint with
`muse-ember-1.1` at `minimal` (same prompt, schema and settings as Rino).
Prints per-suite accuracy, median/p95 latency, misses and confusion matrix.
Reads `suites/*.jsonl` and the cases of `gold.jsonl` with the part `tune` by default. Each
case keeps its part forever. Those with the part `test` are only for `compare`: don't look
at them while tuning. `--suite FILE` repeats; `--limit N`
for a smoke test; `--require-perfect` exits non-zero on any miss; `--json-out
FILE` saves results.

### 4. Iterate on few-shot examples/rules

- Cluster misses by boundary (`cut`↔`open`, `open`↔`done`, `done`↔`send`).
- Write the candidate block to `eval/candidate.txt`, test without editing Rust:

```sh
python3 scripts/rino_eval.py run --block eval/candidate.txt --rounds 3
```

- Rules: 1–2 targeted examples or one clarifying rule per failure cluster; keep
  the block short; prefer real-log patterns (ellipses, ASR mishears, Hinglish).
  Do not copy holdout sentences verbatim; use canonical phrases where needed.
- Accept only when accuracy improves without regressions and latency stays
  flat across 3 rounds. A case difference of ±1 is noise at n≈100.

### 5. Apply to writer.rs

Append the winning block at the **end** of the `READ` raw string (after the
`begun` paragraph, before `"#;`), keeping the existing prompt text intact.
The raw string must not contain the sequence `"#`. No schema or logic changes.

```sh
PATH="$HOME/.cargo/bin:$PATH" cargo test --quiet
```

### 6. Compare with the old prompt

```sh
python3 scripts/rino_eval.py compare            # src/writer.rs against main
python3 scripts/rino_eval.py compare --block eval/candidate.txt
```

Take the new prompt only if this says so. It must win on the test cases by more than luck
(under 5%, and stricter with each further prompt tried on the same cases), be worse
nowhere, and never send more unfinished messages. Otherwise keep the old one. Don't run
it again in the hope of a better result.

### 7. Verify the edited file, then Claude review

```sh
python3 scripts/rino_eval.py run --rounds 3
python3 scripts/rino_eval.py review --dry-run   # inspect review prompt
python3 scripts/rino_eval.py review             # Opus 5.6 low, read-only
```

`review` runs `git diff HEAD -- src/writer.rs`, runs `cargo test --quiet`, and
asks Claude Code CLI (tools disabled) for strict JSON
`{verdict, issues, summary}`; exits 0 on approve, 1 on revise. It never edits
files. **Do not git commit** unless the user explicitly asks.

### 8. Install

After `compare` says "take the new prompt", and the tests and the review pass:

```sh
PATH="$HOME/.cargo/bin:$PATH" scripts/update.sh     # builds, replaces and restarts Rino
```

It must print `running Rino <version>`. Rino restarts, so not while the speaker is talking.

## Guardrails

- Cases from logs (`candidates.jsonl`, `gold.jsonl`, `suites/log_*.jsonl`) stay on this
  Mac: Git ignores them, and the repository is public. Only made-up cases are committed.
- Never tune on the test cases; repeat each config ≥3 rounds.
- Only change the `READ` prompt's state examples/rules for state work.
- If `claude` CLI fails, fix parsing/quoting rather than writing unlabeled
  cases into `gold.jsonl`.
