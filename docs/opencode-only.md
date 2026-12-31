# Rino without Jev on OpenRouter

With `through_llm = true` under `[jev]`, the LLM on OpenCode answers Jev's questions too,
and nothing goes to OpenRouter. It is off by default. Measured on 31 December 2026 with
`~typesafe/jev-latest`, and Muse Ember 1.1 at minimal effort.

## Each question alone

Three runs of made-up sentences: `cargo test decide_alike -- --ignored --nocapture`.

| | Jev | LLM |
|---|---|---|
| The right action, app, box and next step | 48 of 48 | 48 of 48 |
| Messages that sound like actions | 30 of 30 | 30 of 30 |
| The right control to click | 29 of 30 | 30 of 30 |
| The right box without a cursor | 9 of 9 | 9 of 9 |
| Median time | 0.62 s | 1.64 s |
| 9 of 10 within | 0.71 s | 2.1 to 2.3 s |

## The whole app

One recording, played once each way. Seconds from the recognised words to the result.
Both did all four correctly.

| Spoken | With Jev | LLM only |
|---|---|---|
| Can you make the button bigger? | 2.4 | 2.6 |
| Fix the header. Send this to Claude Code. | 2.4 | 3.0 |
| Click the show history button. | 2.0 | 3.7 |
| Search for lofi songs in the search box. | 2.6 | 3.7 |

## One request for both

The LLM was also asked, in the request that reads a message anyway, what kind of thing
was said. This only settles message or action, so an action needs another request for
its app, box or control. It is not built in.

| 80 sentences | Jev | LLM, two runs |
|---|---|---|
| Actions recognised | 24 of 24 | 23 of 24 |
| Messages recognised | 56 of 56 | 56 of 56 |
| Median time | 0.66 s | 1.5 to 1.6 s, against 1.45 s without the question |
