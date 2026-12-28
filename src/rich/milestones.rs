//! The moments of a session worth going back to (DEV-1919): what you asked and
//! were asked, commits, pull requests, test runs, and the notices from the
//! Floor that led to something. Ordinary tool calls are none.

use super::asks::Ask;
use super::document::{Block, BlockId, BlockKind, Came, RichDocument, ToolCallResult};
use crate::stream::{NoticeKind, Prompt, Sender};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Milestone {
    /// The block that shows it.
    pub id: BlockId,
    /// Seconds since 1970, or `None` when the transcript doesn't say.
    pub at: Option<u64>,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// You wrote this.
    Prompt(String),
    /// What the session was started with, by someone other than you.
    Brief(String),
    /// Claude asked this, and the answer picked in its menu.
    Question {
        text: String,
        answer: Option<String>,
    },
    /// The first line of the message, when the command shows it.
    Commit(Option<String>),
    PullRequest(String),
    Tests {
        passed: u64,
        failed: u64,
    },
    /// The notice, whole.
    Floor(String),
}

/// Every milestone, newest first. It looks through the whole conversation.
/// `asked` is what Claude's replies asked you.
pub(super) fn milestones(document: &RichDocument, asked: Vec<Ask>) -> Vec<Milestone> {
    let mut found = Vec::new();
    let mut started = false;
    let mut add = |id, what| {
        let at = document.time_of(id);
        found.push(Milestone { id, at, what });
    };
    for block in document.blocks() {
        // What a subagent does is part of the call that started it.
        if block.parent_agent_id.is_some() || document.is_left_out(block.id) {
            continue;
        }
        let id = block.id;
        match &block.kind {
            BlockKind::UserPrompt { prompt } => {
                if !matches!(prompt.sender, Sender::Floor | Sender::ClaudeCode) {
                    if let Some(what) = from_prompt(prompt, started) {
                        add(id, what);
                    }
                    started = true;
                } else if document.came_of(id) == Some(Came::Something) {
                    add(id, What::Floor(prompt.text.clone()));
                }
            }
            BlockKind::Notice {
                kind: NoticeKind::PullRequest,
                content,
                ..
            } => add(id, What::PullRequest(content.clone())),
            BlockKind::ToolCall { .. } => {
                for what in from_call(block) {
                    add(id, what);
                }
            }
            _ => {}
        }
    }
    // "Needs you" would rather show one too many. Here that is only noise.
    for Ask { block, text, .. } in asked.into_iter().filter(Ask::is_question) {
        add(block, What::Question { text, answer: None });
    }
    found.sort_by_key(|m| m.id);
    // Of test runs with nothing in between, the last one says where it stands.
    let tests = |m: &Milestone| matches!(m.what, What::Tests { .. });
    let mut kept: Vec<Milestone> = Vec::with_capacity(found.len());
    for milestone in found {
        if tests(&milestone) && kept.last().is_some_and(tests) {
            kept.pop();
        }
        kept.push(milestone);
    }
    kept.reverse();
    kept
}

fn from_prompt(prompt: &Prompt, started: bool) -> Option<What> {
    let text = prompt.text.trim();
    // Also "[Request interrupted by user for tool use]".
    if text.starts_with(crate::interrupted::MARKER.trim_end_matches(']')) {
        return None;
    }
    let text = match (text.is_empty(), prompt.pictures.len()) {
        (false, _) => text.to_string(),
        (true, 0) => return None,
        (true, 1) => "a picture".to_string(),
        (true, n) => format!("{n} pictures"),
    };
    match prompt.sender {
        Sender::You => Some(What::Prompt(text)),
        _ if !started => Some(What::Brief(text)),
        _ => None,
    }
}

fn from_call(block: &Block) -> Vec<What> {
    let BlockKind::ToolCall {
        tool_name,
        input_full: input,
        result,
        ..
    } = &block.kind
    else {
        return Vec::new();
    };
    let result = result.as_ref();
    match tool_name.as_str() {
        "AskUserQuestion" => {
            let questions = input["questions"].as_array().into_iter().flatten();
            let texts = questions.filter_map(|q| q["question"].as_str());
            texts
                .map(|text| What::Question {
                    text: text.to_string(),
                    answer: result.and_then(|r| answer_to(text, &r.output.text)),
                })
                .collect()
        }
        name if name.ends_with("__allele_decisions_post") => {
            let text = input["question"].as_str();
            let text = text.filter(|_| result.is_none_or(|r| !r.is_error));
            text.map(|text| What::Question {
                text: text.to_string(),
                answer: None,
            })
            .into_iter()
            .collect()
        }
        "Bash" => {
            let Some(result) = result else {
                return Vec::new();
            };
            let mut found = Vec::new();
            if committed(result) {
                let commits = commits(input["command"].as_str().unwrap_or_default());
                found.extend(commits.into_iter().map(What::Commit));
            }
            found.extend(tests(&result.output.text));
            found
        }
        _ => Vec::new(),
    }
}

/// Claude Code writes `"question"="answer"` for each one.
fn answer_to(question: &str, result: &str) -> Option<String> {
    let (_, rest) = result.split_once(&format!("\"{question}\"=\""))?;
    let answer = rest.split_once('"').map_or(rest, |(answer, _)| answer);
    (!answer.is_empty()).then(|| answer.to_string())
}

// ── Commits ──────────────────────────────────────────────────────

/// Whether nothing says the commit didn't happen. Most are made with `-q`, so
/// nothing says that it did either.
fn committed(result: &ToolCallResult) -> bool {
    const NOTHING: [&str; 3] = [
        "nothing to commit",
        "nothing added to commit",
        "no changes added to commit",
    ];
    !result.is_error && !NOTHING.iter().any(|n| result.output.text.contains(n))
}

/// The commits a script makes, each by the first line of its message.
fn commits(script: &str) -> Vec<Option<String>> {
    // Most scripts make none, and reading one takes longer.
    if !script.contains("commit") {
        return Vec::new();
    }
    commands(script).iter().filter_map(commit).collect()
}

fn commit(command: &Command) -> Option<Option<String>> {
    const BEFORE: [&str; 7] = ["!", "then", "do", "else", "if", "time", "{"];
    let mut words = command.words.iter().map(String::as_str).skip_while(|word| {
        let name = word.split_once('=').map(|(name, _)| name);
        let sets = name.is_some_and(|n| {
            !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        sets || BEFORE.contains(word)
    });
    if words.next() != Some("git") {
        return None;
    }
    loop {
        match words.next()? {
            "-C" | "-c" => {
                words.next();
            }
            "commit" => break,
            option if option.starts_with('-') => {}
            _ => return None,
        }
    }
    let mut message: Option<&str> = None;
    while let Some(word) = words.next() {
        match word {
            "--amend" | "--dry-run" => return None,
            "--message" => message = message.or(words.next()),
            "--file" => message = file(words.next(), command),
            _ if word.starts_with("--message=") => {
                message = message.or(word.strip_prefix("--message="));
            }
            _ if word.starts_with("--") || !word.starts_with('-') => {}
            _ => {
                if let Some(at) = word.find(['m', 'F']) {
                    let (flag, value) = (&word[at..=at], &word[at + 1..]);
                    let value = Some(value)
                        .filter(|v| !v.is_empty())
                        .or_else(|| words.next());
                    message = if flag == "m" {
                        message.or(value)
                    } else {
                        file(value, command)
                    };
                }
            }
        }
    }
    let first = message.and_then(|m| m.lines().map(str::trim).find(|l| !l.is_empty()));
    // One that the shell fills in isn't known here.
    Some(first.filter(|l| !l.starts_with('$')).map(str::to_string))
}

/// A message read from a file is in the command only when it is written there.
fn file<'a>(name: Option<&str>, command: &'a Command) -> Option<&'a str> {
    command.heredoc.as_deref().filter(|_| name == Some("-"))
}

/// One simple command of a shell script.
#[derive(Debug, Default)]
struct Command {
    words: Vec<String>,
    heredoc: Option<String>,
}

/// The commands in a script. Quoted text, comments and heredocs are never
/// commands, so a script that only mentions one doesn't count.
fn commands(script: &str) -> Vec<Command> {
    let mut found = vec![Command::default()];
    let mut word: Option<String> = None;
    // Heredocs whose text starts on the next line, and whose they are.
    let mut heredocs: Vec<(usize, String)> = Vec::new();
    let mut rest = script;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        match c {
            '\'' => {
                let (quoted, after) = after.split_once('\'').unwrap_or((after, ""));
                word.get_or_insert_default().push_str(quoted);
                rest = after;
                continue;
            }
            '"' => {
                rest = double_quoted(after, word.get_or_insert_default());
                continue;
            }
            '\\' => {
                let next = after.chars().next();
                if let Some(next) = next.filter(|n| *n != '\n') {
                    word.get_or_insert_default().push(next);
                }
                rest = &after[next.map_or(0, char::len_utf8)..];
                continue;
            }
            '#' if word.is_none() => {
                rest = after.find('\n').map_or("", |end| &after[end..]);
                continue;
            }
            '<' if after.starts_with("<<") => {
                rest = &after[2..];
                continue;
            }
            '<' if after.starts_with('<') => {
                let (name, after) = heredoc_name(&after[1..]);
                heredocs.push((found.len() - 1, name));
                rest = after;
                continue;
            }
            ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' => {
                if let (Some(word), Some(command)) = (word.take(), found.last_mut()) {
                    command.words.push(word);
                }
                if !matches!(c, ' ' | '\t' | '\r') {
                    found.push(Command::default());
                }
            }
            c => word.get_or_insert_default().push(c),
        }
        rest = after;
        if c == '\n' {
            for (of, name) in heredocs.drain(..) {
                let (text, after) = heredoc(rest, &name);
                found[of].heredoc = Some(text.to_string());
                rest = after;
            }
        }
    }
    if let (Some(word), Some(command)) = (word, found.last_mut()) {
        command.words.push(word);
    }
    found
}

/// Adds the text up to the closing quote to `word`, and returns what follows.
fn double_quoted<'a>(text: &'a str, word: &mut String) -> &'a str {
    // How Claude Code writes a message of several lines. The text may hold
    // quotes of its own.
    if let Some((name, after)) = text.strip_prefix("$(cat <<").map(heredoc_name) {
        let after = after.split_once('\n').map_or("", |(_, after)| after);
        let (text, after) = heredoc(after, &name);
        word.push_str(text);
        return after.split_once('"').map_or("", |(_, after)| after);
    }
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return &text[at + 1..],
            '\\' => word.extend(chars.next().map(|(_, c)| c)),
            c => word.push(c),
        }
    }
    ""
}

/// The word that ends a heredoc, from what follows its `<<`.
fn heredoc_name(text: &str) -> (String, &str) {
    let text = text.strip_prefix('-').unwrap_or(text);
    let text = text.trim_start_matches([' ', '\t']);
    let ends = |c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')' | '<' | '>');
    let (name, after) = text.split_at(text.find(ends).unwrap_or(text.len()));
    (name.replace(['\'', '"', '\\'], ""), after)
}

/// The text of a heredoc, and what follows it.
fn heredoc<'a>(text: &'a str, name: &str) -> (&'a str, &'a str) {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == name {
            return (&text[..at], &text[at + line.len()..]);
        }
        at += line.len();
    }
    (text, "")
}

// ── Test runs ────────────────────────────────────────────────────

/// What the test runs in an output come to together, by the closing lines that
/// cargo, Pest, PHPUnit, Jest, Vitest, pytest and Bun print.
fn tests(output: &str) -> Option<What> {
    let (mut passed, mut failed) = (0, 0);
    for line in output.lines() {
        for (count, word) in counts(line).into_iter().flatten() {
            match word {
                "passed" | "pass" => passed += count,
                _ => failed += count,
            }
        }
    }
    (passed + failed > 0).then_some(What::Tests { passed, failed })
}

/// How many passed and failed, when `line` closes a test run.
fn counts(line: &str) -> Option<Vec<(u64, &str)>> {
    let line = line.trim().trim_matches('=').trim();
    let titled = ["test result:", "Tests:", "Tests "];
    let titled = titled.iter().any(|title| line.starts_with(title));
    if !titled && !line.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let pairs = words.windows(2).filter_map(|pair| {
        let count = pair[0].replace(',', "").parse().ok()?;
        let word = pair[1].trim_end_matches([',', ';', '.']);
        let counts = matches!(word, "passed" | "failed" | "pass" | "fail");
        counts.then_some((count, word))
    });
    let pairs: Vec<_> = pairs.collect();
    // "3 failed attempts to sign in" is not a test run.
    let closes = match words.as_slice() {
        _ if titled => true,
        [_, _] => true,
        [_, word, next, ..] => word.ends_with(',') || *next == "in",
        _ => false,
    };
    (closes && !pairs.is_empty()).then_some(pairs)
}

#[cfg(test)]
mod tests;
