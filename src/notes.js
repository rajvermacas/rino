// Adds text to the end of a note in Apple Notes. Run by src/notes.rs with osascript.

// What Notes makes of the name, which is the first line of a note, as `heading` wrote it.
const HEADING = /^<div><b><font face="[^"<>]*"><span style="font-size: 24px">([^<>]*)<\/span><\/font><\/b><\/div>/;
const PLAIN = /^<\/?(div|br|b|i|u)>$/;

const heading = (html) => `<div><h1>${html}</h1></div>`;

function escaped(text) {
    return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

// Notes may change the white space.
function words(text) {
    return text.normalize().split(/\s+/).filter(Boolean).join(" ");
}

// The words that Notes will show for this HTML.
function wordsIn(html) {
    const text = html.replace(/<\/(div|h1)>|<br>/g, "\n").replace(/<[^>]*>/g, "");
    const signs = { amp: "&", lt: "<", gt: ">", quot: '"', nbsp: " " };
    return words(text.replace(/&(amp|lt|gt|quot|nbsp);/g, (_, name) => signs[name]));
}

// The HTML to write a note again as it is, or null if that could lose something. A script
// can only replace all of a note, and its HTML doesn't show everything: a checklist looks
// like any list, and a picture may be missing. So it has to be nothing but plain text.
function rewritable(note) {
    try {
        if (note.passwordProtected() || note.attachments.length > 0) return null;
        const text = note.plaintext();
        if (text.includes("\t")) return null;
        const [, name = ""] = note.body().match(HEADING) || [];
        const rest = note.body().replace(HEADING, "");
        if (!(rest.match(/<[^>]*>?/g) || []).every((tag) => PLAIN.test(tag))) return null;
        // HTML shows several spaces as one, but not these.
        const body = ((name && heading(name)) + rest).replace(/ (?= )|(?<=<div>) /g, "\u00a0");
        // Notes writes "&lt" without the semicolon, which is then a part of the text.
        const ended = body.replace(/&(amp|lt|gt|quot|nbsp)/g, "&$1;");
        return [ended, body].find((html) => wordsIn(html) === words(text)) ?? null;
    } catch (e) {
        return null;
    }
}

// Returns the note that it wrote to.
function add(notes, title, text) {
    const lines = text.split("\n").map((line) => `<div>${escaped(line) || "<br>"}</div>`).join("");
    // Deleted notes are in another folder.
    const folder = notes.defaultAccount().defaultFolder();
    for (let i = 1; i < 100; i++) {
        const name = i === 1 ? title : `${title} ${i}`;
        // Notes itself doesn't tell capitals from small letters.
        const named = folder.notes.whose({ name })().filter((note) => note.name() === name);
        if (named.length === 0) {
            const note = notes.Note({ body: heading(escaped(name)) + lines });
            folder.notes.push(note);
            return note;
        }
        for (const note of named) {
            const body = rewritable(note);
            if (body === null) continue;
            const wanted = words(`${note.plaintext()}\n${text}`);
            note.body = body + lines;
            if (words(note.plaintext()) !== wanted) {
                note.body = body;
                throw new Error("Notes changed the text, so the note was put back.");
            }
            return note;
        }
    }
    throw new Error("There is no note to write to.");
}

function run([title, text, shows]) {
    const notes = Application("Notes");
    const note = add(notes, title, text);
    if (shows === "true") {
        try {
            note.show();
            notes.activate();
        } catch (e) {
            // The text is in the note, so this is no reason to add it again.
        }
    }
    return note.name();
}
