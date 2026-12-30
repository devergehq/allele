//! The plan Claude wrote for the user to read before it starts (DEV-2191).
//!
//! Claude Code shows it in a pane of its terminal, which the Session tab
//! doesn't have. Claude is told to write the plan to one file per
//! conversation, and that file is what is read here: how it was written, with
//! Write or with Bash, makes no difference. Claude Code documents neither the
//! file nor the pane. If the file moves, there is no plan to show and nothing
//! else changes.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::{Context, Entity};
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};

use crate::app_state::AppState;
use crate::catch_up::facts::WantsNow;
use crate::rich::milestones::{Milestone, What};
use crate::rich::PlanCard;
use crate::text_input::TextInput;

/// What Claude Code's own button says to Claude.
pub(crate) const START: &str = "Start the plan";

/// How a message with comments from here begins.
const COMMENTS: &str = "My comments on the plan in ";

/// The file is asked for again after this long.
pub(super) const LOOK_AGAIN: Duration = Duration::from_secs(2);

/// Claude is asked for about 25 lines. One this large is something else, and
/// would not fit in what is sent to another Mac.
const LARGEST: u64 = 128 * 1024;

/// How long the buttons stay away after a click, until the message shows up.
pub(super) const ON_ITS_WAY: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// On the Mac the session runs on.
    pub path: String,
    /// Seconds since 1970.
    pub written_at: u64,
    pub text: String,
    /// Why there is no text.
    #[serde(default)]
    pub problem: Option<String>,
}

// ── The file ─────────────────────────────────────────────────────

/// Where Claude writes the plan of one conversation.
fn file_of(claude_session_id: &str) -> Option<PathBuf> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if claude_session_id.is_empty() || !claude_session_id.chars().all(plain) {
        return None;
    }
    let plans = crate::transcript::home()?.join(".claude").join("plans");
    let drafts = plans.join(format!("{claude_session_id}-drafts"));
    Some(drafts.join("plan-for-review.md"))
}

/// The plan in `path`, or `None` when there is none.
fn read(path: &Path) -> Option<Plan> {
    let about = match path.metadata() {
        Ok(about) => about,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(unreadable(path, 0, e.to_string())),
    };
    let written = about.modified().ok();
    let written = written.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
    let written_at = written.map_or(0, |d| d.as_secs());
    if !about.is_file() {
        return Some(unreadable(path, written_at, "it is not a file".into()));
    }
    if about.len() > LARGEST {
        let why = format!("it is {} KB, too large for a plan", about.len() / 1024);
        return Some(unreadable(path, written_at, why));
    }
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            // Empty for a moment while it is written.
            (!text.trim().is_empty()).then(|| Plan {
                path: path.display().to_string(),
                written_at,
                text,
                problem: None,
            })
        }
        Err(e) => Some(unreadable(path, written_at, e.to_string())),
    }
}

fn unreadable(path: &Path, written_at: u64, why: String) -> Plan {
    Plan {
        path: path.display().to_string(),
        written_at,
        text: String::new(),
        problem: Some(why),
    }
}

/// What was last found for one session.
#[derive(Default)]
pub(super) struct OnDisk {
    claude_session_id: String,
    looked: Option<Instant>,
    looking: bool,
    plan: Option<Plan>,
}

impl OnDisk {
    pub(super) fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }
}

impl AppState {
    /// The plan of a session as last read. Reads it again, away from the UI
    /// thread, when that was a while ago.
    pub(super) fn plan_of(
        &mut self,
        session_id: &str,
        claude_session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Plan> {
        let found = &mut self.session_panel.plans;
        let found = found.entry(session_id.to_string()).or_default();
        // After /clear, the plan of the conversation before is not this one's.
        if found.claude_session_id != claude_session_id {
            *found = OnDisk {
                claude_session_id: claude_session_id.to_string(),
                ..Default::default()
            };
        }
        let due = found.looked.is_none_or(|at| at.elapsed() >= LOOK_AGAIN);
        if due && !found.looking {
            if let Some(path) = file_of(claude_session_id) {
                found.looking = true;
                let of = (session_id.to_string(), claude_session_id.to_string());
                cx.spawn(async move |this, cx| {
                    let reading = cx.background_executor().spawn(async move { read(&path) });
                    let plan = reading.await;
                    let _ = this.update(cx, |this: &mut Self, cx| this.plan_read(of, plan, cx));
                })
                .detach();
            }
        }
        found.plan.clone()
    }

    fn plan_read(&mut self, of: (String, String), plan: Option<Plan>, cx: &mut Context<Self>) {
        let Some(found) = self.session_panel.plans.get_mut(&of.0) else {
            return;
        };
        if found.claude_session_id != of.1 {
            return;
        }
        found.looking = false;
        found.looked = Some(Instant::now());
        if found.plan != plan {
            found.plan = plan;
            cx.notify();
        }
    }
}

// ── Where it stands ──────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Claude waits for the user to read it.
    Waiting,
    /// The user's comments are with Claude, which works on them.
    Commented,
    Started {
        at: u64,
    },
    /// The user went on to something else.
    Left,
}

/// Where the plan written at `written_at` stands, from what the conversation
/// says. `said` is newest first.
///
/// The transcript decides, not a click in Allele: a plan can also be started
/// in the Claude tab, on another Mac, or before Allele was restarted.
pub(crate) fn stage(written_at: u64, said: &[Milestone], wants: &WantsNow) -> Stage {
    // Somebody asked for the plan. Until that is read, nothing is known.
    let asked = |m: &Milestone| matches!(m.what, What::Prompt(_) | What::Brief(_));
    if !said.iter().any(asked) {
        return Stage::Left;
    }
    let yours = said.iter().filter_map(|m| match &m.what {
        What::Prompt(text) => Some((m.at.unwrap_or(0), text.as_str())),
        _ => None,
    });
    let (since, before): (Vec<_>, Vec<_>) = yours.partition(|(at, _)| *at >= written_at);
    if let Some((at, _)) = since.iter().find(|(_, text)| starts(text)) {
        return Stage::Started { at: *at };
    }
    if since.iter().any(|(_, text)| !text.starts_with(COMMENTS)) {
        return Stage::Left;
    }
    match (since.is_empty(), before.first()) {
        // Claude ticks off what is done in the file, long after the start.
        (true, Some((at, text))) if starts(text) => Stage::Started { at: *at },
        (false, _) if matches!(wants, WantsNow::Working { .. }) => Stage::Commented,
        // Also when Claude answered the comments without changing the plan.
        _ => Stage::Waiting,
    }
}

/// Whether a message starts the plan, alone or below comments.
fn starts(text: &str) -> bool {
    let start = |line: &str| line.trim().trim_end_matches('.') == START;
    start(text) || (text.starts_with(COMMENTS) && text.lines().last().is_some_and(start))
}

/// Whether the user has something to do with it now. While Claude works it
/// may still be writing.
pub(crate) fn waits(stage: Stage, wants: &WantsNow) -> bool {
    stage == Stage::Waiting && !matches!(wants, WantsNow::Working { .. })
}

/// What points to a plan that waits, in the conversation.
pub(crate) fn card(plan: Option<&Plan>, said: &[Milestone], wants: &WantsNow) -> Option<PlanCard> {
    let plan = plan.filter(|plan| waits(stage(plan.written_at, said, wants), wants))?;
    let lines = lines(&plan.text);
    Some(PlanCard {
        title: match plan.problem {
            Some(_) => "Claude wrote a plan that can't be read".to_string(),
            None => title(&lines),
        },
        summary: summary(&lines).map_or("Plan".into(), |s| format!("Plan, {s}")),
    })
}

// ── Its lines ────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Title,
    Heading,
    /// With its number, or a dot, and how deep it is in the list.
    Item {
        marker: String,
        depth: usize,
    },
    Text,
    /// Shown as it is written.
    Code,
}

/// Something in the plan that can be commented on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub kind: Kind,
    pub text: String,
}

impl Line {
    fn new(kind: Kind, text: &str) -> Self {
        let text = text.trim().to_string();
        Self { kind, text }
    }
}

/// "3. " or "3) " at the start, and what follows.
fn numbered(text: &str) -> Option<(&str, &str)> {
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let rest = text[digits..].strip_prefix(['.', ')'])?;
    let rest = rest.strip_prefix(' ')?;
    (1..=3).contains(&digits).then(|| (&text[..digits], rest))
}

fn item(text: &str) -> Option<(String, &str)> {
    let dot = ["- ", "* ", "+ "].iter().find_map(|m| text.strip_prefix(m));
    match dot {
        Some(rest) => Some(("•".to_string(), rest)),
        None => numbered(text).map(|(n, rest)| (format!("{n}."), rest)),
    }
}

pub(super) fn lines(plan: &str) -> Vec<Line> {
    let mut found: Vec<Line> = Vec::new();
    let mut fenced = false;
    // Whether the next plain line belongs to the last one.
    let mut goes_on = false;
    for raw in plan.lines() {
        let text = raw.trim();
        if text.starts_with("```") || text.starts_with("~~~") {
            fenced = !fenced;
            goes_on = false;
            continue;
        }
        if fenced {
            if !text.is_empty() {
                let text = raw.trim_end().to_string();
                let kind = Kind::Code;
                found.push(Line { kind, text });
            }
            continue;
        }
        let rule = text.len() >= 3 && text.chars().all(|c| c == '-');
        if text.is_empty() || rule {
            goes_on = false;
            continue;
        }
        let level = text.chars().take_while(|c| *c == '#').count();
        let heading = text[level..].strip_prefix(' ');
        if let Some(heading) = heading.filter(|_| (1..=6).contains(&level)) {
            let kind = match found.is_empty() {
                true => Kind::Title,
                false => Kind::Heading,
            };
            found.push(Line::new(kind, heading));
            goes_on = false;
        } else if let Some((marker, rest)) = item(text) {
            let indent = raw.len() - raw.trim_start().len();
            let depth = (indent / 2).min(4);
            found.push(Line::new(Kind::Item { marker, depth }, rest));
            goes_on = true;
        } else if text.starts_with('|') {
            found.push(Line::new(Kind::Code, text));
            goes_on = false;
        } else if let Some(last) = found.last_mut().filter(|_| goes_on) {
            last.text.push(' ');
            last.text.push_str(text);
        } else {
            found.push(Line::new(Kind::Text, text));
            goes_on = true;
        }
    }
    found
}

/// The plan's title, without the marks of Markdown.
pub(super) fn title(lines: &[Line]) -> String {
    let title = lines.iter().find(|l| l.kind == Kind::Title);
    let title = title.or(lines.first()).map_or("", |l| l.text.as_str());
    let plain = title.replace("**", "").replace('`', "");
    match plain.char_indices().nth(120) {
        Some((at, _)) => format!("{}…", &plain[..at]),
        None => plain,
    }
}

/// "3 steps, 2 questions for you", as far as it has any.
pub(super) fn summary(lines: &[Line]) -> Option<String> {
    let listed = lines.iter().filter(|l| match &l.kind {
        Kind::Item { marker, depth: 0 } => marker != "•",
        _ => false,
    });
    let headed = lines
        .iter()
        .filter(|l| l.kind == Kind::Heading && numbered(&l.text).is_some());
    let headed = headed.count();
    // Numbered headings hold the steps, and what is numbered below is detail.
    let steps = if headed > 0 { headed } else { listed.count() };
    let asks = lines.iter().filter(|l| l.kind != Kind::Code);
    let asks = asks.filter(|l| l.text.trim_end_matches('*').ends_with('?'));
    let count = |n: usize, one: &str, more: &str| {
        let what = if n == 1 { one } else { more };
        (n > 0).then(|| format!("{n} {what}"))
    };
    let parts = [
        count(steps, "step", "steps"),
        count(asks.count(), "question for you", "questions for you"),
    ];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Which of `now` are not in `before`, in order. A step that only got another
/// number is the same step.
pub(super) fn changed(before: &[Line], now: &[Line]) -> Vec<bool> {
    let texts = |lines: &[Line]| lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    let (before, texts) = (texts(before), texts(now));
    let before: Vec<&str> = before.iter().map(String::as_str).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut changed = vec![false; now.len()];
    for change in TextDiff::from_slices(&before, &texts).iter_all_changes() {
        if let (ChangeTag::Insert, Some(ix)) = (change.tag(), change.new_index()) {
            changed[ix] = true;
        }
    }
    changed
}

// ── The user's comments ──────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Comment {
    /// The line as it was: Claude may change the plan before this is sent.
    line: String,
    /// Which line that was. The same words can be there twice.
    ix: usize,
    pub(super) text: String,
}

impl Comment {
    /// Where its line is now.
    pub(super) fn place(&self, lines: &[Line]) -> Option<usize> {
        place(&self.line, self.ix, lines)
    }

    pub(super) fn quoted(&self) -> &str {
        &self.line
    }
}

/// Where a line is that was at `ix`, or `None` when the plan has it no more.
fn place(text: &str, ix: usize, lines: &[Line]) -> Option<usize> {
    let same = |line: &Line| line.text == text;
    if lines.get(ix).is_some_and(same) {
        return Some(ix);
    }
    lines.iter().position(same)
}

/// A comment being typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Typing {
    line: String,
    ix: usize,
    /// The comment it changes, if it is not a new one.
    changes: Option<usize>,
    pub input: Entity<TextInput>,
}

impl Typing {
    /// Where its line is now.
    pub(super) fn place(&self, lines: &[Line]) -> Option<usize> {
        place(&self.line, self.ix, lines)
    }

    pub(super) fn is_new(&self) -> bool {
        self.changes.is_none()
    }

    pub(super) fn changes(&self, comment: usize) -> bool {
        self.changes == Some(comment)
    }
}

/// The plan as it was when comments on it were sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Before {
    pub text: String,
    pub comments: usize,
}

/// What the user has done with a session's plan and Claude hasn't heard yet,
/// and what it takes to say what changed since.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Draft {
    pub(super) comments: Vec<Comment>,
    pub(super) typing: Option<Typing>,
    pub(super) before: Option<Before>,
    sent: Option<Instant>,
}

impl Draft {
    pub(crate) fn type_on(
        &mut self,
        ix: usize,
        line: &str,
        changes: Option<usize>,
        input: Entity<TextInput>,
    ) {
        let line = line.to_string();
        self.typing = Some(Typing {
            line,
            ix,
            changes,
            input,
        });
    }

    /// Keep what was typed. An empty comment is none.
    pub(crate) fn keep(&mut self, text: &str) {
        let Some(typing) = self.typing.take() else {
            return;
        };
        let text = text.trim().to_string();
        match (typing.changes, text.is_empty()) {
            (Some(at), true) => self.remove(at),
            (Some(at), false) => {
                if let Some(comment) = self.comments.get_mut(at) {
                    comment.text = text;
                }
            }
            (None, true) => {}
            (None, false) => self.comments.push(Comment {
                line: typing.line,
                ix: typing.ix,
                text,
            }),
        }
    }

    pub(super) fn remove(&mut self, at: usize) {
        if at < self.comments.len() {
            self.comments.remove(at);
            // What is being typed may have been about it, or one after it.
            self.typing = None;
        }
    }

    pub(super) fn on_its_way(&self) -> bool {
        self.sent.is_some_and(|at| at.elapsed() < ON_ITS_WAY)
    }

    /// The message for Claude: the comments, if any, and whether to start.
    pub(super) fn message(&self, plan: &Plan, start: bool) -> Option<String> {
        if self.comments.is_empty() {
            return start.then(|| START.to_string());
        }
        // In the order of the plan, whatever order they were written in.
        let lines = lines(&plan.text);
        let mut comments: Vec<_> = self.comments.iter().collect();
        comments.sort_by_key(|c| c.place(&lines).unwrap_or(usize::MAX));
        let quoted = comments
            .iter()
            .map(|c| format!("> {}\n{}\n\n", c.line, c.text));
        let quoted: String = quoted.collect();
        let then = match start {
            true => format!("Change that file where a comment calls for it. Then:\n{START}"),
            false => "Change that file only where a comment calls for it. \
                      Don't start the plan yet."
                .to_string(),
        };
        Some(format!("{COMMENTS}{}:\n\n{quoted}{then}", plan.path))
    }

    /// It is on its way to Claude.
    pub(super) fn went(&mut self, plan: &Plan) {
        if !self.comments.is_empty() {
            self.before = Some(Before {
                text: plan.text.clone(),
                comments: self.comments.len(),
            });
        }
        self.comments.clear();
        self.typing = None;
        self.sent = Some(Instant::now());
    }

    /// It didn't arrive. What was written since stays too.
    pub(crate) fn give_back(&mut self, was: Draft) {
        self.comments.splice(0..0, was.comments);
        self.before = was.before;
        self.sent = None;
        // It counts from the front, where there are others now.
        self.typing = None;
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
