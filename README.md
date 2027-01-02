# Rino

Hands-free dictation into any Mac app, in English and Hindi. It can also run on top of
[Hex](https://github.com/anomalyco/hex).

    scripts/bundle.sh   # build
    scripts/start.sh    # listen, with the OPENCODE_API_KEY in ../.env

Just talk. When you have finished and stay silent for a moment, Rino sends it. You can also say **"send it now"** or "yeah done". While you are
silent, the panel says how it understood you: "Complete" (sends after 2 seconds of silence, or at once if you said to send it),
"Maybe more" (after 5) or "Incomplete" (waits for you, however long). A message that makes
no sense yet is "Incomplete" too, unless you say to send it. A panel shows all you have said so far, with
a red dot while Rino hears you; "Clear" starts over. After the stop phrase Rino
chooses the window, pastes the text and presses Return, without waiting. Until it
pastes, "cancel" or the Cancel button stops it, and if you go on talking, so does the message.

A small pill stays at the bottom right, over every app; drag it anywhere. Its **Mute** button turns
Rino off until you press **Unmute** or say "unmute": until then it listens for that word alone, on your Mac, and keeps
nothing else. Control-Option-M does the same from any app. Text not yet sent
stays, and **Clear** deletes it, also while muted. You hear the same low sound for muting, unmuting, clearing and
canceling; the bright one means that your message was sent. Choose other sounds, or none, in the settings.

Settings, **Show messages…**, lists your last 50 messages: what you said, where Rino waited
and why, and where it sent it. ▶ plays your voice if **Keep my recordings** was on. If
you want to, like or dislike one and say why; Rino never asks. You can also dictate the reason.
The list and your answers stay on this Mac, in `sent.jsonl` and `feedback.jsonl` in
`~/Library/Application Support/rino`.

Any other closing remark works too, such as "that's everything from my side" or "bhej do".
The LLM that reads your message notices it and leaves it out. It judges by what you mean,
not by the marks that speech recognition adds. Without the LLM, Rino only knows the
common ones.

Say "open Safari" or "navigate to Notes" on its own, and Rino opens that app and puts
the cursor in a text box if it finds one. "In OpenCode, research electric cars" opens
the app if needed and types only the message. If you had begun a
message before such a command, Rino keeps it until you go on or say "send it now".

Say "in a side chat, ask what this means" or "btw, what does this mean", and Rino types
`/btw what does this mean?`, which Claude Code and OpenCode answer in a side chat.
Say "close the side chat" or "press escape", and Rino presses Esc in the window in front.
If no side chat is open, Esc may stop what the assistant is doing.

Say "make a note of ..." or "..., make a note of it", and Rino adds that to the end of the note
"Rino Notes" in Apple Notes, which it makes if there is none. Notes stays in the background,
and a sound of its own tells you that it worked. Like a message, it
waits until you have finished. Rino only adds to plain text: once that note has a
picture, a checklist or a lock, for example, it goes on in "Rino Notes 2". If Notes fails, your words stay
in the panel and **Send** tries again. The first time, macOS asks whether Rino may control
Notes. This needs the LLM.

If Rino misses the stop phrase, press **Send** in the panel instead. **Copy** puts all of the
text so far on the clipboard.

Rino listens for English or for Hindi, which it writes in English letters: "ise theek kar
do". English is on at first. To change it, say "change the Rino
language to Hindi" or "Rino ki language English kar do", or use the settings. By voice,
this needs the LLM.

Say just "hello", and a chime tells you that Rino is on and hears you. This needs the LLM too.

What you say stays in the panel, however long you pause, until you send or clear it.
Only the newest 30 minutes of speech are kept. To start with "Hey Rino"
instead, set `require_start_phrase = true`; `rino learn` then adapts it to your voice.

| Say | Effect |
|---|---|
| "Write it in my Claude Code session in VS Code, fix the login bug" | the LLM picks the window and removes the instruction |
| no destination | goes to the input you were in when you started speaking, or after a command, to the one in front |
| "Hey Claude", "Hey browser", or "Slack, ..." | goes to that alias |
| "... cancel prompt, yeah done" | throws the dictation away |
| nothing, with the display off or the Mac locked | Rino stops listening until you are back |
| "mute yourself" | mutes Rino and keeps the text; say "unmute" or press Unmute to go on |
| "pin claude" / "unpin" (then the stop phrase) | keeps sending to one alias |
| "cancel", or a number when asked | answers the preview |

When the window has no text box, or several and nothing tells which, Rino shows numbered
choices and types nothing. They stay up until you pick one or cancel.

## Settings

Copy `config.example.toml` to `~/Library/Application Support/rino/config.toml`.
It lists every setting and its default, including other start phrases.

With `on_this_mac = true` under `[router]`, a small model on this Mac only picks the window,
and nothing you dictate is sent away. It is not in the package: Rino looks in
`~/Library/Application Support/rino/jev-style` for `venv`, a Python environment with
`jev-style[mlx]`, and `model`, the files of `chaoliangUNSW/Jev-Style-0.8B-Decision-v3-MLX`
(only `8bit` is needed).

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
where the OpenCode key goes; it is kept in the login keychain. Settings (⚙) and Quit
(✕) are on the pill and in the menu bar. The log of the latest launch is `~/Library/Logs/Rino.log`.

Started from a terminal, Rino uses that terminal's permissions instead. The scripts
sign the app with a certificate called "Rino Local Signing" if there is one, or with
`RINO_SIGN_IDENTITY="its name"`. Without one, macOS forgets the app's permissions
after each update. To make one, use Keychain Access: Certificate Assistant > Create a
Certificate > Code Signing.

## Privacy

Audio stays on this Mac. It is never written to disk unless you tick **Keep my recordings**
in the settings, which is off at first. Rino then keeps what you say before each pause, its
text, what Rino made of it and what became of it, up to 1 GB, in `recordings` next to the config, to learn from your voice when
you have finished. Clear and "cancel prompt" delete the recordings of that message. TinyASR, a set of small models
inside Rino, turns it into text; Rino keeps the text of up to 30 minutes of unsent
speech in memory. Once Rino knows how loud you usually are from the messages you sent, it skips
voices and noises far quieter than that; it keeps only those levels, in its settings. Teach Rino… in the
settings records a few of your coughs, “hmm” and short words, so that English ignores the
former. It keeps only numbers that describe them, in `sounds.json` next to the config. What it hears, where it types it, and all it asks the LLM with the
answers, such as window titles and names of text boxes, is also logged on this Mac, in
`~/Library/Logs/Rino.log` and, for the launch before, `Rino.previous.log`, readable
only by you. Hex isn't used, except with `require_start_phrase`, where it
does all the listening and writing.

Choose English or Hindi under **Language** in the settings. TinyASR writes the words
on the panel while you speak. When you pause, Cohere Transcribe 2 Nano writes English
again with fewer mistakes, on the GPU. It takes about 700 MB, so Rino loads it when you
begin to speak and drops it five minutes after you last did. Hindi, also when it has
English words in it, is written by TinyASR alone.

A message goes to the text box where you began speaking. If the cursor is in none,
it goes to the box you last used in that window, or else the LLM chooses the one it fits. To use another box of that
window or another app, name it ("In the search box, ..."), or open the app first.

Rino also does things in the current window, without asking first:

- "Create a new session" or "like this video" clicks that button.
- "Search for sandals" or "comment great video" writes only that text into the right
  box, then presses Return or clicks the button that posts it.
- "Open YouTube, search for jazz and play one of them" does one step after the other.
  The LLM splits the request, and Rino stops at the first step that fails.
- "Fix the login bug" is a message. It is sent when you have finished.

This can delete, buy or post something if you say so, or if Rino misunderstands you.

One LLM on OpenCode decides all this. At each pause it gets what you have said for this
message, with the names of the app, the window, its text boxes and your apps. For a click it
also gets the names of the buttons and links. Rino never takes or sends a picture.

In the same answer it tells whether you broke off, may go on, or are done, and which words were only for Rino, such as
"send this to the terminal". The others are typed with better spelling, grammar and
wording, but the same meaning and language. If the LLM fails, or its text is very
different, your own words are typed. A message that breaks off waits for
more, or for "send it now". Without a key for the LLM, with `[router]` off or `on_this_mac` set,
or with a start phrase, your words are typed as they are, and only sent after a closing remark.

It also writes the text for a box. It gets that one request, the app, the
window title and the name of the box. Its key, model and
reasoning effort are in the settings. OpenCode says how long each model keeps the text.

## Third-party code

`vendor/tinyasr` is [TinyASR](https://github.com/dkaraush/tinyasr) at commit c2e03f2,
and `assets/tinyasr-en.tzf` and `assets/tinyasr-hi.tzf` are its models, all under Apache 2.0. The version
on crates.io can't favour expected phrases, which Rino needs.
`scripts/cohere.sh` downloads [Cohere Transcribe 2 Nano](https://huggingface.co/CohereLabs/cohere-transcribe-2.0-nano),
Apache 2.0, about 410 MB, which `scripts/bundle.sh` puts into Rino.app.
`assets/silero_vad.onnx` is [Silero VAD](https://github.com/snakers4/silero-vad), MIT.
`assets/smart_turn.onnx` is [Smart Turn v3.2](https://huggingface.co/pipecat-ai/smart-turn-v3), BSD-2-Clause.
