# Rino

Hands-free dictation into any Mac app, on top of [Hex](https://github.com/anomalyco/hex).

    scripts/bundle.sh   # build
    target/release/rino learn   # say "Rino" ten times, so it knows your voice
    scripts/start.sh    # listen, with the OPENROUTER_KEY in ../.env

Say **"Rino"** or **"Hey Rino"**, wait for the chime, dictate, and finish with Hex's stop
phrase (**"yeah it's done"**). Rino shows where the text is going, pastes it
and presses Return.

| Say | Effect |
|---|---|
| "Write it in my Claude Code session in VS Code, fix the login bug" | Jev picks the window and removes the instruction |
| no destination | goes to the focused input |
| "Hey Claude", "Hey browser", or "Slack, ..." | goes to that alias, without asking Jev |
| "... cancel prompt, yeah it's done" | throws the dictation away |
| "pin claude" / "unpin" (then the stop phrase) | keeps sending to one alias |
| "cancel", or a number when asked | answers the preview |

When Rino isn't sure, or can't see an editable input, it shows numbered
choices and types nothing until you pick one.

## Settings

Copy `config.example.toml` to `~/Library/Application Support/rino/config.toml`.
It lists every setting and its default, including other start phrases.

Routing uses Jev on OpenRouter. `scripts/start.sh --local` runs a Jev-style model
on this Mac instead: private and about 0.5 s faster, but less accurate.

## Commands

    rino probe-hex [--live]     check Hex
    rino learn                    teach it how you say the name
    rino listen                 show what the microphone hears
    rino list-targets [--json]  windows and inputs
    rino route "..."            where a dictation would go; sends nothing
    rino inject --target ID --text "..." [--dry-run] [--no-return]
    rino pin ALIAS | unpin

## Permissions

Rino needs Microphone and Accessibility. Started from a terminal, it uses that
terminal's permissions. `open dist/Rino.app` uses its own, but `open` passes no
API key: use `open dist/Rino.app --args --local` with the local server running. The app is signed ad hoc by default, so macOS forgets its
permissions after each rebuild. To avoid that, create a certificate in Keychain
Access (Certificate Assistant > Create a Certificate > Code Signing) and build
with `RINO_SIGN_IDENTITY="its name" scripts/bundle.sh`.

## Privacy

Audio stays on this Mac. While Rino waits, each stretch of speech is transcribed
by Hex to check for the start phrase; Hex keeps no history of those clips, and
Rino doesn't store or log what was said, unless you set `RUST_LOG=rino=debug` to
see what it heard instead of its name. `rino learn` saves the text of how your
"Rino" was heard, never audio.

Each finished dictation is sent to OpenRouter with the app names and window titles
of your open windows, unless you name an alias ("Hey Claude"), pass `--local`, or
turn Jev off.
