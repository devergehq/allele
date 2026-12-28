//! What Claude has asked you in its replies, until you answer (DEV-1983,
//! DEV-2047).
//!
//! An agent that Locus runs says which questions are open, and then that is
//! the list ([`Asks::stated`], DEV-2050). Otherwise it is read out of prose, so
//! it is a guess. It leans towards showing one too many: a question that is
//! missed costs more than one to dismiss.

use std::collections::{HashMap, HashSet};

use super::document::BlockId;
use super::locus_status::Question;
use crate::stream::Sender;

/// Longest text shown whole. Of a longer one, its end.
const LONGEST: usize = 300;

/// Something that waits for you.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The reply that asked it.
    pub block: BlockId,
    pub text: String,
    /// The number the agent gave it, such as "Q1". `None` for a guess.
    pub id: Option<String>,
    /// The answers the agent offers for this one.
    pub answers: Vec<String>,
}

impl Ask {
    fn guessed(block: BlockId, text: String) -> Self {
        Self {
            block,
            text,
            id: None,
            answers: Vec::new(),
        }
    }

    /// What to write when `answer` is chosen.
    pub fn answered(&self, answer: &str) -> String {
        match &self.id {
            Some(id) => format!("{id}: {answer}"),
            None => answer.to_string(),
        }
    }
}

impl Ask {
    /// Whether it is put as a question, and not as "that waits for you".
    pub fn is_question(&self) -> bool {
        self.id.is_some() || is_question(&self.text)
    }
}

/// What one reply asks.
#[derive(Debug, Default, PartialEq, Eq)]
struct Read {
    asks: Vec<String>,
    /// The answers it offers, such as "yes to all three".
    offers: Vec<String>,
    /// It says that something asked before is still open.
    reminds: Option<String>,
    /// It lists all that waits for you, under "Needs you" or the like.
    is_list: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Asks {
    open: Vec<Ask>,
    offers: Vec<String>,
    /// What was open when you last wrote. It comes back when Claude says that
    /// it is still open: you may have written about something else.
    before: (Vec<Ask>, Vec<String>),
    /// Who wrote the first prompt. When that was another session, its answers
    /// count like yours.
    started_by: Option<Sender>,
    /// The reply that first had each question the agent numbered.
    asked_in: HashMap<String, BlockId>,
    /// The numbered ones you dismissed. The agent goes on listing them.
    dismissed: HashSet<(String, String)>,
}

/// Where the last `**Needs you**` line of a reply starts, outside code.
fn needs_you_at(reply: &str) -> Option<usize> {
    let (mut at, mut found, mut in_code) = (0, None, false);
    for line in reply.split_inclusive('\n') {
        let text = line.trim();
        in_code ^= text.starts_with("```");
        let title = text.trim_start_matches(['#', '*', ' ']);
        if !in_code && title.len() < text.len() && title.starts_with("Needs you") {
            found = Some(at);
        }
        at += line.len();
    }
    found
}

/// "Q1" of `- Q1: text`.
fn question_id(line: &str) -> Option<&str> {
    let item = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))?;
    let id = item.split_once(':')?.0.trim_matches(['*', ' ']);
    let number = id.strip_prefix('Q')?;
    let is_number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    is_number.then_some(id)
}

/// How many questions of one frame are listed.
const MOST: usize = 20;

impl Asks {
    /// Claude finished a reply. Whether it asks anything new.
    pub fn heard(&mut self, block: BlockId, reply: &str) -> bool {
        let read = read(reply);
        let mut new = false;
        if read.is_list {
            self.open.clear();
        }
        if let Some(reminder) = read.reminds.as_ref().filter(|_| self.open.is_empty()) {
            let (before, offers) = &self.before;
            // The newest ones, as many as it says. It must not bring back
            // what you answered long ago.
            let count = said_count(reminder).unwrap_or_else(|| {
                let newest = before.last().map(|ask| ask.block);
                let newest = before.iter().filter(|ask| Some(ask.block) == newest);
                newest.count()
            });
            let from = before.len().saturating_sub(count);
            self.open = before[from..].to_vec();
            if from == 0 {
                self.offers = offers.clone();
            }
        }
        let mut asks = read.asks;
        // It points at something this never saw: better that than nothing.
        if asks.is_empty() && self.open.is_empty() {
            asks.extend(
                read.reminds
                    .filter(|text| is_to_you(text) || words(text).any(|w| w == "my")),
            );
        }
        for text in asks {
            if self.open.iter().any(|ask| alike(&ask.text, &text)) {
                continue;
            }
            self.open.push(Ask::guessed(block, text));
            new = true;
        }
        if !read.offers.is_empty() {
            self.offers = read.offers;
        } else if new {
            // An older "yes to all two" would leave out the new one.
            self.offers.clear();
        }
        new
    }

    /// The agent said which questions are open after its reply `block`. That
    /// replaces what was guessed. Whether one of them is new.
    pub fn stated(&mut self, block: BlockId, questions: &[Question]) -> bool {
        self.open.clear();
        self.offers.clear();
        self.before = Default::default();
        let mut new = false;
        for question in questions.iter().take(MOST) {
            let (Some(id), Some(text)) = (question.display_id(), question.display_text()) else {
                continue;
            };
            if self.dismissed.contains(&(id.clone(), text.clone())) {
                continue;
            }
            new |= !self.asked_in.contains_key(&id);
            let block = *self.asked_in.entry(id.clone()).or_insert(block);
            self.open.push(Ask {
                block,
                text,
                id: Some(id),
                answers: question.display_answers(),
            });
        }
        new
    }

    /// `reply` without the questions an earlier reply asked, so that each is in
    /// the conversation once. `None` when nothing changes.
    pub fn without_repeats(&self, block: BlockId, reply: &str) -> Option<String> {
        let start = needs_you_at(reply)?;
        let (said, list) = reply.split_at(start);
        let mut lines = list.lines();
        let heading = lines.next()?;
        let mut kept = Vec::new();
        let mut keeps = None;
        for line in lines.filter(|line| !line.trim().is_empty()) {
            if let Some(id) = question_id(line) {
                // One that no frame named is not known to be a repeat.
                keeps = Some(self.asked_in.get(id).is_none_or(|first| *first == block));
            } else if !line.starts_with([' ', '\t']) {
                return None;
            }
            if keeps? {
                kept.push(line);
            }
        }
        let said = said.trim_end();
        if said.is_empty() {
            return None;
        }
        let left = match kept.is_empty() {
            true => said.to_string(),
            false => format!("{said}\n\n{heading}\n{}", kept.join("\n")),
        };
        (left != reply.trim_end()).then_some(left)
    }

    /// Somebody wrote to the session.
    pub fn told(&mut self, sender: &Sender) {
        let started_by = self.started_by.get_or_insert_with(|| sender.clone());
        let answers = match (sender, started_by) {
            (Sender::You, _) => true,
            (Sender::Session(_), Sender::Session(None)) => true,
            (Sender::Session(a), Sender::Session(b)) => a == b,
            (Sender::Program(a), Sender::Program(b)) => a == b,
            _ => false,
        };
        if answers && !self.open.is_empty() {
            self.before = (
                std::mem::take(&mut self.open),
                std::mem::take(&mut self.offers),
            );
        }
    }

    pub fn dismiss(&mut self, ask: &Ask) {
        self.open.retain(|open| open != ask);
        if let Some(id) = &ask.id {
            self.dismissed.insert((id.clone(), ask.text.clone()));
        }
        if self.open.is_empty() {
            self.offers.clear();
            self.before = Default::default();
        }
    }

    pub fn open(&self) -> &[Ask] {
        &self.open
    }

    /// What the reply in `block` asked and is still open.
    pub fn of(&self, block: BlockId) -> impl Iterator<Item = &Ask> {
        self.open.iter().filter(move |ask| ask.block == block)
    }

    pub fn offers(&self) -> &[String] {
        &self.offers
    }
}

/// Whether two texts ask the same thing: most of their longer words are the
/// same.
fn alike(a: &str, b: &str) -> bool {
    let words = |text: &str| -> std::collections::BTreeSet<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        let long = words.filter(|w| w.chars().count() > 3 || w.parse::<u32>().is_ok());
        long.map(str::to_lowercase).collect()
    };
    let (a, b) = (words(a), words(b));
    // "Merge 48?" is not "merge 47?".
    let is_number = |w: &&String| w.parse::<u32>().is_ok();
    if b.iter().filter(is_number).any(|n| !a.contains(n)) {
        return false;
    }
    let both = a.intersection(&b).count();
    both > 0 && 2 * both >= a.len().min(b.len()) + usize::from(a.len() != b.len())
}

fn read(reply: &str) -> Read {
    let mut found = Read::default();
    let mut in_code = false;
    // Below a line such as "Needs you:".
    let mut in_list = false;
    let lines: Vec<&str> = reply.lines().map(str::trim).collect();
    let last = lines.iter().rposition(|line| !line.is_empty());
    // Shown when nothing better was found.
    let mut otherwise = None;
    for (ix, line) in lines.iter().enumerate() {
        if line.starts_with("```") {
            in_code = !in_code;
        }
        // Code, tables and quotes are not Claude speaking to you.
        if line.is_empty() || in_code || line.starts_with("```") || line.starts_with(['|', '>']) {
            continue;
        }
        let (is_item, line) = without_marker(line);
        let whole = plain(line.trim_start_matches('#'));
        let is_title = line.starts_with('#') || line.starts_with("**") && line.ends_with("**");
        if whole.ends_with(':') || (is_title && !is_question(&whole)) {
            in_list = waits_for_you(&whole) || opens_list(&whole);
            if in_list {
                found.is_list |= words(&whole).count() <= 4;
                otherwise.get_or_insert(whole);
            }
            continue;
        }
        in_list &= is_item;
        let before = found.asks.len();
        let sentences: Vec<String> = sentences(line).into_iter().map(str::to_string).collect();
        for (n, sentence) in sentences.iter().enumerate() {
            let next = sentences.get(n + 1).map(|next| plain(next));
            let text = plain(sentence);
            let offers = offers(sentence);
            if !offers.is_empty() {
                otherwise = Some(text.clone());
                for offer in offers {
                    if !found.offers.contains(&offer) {
                        found.offers.push(offer);
                    }
                }
                if !is_question(&text) {
                    continue;
                }
            }
            if is_question(&text) {
                let ends_reply = Some(ix) == last && next.is_none();
                let ends_item = is_item && next.is_none();
                let answered = next.and_then(|next| words(&next).next());
                let answered = answered.is_some_and(|w| w == "yes" || w == "no");
                if !answered && (ends_reply || ends_item || is_to_you(&text)) {
                    found.asks.push(shown(&text));
                }
            } else if reminds(&text) {
                found.asks.extend(also_waits(&text).map(shown));
                found.reminds = Some(shown(&text));
            } else if waits_for_you(&text) {
                found.asks.push(shown(&text));
            }
        }
        if in_list && found.asks.len() == before {
            match sentences.first().map(|first| plain(first)) {
                Some(text) if !denies(&text) => found.asks.push(shown(&text)),
                _ => otherwise = None,
            }
        }
    }
    found.is_list &= !found.asks.is_empty();
    if found.asks.is_empty() && found.reminds.is_none() {
        found.asks.extend(otherwise.as_deref().map(shown));
    }
    found
}

/// Whether a line says that what waits for you follows.
fn opens_list(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let starts = [
        "still open for you",
        "open questions for you",
        "questions for you",
        "your decision",
    ];
    starts.iter().any(|s| lower.starts_with(s)) && !denies(&lower)
}

/// How many questions "my two questions are still open" speaks of.
fn said_count(reminder: &str) -> Option<usize> {
    const NUMBERS: [&str; 9] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    let words: Vec<String> = words(reminder).collect();
    let is_what = |w: &String| {
        let one = w.strip_suffix('s').unwrap_or(w);
        matches!(one, "question" | "decision" | "choice")
    };
    let at = words.iter().position(is_what)?;
    let number = words[..at].iter().rev().take(3).find_map(|w| {
        let word = NUMBERS.iter().position(|n| n == w).map(|n| n + 1);
        word.or_else(|| w.parse().ok())
    });
    number.or_else(|| (!words[at].ends_with('s')).then_some(1))
}

/// A line without its bullet or number, and whether it had one.
fn without_marker(line: &str) -> (bool, &str) {
    if let Some(rest) = ["- ", "* ", "• "].iter().find_map(|m| line.strip_prefix(m)) {
        return (true, rest.trim_start());
    }
    let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
    if digits.len() < line.len() {
        if let Some(rest) = digits
            .strip_prefix(". ")
            .or_else(|| digits.strip_prefix(") "))
        {
            return (true, rest.trim_start());
        }
    }
    (false, line)
}

/// Split at a full stop, question or exclamation mark before a space. What
/// closes a quote, bold text or a bracket stays with its sentence.
fn sentences(line: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut ended = false;
    for (at, c) in line.char_indices() {
        if ended && c.is_whitespace() {
            found.push(line[start..at].trim());
            start = at;
            ended = false;
        } else if matches!(c, '.' | '?' | '!') {
            ended = true;
        } else if !matches!(c, '*' | '_' | '"' | '”' | '’' | '\'' | ')' | '`') {
            ended = false;
        }
    }
    found.push(line[start..].trim());
    found.retain(|s| !s.is_empty());
    found
}

fn plain(text: &str) -> String {
    let text = text.replace("**", "").replace('`', "");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shown(text: &str) -> String {
    let text = text.trim_end_matches(['*', '_']);
    let count = text.chars().count();
    if count <= LONGEST {
        return text.to_string();
    }
    let end: String = text.chars().skip(count - LONGEST).collect();
    format!("…{}", end.trim_start())
}

/// A question of its own, not one that is quoted.
fn is_question(text: &str) -> bool {
    text.trim_end_matches(['*', '_', ')']).ends_with('?')
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '\'' | '’')))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase().replace('’', "'"))
}

/// Whether a question is for the reader, and not one it goes on to answer.
fn is_to_you(question: &str) -> bool {
    words(question).any(|w| {
        matches!(
            w.as_str(),
            "i" | "we" | "you" | "your" | "me" | "us" | "should" | "shall" | "may" | "ok" | "okay"
        )
    })
}

/// The part of a sentence `at` falls in, between commas and the like.
fn clause(text: &str, at: usize) -> &str {
    let ends = |c: char| matches!(c, ',' | ';' | ':' | '(' | ')' | '–' | '—');
    let from = text[..at].char_indices().rfind(|(_, c)| ends(*c));
    let from = from.map_or(0, |(i, c)| i + c.len_utf8());
    let from = text[..at].rfind(" and ").map_or(from, |i| from.max(i));
    let to = text[at..].find(ends).map_or(text.len(), |i| at + i);
    let to = text[at..].find(" and ").map_or(to, |i| to.min(at + i));
    &text[from..to]
}

fn denies(clause: &str) -> bool {
    words(clause).any(|w| {
        w.ends_with("n't")
            || matches!(
                w.as_str(),
                "no" | "not"
                    | "nothing"
                    | "none"
                    | "nobody"
                    | "never"
                    | "without"
                    | "if"
                    | "when"
                    | "could"
                    | "would"
            )
    })
}

fn is_an_answer(word: &str) -> bool {
    matches!(
        word,
        "yes"
            | "ok"
            | "okay"
            | "go"
            | "approval"
            | "decision"
            | "decisions"
            | "answer"
            | "answers"
            | "call"
            | "choice"
            | "confirmation"
            | "word"
            | "permission"
            | "reply"
            | "review"
            | "input"
            | "agreement"
            | "click"
    )
}

/// "PR 3 is still waiting for your yes to merge".
fn waits_for_you(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("please ")
        || lower.starts_with("tell me ") && !lower.starts_with("tell me if")
    {
        return true;
    }
    // "Merging is still your call".
    let yours = ["still your ", "is your ", "still yours", "up to you"];
    if let Some(at) = yours.iter().find_map(|y| lower.find(y)) {
        let mut said = words(&lower[at..]).take(3);
        if said.any(|w| matches!(w.as_str(), "yours" | "you" | "call" | "decision")) {
            return !denies(clause(&lower, at));
        }
    }
    // "I'm still waiting for two things from you".
    if let Some(at) = lower.find(" from you").filter(|at| {
        let after = lower[at + " from you".len()..].chars().next();
        let waits = |w: String| w.starts_with("wait") || w.starts_with("need");
        !after.is_some_and(char::is_alphabetic) && words(&lower[..*at]).any(waits)
    }) {
        return !denies(clause(&lower, at));
    }
    // "is waiting only for your yes", "ready for your decision".
    let is_ready = |start: usize| {
        let waits = |w: String| w.starts_with("wait") || w == "ready";
        words(&lower[..start]).any(waits)
    };
    let mut from = 0;
    while let Some((start, len)) = ["for you", "on you", "needs you", "need you"]
        .iter()
        .filter_map(|p| lower[from..].find(p).map(|at| (from + at, p.len())))
        .min()
    {
        from = start + len;
        let rest = &lower[from..];
        if names_the_list(&lower[..start], rest) {
            continue;
        }
        let next = rest.trim_start_matches(|c: char| c.is_alphabetic());
        let of_yours = &rest[..rest.len() - next.len()];
        let is_yours = match of_yours {
            "" => true,
            // Your Mac is not you.
            "r" => {
                // "your own click", "your merge decision"
                words(next).take(2).any(|w| is_an_answer(&w))
            }
            _ => false,
        };
        // "Needs you: nothing."
        let nothing = words(rest).find(|w| w != "r");
        let nothing = nothing.is_some_and(|w| w == "nothing" || w == "none");
        let needs = lower[start..].starts_with("need") || is_ready(start);
        if is_yours && needs && !nothing && !denies(clause(&lower, start)) {
            return true;
        }
    }
    false
}

/// Whether a "needs you" between `before` and `after` is the name of the list,
/// in a sentence about it: in quotes, or "Needs you: lists every question".
fn names_the_list(before: &str, after: &str) -> bool {
    let is_quoted = before.ends_with(['"', '“'])
        && after.trim_start_matches(['.', ',']).starts_with(['"', '”']);
    let says_what_it_does = before.is_empty()
        && after.strip_prefix(':').is_some_and(|does| {
            let verb = words(does).next().unwrap_or_default();
            matches!(
                verb.as_str(),
                "lists" | "shows" | "works" | "stays" | "keeps" | "finds" | "says" | "has"
            )
        });
    is_quoted || says_what_it_does
}

/// "My two questions are still open".
fn reminds(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let what = ["question", "decision", "choice"];
    let Some(at) = what.iter().filter_map(|w| lower.find(w)).min() else {
        return false;
    };
    let rest = &lower[at..];
    let open = [
        "still open",
        "still stand",
        "still wait",
        "still need",
        "still unanswered",
        "remain open",
        "remains open",
        "stay open",
        "stays open",
        "are open",
        "is open",
        "are waiting",
        "is waiting",
        "wait for you",
        "waits for you",
        "are unanswered",
    ];
    let still_before = lower[..at].contains("still open");
    (still_before || open.iter().any(|o| rest.contains(o))) && !denies(clause(&lower, at))
}

/// What waits for you beside the questions a reminder speaks of: "my question
/// is still open, and the order is waiting for your yes".
fn also_waits(reminder: &str) -> impl Iterator<Item = &str> {
    let parts = reminder.split(", and ").flat_map(|part| part.split("; "));
    let parts = parts.flat_map(|part| part.split(", but "));
    parts.map(str::trim).filter(|part| {
        // "…, and both wait for you" is about the same questions.
        let same = |w: String| {
            let one = w.strip_suffix('s').unwrap_or(&w);
            matches!(
                one,
                "question" | "decision" | "choice" | "both" | "they" | "it" | "all"
            ) || matches!(one, "each" | "these" | "those" | "neither" | "either")
        };
        !words(part).take(3).any(same) && !reminds(part) && waits_for_you(part)
    })
}

/// The answers a sentence tells you to write: what stands in quotes or bold
/// after "write", "say" and the like.
fn offers(sentence: &str) -> Vec<String> {
    let lower = sentence.to_ascii_lowercase();
    let asks_for = |w: &str| matches!(w, "write" | "say" | "reply" | "answer" | "type" | "send");
    let Some(verb) = words(&lower).find(|w| asks_for(w)) else {
        return Vec::new();
    };
    // Somebody else's words, or something that was said.
    if words(&lower).any(|w| matches!(w.as_str(), "they" | "it" | "he" | "she" | "i" | "i'll")) {
        return Vec::new();
    }
    let Some(at) = lower.find(&verb) else {
        return Vec::new();
    };
    // "You write …" tells what happens, not what to do.
    if words(&lower[..at]).last().is_some_and(|w| w == "you") {
        return Vec::new();
    }
    let mut rest = &sentence[at + verb.len()..];
    let mut found = Vec::new();
    while let Some((start, open)) = rest
        .char_indices()
        .find(|(at, c)| matches!(c, '"' | '“' | '`') || rest[*at..].starts_with("**"))
    {
        // Only what follows at once: "write only "yes"", "or "no"".
        if start > 12 {
            break;
        }
        let (open_len, close) = match open {
            '“' => (open.len_utf8(), "”"),
            '"' => (1, "\""),
            '`' => (1, "`"),
            _ => (2, "**"),
        };
        let inner = &rest[start + open_len..];
        let Some(end) = inner.find(close) else { break };
        let offer = inner[..end]
            .trim_matches(['"', '“', '”', '*', '`', '.', ','])
            .trim();
        let count = offer.chars().count();
        if (1..=80).contains(&count) && !offer.contains(['/', '{', '<']) {
            found.push(offer.to_string());
        }
        rest = &inner[end + close.len()..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts that are open after `told` and `heard`, in order.
    enum Then {
        Told(Sender),
        Heard(&'static str),
    }
    use Then::{Heard, Told};

    fn after(all: Vec<Then>) -> Asks {
        let mut asks = Asks::default();
        for (block, then) in all.into_iter().enumerate() {
            match then {
                Told(sender) => asks.told(&sender),
                Heard(reply) => {
                    asks.heard(block, reply);
                }
            }
        }
        asks
    }

    fn open(all: Vec<Then>) -> Vec<String> {
        after(all).open.into_iter().map(|a| a.text).collect()
    }

    fn asked(reply: &'static str) -> Vec<String> {
        open(vec![Told(Sender::You), Heard(reply)])
    }

    const TWO: &str = "Both loaves are ready.\n\n\
        1. **Loaf 412:** may I slice it now? It is still warm.\n\
        2. **Oven:** turn it off and clean it?\n\n\
        If you agree with both, just write \"yes to both\".";

    #[test]
    fn every_question_of_a_reply_is_open_with_the_answer_it_offers() {
        let asks = after(vec![Told(Sender::You), Heard(TWO)]);
        let texts: Vec<_> = asks.open.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Loaf 412: may I slice it now?",
                "Oven: turn it off and clean it?"
            ]
        );
        assert_eq!(asks.offers, ["yes to both"]);
        assert!(asks.open.iter().all(|a| a.block == 1));
    }

    #[test]
    fn a_question_need_not_be_the_last_word() {
        for (reply, expected) in [
            (
                "It is baked.\n\nDo you want me to **slice** `412`\nand 413?\n",
                "and 413?",
            ),
            (
                "Shall I tell the baker? That means no rye today.",
                "Shall I tell the baker?",
            ),
            ("Rye or wheat?", "Rye or wheat?"),
            (
                "Loaf 3 is still waiting for your yes to slice it.",
                "Loaf 3 is still waiting for your yes to slice it.",
            ),
            ("Please open the oven.", "Please open the oven."),
            (
                "I'm waiting for two things from you: salt and flour.",
                "I'm waiting for two things from you: salt and flour.",
            ),
            ("Slicing is still your call.", "Slicing is still your call."),
            (
                "Loaf 4 waits only for your yes.",
                "Loaf 4 waits only for your yes.",
            ),
            (
                "Loaf 4 is ready for your decision.",
                "Loaf 4 is ready for your decision.",
            ),
            (
                "It waits on the oven, and on your answer.",
                "It waits on the oven, and on your answer.",
            ),
            (
                "It hasn't cooled and is waiting for your slicing decision.",
                "It hasn't cooled and is waiting for your slicing decision.",
            ),
            (
                "Loaf 3 is waiting for your three answers.",
                "Loaf 3 is waiting for your three answers.",
            ),
        ] {
            assert_eq!(asked(reply), [expected], "{reply}");
        }
        assert_eq!(
            asked("It is ready.\n\nWrite **yes to all four**."),
            ["Write yes to all four."]
        );
    }

    #[test]
    fn what_asks_you_nothing_is_not_open() {
        for reply in [
            "Done.",
            "Why twice?\n\nTwo parts start it.",
            "What went wrong? The yeast was old.",
            "Nothing is waiting for you.",
            "It isn't waiting for your answer.",
            "I'm waiting for your Mac to be idle.",
            "I'll say so when the oven needs you.",
            "```\nShall I?\n```\nThat is the text.",
            "| May I? | yes |\n|---|---|\nThat is the table.",
            "> May I?\n\nThat was the question I sent.",
            "If they write \"stop\", I stop.",
            "The number of open questions now matches.",
            "**Still open:**\n- The oven: I clean it next.",
            "This is your loaf.",
            "I baked it for you.",
            "The oven is ready for your loaf.",
            "- **Is it safe?** Yes, it is only flour.",
            "With rye you could miss a loaf that's waiting for you.",
            "Tell me if you see it differently.",
        ] {
            assert_eq!(asked(reply), [""; 0], "{reply}");
        }
    }

    #[test]
    fn it_stays_open_until_you_answer() {
        let after = |sender| {
            let all = vec![Told(Sender::You), Heard(TWO), Told(sender), Heard("Noted.")];
            open(all).len()
        };
        for sender in [
            Sender::Floor,
            Sender::ClaudeCode,
            Sender::Allele,
            Sender::Session(None),
            Sender::Session(Some("Baker".into())),
            Sender::Program(None),
        ] {
            assert_eq!(after(sender.clone()), 2, "{sender:?}");
        }
        assert_eq!(after(Sender::You), 0);
    }

    #[test]
    fn whoever_started_the_session_answers_too() {
        let lead = || Sender::Session(Some("Lead".into()));
        let after = |sender| open(vec![Told(lead()), Heard(TWO), Told(sender)]).len();
        assert_eq!(after(lead()), 0);
        assert_eq!(after(Sender::Session(Some("Baker".into()))), 2);
        assert_eq!(after(Sender::You), 0);
    }

    #[test]
    fn what_the_agent_says_is_open_replaces_the_guess() {
        let question = |id: &str, text: &str, answers: &[&str]| Question {
            id: id.into(),
            text: text.into(),
            answers: answers.iter().map(|a| a.to_string()).collect(),
        };
        let heat = question("Q1", "Heat oven 2?", &["yes", "no"]);
        let flour = question("Q2", "Which\u{1b}[1m flour?", &[]);
        let ids = |asks: &Asks| -> Vec<_> {
            let open = asks.open().iter();
            open.map(|a| (a.id.clone().unwrap(), a.block)).collect()
        };
        let mut asks = Asks::default();
        asks.heard(1, "May I heat it? And should we bake rye?");
        assert!(asks.stated(1, std::slice::from_ref(&heat)));
        assert_eq!(ids(&asks), [("Q1".into(), 1)]);
        assert_eq!(asks.open()[0].answered("yes"), "Q1: yes");

        // It keeps the place where it was asked, also after you wrote.
        asks.told(&Sender::You);
        assert!(asks.open().is_empty());
        assert!(asks.stated(5, &[heat.clone(), flour.clone()]));
        assert_eq!(ids(&asks), [("Q1".into(), 1), ("Q2".into(), 5)]);
        assert_eq!(asks.open()[1].text, "Which flour?");

        // Dismissed stays dismissed, unless the agent asks something else.
        let first = asks.open()[0].clone();
        asks.dismiss(&first);
        assert!(!asks.stated(7, &[heat, flour]));
        assert_eq!(ids(&asks), [("Q2".into(), 5)]);
        asks.stated(8, &[question("Q1", "Heat oven 3?", &[])]);
        assert_eq!(ids(&asks), [("Q1".into(), 1)]);
        assert!(!asks.stated(9, &[]));
        assert!(asks.open().is_empty());
    }

    #[test]
    fn a_sentence_about_the_list_asks_nothing() {
        for reply in [
            "Allele shows that list in \"Needs you\", with answer buttons.",
            "1. Bake the rye, with steps 1–3 and \"Needs you\".",
            "- **Needs you:** lists every question Claude has open for you.",
            "In this version \"Needs you\" still works out the questions.",
            "Any reply will end with a numbered “Needs you” list.",
        ] {
            assert_eq!(asked(reply), [""; 0], "{reply}");
        }
        for (reply, ask) in [
            (
                "**Needs you:** may I heat oven 2?",
                "Needs you: may I heat oven 2?",
            ),
            (
                "- **Needs you:** your yes to the rye.",
                "Needs you: your yes to the rye.",
            ),
            ("The \"rye\" oven needs you.", "The \"rye\" oven needs you."),
        ] {
            assert_eq!(asked(reply), [ask]);
        }
    }

    #[test]
    fn a_question_is_in_the_conversation_once() {
        let question = |id: &str| Question {
            id: id.into(),
            text: "Bake?".into(),
            answers: Vec::new(),
        };
        let mut asks = Asks::default();
        asks.stated(1, &[question("Q1")]);
        asks.stated(2, &[question("Q1"), question("Q2")]);
        let both = "Done.\n\n**Needs you**\n- Q1: Bake?\n  Tonight.\n- Q2: Rest?";
        let left = |block, reply| asks.without_repeats(block, reply);
        assert_eq!(
            left(2, both).unwrap(),
            "Done.\n\n**Needs you**\n- Q2: Rest?"
        );
        assert_eq!(left(3, both).unwrap(), "Done.");
        assert_eq!(left(3, "Done.\n\n**Needs you:** nothing").unwrap(), "Done.");
        for same in [
            "Done.\n\n**Needs you**\n- Q9: Not reported?",
            "Done.\n\n**Needs you**\n- Q1: Bake?\nThanks!",
            "**Needs you**\n- Q1: Bake?",
            "```\n**Needs you**\n- Q1: Bake?\n```",
            "The panel says Needs you.",
        ] {
            assert_eq!(left(3, same), None, "{same}");
        }
        assert_eq!(left(1, "Done.\n\n**Needs you**\n- Q1: Bake?"), None);
    }

    #[test]
    fn a_reminder_can_ask_for_something_new() {
        let after = |reply| {
            let mut asks = Asks::default();
            asks.heard(1, "1. May I heat oven 2?\n2. Cinnamon or cardamom?");
            asks.heard(2, reply);
            asks.open()
                .iter()
                .map(|a| a.text.clone())
                .skip(2)
                .collect::<Vec<_>>()
        };
        let new = "the sugar order is waiting for your yes.";
        for reply in [
            "My two questions are still open, and the sugar order is waiting for your yes.",
            "My two questions are still open; the sugar order is waiting for your yes.",
        ] {
            assert_eq!(after(reply), [new], "{reply}");
        }
        for reply in [
            "My two questions are still open.",
            "My two questions are still open, and both are waiting for your answer.",
            "My two questions are still open, and nothing else is waiting for you.",
        ] {
            assert!(after(reply).is_empty(), "{reply}");
        }
    }

    #[test]
    fn what_claude_says_is_still_open_comes_back() {
        let about_something_else = |reply| {
            after(vec![
                Told(Sender::You),
                Heard(TWO),
                Told(Sender::You),
                Heard(reply),
            ])
        };
        let back = about_something_else("The flour is here. My two questions are still open.");
        assert_eq!(back.open.len(), 2);
        assert_eq!(back.offers, ["yes to both"]);
        assert_eq!(back.open[0].block, 1, "the reply that asked");
        for reply in ["Sliced and cleaned.", "There are no questions still open."] {
            assert!(about_something_else(reply).open.is_empty(), "{reply}");
        }
        // It never saw them asked.
        let unseen = "My question about rye is still open.";
        assert_eq!(asked(unseen), [unseen]);
    }

    #[test]
    fn it_brings_back_as_many_as_it_says() {
        for (reply, expected) in [
            ("One question is still open.", 1),
            ("The oven question is still open.", 1),
            ("My two questions are still open.", 2),
            ("Those questions are still open.", 2),
        ] {
            let all = vec![
                Told(Sender::You),
                Heard("Rye today?"),
                Told(Sender::Floor),
                Heard(TWO),
                Told(Sender::You),
                Heard(reply),
            ];
            assert_eq!(open(all).len(), expected, "{reply}");
        }
    }

    #[test]
    fn a_list_of_what_needs_you_takes_the_place_of_what_was_open() {
        let list = "The bakery is quiet.\n\n**Needs you:**\n\n\
            - **Loaf 9:** passed, ready to slice. It is rye.\n\
            - Flour: buy more?\n\nThe oven is off.";
        let all = vec![
            Told(Sender::You),
            Heard(TWO),
            Told(Sender::Floor),
            Heard(list),
        ];
        assert_eq!(
            open(all),
            ["Loaf 9: passed, ready to slice.", "Flour: buy more?"]
        );
        assert_eq!(asked("**Needs you:** nothing."), [""; 0]);
        assert_eq!(asked("**Needs you:**\n- Nothing."), [""; 0]);
    }

    #[test]
    fn only_what_you_are_told_to_write_is_offered() {
        for (reply, expected) in [
            ("Rye? Reply \"yes\" or \"no\".", vec!["yes", "no"]),
            ("Rye? You write \"rye\" on it.", vec![]),
            ("Rye? Write it as they do in the book \"Bread\".", vec![]),
            ("Rye? Write `${h}/refs`.", vec![]),
        ] {
            assert_eq!(
                after(vec![Told(Sender::You), Heard(reply)]).offers,
                expected,
                "{reply}"
            );
        }
    }

    #[test]
    fn asking_again_adds_nothing_and_asking_more_adds_that() {
        let all = vec![
            Told(Sender::You),
            Heard(TWO),
            Told(Sender::Floor),
            Heard("Still: may I slice loaf 412? And should I buy flour?"),
        ];
        let asks = after(all);
        assert_eq!(asks.open.len(), 3);
        assert_eq!(asks.open[2].text, "And should I buy flour?");
        assert!(asks.offers.is_empty(), "both would leave out the flour");
    }

    #[test]
    fn another_number_is_another_question() {
        let all = vec![
            Told(Sender::You),
            Heard("May I slice loaf 48?"),
            Heard("May I slice loaf 47?"),
            Heard("Again: may I slice loaf 48?"),
        ];
        assert_eq!(open(all), ["May I slice loaf 48?", "May I slice loaf 47?"]);
    }

    #[test]
    fn one_can_be_dismissed_for_good() {
        let mut asks = after(vec![Told(Sender::You), Heard(TWO)]);
        for left in [1, 0] {
            let first = asks.open[0].clone();
            asks.dismiss(&first);
            assert_eq!(asks.open.len(), left);
        }
        assert!(asks.offers.is_empty());
        asks.heard(9, "My questions are still open.");
        assert_eq!(asks.open.len(), 1, "only what it says now");
    }

    #[test]
    fn of_a_long_text_the_end_is_shown() {
        let long = format!("{}shall I go on?", "it is a long story, ".repeat(20));
        let text = shown(&long);
        assert!(text.starts_with('…') && text.ends_with("shall I go on?"));
        assert_eq!(text.chars().count(), LONGEST + 1);
    }
}
