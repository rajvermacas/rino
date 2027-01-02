//! Writes down in Apple Notes what the speaker wants to keep.

use anyhow::{Result, bail};
use std::time::Duration;
use tokio::{process::Command, time::timeout};

/// The only note that Rino writes to. If it holds more than plain text, `notes.js` goes on in
/// "Rino Notes 2", because a script can't add to such a note without harming it.
const TITLE: &str = "Rino Notes";
const SCRIPT: &str = include_str!("notes.js");
/// Long enough to answer macOS, which asks once whether Rino may control Notes.
const PATIENCE: Duration = Duration::from_secs(60);

/// Adds `text` to the end of the note, and brings the note to the front if `shows`. The
/// error is for the speaker.
pub async fn add(text: &str, shows: bool) -> Result<()> {
    add_to(TITLE, text, shows).await
}

async fn add_to(title: &str, text: &str, shows: bool) -> Result<()> {
    let mut script = Command::new("/usr/bin/osascript");
    // The text is an argument and never a part of the script.
    script.args(["-l", "JavaScript", "-e", SCRIPT, title, text]);
    script.arg(shows.to_string()).kill_on_drop(true);
    let Ok(output) = timeout(PATIENCE, script.output()).await else {
        tracing::warn!("Notes took too long");
        bail!("Notes didn't answer. Look whether it has the note, then press Send to try again.");
    };
    let output = output?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        tracing::warn!("no note taken: {}", error.trim());
        bail!(reason(&error));
    }
    let name = String::from_utf8_lossy(&output.stdout);
    tracing::info!("added to the note {:?}", name.trim());
    Ok(())
}

/// What to tell the speaker about an error of osascript.
fn reason(error: &str) -> &'static str {
    // The number for "not authorized to send Apple events".
    if error.contains("-1743") {
        "Allow Rino to control Notes in System Settings > Privacy & Security > Automation, then press Send."
    } else {
        "Notes didn't take it. Press Send to try again."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `check` with the functions of `notes.js`, without Notes.
    fn js(check: &str) -> String {
        let script = format!("{SCRIPT}\nrun = () => {check};");
        let output = std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn text_is_no_html() {
        let html = js(r#"escaped('a < b && c > d &lt; <b>"x"</b>')"#);
        assert_eq!(
            html,
            r#"a &lt; b &amp;&amp; c &gt; d &amp;lt; &lt;b&gt;"x"&lt;/b&gt;"#
        );
    }

    #[test]
    fn only_a_plain_note_is_written_again() {
        let can = |html: &str, text: &str, files: usize, locked: bool| {
            js(&format!(
                "rewritable({{ passwordProtected: () => {locked}, attachments: {{ length: {files} }}, \
                 body: () => {html:?}, plaintext: () => {text:?} }}) !== null"
            )) == "true"
        };
        let plain = "<div>Milk &amp eggs</div>\n<div><b>Now</b><br></div>\n";
        assert!(can(plain, "Milk & eggs\nNow\n", 0, false));
        assert!(!can(plain, "Milk & eggs\nNow\n", 1, false));
        assert!(!can(plain, "Milk & eggs\nNow\n", 0, true));
        // Something that the HTML doesn't show.
        assert!(!can(plain, "Milk & eggs\nNow\nand more\n", 0, false));
        // It may be a checklist.
        assert!(!can("<ul>\n<li>Milk</li>\n</ul>\n", "Milk\n", 0, false));
        assert!(!can(
            "<div><a href=\"x\">Milk</a></div>\n",
            "Milk\n",
            0,
            false
        ));
    }

    #[test]
    fn a_refusal_says_where_to_allow_it() {
        let refused = "execution error: Not authorized to send Apple events to Notes. (-1743)";
        assert!(reason(refused).contains("Automation"));
        assert!(!reason("execution error: Error (-2700)").contains("Automation"));
    }

    #[tokio::test]
    #[ignore = "writes a note called “Rino test 7f3a”, which you have to delete"]
    async fn adds_to_a_note() {
        for text in ["-l \"First\" & <b>", "दूसरा"] {
            add_to("Rino test 7f3a", text, false).await.unwrap();
        }
    }
}
