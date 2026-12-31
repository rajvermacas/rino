# Rino

Hands-free dictation into any Mac app, in English and Hindi. It can also run on top of
[Hex](https://github.com/anomalyco/hex).

    scripts/bundle.sh   # build
    scripts/start.sh    # listen, with the OPENROUTER_KEY in ../.env

Just talk, then say **"yeah done"**. A panel shows all you have said so far, with
a red dot while Rino hears you; "Clear" starts over. After the stop phrase Rino
chooses the window, pastes the text and presses Return, without waiting. Until it
pastes, "cancel" or the Cancel button stops it, and if you go on talking, so does the message.

A small pill stays at the bottom right, over every app; drag it anywhere. Its **Mute** button turns
Rino's microphone off until you press **Unmute**. Text not yet sent
stays.

Any short remark of your own that only asks to send works too, such as "okay, I'm
done, send it" or "ab bhej do", as a sentence of its own.

For other wordings, such as "that's everything from my side", a small model on this
Mac can judge the last sentence. If it takes it for a closing remark, Rino cuts it off
and sends the rest. The model is optional and not in the package. Rino looks in
`~/Library/Application Support/rino/jev-style` for `venv`, a Python environment with
`jev-style[mlx]`, and `model`, the files of `chaoliangUNSW/Jev-Style-0.8B-Decision-v3-MLX`
(only `8bit` is needed). It uses about 1 GB of memory.

With **Send when I sound finished** turned on in Settings, no phrase is needed. Smart Turn
(`assets/smart_turn.onnx`, BSD-2-Clause) hears from your voice whether a sentence is
finished, and Rino then counts down from 8 seconds (`auto_send_seconds`). Keep talking, say
"cancel" or press **Wait** to stop it. A long pause after a full sentence sends too early.

If Rino misses the stop phrase, press **Send** in the panel instead. **Copy** puts all of the
text so far on the clipboard.

Speak English, Hindi or a mix. Rino tells them apart by itself, and writes Hindi in
English letters: "ise theek kar do".

What you say stays in the panel, however long you pause, until you send or clear it.
Only the newest 30 minutes of speech are kept. To start with "Hey Rino"
instead, set `require_start_phrase = true`; `rino learn` then adapts it to your voice.

| Say | Effect |
|---|---|
| "Write it in my Claude Code session in VS Code, fix the login bug" | Jev picks the window and removes the instruction |
| no destination | goes to the input you were in when you started speaking |
| "Hey Claude", "Hey browser", or "Slack, ..." | goes to that alias, without asking Jev |
| "... cancel prompt, yeah done" | throws the dictation away |
| "mute yourself" | mutes Rino and keeps the text; press Unmute to go on |
| "pin claude" / "unpin" (then the stop phrase) | keeps sending to one alias |
| "cancel", or a number when asked | answers the preview |

When Rino isn't sure, or can't see an editable input, it shows numbered
choices and types nothing. They stay up until you pick one or cancel.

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

`scripts/package.sh` builds `dist/Rino.pkg`, which installs Rino into Applications.
On first launch, Rino asks for Accessibility and Microphone and opens its settings,
where the OpenRouter key goes; it is kept in the login keychain. Settings (⚙) and Quit
(✕) are on the pill and in the menu bar. The log of the latest launch is `~/Library/Logs/Rino.log`.

Started from a terminal, Rino uses that terminal's permissions instead. The scripts
sign the app with a certificate called "Rino Local Signing" if there is one, or with
`RINO_SIGN_IDENTITY="its name"`. Without one, macOS forgets the app's permissions
after each update. To make one, use Keychain Access: Certificate Assistant > Create a
Certificate > Code Signing.

## Privacy

Audio stays on this Mac and is never written to disk. TinyASR, a set of small models
inside Rino, turns it into text; Rino keeps the text of up to 30 minutes of unsent
speech in memory. Hex isn't used, except with `require_start_phrase`, where it
does all the listening and writing.

Each finished dictation is sent to OpenRouter with the app names and window titles
of your open windows, unless you name an alias ("Hey Claude"), pass `--local`, or
turn Jev off.

## Third-party code

`vendor/tinyasr` is [TinyASR](https://github.com/dkaraush/tinyasr) at commit c2e03f2,
and `assets/tinyasr-en.tzf` is its English model, both under Apache 2.0. The version
on crates.io can't favour expected phrases, which Rino needs.
`assets/silero_vad.onnx` is [Silero VAD](https://github.com/snakers4/silero-vad), MIT.
