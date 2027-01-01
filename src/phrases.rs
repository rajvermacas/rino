//! Fuzzy phrase matching that leaves the surrounding text untouched.

use crate::{config::Config, macos::ax::Element, request, sound};
use std::ops::Range;

#[derive(Debug)]
pub struct Word {
    norm: String,
    span: Range<usize>,
}

/// Splits on whitespace and punctuation. Apostrophes stay inside a word and
/// other scripts pass through whole, so "it's" is one word and Hindi survives.
pub fn words(text: &str) -> Vec<Word> {
    let is_break = |c: char| {
        c.is_whitespace()
            || (c.is_ascii_punctuation() && c != '\'')
            || matches!(c, '\u{2010}'..='\u{2018}' | '\u{201C}'..='\u{2027}' | '।' | '॥' | '¿' | '¡')
    };
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        if !is_break(c) {
            start.get_or_insert(i);
        } else if let Some(from) = start.take() {
            let norm: String = text[from..i]
                .chars()
                .filter(|c| !matches!(c, '\'' | '’'))
                .flat_map(char::to_lowercase)
                .collect();
            if !norm.is_empty() {
                out.push(Word {
                    norm,
                    span: from..i,
                });
            }
        }
    }
    out
}

fn join(words: &[Word]) -> String {
    words.iter().map(|w| w.norm.as_str()).collect()
}

/// How many leading (or trailing) words of `text` best match `phrase`, and how
/// well. Words are compared joined, so "ship-it", "ship it" and "shipit" agree.
fn best(text: &[Word], phrase: &str, from_end: bool) -> Option<(usize, f64)> {
    let phrase = words(phrase);
    let target = join(&phrase);
    let n = phrase.len();
    // The exact word count comes first, so it wins ties.
    [n, n + 1, n.saturating_sub(1)]
        .into_iter()
        .filter(|&k| k > 0 && k <= text.len())
        .map(|k| {
            let part = if from_end {
                &text[text.len() - k..]
            } else {
                &text[..k]
            };
            (k, strsim::normalized_levenshtein(&join(part), &target))
        })
        .fold(None, |best, next| match best {
            Some((_, score)) if score >= next.1 => best,
            _ => Some(next),
        })
}

/// The text before `phrase` when `text` ends with it.
pub fn strip_suffix<'a>(text: &'a str, phrase: &str, threshold: f64) -> Option<&'a str> {
    let heard = words(text);
    let (k, score) = best(&heard, phrase, true)?;
    (score >= threshold).then(|| {
        text[..heard[heard.len() - k].span.start]
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '-' | '–' | '—'))
    })
}

/// The text before the stop phrase, or a send phrase, when the last words of
/// `text` sound like that, once or several times.
pub fn strip_stop<'a>(text: &'a str, config: &Config) -> Option<&'a str> {
    let strip = |text: &'a str| {
        std::iter::once(&config.stop_phrase)
            .chain(&config.stop_phrase_variants)
            .find_map(|phrase| sound::strip_suffix(text, phrase))
            .or_else(|| {
                let phrases = config.send_phrases.iter();
                phrases
                    .filter_map(|phrase| sound::strip_suffix(text, phrase))
                    .map(without_lead_in)
                    .find(|rest| is_sentence_start(text, rest.len()))
            })
            .or_else(|| request::strip(text))
            .map(|rest| rest.trim_end_matches([',', ' ', '-', '–', '—']))
    };
    let mut rest = strip(text)?;
    while let Some(shorter) = strip(rest) {
        rest = shorter;
    }
    Some(rest)
}

/// Whether `text` ends by asking to throw the message away.
pub fn is_abort(text: &str, config: &Config) -> bool {
    strip_suffix(text, &config.abort_phrase, config.match_threshold).is_some()
        || config
            .abort_phrase_variants
            .iter()
            .filter_map(|phrase| sound::strip_suffix(text, phrase))
            .map(without_lead_in)
            .any(|rest| is_sentence_start(text, rest.len()))
}

/// The text before "mute", if that is the last thing said, as its own sentence.
pub fn strip_mute(text: &str) -> Option<&str> {
    [
        "mute",
        "mute rino",
        "mute yourself",
        "mute the mic",
        "mute it",
    ]
    .iter()
    .filter_map(|phrase| sound::strip_suffix(text, phrase))
    .map(without_lead_in)
    .find(|rest| is_sentence_start(text, rest.len()))
}

/// Whether "unmute" is all that was said. By its sound alone, "on mute" is the same.
pub fn is_unmute(text: &str) -> bool {
    let letters = |text: &str| -> String {
        let letters = text.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let said = letters(text);
    [
        "unmute",
        "unmute rino",
        "unmute yourself",
        "unmute the mic",
        "unmute it",
        "unmute now",
        "unmute please",
    ]
    .iter()
    .filter_map(|phrase| said.strip_suffix(&letters(phrase)))
    .any(|before| {
        matches!(
            before,
            "" | "yeah" | "yes" | "okay" | "ok" | "please" | "now"
        )
    })
}

/// Drops the "yeah" of "yeah, send it now".
fn without_lead_in(mut text: &str) -> &str {
    while let Some(rest) = ["yeah", "yes", "okay", "ok", "please", "now", "and"]
        .iter()
        .find_map(|word| strip_suffix(text, word, 1.0))
    {
        text = rest;
    }
    text
}

/// Whether a new sentence, or part of one after a comma, starts at `at`.
fn is_sentence_start(text: &str, at: usize) -> bool {
    let ends = |c: char| matches!(c, '.' | '?' | '!' | '…' | ',' | '-' | '–' | '—');
    text[..at].chars().next_back().is_none_or(ends) || text[at..].trim_start().starts_with(ends)
}

fn after(text: &str, heard: &[Word], k: usize) -> String {
    text[heard[k - 1].span.end..]
        .trim_start_matches(|c: char| {
            c.is_whitespace() || (c.is_ascii_punctuation() && !matches!(c, '/' | '"' | '(' | '`'))
        })
        .to_owned()
}

/// A message that the LLM has told from the words that were only for Rino.
#[derive(Debug, PartialEq)]
pub struct Exact {
    pub text: String,
    /// The box that the speaker named.
    pub input: Option<Element>,
    /// Whether some words were for Rino. They may name an app, which the LLM doesn't know.
    pub has_instruction: bool,
}

#[derive(Debug, PartialEq)]
pub struct Wake {
    /// What to type, if it is known already.
    pub exact: Option<Exact>,
    pub alias: Option<String>,
    /// What was said after the start phrase in the same breath.
    pub rest: String,
}

/// Matches the start phrase, or its greeting followed by an alias: with
/// "hey agent" configured, "hey cursor" also wakes and names the target.
pub fn match_start(text: &str, config: &Config) -> Option<Wake> {
    let heard = words(text);
    // These can be ordinary words, so they must be all that was said.
    let whole = join(&heard);
    let mut alone = config.start_phrase_alone.iter().chain(&config.learned);
    if !whole.is_empty() && alone.any(|p| join(&words(p)) == whole) {
        return Some(Wake {
            exact: None,
            alias: None,
            rest: String::new(),
        });
    }
    let plain = std::iter::once(&config.start_phrase)
        .chain(&config.start_phrase_variants)
        .map(|p| (p.clone(), None));
    let greeting = greeting(config);
    let aliased = config.aliases.iter().flat_map(|(name, alias)| {
        alias
            .spoken
            .iter()
            .map(|s| (format!("{greeting} {s}"), Some(name.clone())))
    });
    let (k, score, alias) = plain
        .chain(aliased)
        .filter_map(|(phrase, alias)| best(&heard, &phrase, false).map(|(k, s)| (k, s, alias)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    (score >= config.match_threshold).then(|| Wake {
        exact: None,
        alias,
        rest: after(text, &heard, k),
    })
}

/// Whether a mishearing is close enough to the name to be learned. Otherwise a
/// stray "yeah" picked up while learning would start dictations ever after.
pub fn is_learnable(text: &str, config: &Config) -> bool {
    let heard = join(&words(text));
    heard.chars().count() >= 4
        && std::iter::once(&config.start_phrase)
            .chain(&config.start_phrase_variants)
            .any(|p| strsim::normalized_levenshtein(&heard, &join(&words(p))) >= 0.5)
}

/// The start phrase without its last word.
fn greeting(config: &Config) -> String {
    let words = words(&config.start_phrase);
    let last = words.last().map_or(0, |w| w.span.start);
    config.start_phrase[..last].trim().to_owned()
}

/// Takes an alias off the front of a transcript. It must be addressed, as in
/// "hey cursor ..." or "Cursor, ...", so that a sentence that merely starts
/// with the word ("cursor blinks too fast") keeps it.
pub fn split_alias(text: &str, config: &Config) -> (Option<String>, String) {
    let heard = words(text);
    if let Some(first) = heard.first() {
        let addressed = text[first.span.end..].starts_with([',', ':']);
        for (name, alias) in &config.aliases {
            if addressed && alias.spoken.iter().any(|s| join(&words(s)) == first.norm) {
                return (Some(name.clone()), after(text, &heard, 1));
            }
        }
    }
    match match_start(text, config) {
        Some(wake) if wake.alias.is_some() => (wake.alias, wake.rest),
        _ => (None, text.trim().to_owned()),
    }
}

/// The first sentence, and the last if there are several.
pub fn outer_sentences(text: &str) -> (&str, Option<&str>) {
    let mut sentences = text
        .split_inclusive(['.', '!', '?', '…', '।'])
        .map(str::trim)
        .filter(|s| s.contains(char::is_alphanumeric));
    (sentences.next().unwrap_or(text), sentences.next_back())
}

/// Ways to cut `text` into words about where to type it and the message itself:
/// at each punctuation mark, or after each early word if there is none.
pub fn instruction_splits(text: &str) -> Vec<(&str, &str)> {
    let text = text.trim();
    let heard = words(text);
    let cuts: Vec<usize> = text
        .char_indices()
        .filter(|&(i, c)| {
            let end = i + c.len_utf8();
            matches!(c, '.' | '!' | '?' | ',' | ':' | ';' | '।')
                && text[end..].starts_with(char::is_whitespace)
        })
        .map(|(i, c)| i + c.len_utf8())
        .take(20)
        .collect();
    let mut splits = Vec::new();
    if cuts.is_empty() {
        let ends = heard.iter().map(|w| w.span.end);
        splits.extend(ends.skip(1).take(13).map(|end| text.split_at(end)));
    }
    for cut in cuts {
        let (before, after) = text.split_at(cut);
        splits.push((before, after));
        splits.push((after, before));
    }
    splits
        .into_iter()
        .map(|(instruction, message)| (instruction.trim(), message.trim()))
        .filter(|(_, message)| !words(message).is_empty())
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum Pin {
    Set(String),
    Clear,
}

/// "pin claude" and "unpin", when that is the whole dictation.
pub fn pin_command(text: &str, config: &Config) -> Option<Pin> {
    let heard = words(text);
    let heard: Vec<&str> = heard.iter().map(|w| w.norm.as_str()).collect();
    match heard[..] {
        ["unpin"] => Some(Pin::Clear),
        ["pin", spoken] => config
            .aliases
            .iter()
            .find(|(_, a)| a.spoken.iter().any(|s| join(&words(s)) == spoken))
            .map(|(name, _)| Pin::Set(name.clone())),
        _ => None,
    }
}

/// "two" or "number 2" as an index into the numbered candidates.
pub fn choice(text: &str, count: usize) -> Option<usize> {
    let heard = words(text);
    let heard: Vec<&str> = heard.iter().map(|w| w.norm.as_str()).collect();
    let word = match heard[..] {
        [word] | ["number" | "nambar" | "option", word] => word,
        _ => return None,
    };
    let n = match word {
        "1" | "one" => 1,
        "2" | "two" => 2,
        "3" | "three" => 3,
        "4" | "four" => 4,
        "5" | "five" => 5,
        // The same sounds, spelled as other words.
        "won" => 1,
        "to" | "too" => 2,
        "for" => 4,
        _ => return None,
    };
    (n <= count).then(|| n - 1)
}

/// Drops control characters. `single_line` also joins lines, because a newline
/// pasted into a terminal can run a half-finished command.
pub fn clean_for_paste(text: &str, single_line: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.trim().chars() {
        match c {
            '\n' | '\r' if single_line => out.push(' '),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::parse("").unwrap()
    }

    #[test]
    fn strips_stop_phrase_despite_drift() {
        for (text, phrase, want) in [
            ("Fix the bug. Ship it.", "ship it", "Fix the bug."),
            ("Fix the bug, ship-it.", "ship it", "Fix the bug"),
            ("Fix the bug SHIPIT!", "ship it", "Fix the bug"),
            ("Fix it. Yeah, it’s done.", "yeah it's done", "Fix it."),
            (
                "login wala bug theek karo yeah its done",
                "yeah it's done",
                "login wala bug theek karo",
            ),
            (
                "लॉगिन ठीक करो। yeah it's done",
                "yeah it's done",
                "लॉगिन ठीक करो।",
            ),
        ] {
            assert_eq!(strip_suffix(text, phrase, 0.85), Some(want), "{text}");
        }
    }

    #[test]
    fn keeps_text_that_only_resembles_a_phrase() {
        assert_eq!(
            strip_suffix("say yes it's done", "yeah it's done", 0.85),
            None
        );
        assert_eq!(
            strip_suffix("yeah it's done now", "yeah it's done", 0.85),
            None
        );
        assert_eq!(strip_suffix("", "ship it", 0.85), None);
        assert_eq!(strip_suffix("ship it", "ship it", 0.85), Some(""));
    }

    #[test]
    fn outer_sentences_leave_out_the_middle() {
        assert_eq!(outer_sentences("A b. C? D."), ("A b.", Some("D.")));
        assert_eq!(outer_sentences("A b"), ("A b", None));
        assert_eq!(outer_sentences(""), ("", None));
    }

    #[test]
    fn unmute_must_be_all_that_is_said() {
        for text in [
            "Unmute.",
            "Okay, unmute...",
            "Unmute yourself.",
            "Un-mute",
            "Unmute, please.",
        ] {
            assert!(is_unmute(text), "{text}");
        }
        for text in [
            "",
            "Mute.",
            "Unmute the video.",
            "Can you unmute?",
            "You're on mute.",
            "On mute.",
            "In mute.",
            "One minute.",
            "I knew it...",
            "You moved.",
            "In a minute",
            "Remote",
        ] {
            assert!(!is_unmute(text), "{text}");
        }
    }

    #[test]
    fn mute_must_be_a_sentence_of_its_own() {
        assert_eq!(strip_mute("Mute."), Some(""));
        assert_eq!(strip_mute("Okay, mute."), Some(""));
        assert_eq!(strip_mute("Fix it. Mute yourself."), Some("Fix it."));
        for text in [
            "Add a button for mute.",
            "Unmute.",
            "Mute the video.",
            "One minute.",
            "",
        ] {
            assert_eq!(strip_mute(text), None, "{text}");
        }
    }

    #[test]
    fn a_message_is_thrown_away_only_when_asked() {
        let c = config();
        for text in [
            "Fix it. Cancel prompt.",
            "Fix it. Cancel the prompt.",
            "Okay, clear the pront.",
            "Clear prompt",
        ] {
            assert!(is_abort(text, &c), "{text}");
        }
        for text in [
            "Cancel side chat.",
            "Press escape to cancel the side chat.",
            "Don't clear the prompt.",
            "Add a button to cancel the prompt",
            "Clear the prompt box first.",
        ] {
            assert!(!is_abort(text, &c), "{text}");
        }
    }

    #[test]
    fn send_phrases_must_be_a_sentence_of_their_own() {
        let c = config();
        for text in [
            "Fix it. Send the prompt now.",
            "Fix it. The prompt is completed. End of prompt.",
            "Fix it. End of prompt. yeh dan. Yeah, it's done.",
            "Fix it. Yads done.",
            "Fix it. Yeah send it now.",
            "Fix it. Yes, it's done.",
            "Fix it. Yes done",
            "Fix it. And now... Send it...",
            "Fix it. Yes, it's done, yes done, and now... Send it...",
            "Fix it. Okay, please send the prompt.",
            "Fix it. It's done...",
        ] {
            assert_eq!(strip_stop(text, &c), Some("Fix it."), "{text}");
        }
        assert_eq!(strip_stop("Fix it, send the prompt", &c), Some("Fix it"));
        assert_eq!(strip_stop("End of prompt.", &c), Some(""));
        for text in [
            "Don't send the prompt.",
            "Yeah, don't send it now.",
            "Write the mail and send it to Dana.",
            "Write the mail but don't send it.",
            "Yes, one.",
            "Yes, I am done with that part.",
            "Tell me when it's done.",
            "Add a button to send the prompt",
            "The prompt is not completed.",
            "Is this the end of the prompt?",
            "Send the prompt to Claude.",
        ] {
            assert_eq!(strip_stop(text, &c), None, "{text}");
        }
    }

    #[test]
    fn stop_phrase_must_be_the_last_words() {
        let c = config();
        for text in [
            "Fix it. Yeah, done.",
            "Fix it. Yeah done",
            "Fix it. Ya done.",
            "Fix it. yeh dan. yeh dan. Yeah, done.",
        ] {
            assert_eq!(strip_stop(text, &c), Some("Fix it."), "{text}");
        }
        for text in ["Yeah, gone.", "Yeah, one.", "Is it done?", "Yeah, don't"] {
            assert_eq!(strip_stop(text, &c), None, "{text}");
        }
    }

    #[test]
    fn start_phrase_keeps_the_rest_verbatim() {
        let wake = match_start("Hey, agent! Fix the Login-Bug.", &config()).unwrap();
        assert_eq!(wake.alias, None);
        assert_eq!(wake.rest, "Fix the Login-Bug.");
        for start in [
            "Hey Rino.",
            "Hey Rhino",
            "Hey Reno",
            "Hey Rina",
            "Hey Reeno",
            "Hey Rhyno",
            "Hirino",
            "Harino",
            "Hey Jev",
            "Hey Jeff,",
            "Hey agents",
        ] {
            assert_eq!(match_start(start, &config()).unwrap().rest, "", "{start}");
        }
    }

    #[test]
    fn name_alone_wakes_only_when_it_comes_first() {
        for name in [
            "Rino", "Rhino", "Reno", "Reeno", "Rhyno", "Rieno", "Renault", "Renew",
        ] {
            let wake = match_start(&format!("{name}, fix the bug."), &config());
            assert_eq!(wake.unwrap().rest, "fix the bug.", "{name}");
        }
        for text in [
            "Renovate the kitchen",
            "Rain",
            "Dino",
            "I saw a rhino",
            "We know the way",
            "Reload it",
            "Remove it",
        ] {
            assert_eq!(match_start(text, &config()), None, "{text}");
        }
    }

    #[test]
    fn learned_phrases_match_only_as_the_whole_utterance() {
        let mut c = config();
        assert_eq!(match_start("Reload.", &c), None);
        c.learned = vec!["Reload.".into(), String::new()];
        for text in ["reload", "Here I know.", "Hey, you know"] {
            assert_eq!(match_start(text, &c).unwrap().rest, "", "{text}");
        }
        for text in [
            "Reload the page",
            "Here I know the way",
            "Hey, you know what",
        ] {
            assert_eq!(match_start(text, &c), None, "{text}");
        }
        assert_eq!(match_start("", &c), None);
    }

    #[test]
    fn only_near_misses_are_learnable() {
        let c = config();
        for text in ["We know.", "Why no?", "Reload", "Rhinos"] {
            assert!(is_learnable(text, &c), "{text}");
        }
        for text in [
            "",
            "No.",
            "Yeah.",
            "Okay",
            "Thank you.",
            "What are you doing?",
        ] {
            assert!(!is_learnable(text, &c), "{text}");
        }
    }

    #[test]
    fn greeting_with_alias_wakes() {
        let wake = match_start("Hey Cursor, naya test likho", &config()).unwrap();
        assert_eq!(wake.alias.as_deref(), Some("cursor"));
        assert_eq!(wake.rest, "naya test likho");
        let wake = match_start("hey cloud", &config()).unwrap();
        assert_eq!(wake.alias.as_deref(), Some("claude"));
    }

    #[test]
    fn ordinary_speech_does_not_wake() {
        for text in [
            "",
            "hey",
            "hey there",
            "the agent said hello",
            "I told my agent",
            "the rhino carried it",
            "hearing",
            "Marino",
            "say hey agent",
        ] {
            assert_eq!(match_start(text, &config()), None, "{text}");
        }
    }

    #[test]
    fn transcript_alias_must_be_addressed() {
        let c = config();
        assert_eq!(
            split_alias("Slack, tell them I'm late", &c),
            (Some("slack".into()), "tell them I'm late".into())
        );
        assert_eq!(
            split_alias("hey cursor add a test", &c),
            (Some("cursor".into()), "add a test".into())
        );
        for text in ["cursor blinks too fast", "Cloud costs are up"] {
            assert_eq!(split_alias(text, &c), (None, text.into()));
        }
    }

    #[test]
    fn instruction_can_lead_or_trail() {
        let splits = instruction_splits("Put it in VS Code, fix the bug.");
        assert!(splits.contains(&("Put it in VS Code,", "fix the bug.")));
        let splits = instruction_splits("Fix the bug. Send it to Slack.");
        assert!(splits.contains(&("Send it to Slack.", "Fix the bug.")));
        let splits = instruction_splits("put it in slack hello");
        assert!(splits.contains(&("put it in slack", "hello")));
        assert!(instruction_splits("hello").is_empty());
        // Every cut must fall between characters.
        instruction_splits("इसे VS Code में लिखो। बग ठीक करो");
    }

    #[test]
    fn pin_and_choice_need_the_whole_utterance() {
        let c = config();
        assert_eq!(
            pin_command("Pin Claude.", &c),
            Some(Pin::Set("claude".into()))
        );
        assert_eq!(pin_command("unpin", &c), Some(Pin::Clear));
        assert_eq!(pin_command("pin claude to the wall", &c), None);
        assert_eq!(choice("Number two.", 3), Some(1));
        assert_eq!(choice("nambar 2.", 5), Some(1));
        assert_eq!(choice("number to", 3), Some(1));
        assert_eq!(choice("To.", 3), Some(1));
        assert_eq!(choice("four", 3), None);
        assert_eq!(choice("two things", 3), None);
    }

    #[test]
    fn paste_text_is_safe_for_terminals() {
        assert_eq!(clean_for_paste("a\nb\u{1b}[31m\u{3} ", true), "a b[31m");
        assert_eq!(clean_for_paste("a\nb", false), "a\nb");
    }
}
