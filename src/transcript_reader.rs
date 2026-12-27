//! Reads a session's transcript away from the UI thread and keeps a
//! conversation view up to date with it (DEV-1913).
//!
//! A transcript can be hundreds of megabytes, so it arrives in this order:
//!
//! 1. The end of it, which is what someone opening a session wants to see.
//! 2. All of it, in place of the end.
//! 3. Each line as Claude Code writes it.
//!
//! One thread per open conversation does the reading and builds what will be
//! shown. The UI thread only swaps it in.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use gpui::{App, Entity, Task};

use crate::live_text::LiveText;
use crate::rich::{Conversation, RichView};
use crate::senders::Senders;
use crate::settings::AgentKind;
use crate::transcript::{TranscriptEvent, TranscriptTailer};

/// How much of the end is shown first. Larger than most turns, and parsed in
/// a few milliseconds.
const END_BYTES: u64 = 1024 * 1024;

/// How often to look when no change was announced: before the folder exists
/// there is nothing to watch, and a missed event must not stop the updates.
const LOOK_ANYWAY: Duration = Duration::from_millis(500);

/// How much is read before checking that anyone still wants it.
const READ_BYTES: u64 = 8 * 1024 * 1024;

/// How many events the UI thread applies before it gets to do other work.
const EVENTS_AT_ONCE: usize = 100;

pub(crate) struct Source {
    pub jsonl: PathBuf,
    /// Where what Claude is writing right now appears, if anywhere.
    pub live: Option<PathBuf>,
    pub agent_kind: AgentKind,
    pub tool_visibility: HashMap<String, bool>,
    /// Allele's own id for the session, which its sender records go by.
    pub session_id: String,
}

enum Update {
    /// Show this conversation instead. `moved` is how much higher its ids are
    /// than in the one before, or `None` if they have nothing in common.
    Show {
        conversation: Box<Conversation>,
        moved: Option<usize>,
    },
    /// These happened next.
    Add(Vec<TranscriptEvent>),
    /// Claude is writing this, and the transcript doesn't have it yet.
    Live(Option<String>),
}

/// Read `source` into `view` until the task is dropped or the view is gone.
///
/// The updates can only reach the view they were read for, so switching
/// sessions part-way never shows one session's words in another.
pub(crate) fn read_into(view: &Entity<RichView>, source: Source, cx: &mut App) -> Task<()> {
    let view = view.downgrade();
    let (updates, alive) = start(source);
    cx.spawn(async move |cx| {
        let _alive = alive;
        while let Ok(update) = updates.recv_async().await {
            match update {
                Update::Show {
                    conversation,
                    moved,
                } => {
                    let shown = view.update(cx, |view, cx| view.replace(*conversation, moved, cx));
                    if shown.is_err() {
                        return;
                    }
                }
                Update::Live(text) => {
                    if view.update(cx, |view, cx| view.set_live(text, cx)).is_err() {
                        return;
                    }
                }
                Update::Add(events) => {
                    let mut events = events.into_iter().peekable();
                    while events.peek().is_some() {
                        let some = events.by_ref().take(EVENTS_AT_ONCE);
                        let added = view.update(cx, |view, cx| {
                            for event in some {
                                match event {
                                    TranscriptEvent::Rich(event) => view.apply_event(event, cx),
                                    TranscriptEvent::Vitals(now) => view.set_vitals(now, cx),
                                    TranscriptEvent::UserPrompt(prompt) => {
                                        view.push_user_prompt(prompt, cx)
                                    }
                                }
                            }
                        });
                        if added.is_err() {
                            return;
                        }
                        if events.peek().is_some() {
                            // Let a frame through.
                            cx.background_executor()
                                .timer(Duration::from_millis(1))
                                .await;
                        }
                    }
                }
            }
        }
    })
}

/// Start the reading thread. It ends soon after the returned `Arc` or the
/// receiver is dropped.
fn start(source: Source) -> (flume::Receiver<Update>, Arc<()>) {
    let (tx, rx) = flume::unbounded();
    let alive = Arc::new(());
    let wanted = Arc::downgrade(&alive);
    let name = "transcript reader".to_string();
    let started = std::thread::Builder::new().name(name).spawn(move || {
        Reader {
            source,
            updates: tx,
            wanted,
        }
        .run()
    });
    if let Err(e) = started {
        tracing::error!("transcript: could not start reading: {e}");
    }
    (rx, alive)
}

struct Reader {
    source: Source,
    updates: flume::Sender<Update>,
    wanted: Weak<()>,
}

/// The end of a transcript, as shown before the rest is read.
struct End {
    /// Where the last line it holds ends in the file.
    read_to: u64,
    next_id: usize,
}

/// Nobody is showing this conversation any more.
struct Unwanted;

impl Reader {
    fn run(&self) {
        // Watch before reading, so nothing written in between is missed.
        let (changed_tx, changed) = flume::bounded(1);
        let mut watcher = watch(&self.source.jsonl, changed_tx.clone());

        let live_path = self.source.live.clone();
        let mut live_watcher = live_path
            .as_ref()
            .and_then(|p| watch(p, changed_tx.clone()));

        let end = self.show_end();
        let mut live = LiveText::new(live_path.clone());
        let mut shown = None;
        let Ok(mut tailer) = self.show_whole(end, &mut live) else {
            return;
        };
        loop {
            // After what the transcript added, which takes its place.
            let writing = live.read();
            if writing != shown {
                shown = writing.clone();
                if self.updates.send(Update::Live(writing)).is_err() {
                    return;
                }
            }
            // The sender is kept here, so this only ever times out or hears
            // of a change.
            let _ = changed.recv_timeout(LOOK_ANYWAY);
            if watcher.is_none() {
                watcher = watch(&self.source.jsonl, changed_tx.clone());
            }
            if live_watcher.is_none() {
                live_watcher = live_path
                    .as_ref()
                    .and_then(|p| watch(p, changed_tx.clone()));
            }
            if self.wanted.strong_count() == 0 {
                return;
            }
            let main = tailer.poll_main(u64::MAX);
            if main.restarted {
                // What is shown came from a file that no longer exists.
                live = LiveText::new(live_path.clone());
                shown = None;
                match self.show_whole(None, &mut live) {
                    Ok(fresh) => tailer = fresh,
                    Err(Unwanted) => return,
                }
                continue;
            }
            let mut events: Vec<_> = main.lines.into_iter().flat_map(|(_, e)| e).collect();
            events.extend(tailer.poll_subagents());
            live.heard(&events);
            if !events.is_empty() {
                // The view takes it down to add these below what came before.
                shown = None;
            }
            if !events.is_empty() && self.updates.send(Update::Add(events)).is_err() {
                return;
            }
        }
    }

    fn tailer(&self) -> TranscriptTailer {
        TranscriptTailer::new(self.source.jsonl.clone(), self.source.agent_kind)
            .with_senders(Senders::of(&self.source.session_id))
            .without_record()
    }

    fn conversation(&self) -> Conversation {
        Conversation::new(self.source.tool_visibility.clone())
    }

    /// Show the end of a long transcript. `None` for one short enough to read
    /// whole just as quickly.
    fn show_end(&self) -> Option<End> {
        let from = last_lines_from(&self.source.jsonl, END_BYTES)?;
        let mut conversation = self.conversation();
        let read = self.tailer().starting_at(from).poll_main(u64::MAX);
        let read_to = read.lines.last()?.0;
        for (_, events) in read.lines {
            add(&mut conversation, events);
        }
        let next_id = conversation.next_id();
        self.show(conversation, None).ok()?;
        Some(End { read_to, next_id })
    }

    /// Read everything and show it. `end` is what is on screen, if it came
    /// from this same file.
    fn show_whole(
        &self,
        end: Option<End>,
        live: &mut LiveText,
    ) -> Result<TranscriptTailer, Unwanted> {
        'read: loop {
            let mut tailer = self.tailer();
            let mut conversation = self.conversation();
            let mut moved = None;
            loop {
                if self.wanted.strong_count() == 0 {
                    return Err(Unwanted);
                }
                let read = tailer.poll_main(READ_BYTES);
                if read.restarted {
                    continue 'read;
                }
                if read.lines.is_empty() {
                    break;
                }
                for (line_end, events) in read.lines {
                    live.heard(&events);
                    add(&mut conversation, events);
                    if let Some(end) = end.as_ref().filter(|end| end.read_to == line_end) {
                        moved = conversation.next_id().checked_sub(end.next_id);
                    }
                }
            }
            add(&mut conversation, tailer.poll_subagents());
            self.show(conversation, moved)?;
            return Ok(tailer);
        }
    }

    fn show(&self, conversation: Conversation, moved: Option<usize>) -> Result<(), Unwanted> {
        self.updates
            .send(Update::Show {
                conversation: Box::new(conversation),
                moved,
            })
            .map_err(|_| Unwanted)
    }
}

fn add(conversation: &mut Conversation, events: Vec<TranscriptEvent>) {
    for event in events {
        match event {
            TranscriptEvent::Rich(event) => conversation.apply_event(event),
            TranscriptEvent::Vitals(now) => conversation.vitals = now,
            TranscriptEvent::UserPrompt(prompt) => conversation.push_user_prompt(prompt),
        }
    }
}

/// Where the first whole line in the last `bytes` of `path` starts. `None`
/// when the file is no longer than that, can't be read, or ends in one line
/// longer than that.
fn last_lines_from(path: &Path, bytes: u64) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let from = size.checked_sub(bytes).filter(|from| *from > 0)?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut rest_of_line = Vec::new();
    let read = BufReader::new(file.take(bytes))
        .read_until(b'\n', &mut rest_of_line)
        .ok()?;
    let start = from + read as u64;
    (start < size).then_some(start)
}

/// Say on `changed` when the transcript or one of its subagents' is written.
/// `None` while its folder does not exist.
fn watch(jsonl: &Path, changed: flume::Sender<()>) -> Option<notify::RecommendedWatcher> {
    use notify::Watcher as _;
    let dir = jsonl.parent()?;
    // Changes are announced with links resolved, so only names are compared.
    let file = jsonl.file_name()?.to_os_string();
    let session = jsonl.file_stem()?.to_os_string();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let ours = event.is_ok_and(|event| {
            let mut names = event.paths.iter().flat_map(|path| path.iter());
            names.any(|name| name == file || name == session)
        });
        if ours {
            // Full means a change is already waiting to be looked at.
            let _ = changed.try_send(());
        }
    })
    .ok()?;
    watcher
        .watch(dir, notify::RecursiveMode::Recursive)
        .ok()
        .map(|()| watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::time::Instant;

    fn source(jsonl: PathBuf) -> Source {
        Source {
            live: Some(jsonl.with_extension("live")),
            jsonl,
            agent_kind: AgentKind::Claude,
            tool_visibility: HashMap::new(),
            session_id: "test".into(),
        }
    }

    /// One exchange, about `size` bytes long.
    fn exchange(n: usize, size: usize) -> String {
        let padding = "x".repeat(size);
        format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"ask {n}\"}}}}\n\
             {{\"type\":\"assistant\",\"message\":{{\"id\":\"m{n}\",\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"answer {n} {padding}\"}}]}}}}\n"
        )
    }

    fn append(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn next(updates: &flume::Receiver<Update>) -> Update {
        updates.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    fn shown(update: Update) -> (Conversation, Option<usize>) {
        match update {
            Update::Show {
                conversation,
                moved,
            } => (*conversation, moved),
            Update::Add(_) | Update::Live(_) => panic!("expected a conversation"),
        }
    }

    /// The first word or two of every block, by id.
    fn said(conversation: &Conversation) -> Vec<(usize, String)> {
        conversation
            .said()
            .into_iter()
            .map(|(id, text)| {
                let words: Vec<_> = text.split(' ').take(2).collect();
                (id, words.join(" "))
            })
            .collect()
    }

    #[test]
    fn the_end_comes_first_and_lines_up_with_the_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let text: String = (0..300).map(|n| exchange(n, 10_000)).collect();
        std::fs::write(&path, text).unwrap();

        let (updates, _alive) = start(source(path));
        let (end, moved) = shown(next(&updates));
        assert_eq!(moved, None);
        let (whole, moved) = shown(next(&updates));
        let by = moved.expect("the end is part of the whole");

        let end = said(&end);
        let whole = said(&whole);
        assert!(end.len() < whole.len());
        assert_eq!(whole.first().unwrap().1, "ask 0");
        assert_eq!(whole.last().unwrap().1, "answer 299");
        let moved_end: Vec<_> = end.into_iter().map(|(id, t)| (id + by, t)).collect();
        assert_eq!(whole[whole.len() - moved_end.len()..], moved_end);
    }

    #[test]
    fn repeated_pull_requests_keep_the_end_lined_up_with_the_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let link = "{\"type\":\"pr-link\",\"prNumber\":7,\"prRepository\":\"o/r\",\
                    \"prUrl\":\"https://github.com/o/r/pull/7\"}\n";
        let text: String = (0..300)
            .map(|n| exchange(n, 10_000) + link + link)
            .collect();
        std::fs::write(&path, text).unwrap();

        let (updates, _alive) = start(source(path));
        let (end, _) = shown(next(&updates));
        let (whole, moved) = shown(next(&updates));
        let by = moved.expect("the end is part of the whole");
        let (end, whole) = (said(&end), said(&whole));
        let lines = |of: &[(usize, String)]| {
            let named = of.iter().filter(|(_, text)| text.starts_with("pull"));
            named.count()
        };
        assert_eq!((lines(&end), lines(&whole)), (1, 1));
        let answers = end.iter().filter(|(_, text)| text.starts_with("answer"));
        for (id, text) in answers {
            assert!(whole.contains(&(id + by, text.clone())), "{text} moved");
        }
    }

    #[test]
    fn a_line_written_later_arrives_once_and_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, exchange(0, 10)).unwrap();
        let (updates, _alive) = start(source(path.clone()));
        shown(next(&updates));

        let mut waits = Vec::new();
        for n in 1..=5 {
            std::thread::sleep(Duration::from_millis(30));
            let written = Instant::now();
            append(&path, &exchange(n, 10));
            let Update::Add(events) = next(&updates) else {
                panic!("expected new events");
            };
            waits.push(written.elapsed());
            assert_eq!(events.len(), 2);
        }
        assert!(updates.recv_timeout(LOOK_ANYWAY * 2).is_err(), "twice");
        waits.sort();
        println!("a new line took {waits:?}");
        // Looking every so often would take half of LOOK_ANYWAY on average.
        assert!(waits[2] < LOOK_ANYWAY / 5, "{waits:?}");
    }

    /// Claude Code writes a message's lines only once all of it is finished.
    #[test]
    fn what_claude_writes_shows_before_the_transcript_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, exchange(0, 10)).unwrap();
        let (updates, _alive) = start(source(path.clone()));
        shown(next(&updates));

        let batch = r#"{"message_id":"m","index":0,"delta":"answer 1 xxxxxxxxxx\n"}"#;
        let written = Instant::now();
        std::fs::write(path.with_extension("live"), format!("{batch}\n")).unwrap();
        let Update::Live(Some(text)) = next(&updates) else {
            panic!("expected live text");
        };
        assert!(written.elapsed() < Duration::from_secs(1));
        assert_eq!(text, "answer 1 xxxxxxxxxx");

        append(&path, &exchange(1, 10));
        assert!(matches!(next(&updates), Update::Add(events) if events.len() == 2));
        assert!(updates.recv_timeout(LOOK_ANYWAY * 2).is_err(), "twice");
    }

    #[test]
    fn a_rewritten_file_is_shown_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let text: String = (0..3).map(|n| exchange(n, 10)).collect();
        std::fs::write(&path, text).unwrap();
        let (updates, _alive) = start(source(path.clone()));
        assert_eq!(said(&shown(next(&updates)).0).len(), 6);

        std::fs::write(&path, exchange(7, 10)).unwrap();
        let (fresh, moved) = shown(next(&updates));
        assert_eq!(moved, None);
        let words: Vec<_> = said(&fresh).into_iter().map(|(_, t)| t).collect();
        assert_eq!(words, ["ask 7", "answer 7"]);
    }

    #[test]
    fn a_file_that_appears_later_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-yet").join("s.jsonl");
        let (updates, _alive) = start(source(path.clone()));
        assert!(said(&shown(next(&updates)).0).is_empty());
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, exchange(0, 10)).unwrap();
        let Update::Add(events) = next(&updates) else {
            panic!("expected new events");
        };
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn reading_ends_when_nobody_wants_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, exchange(0, 10)).unwrap();
        let (updates, alive) = start(source(path));
        shown(next(&updates));
        drop(alive);
        assert_eq!(
            updates.recv_timeout(Duration::from_secs(10)).err(),
            Some(flume::RecvTimeoutError::Disconnected)
        );
    }

    /// Times a real transcript: `ALLELE_TRANSCRIPT=<file> cargo test --release
    /// measure_a_real -- --ignored --nocapture`.
    #[gpui::test]
    #[ignore]
    fn measure_a_real_transcript(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let path = PathBuf::from(std::env::var("ALLELE_TRANSCRIPT").unwrap());
        let view = cx.update(|cx| {
            cx.new(|cx| RichView::new(cx, "s".into(), 13.0, HashMap::new(), AgentKind::Claude))
        });
        let opened = Instant::now();
        let (updates, _alive) = start(source(path));
        while let Ok(update) = updates.recv_timeout(Duration::from_secs(3)) {
            let ready = opened.elapsed();
            let (conversation, moved) = shown(update);
            let n = conversation.said().len();
            let swapping = Instant::now();
            view.update(cx, |view, cx| view.replace(conversation, moved, cx));
            let swap = swapping.elapsed();
            println!("{n} blocks, ready after {ready:?}, on the UI thread for {swap:?}");
        }
    }
}
