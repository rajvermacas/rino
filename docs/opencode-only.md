# One LLM instead of Jev and an LLM

Rino used to ask Jev on OpenRouter whether something was a message or a request, next to
the LLM on OpenCode that reads each message. Now the LLM decides both in one answer.
Measured on 31 December 2026 with `~typesafe/jev-latest` and Muse Ember 1.1 at minimal
effort, on made-up sentences.

| | Jev | LLM |
|---|---|---|
| Actions recognised | 24 of 24 | 60 of 60, with the app, box and next step |
| Messages recognised | 56 of 56 | 114 of 114 |
| The right control to click | 29 of 30 | 30 of 30 |
| Median time for one answer | 0.6 s | 1.4 s, 0 s more for messages, which need it anyway |

The LLM's rows are from two runs with the final prompt, except for the clicks.

Its answer has a fixed form (`response_format` with a JSON schema). All models in the
settings accept that. In 222 sentences it was neither faster nor more accurate than asking
for JSON in the prompt, which gave valid JSON each time too, but it rules out bad answers.
