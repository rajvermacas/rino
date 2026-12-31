//! Recognises a closing remark in the speaker's own words, such as "okay, I'm
//! done, please send it" or "ab bhej do", without a list of whole phrases.

/// At least one of these must be there. "Not" and "mat" are in neither list, so
/// "don't send it" is no request.
const ASKS: &[&str] = &[
    "send",
    "submit",
    "done",
    "finished",
    "completed",
    "completes",
    "ends",
    "bhej",
    "bhejo",
    "bhejdo",
];
/// "The prompt is complete" says so too, but "complete it" is an instruction, so
/// "complete" must follow one of these.
const BEFORE_COMPLETE: &[&str] = &["is", "it's", "its", "that's", "all", "prompt", "message"];
/// All other words of the remark must be among these.
const FILLERS: &[&str] = &[
    "i've", "ive", "yahan", "have", "you", "can", "we", "me", "for",
    // What the English model writes for "send", so not enough alone.
    "sell", "sand", "sent", "sending", "complete", "here", "yes", "yeah", "yep", "ok", "okay",
    "alright", "please", "now", "just", "and", "so", "go", "ahead", "i", "i'm", "im", "am", "it",
    "it's", "its", "is", "this", "that", "that's", "thats", "the", "a", "my", "all", "prompt",
    "message", "to", "window", "right", "away", "with", "haan", "han", "ab", "bas", "ise", "isko",
    "isse", "ye", "yeh", "do", "de", "dijiye", "kar", "karo",
];
/// A remark may follow a comma only if it opens like this. Otherwise it is part
/// of the sentence: "when you are ready, send it".
const OPENERS: &[&str] = &[
    "yes", "yeah", "yep", "ok", "okay", "alright", "please", "haan", "han", "bas",
];

fn is_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '।')
}

fn words(part: &str) -> Vec<String> {
    part.split_whitespace()
        .map(|w| {
            w.replace('’', "'")
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether `text` is only words such as "okay" and "yes please".
pub fn is_filler(text: &str) -> bool {
    words(text).iter().all(|w| FILLERS.contains(&w.as_str()))
}

/// The text before the closing remark, if it ends with one.
pub fn strip(text: &str) -> Option<&str> {
    strip_sentences(text).or_else(|| strip_run_on(text))
}

fn is_remark(word: &str) -> bool {
    [ASKS, FILLERS].iter().any(|l| l.contains(&word))
}

/// Without punctuation, as in "fix it yes I am done", a remark must open with a
/// yes, because "and send it" may be part of the message.
fn strip_run_on(text: &str) -> Option<&str> {
    if text.trim_end().ends_with('?') {
        return None;
    }
    let mut starts = text
        .char_indices()
        .filter(|&(i, c)| !c.is_whitespace() && text[..i].ends_with(char::is_whitespace))
        .map(|(i, _)| i);
    starts.find_map(|start| {
        let remark = words(&text[start..]);
        let first = remark.first()?.as_str();
        let opens = matches!(first, "yes" | "yeah" | "yep" | "okay" | "ok" | "haan");
        let asks = remark.iter().any(|w| ASKS.contains(&w.as_str()));
        (opens && asks && remark.iter().all(|w| is_remark(w))).then(|| text[..start].trim_end())
    })
}

fn strip_sentences(text: &str) -> Option<&str> {
    let end = text.trim_end();
    if end.ends_with('?') {
        return None;
    }
    let mut rest = end;
    let mut remark: Vec<String> = Vec::new();
    loop {
        let body = rest.trim_end_matches(|c: char| is_end(c) || c == ',' || c.is_whitespace());
        let start = body
            .char_indices()
            .rev()
            .find(|(_, c)| is_end(*c) || *c == ',')
            .map_or(0, |(i, c)| i + c.len_utf8());
        let part = words(&body[start..]);
        if part.is_empty() || !part.iter().all(|w| is_remark(w)) {
            break;
        }
        remark.splice(0..0, part);
        rest = body[..start].trim_end();
    }
    let has = |list: &[&str], word: &String| list.contains(&word.as_str());
    let first = remark.first()?;
    let is_own_sentence = rest.is_empty() || rest.ends_with(is_end) || has(OPENERS, first);
    // "Is it done" and "can you send it" ask something else.
    let second = remark.get(1).map(String::as_str);
    let is_question = match first.as_str() {
        "is" => matches!(second, Some("it" | "this" | "that" | "the" | "my")),
        "can" | "have" => true,
        _ => false,
    };
    let is_complete = remark
        .windows(2)
        .any(|w| w[1] == "complete" && has(BEFORE_COMPLETE, &w[0]));
    let asks = is_complete || remark.iter().any(|w| has(ASKS, w));
    (is_own_sentence && !is_question && asks).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn any_wording_that_only_asks_to_send_counts() {
        for remark in [
            "Send it.",
            "Send it. Now. Sell it now.",
            "Yeah, I've done it.",
            "I have completed the prompt.",
            "You can send it now.",
            "Is done.",
            "Yes done The prompt is completed",
            "Yes, send.",
            "yahan send it now.",
            "Yes, it's done, yes done, and now... Send it...",
            "Okay, I'm done, please send it.",
            "I am done now",
            "Go ahead and send this message.",
            "All done.",
            "That's it, submit the prompt.",
            "The message is complete.",
            "The prompt is completed.",
            "Prompt completes here.",
            "Completed, done...",
            "The prompt ends here.",
            "Send it to the window.",
            "ab bhej do.",
            "Haan, ise send kar do।",
        ] {
            let text = format!("Fix it. {remark}");
            assert_eq!(strip(&text), Some("Fix it."), "{text}");
        }
        assert_eq!(strip("Fix the bug, okay send it"), Some("Fix the bug,"));
        assert_eq!(strip("Fix it yes I am done"), Some("Fix it"));
    }

    #[test]
    fn ordinary_sentences_do_not() {
        for text in [
            "Don't send it.",
            "Complete it.",
            "Sell it now.",
            "I have sent it.",
            "Can you send it.",
            "Open the file and send it",
            "Say yes when the build is done",
            "Okay, complete this.",
            "It is not done.",
            "Is it done?",
            "Is it done",
            "When you are ready, send it.",
            "Write the mail and send it to Dana.",
            "Write the mail, and send it.",
            "Tell me when you are done.",
            "Send it to Claude.",
            "Abhi mat bhejo.",
            "Okay, now this.",
            "The tests are done and the build is complete.",
            "Send it. Then run the tests.",
            "",
        ] {
            assert_eq!(strip(text), None, "{text}");
        }
    }
}
