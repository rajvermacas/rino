# Rino

Hands-free dictation into any Mac app, in English and Hindi. It can also run on top of
[Hex](https://github.com/anomalyco/hex).

    scripts/bundle.sh   # build
    scripts/start.sh    # listen, with the OPENROUTER_KEY in ../.env

Just talk. When you have finished and stay silent for a moment, Rino sends it. You can also say **"send it now"** or "yeah done". A panel shows all you have said so far, with
a red dot while Rino hears you; "Clear" starts over. After the stop phrase Rino
chooses the window, pastes the text and presses Return, without waiting. Until it
pastes, "cancel" or the Cancel button stops it, and if you go on talking, so does the message.

A small pill stays at the bottom right, over every app; drag it anywhere. Its **Mute** button turns
Rino's microphone off until you press **Unmute**. Text not yet sent
stays.

Any other closing remark works too, such as "that's everything from my side". A small
model on this Mac judges the last sentence. If it takes it for a closing remark, Rino
cuts it off and sends the rest. If it isn't sure, or you didn't pause before the
remark, Rino asks: say "yes" or "no", or keep talking to go on. The model is not in the package, and without it only
**Send** ends a message. Rino looks in
`~/Library/Application Support/rino/jev-style` for `venv`, a Python environment with
`jev-style[mlx]`, and `model`, the files of `chaoliangUNSW/Jev-Style-0.8B-Decision-v3-MLX`
(only `8bit` is needed). It uses about 1 GB of memory.

Say "open Safari" or "navigate to Notes" on its own, and Rino opens that app and puts
the cursor in a text box if it finds one. "In OpenCode, research electric cars" opens
the app if needed and types only the message. Jev on OpenRouter decides whether the
first thing you say is such a command. It gets everything of up to four words, and
longer sentences only if the model on this Mac takes them for a possible command.

If Rino misses the stop phrase, press **Send** in the panel instead. **Copy** puts all of the
text so far on the clipboard.

Speak English, Hindi or a mix. Rino tells them apart by itself, and writes Hindi in
English letters: "ise theek kar do". To change what it listens for, say "change the Rino
language to Hindi" or "Rino ki language English kar do", or use the settings. By voice,
this needs Jev on OpenRouter.

What you say stays in the panel, however long you pause, until you send or clear it.
Only the newest 30 minutes of speech are kept. To start with "Hey Rino"
instead, set `require_start_phrase = true`; `rino learn` then adapts it to your voice.

| Say | Effect |
|---|---|
| "Write it in my Claude Code session in VS Code, fix the login bug" | Jev picks the window and removes the instruction |
| no destination | goes to the input you were in when you started speaking |
| "Hey Claude", "Hey browser", or "Slack, ..." | goes to that alias, without asking Jev |
| "... cancel prompt, yeah done" | throws the dictation away |
| nothing, with the display off or the Mac locked | Rino stops listening until you are back |
| "mute yourself" | mutes Rino and keeps the text; press Unmute to go on |
| "pin claude" / "unpin" (then the stop phrase) | keeps sending to one alias |
| "cancel", or a number when asked | answers the preview |

When the window has no text box, or several and nothing tells which, Rino shows numbered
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
`scripts/update.sh` builds Rino and replaces the installed one without a password, if
you own it (`sudo chown -R "$USER" /Applications/Rino.app` once after the package).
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
speech in memory. What it hears and where it types it is also logged on this Mac, in
`~/Library/Logs/Rino.log` and, for the launch before, `Rino.previous.log`, readable
only by you. Hex isn't used, except with `require_start_phrase`, where it
does all the listening and writing.

Rino understands English and Hindi. If you speak only one, choose it under **Language**
in the settings.

A message goes to the text box where you began speaking. If the cursor is in none,
it goes to the box you last used in that window, or else Jev chooses the one it fits. To use another box of that
window or another app, name it ("In the search box, ..."), or open the app first.

Rino also does things in the current window, without asking first:

- "Create a new session" or "like this video" clicks that button.
- "Search for sandals" or "comment great video" writes only that text into the right
  box, then presses Return or clicks the button that posts it.
- "Open YouTube, search for jazz and play one of them" does one step after the other.
  The LLM splits the request, and Rino stops at the first step that fails.
- "Fix the login bug" is a message. It is sent when you have finished.

This can delete, buy or post something if you say so, or if Rino misunderstands you.

To tell these apart, Rino sends the first words of each message, up to the first pause, to
OpenRouter as soon as they are spoken, with the names of the boxes in that window. For a
click it also sends the names of the buttons. It never takes or sends a picture.

At each pause, an LLM on OpenCode gets all you have said for this message. It tells
whether you broke off, may go on, or are done, and which words were only for Rino, such as
"send this to the terminal". The others are typed with better spelling, grammar and
wording, but the same meaning and language. If the LLM fails, or its text is very
different, your own words are typed. It starts before Rino knows whether you want
something done, so it gets the words of requests too. A message that breaks off waits for
more, or for "send it now". Without a key for the LLM, with Jev off or `on_this_mac` set,
or with a start phrase, your words are typed as they are and never sent by themselves.

An LLM on OpenCode also writes the text for a box. It gets that one request, the app, the
window title and the name of the box. Its key, model and
reasoning effort are in the settings. OpenCode says how long each model keeps the text.

Each finished dictation is sent to OpenRouter with the names of your apps and of the
text boxes in the current window, unless you name an alias ("Hey Claude"), pass `--local`, set
`on_this_mac = true` under `[jev]`, or turn Jev off. Rino only lets OpenRouter use
providers with zero data retention, which delete the text once they have answered.

## Third-party code

`vendor/tinyasr` is [TinyASR](https://github.com/dkaraush/tinyasr) at commit c2e03f2,
and `assets/tinyasr-en.tzf` is its English model, both under Apache 2.0. The version
on crates.io can't favour expected phrases, which Rino needs.
`assets/silero_vad.onnx` is [Silero VAD](https://github.com/snakers4/silero-vad), MIT.
