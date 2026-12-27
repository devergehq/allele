//! What the message box offers while someone types: `/` commands and `@` files
//! (DEV-1934).

use std::ops::Range;
use std::path::Path;

use crate::file_search::{collect_files_result, fuzzy_score};

/// Enough to choose from; typing one more letter is quicker than scrolling.
const MOST: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Without the slash.
    pub name: String,
    pub about: String,
}

/// Claude Code's own commands that make sense in a session, and whether the
/// answer is a menu or a page that only the Claude tab shows.
///
/// Skills and custom commands are not here: the transcript lists the ones a
/// session can use.
const BUILT_IN: &[(&str, &str, bool)] = &[
    (
        "clear",
        "Start a new conversation with empty context",
        false,
    ),
    (
        "compact",
        "Summarize the conversation to free up context",
        false,
    ),
    ("context", "Show what fills the context", true),
    ("model", "Switch the model", true),
    ("effort", "Set the effort level", true),
    ("fast", "Turn fast mode on or off", true),
    ("plan", "Write a plan before starting the work", false),
    ("goal", "Keep working until a condition is met", false),
    ("btw", "Ask a side question outside the conversation", true),
    ("usage", "Show cost, plan limits and activity", true),
    (
        "status",
        "Show version, model, account and connections",
        true,
    ),
    ("tasks", "See and manage background work", true),
    ("diff", "Review the changes in the work tree", true),
    ("rewind", "Go back to an earlier point", true),
    ("resume", "Resume another conversation", true),
    ("branch", "Try another direction from this point", true),
    ("rename", "Rename the session", true),
    ("recap", "Summarize the session in one line", true),
    ("export", "Export the conversation as text", true),
    ("copy", "Copy the last response", true),
    ("init", "Write a CLAUDE.md for the project", false),
    ("memory", "Edit CLAUDE.md files and memory", true),
    ("permissions", "Manage what tools may do", true),
    ("hooks", "See the hooks", true),
    ("mcp", "Manage MCP servers", true),
    ("plugin", "Manage plugins", true),
    ("skills", "List the skills", true),
    ("reload-skills", "Look for new or changed skills", true),
    ("config", "Change the settings", true),
    ("add-dir", "Give access to another folder", true),
    ("help", "Show help", true),
];

pub fn built_in() -> impl Iterator<Item = Command> {
    BUILT_IN.iter().map(|(name, about, _)| Command {
        name: (*name).into(),
        about: (*about).into(),
    })
}

/// Whether sending `text` gets an answer that only the Claude tab shows.
pub fn answers_in_terminal(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let name = words.next().and_then(|word| word.strip_prefix('/'));
    BUILT_IN
        .iter()
        .any(|(built_in, _, terminal)| *terminal && Some(*built_in) == name)
}

/// The skills in Claude Code's own list: "- name: what it is for".
pub fn read_listing(listing: &str) -> Vec<Command> {
    let commands = listing.lines().filter_map(|line| {
        let (head, about) = line.strip_prefix("- ")?.split_once(": ")?;
        // "name (Shown As)"
        let name = head.split(" (").next()?;
        let is_name = !name.is_empty() && !name.contains(char::is_whitespace);
        is_name.then(|| Command {
            name: name.into(),
            about: about.trim().into(),
        })
    });
    commands.collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Command,
    File,
}

/// What the text before the cursor asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub kind: Kind,
    /// What a choice replaces: the slash or the @, and what follows it.
    pub range: Range<usize>,
    pub query: String,
}

pub fn asked(content: &str, cursor: usize) -> Option<Asked> {
    let before = content.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |at| {
        at + before[at..].chars().next().map_or(1, char::len_utf8)
    });
    let word = &before[start..];
    let kind = match word.chars().next()? {
        // Anywhere else a slash is part of a path or a sentence.
        '/' if start == 0 => Kind::Command,
        '@' => Kind::File,
        _ => return None,
    };
    // The cursor may be inside the word.
    let rest = content[cursor..].find(char::is_whitespace);
    let end = rest.map_or(content.len(), |at| cursor + at);
    Some(Asked {
        kind,
        range: start..end,
        query: word[1..].to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What goes into the message, with its slash or @.
    pub text: String,
    pub about: String,
}

pub fn commands(query: &str, known: &[Command]) -> Vec<Choice> {
    let query = query.to_lowercase();
    let mut found: Vec<_> = known
        .iter()
        .filter_map(|command| {
            let name = command.name.to_lowercase();
            // "council" finds "locus:council" as well as "/council" would.
            let own = name.rsplit(':').next().unwrap_or(&name);
            let starts = name.starts_with(&query) || own.starts_with(&query);
            let score = fuzzy_score(&query, &name)?;
            Some((!starts, -score, command))
        })
        .collect();
    if !query.is_empty() {
        found.sort_by_key(|(late, score, command)| (*late, *score, command.name.len()));
    }
    let choices = found.into_iter().take(MOST).map(|(_, _, command)| Choice {
        text: format!("/{}", command.name),
        about: command.about.clone(),
    });
    choices.collect()
}

/// Every file of the workspace, by its path inside it. Slow for a large one.
pub fn list_files(root: &Path) -> Vec<String> {
    let files = collect_files_result(root).unwrap_or_else(|why| {
        tracing::warn!("message box: no files to offer: {why}");
        Vec::new()
    });
    let inside = files.iter().filter_map(|file| file.strip_prefix(root).ok());
    inside.map(|file| file.to_string_lossy().into()).collect()
}

pub fn files(query: &str, files: &[String]) -> Vec<Choice> {
    let query = query.to_lowercase();
    let mut found: Vec<_> = files
        .iter()
        .filter_map(|file| Some((-fuzzy_score(&query, &file.to_lowercase())?, file)))
        .collect();
    found.sort_by_key(|(score, file)| (*score, file.len()));
    let choices = found.into_iter().take(MOST).map(|(_, file)| Choice {
        // Claude Code reads a path with a space only in quotes.
        text: if file.contains(char::is_whitespace) {
            format!("@\"{file}\"")
        } else {
            format!("@{file}")
        },
        about: String::new(),
    });
    choices.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(choices: Vec<Choice>) -> Vec<String> {
        choices.into_iter().map(|c| c.text).collect()
    }

    #[test]
    fn a_slash_asks_only_at_the_start_and_an_at_sign_at_any_word() {
        let kind = |text: &str| asked(text, text.len()).map(|a| (a.kind, a.query));
        assert_eq!(kind("/com"), Some((Kind::Command, "com".into())));
        assert_eq!(kind("see src/com"), None);
        assert_eq!(kind("see /com"), None);
        assert_eq!(kind("/compact keep"), None, "its arguments are free text");
        assert_eq!(kind("look at @ma"), Some((Kind::File, "ma".into())));
        assert_eq!(kind("one\n@"), Some((Kind::File, String::new())));
        assert_eq!(kind("me@example"), None);
        assert_eq!(asked("é @ma now", 6).unwrap().range, 3..6);
        assert_eq!(asked("@main.rs now", 3).unwrap().range, 0..8);
    }

    #[test]
    fn the_skill_list_becomes_commands() {
        let listing = "- goal-forge: Make a goal.\n- locus:council (locus:Council): Debate.\n\
                       TRIGGER when: asked\n- not a name: x\n- claude-api: Reference";
        let names: Vec<_> = read_listing(listing).into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["goal-forge", "locus:council", "claude-api"]);
    }

    #[test]
    fn a_command_is_found_by_its_start_first() {
        let mut known: Vec<_> = built_in().collect();
        known.extend(read_listing("- locus:council (x): Debate.\n- decompact: x"));
        assert_eq!(texts(commands("comp", &known))[0], "/compact");
        assert_eq!(texts(commands("council", &known)), ["/locus:council"]);
        assert_eq!(commands("", &known).len(), MOST);
        assert!(commands("zzz", &known).is_empty());
    }

    #[test]
    fn files_are_found_and_a_space_is_quoted() {
        let all = ["src/rich/mod.rs", "docs/my notes.md", "src/main.rs"].map(String::from);
        assert_eq!(texts(files("main", &all)), ["@src/main.rs"]);
        assert_eq!(texts(files("notes", &all)), ["@\"docs/my notes.md\""]);
    }

    #[test]
    fn a_menu_is_known_to_open_in_the_claude_tab() {
        assert!(answers_in_terminal("/model"));
        assert!(answers_in_terminal("/model opus"));
        assert!(!answers_in_terminal("/compact"));
        assert!(!answers_in_terminal("/goal-forge"));
        assert!(!answers_in_terminal("the /model menu"));
    }
}
