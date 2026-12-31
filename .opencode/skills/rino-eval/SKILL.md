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
personal logs, so review before committing them):

```
suites/*.jsonl      benchmark cases {text, state, ...}
candidates.jsonl    mined from logs, unlabeled
gold.jsonl          Claude-labeled + tune/holdout split
```

Claude Code CLI defaults: `--model opus` (resolves to Claude Opus 5.6 on this
machine) and `--effort low`. Each non-interactive call loads a large system
prompt, so label in batches (one CLI call per 25 cases) and avoid unnecessary
calls. `--dry-run` prints the prompt without calling Claude.

## Pipeline

### 1. Collect cases from logs

```sh
python3 scripts/rino_eval.py collect
```

Parses `~/Library/Logs/Rino.previous.log` and `Rino.log`. One case per pause:
full transcript so far, timestamp, what Rino predicted, and what happened
after (speaker continued / auto-sent / clicked Send / cleared). Deduplicated
by transcript text.

### 2. Label with Claude Code CLI (replaces human review)

```sh
python3 scripts/rino_eval.py label --dry-run          # inspect prompt
python3 scripts/rino_eval.py label --batch-size 25    # writes gold.jsonl
python3 scripts/rino_eval.py label --limit 20         # small batch first
```

Claude labels each case `cut|open|done|send` from the text (+ context of what
happened next; Rino's prediction is hidden to avoid anchoring), returning
state/confidence/reason. Records are marked `labeler: claude:opus/low` and
split deterministically into `tune` / `holdout` (default 30% holdout). Only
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
Reads all `suites/*.jsonl` by default; `--suite FILE` repeats; `--limit N`
for a smoke test; `--require-perfect` exits non-zero on any miss; `--json-out
FILE` saves results.

### 4. Iterate on few-shot examples/rules

- Cluster misses by boundary (`cut`↔`open`, `open`↔`done`, `done`↔`send`).
- Write candidate block to a temp file, test without editing Rust:

```sh
python3 scripts/rino_eval.py run --block /tmp/candidate.txt --rounds 3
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

### 6. Verify the edited file, then Claude review

```sh
python3 scripts/rino_eval.py run --rounds 3 --require-perfect
python3 scripts/rino_eval.py review --dry-run   # inspect review prompt
python3 scripts/rino_eval.py review             # Opus 5.6 low, read-only
```

`review` runs `git diff HEAD -- src/writer.rs`, runs `cargo test --quiet`, and
asks Claude Code CLI (tools disabled) for strict JSON
`{verdict, issues, summary}`; exits 0 on approve, 1 on revise. It never edits
files. **Do not git commit** unless the user explicitly asks.

## Guardrails

- Cases and labeled data are kept in the repository under `eval/`;
  transcripts are read from local logs. Review transcripts before committing
  (no git commit unless the user explicitly asks).
- Keep a frozen holdout; repeat each config ≥3 rounds.
- Only change the `READ` prompt's state examples/rules for state work.
- If `claude` CLI fails, fix parsing/quoting rather than writing unlabeled
  cases into `gold.jsonl`.
