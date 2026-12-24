//! What the log says when a naming call fails.
//!
//! `claude -p` prints its real error ("Prompt is too long") to standard
//! output, and standard error often holds only unrelated warnings, so both are
//! kept (DEV-1779). Either can quote the user's task, a path or a key, and
//! people paste logs into bug reports, so [`clean`] takes those out first.

use std::collections::HashSet;
use std::ops::Range;
use std::process::Output;

/// The most characters kept from each stream.
const MAX_CHARS: usize = 300;

/// The most bytes looked at in each stream, so that endless output cannot keep
/// Allele busy. No real error comes near it.
const MAX_BYTES: usize = 64 * 1024;

/// How many words in a row must match the prompt before they are hidden. An
/// error that shares this many with the task is hidden too: better a vague log
/// line than one that quotes the task.
const PROMPT_RUN: usize = 3;

/// One log line for a naming call that ended with an error.
pub(super) fn describe(program: &str, output: &Output, prompt: &str) -> String {
    let mut line = format!("naming: {program} exited with {}", output.status);
    let mut printed = false;
    for (label, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
        let start = &bytes[..bytes.len().min(MAX_BYTES)];
        let text = clean(&String::from_utf8_lossy(start), prompt);
        if !text.is_empty() {
            line.push_str(&format!("; {label}: {text}"));
            printed = true;
        }
    }
    if !printed {
        line.push_str("; it printed nothing");
    }
    line
}

/// `text` on one line, without the prompt, paths in a home folder or on
/// another disk, email addresses and keys, cut to [`MAX_CHARS`].
fn clean(text: &str, prompt: &str) -> String {
    let text = hide_prompt(&plain(text), &plain(prompt));
    let text = hide_paths(&text)
        .split_whitespace()
        .map(hide_private_word)
        .collect::<Vec<_>>()
        .join(" ");
    // Cut last, so that a cut cannot make something private unrecognisable.
    match text.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// Without terminal colours and control characters other than line breaks, and
/// with escaped line breaks as real ones, so that a prompt quoted as JSON still matches.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                // A colour code ends at its first letter.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else if c.is_control() && c != '\n' {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out.replace("\\n", "\n")
        .replace("\\r", " ")
        .replace("\\t", " ")
}

/// Each word of `text`, in lower case, with its place. Every letter outside
/// ASCII counts as a word, because Chinese, Japanese and Thai put no spaces
/// between theirs.
fn words(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, c) in text.char_indices().chain([(text.len(), ' ')]) {
        if c.is_ascii_alphanumeric() {
            start.get_or_insert(at);
            continue;
        }
        if let Some(from) = start.take() {
            found.push((from..at, text[from..at].to_lowercase()));
        }
        if c.is_alphanumeric() {
            found.push((at..at + c.len_utf8(), c.to_lowercase().to_string()));
        }
    }
    found
}

fn hide_prompt(text: &str, prompt: &str) -> String {
    fn run(words: &[(Range<usize>, String)]) -> Vec<&str> {
        words.iter().map(|(_, word)| word.as_str()).collect()
    }
    let prompt = words(prompt);
    let known: HashSet<Vec<&str>> = prompt.windows(PROMPT_RUN).map(run).collect();

    let found = words(text);
    let mut hidden = vec![false; found.len()];
    for (at, window) in found.windows(PROMPT_RUN).enumerate() {
        if known.contains(&run(window)) {
            hidden[at..at + PROMPT_RUN].fill(true);
        }
    }

    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < found.len() {
        if !hidden[at] {
            at += 1;
            continue;
        }
        out.push_str(&text[copied..found[at].0.start]);
        out.push_str("[prompt]");
        while at < found.len() && hidden[at] {
            copied = found[at].0.end;
            at += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Hides each path from its root on. Folder names can hold spaces and commas,
/// so a path in quotes ends at the closing quote, and any other one at a colon
/// followed by a space or at the end of the line. That can hide words after it.
fn hide_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before = ' ';
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        if ["/Users/", "/Volumes/", "~/"]
            .iter()
            .any(|root| rest.starts_with(root))
        {
            out.push_str("[path]");
            let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
            let end = if "\"'`".contains(before) {
                closing_quote(line, before)
            } else {
                line.find(": ")
            };
            at += end.unwrap_or(line.len());
            before = ' ';
        } else {
            out.push(c);
            before = c;
            at += c.len_utf8();
        }
    }
    out
}

/// Where `quote` closes in `line`. One before a letter is an apostrophe.
fn closing_quote(line: &str, quote: char) -> Option<usize> {
    line.match_indices(quote)
        .map(|(at, _)| at)
        .find(|at| !line[at + 1..].starts_with(char::is_alphanumeric))
}

/// Hides an email address, or a key: `sk-…`, or 32 and more letters, digits,
/// `-` and `_` in a row with a digit among them. Model names are shorter.
fn hide_private_word(word: &str) -> String {
    if let Some((_, domain)) = word.split_once('@') {
        if domain.contains('.') {
            return "[email]".to_string();
        }
    }
    let in_key = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while !rest.is_empty() {
        let end = rest.find(|c| !in_key(c)).unwrap_or(rest.len());
        let (part, after) = rest.split_at(end);
        let long = part.len() >= 32 && part.contains(|c: char| c.is_ascii_digit());
        if long || part.starts_with("sk-") {
            out.push_str("[key]");
        } else {
            out.push_str(part);
        }
        let next = after.find(in_key).unwrap_or(after.len());
        out.push_str(&after[..next]);
        rest = &after[next..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "Task description:\nMove the bakery's \"late orders\" list\nto page two";

    #[test]
    fn the_real_error_is_kept() {
        assert_eq!(clean("Prompt is too long\n", PROMPT), "Prompt is too long");
        let unknown = "error: unknown option '--strict-mcp-config'";
        assert_eq!(clean(unknown, PROMPT), unknown);
        let model = "model claude-haiku-4-5-20251001 not found (404)";
        assert_eq!(clean(model, PROMPT), model);
    }

    #[test]
    fn the_prompt_is_hidden_however_it_is_quoted() {
        for quoted in [
            PROMPT.to_string(),
            serde_json::to_string(PROMPT).unwrap(),
            PROMPT.to_uppercase(),
            format!("\u{1b}[31m{}\u{1b}[0m", PROMPT.replace(' ', "  ")),
        ] {
            let line = clean(&format!("Cannot send {quoted}: refused"), PROMPT);
            assert!(line.starts_with("Cannot send "), "{line}");
            assert!(line.ends_with(": refused"), "{line}");
            for word in ["bakery", "late", "orders", "page", "two"] {
                assert!(!line.to_lowercase().contains(word), "{word} in {line}");
            }
        }
    }

    #[test]
    fn a_part_of_the_prompt_is_hidden() {
        assert_eq!(
            clean("bad input near late orders list, try again", PROMPT),
            "bad input near [prompt], try again"
        );
    }

    #[test]
    fn paths_addresses_and_keys_are_hidden() {
        assert_eq!(
            clean(
                "cannot read \"/Users/sam/Sites/a.json\" or ~/notes: gone\nsee /Volumes/disk/b\nbye",
                PROMPT
            ),
            "cannot read \"[path]\" or [path]: gone see [path] bye"
        );
        assert_eq!(clean("for <sam@example.com>", PROMPT), "for [email]");
        assert_eq!(clean("key=sk-made-up, no", PROMPT), "key=[key], no");
        let long = "a1".repeat(16);
        assert_eq!(clean(&format!("token:{long}."), PROMPT), "token:[key].");
    }

    #[test]
    fn a_path_with_spaces_is_hidden_to_its_end() {
        let path = "/Users/sam/Sam's Clients/Acme, Inc/a b.json";
        for (error, logged) in [
            (format!("open '{path}' failed"), "open '[path]' failed"),
            (format!("open \"{path}\" failed"), "open \"[path]\" failed"),
            (format!("{path}: no such file"), "[path]: no such file"),
            (format!("cannot open {path}\nbye"), "cannot open [path] bye"),
            (format!("cannot open '{path}"), "cannot open '[path]"),
        ] {
            assert_eq!(clean(&error, PROMPT), logged);
        }
    }

    #[test]
    fn a_prompt_without_spaces_is_hidden() {
        for prompt in [
            "面包店的订单按街道排序",
            "パン屋の注文を並べ替える",
            "เรียงคำสั่งซื้อ",
        ] {
            let task = format!("Task description:\n{prompt}");
            let line = clean(&format!("cannot send {prompt}: refused"), &task);
            assert_eq!(line, "cannot send [prompt]: refused");
        }
    }

    #[test]
    fn endless_output_is_read_only_in_part() {
        use std::os::unix::process::ExitStatusExt;
        let output = Output {
            status: std::process::ExitStatus::from_raw(256),
            stdout: [vec![b' '; MAX_BYTES], b"too late".to_vec()].concat(),
            stderr: "~/a: ".repeat(400_000).into_bytes(),
        };
        let started = std::time::Instant::now();
        let line = describe("claude", &output, PROMPT);
        assert!(!line.contains("too late"), "{line}");
        assert!(line.contains("stderr: [path]: [path]"), "{line}");
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    #[test]
    fn a_long_error_is_cut_between_characters() {
        let line = clean(&"é".repeat(MAX_CHARS + 50), PROMPT);
        assert_eq!(line, format!("{}…", "é".repeat(MAX_CHARS)));
        let fits = "é".repeat(MAX_CHARS);
        assert_eq!(clean(&fits, PROMPT), fits);
    }

    #[test]
    fn something_private_at_the_cut_is_still_hidden() {
        let line = clean(
            &format!("{} sam@example.com", "x".repeat(MAX_CHARS - 5)),
            PROMPT,
        );
        assert!(!line.contains("sam"), "{line}");
    }
}
