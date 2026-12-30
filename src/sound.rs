//! Compares words by how they sound, whatever their spelling: "yeah done",
//! "yeh dan" and "ya dun" are the same, "yeah gone" is not.

/// The sounds of a word: its consonants, and only the vowels that keep apart
/// words which are otherwise alike.
fn key(word: &str) -> String {
    let letters: Vec<char> = word
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    let mut out = String::new();
    let mut i = 0;
    while i < letters.len() {
        let (c, next) = (letters[i], letters.get(i + 1).copied());
        let is_first = i == 0;
        let is_last = i + 1 == letters.len();
        i += 1;
        let sound = match (c, next) {
            ('p', Some('h')) => 'F',
            ('t', Some('h')) => '0',
            ('s' | 'c', Some('h')) => 'X',
            ('y', _) if is_first => 'Y',
            // "you" is not "yeah".
            ('o' | 'u', _) if out == "Y" => 'U',
            // "yeh din" is not "yeh dan".
            ('i', _) | ('e', Some('e')) if !is_first && !is_last => 'I',
            // "Dana" is not "Dan", but the "e" of "done" is silent.
            ('a' | 'i' | 'o' | 'u' | 'y', _) if is_last && out.len() > 1 => 'A',
            ('a' | 'e' | 'i' | 'o' | 'u', _) if is_first => 'A',
            ('a' | 'e' | 'i' | 'o' | 'u' | 'y', _) => continue,
            ('h', _) if !is_first => continue,
            ('c', Some('e' | 'i' | 'y')) | ('z', _) => 'S',
            ('c' | 'q' | 'g', _) => 'K',
            ('v', _) => 'F',
            // "prompt" and "pront" are hard to tell apart.
            ('m', Some('p' | 't')) => 'N',
            // Nobody says the "p" of "prompt".
            ('p', Some('t')) => continue,
            (c, _) => c.to_ascii_uppercase(),
        };
        if !out.ends_with(sound) {
            out.push(sound);
        }
    }
    out
}

/// The text before `phrase` when the last words of `text` sound like it.
pub fn strip_suffix<'a>(text: &'a str, phrase: &str) -> Option<&'a str> {
    let wanted: String = phrase.split_whitespace().map(key).collect();
    let mut heard = String::new();
    let mut end = text.len();
    while heard.len() < wanted.len() {
        let before = text[..end].trim_end();
        let start = before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
        if before.is_empty() {
            return None;
        }
        heard.insert_str(0, &key(&before[start..]));
        end = start;
    }
    (heard == wanted && !wanted.is_empty()).then(|| text[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::strip_suffix;

    #[test]
    fn spelling_does_not_matter() {
        for text in [
            "yeah done",
            "Yeah, done.",
            "yeh dan.",
            "ya dun",
            "ye done",
            "yadan",
            "Yah, Dunn!",
        ] {
            let text = format!("Fix it. {text}");
            assert_eq!(strip_suffix(&text, "yeah done"), Some("Fix it."), "{text}");
        }
        assert!(strip_suffix("and of promt", "end of prompt").is_some());
        assert!(strip_suffix("Send the pront now", "send the prompt now").is_some());
    }

    #[test]
    fn other_sounds_and_later_words_do_not_match() {
        for text in [
            "Yeah, gone.",
            "Yeah, one.",
            "Yeah, don't.",
            "Yeah, I'm done.",
            "Yeah, I done",
            "Are you done?",
            "It is done.",
            "Yeah, Dana.",
            "Yeah, down.",
            "yeh din",
            "yeh dena",
            "yeh dono",
            "Yeah, ten.",
            "Yeah, then.",
            "Hey Dan.",
            "Maya done",
            "done",
            "yeah",
            "",
            "Yeah, done with that.",
            "yeah done and then fix it",
        ] {
            assert_eq!(strip_suffix(text, "yeah done"), None, "{text}");
        }
    }
}
