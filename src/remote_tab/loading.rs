//! Builds a conversation from another Mac out of sight while it arrives, so
//! it isn't drawn line by line from the start (DEV-2014). The end of a long
//! one comes first and is shown meanwhile, as for a local session.
//!
//! A long one is hundreds of megabytes, so its lines are read away from the UI
//! thread.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, Task};

use crate::remote::conversation::MAIN_FILE;
use crate::remote::conversation_client::Received;
use crate::rich::Conversation;
use crate::settings::AgentKind;
use crate::stream::Sender;
use crate::transcript::LineFeeds;

/// With nothing new for this long, what arrived is shown. For a host that
/// doesn't say how much is coming, and for a link that went.
const QUIET: Duration = Duration::from_secs(1);

pub(super) struct Line {
    pub file: String,
    pub end: u64,
    pub text: String,
    pub sender: Option<Sender>,
}

/// The end of a transcript, as shown before the rest is read.
pub(super) struct End {
    /// Where the last line it holds ends in the file.
    pub read_to: u64,
    pub next_id: usize,
}

enum Item {
    Lines(Vec<Line>),
    End(End),
}

/// What was read, and what reads the lines that come after it.
pub(super) struct Built {
    pub conversation: Conversation,
    pub feeds: LineFeeds,
    /// How much higher its ids are than in the end shown before it.
    pub moved: Option<usize>,
}

pub(super) struct Loading {
    items: flume::Sender<Item>,
    /// How far the end on screen goes.
    end: Option<u64>,
    built: Task<Built>,
    since: Instant,
}

impl Loading {
    pub fn start(agent: AgentKind, tool_visibility: HashMap<String, bool>, cx: &App) -> Self {
        let (items, arriving) = flume::unbounded();
        let built = cx.background_executor().spawn(async move {
            let mut feeds = LineFeeds::new(agent);
            let mut conversation = Conversation::new(tool_visibility);
            let (mut end, mut moved) = (None::<End>, None);
            while let Ok(item) = arriving.recv_async().await {
                let lines = match item {
                    Item::Lines(lines) => lines,
                    Item::End(shown) => {
                        end = Some(shown);
                        continue;
                    }
                };
                for line in lines {
                    let events = feeds.apply(&line.file, &line.text, line.sender);
                    conversation.add(events);
                    let main = line.file == MAIN_FILE;
                    if let Some(end) = end.as_ref().filter(|e| main && e.read_to == line.end) {
                        moved = conversation.next_id().checked_sub(end.next_id);
                    }
                }
            }
            Built {
                conversation,
                feeds,
                moved,
            }
        });
        Self {
            items,
            end: None,
            built,
            since: Instant::now(),
        }
    }

    pub fn add(&self, lines: Vec<Line>) {
        let _ = self.items.send(Item::Lines(lines));
    }

    /// The end is on screen. The lines still start from the beginning.
    pub fn shows_end(&mut self, end: End) {
        self.end = Some(end.read_to);
        let _ = self.items.send(Item::End(end));
    }

    pub fn has_end(&self) -> bool {
        self.end.is_some()
    }

    /// Whether everything there was when the stream opened is here.
    pub fn is_over(&self, received: &Received) -> bool {
        let arrived = |of: u64| received.bytes >= of;
        if let Some(end) = self.end {
            // Less than what is on screen is no improvement on it.
            return arrived(end.max(received.of.unwrap_or(0)));
        }
        let quiet = received.at.map_or(self.since, |at| at.max(self.since));
        received.of.is_some_and(arrived) || quiet.elapsed() >= QUIET
    }

    /// No more lines: what they make, once the last one is read.
    pub fn finish(self) -> Task<Built> {
        self.built
    }
}

/// "Loading the conversation from Studio… 40%"
pub(super) fn message(host: &str, received: &Received) -> String {
    progress(format!("Loading the conversation from {host}…"), received)
}

/// Above the end of one, while the rest arrives.
pub(super) fn rest_message(received: &Received) -> String {
    progress("Loading what came before…".into(), received)
}

fn progress(text: String, received: &Received) -> String {
    match received.of.filter(|of| *of > 0) {
        Some(of) => format!("{text} {}%", (received.bytes * 100 / of).min(99)),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Entity, TestAppContext};

    use super::super::conversation::ConversationPane;
    use super::*;
    use crate::remote::conversation::WireLine;
    use crate::remote::conversation_client::RemoteConversation;
    use crate::remote::wire::Frame;
    use crate::rich::milestones::What;
    use crate::session_panel::draw::View;

    const LINE: u64 = 100;

    fn open(bytes: Option<u64>) -> Frame {
        Frame::ConversationOpen {
            transcript: "t".into(),
            agent: AgentKind::Claude,
            started_at_ms: 1,
            fresh: true,
            panel: false,
            files: false,
            fetch: true,
            bytes,
        }
    }

    fn line(n: u64) -> Frame {
        Frame::TranscriptLines {
            lines: vec![wire_line(n)],
        }
    }

    fn wire_line(n: u64) -> WireLine {
        let said = serde_json::json!({"type": "assistant", "message": {
            "id": n.to_string(), "role": "assistant",
            "content": [{"type": "text", "text": format!("loaf {n}")}]}});
        WireLine {
            file: String::new(),
            end: n * LINE,
            text: said.to_string(),
            more: false,
            sender: None,
        }
    }

    struct Fixture {
        pane: Entity<ConversationPane>,
        _runtime: tokio::runtime::Runtime,
    }

    impl Fixture {
        fn new(cx: &mut TestAppContext) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let (_links, none) = tokio::sync::watch::channel(None);
            let remote = RemoteConversation::open(runtime.handle(), none, "s");
            let pane = cx.new(|cx| {
                ConversationPane::new(remote, "Studio".into(), 13.0, Default::default(), cx)
            });
            Self {
                pane,
                _runtime: runtime,
            }
        }

        fn send(&self, cx: &mut TestAppContext, frames: Vec<Frame>) {
            self.pane.update(cx, |pane, cx| {
                for frame in frames {
                    pane.conversation.receive(frame);
                }
                pane.take_in(cx);
            });
        }

        fn shown(&self, cx: &mut TestAppContext) -> (Vec<String>, String) {
            cx.read(|cx| {
                let rich = self.pane.read(cx).rich.read(cx);
                let said = rich.said().into_iter().map(|(_, text)| text).collect();
                (said, rich.empty_message().to_string())
            })
        }

        fn ids(&self, cx: &mut TestAppContext) -> Vec<usize> {
            cx.read(|cx| {
                let rich = self.pane.read(cx).rich.read(cx);
                rich.said().into_iter().map(|(id, _)| id).collect()
            })
        }

        /// Until `count` replies show, looking as the pane's clock does.
        fn until(&self, cx: &mut TestAppContext, count: usize) -> Vec<String> {
            let started = Instant::now();
            loop {
                self.pane.update(cx, |pane, cx| pane.take_in(cx));
                cx.run_until_parked();
                let said = self.shown(cx).0;
                if said.len() >= count {
                    return said;
                }
                assert!(started.elapsed() < Duration::from_secs(10), "{said:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[gpui::test]
    fn nothing_shows_until_all_of_it_is_here(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        pane.send(cx, vec![open(Some(4 * LINE)), line(1)]);
        cx.run_until_parked();
        let (said, message) = pane.shown(cx);
        assert_eq!(said, Vec::<String>::new());
        assert_eq!(message, "Loading the conversation from Studio… 25%");

        pane.send(cx, vec![line(2), line(3), line(4)]);
        // Written there since, and here before the first four are read.
        pane.send(cx, vec![line(5)]);
        let all = ["loaf 1", "loaf 2", "loaf 3", "loaf 4", "loaf 5"];
        assert_eq!(pane.until(cx, 5), all);
        pane.send(cx, vec![line(6)]);
        assert_eq!(pane.until(cx, 6).last().unwrap(), "loaf 6");
    }

    #[gpui::test]
    fn one_from_a_host_that_gives_no_length_shows_once_it_is_quiet(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        pane.send(cx, vec![open(None), line(1), line(2)]);
        let (said, message) = pane.shown(cx);
        assert_eq!(said, Vec::<String>::new());
        assert_eq!(message, "Loading the conversation from Studio…");
        assert_eq!(pane.until(cx, 2), ["loaf 1", "loaf 2"]);
    }

    #[gpui::test]
    fn the_end_shows_until_the_whole_takes_its_place(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        // One more was written after the length was taken.
        let end = |n, last| Frame::TranscriptEnd {
            lines: vec![wire_line(n)],
            last,
        };
        pane.send(cx, vec![open(Some(3 * LINE)), end(3, false), end(4, true)]);
        assert_eq!(pane.shown(cx).0, ["loaf 3", "loaf 4"]);

        pane.send(cx, vec![line(1), line(2), line(3)]);
        // Also when nothing comes for a while, as when the link went.
        std::thread::sleep(QUIET);
        pane.send(cx, vec![]);
        cx.run_until_parked();
        assert_eq!(pane.shown(cx).0, ["loaf 3", "loaf 4"]);
        let reading = |cx: &mut TestAppContext, pane: &Fixture| {
            cx.read(|cx| pane.pane.read(cx).rich.read(cx).top_block())
        };
        // Both are drawn as one piece, which starts at the first.
        let (at, second) = (pane.ids(cx)[0], pane.ids(cx)[1]);
        pane.pane.update(cx, |pane, cx| {
            pane.rich
                .update(cx, |rich, cx| rich.show_from_top(second, cx));
        });
        assert_eq!(reading(cx, &pane), Some(at));

        pane.send(cx, vec![line(4)]);
        assert_eq!(pane.until(cx, 4), ["loaf 1", "loaf 2", "loaf 3", "loaf 4"]);
        // Someone who read back stays at the same words.
        assert_eq!(reading(cx, &pane), Some(pane.ids(cx)[2]));
    }

    #[gpui::test]
    fn a_session_on_another_mac_has_its_milestones_too(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        let asked = serde_json::json!({"type": "user", "timestamp": "1970-01-02T00:00:00Z",
            "message": {"role": "user", "content": "Bake bread"}});
        let mut first = wire_line(1);
        first.text = asked.to_string();
        let first = Frame::TranscriptLines { lines: vec![first] };
        pane.send(cx, vec![open(Some(2 * LINE)), first, line(2)]);
        pane.until(cx, 2);
        let found = cx.read(|cx| pane.pane.read(cx).rich.read(cx).milestones());
        let found: Vec<_> = found.iter().map(|m| (m.at, m.what.clone())).collect();
        let first = (Some(24 * 3600), What::Prompt("Bake bread".into()));
        assert_eq!(found, std::slice::from_ref(&first));

        // One that is written while it is on screen.
        let mut second = wire_line(3);
        second.text = asked.to_string().replace("02T00:00", "02T00:01");
        let second = Frame::TranscriptLines {
            lines: vec![second],
        };
        pane.send(cx, vec![second]);
        let found = cx.read(|cx| pane.pane.read(cx).rich.read(cx).milestones());
        let found: Vec<_> = found.iter().map(|m| (m.at, m.what.clone())).collect();
        assert_eq!(found, [(Some(24 * 3600 + 60), first.1.clone()), first]);
    }

    #[gpui::test]
    fn the_panel_opens_on_now_each_time_it_is_shown(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        pane.pane.update(cx, |pane, cx| {
            pane.show_panel(true, 320.0, cx);
            pane.panel_ui.view = View::Time;
            // Said again on every redraw, which is no reason to leave the view.
            pane.show_panel(true, 320.0, cx);
            assert_eq!(pane.panel_ui.view, View::Time);
            pane.show_panel(false, 320.0, cx);
            pane.show_panel(true, 320.0, cx);
            assert_eq!(pane.panel_ui.view, View::Now);
        });
    }

    #[gpui::test]
    fn a_plan_on_another_mac_is_shown_and_comments_that_fail_come_back(cx: &mut TestAppContext) {
        use crate::dispatch::protocol::{ErrorCode, Response};
        use crate::session_panel::draw::PanelHost as _;
        use crate::session_panel::plan::{Draft, Plan};

        let pane = Fixture::new(cx);
        let asked = serde_json::json!({"type": "user", "timestamp": "1970-01-02T00:00:00Z",
            "message": {"role": "user", "content": "Plan the bread"}});
        let mut first = wire_line(1);
        first.text = asked.to_string();
        let first = Frame::TranscriptLines { lines: vec![first] };
        pane.send(cx, vec![open(Some(2 * LINE)), first, line(2)]);
        pane.until(cx, 2);
        assert!(!pane.pane.read_with(cx, |pane, cx| pane.asks_you(cx)));
        let panel = crate::session_panel::facts::PanelFacts {
            plan: Some(Plan {
                path: "/plans/bread.md".into(),
                written_at: 24 * 3600 + 5,
                text: "# Bread\n1. Mix".into(),
                problem: None,
            }),
            ..Default::default()
        };
        pane.send(cx, vec![Frame::ConversationPanel { panel }]);
        assert!(pane.pane.read_with(cx, |pane, cx| pane.asks_you(cx)));

        pane.pane.update(cx, |pane, cx| {
            pane.rich
                .update(cx, |_, cx| cx.emit(crate::rich::RichViewEvent::OpenPlan));
        });
        let view = pane.pane.read_with(cx, |pane, _| pane.panel_ui.view);
        assert_eq!(view, View::Plan);

        let input = cx.new(|cx| crate::text_input::TextInput::new(cx, "", ""));
        let mut mine = Draft::default();
        mine.type_on(1, "Mix", None, input);
        mine.keep("Sift");
        pane.pane.update(cx, |pane, cx| {
            // No link: it can't go, and stays as it was.
            pane.draft = mine.clone();
            assert!(!pane.tell("My comments".into(), mine.clone(), cx));
            assert_eq!(pane.draft, mine);
            // It went, and the other Mac couldn't take it.
            pane.draft = Draft::default();
            pane.sent_for_test("My comments", mine.clone());
        });
        let result = Response::Error {
            code: ErrorCode::SessionBusy,
            message: "busy".into(),
        };
        pane.send(cx, vec![Frame::PromptSent { result }]);
        pane.pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.draft, mine);
            assert_eq!(pane.compose.read(cx).unsent().0, "", "not there as well");
        });
    }

    #[gpui::test]
    fn one_that_starts_again_shows_only_what_came_after(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        pane.send(cx, vec![open(Some(2 * LINE)), line(1), line(2)]);
        // Before the first two are shown.
        pane.send(cx, vec![open(Some(2 * LINE)), line(1)]);
        cx.run_until_parked();
        assert_eq!(pane.shown(cx).0, Vec::<String>::new());
        pane.send(cx, vec![line(2)]);
        assert_eq!(pane.until(cx, 2), ["loaf 1", "loaf 2"]);
    }

    #[gpui::test]
    fn an_empty_one_says_so(cx: &mut TestAppContext) {
        let pane = Fixture::new(cx);
        pane.send(cx, vec![open(Some(0))]);
        for _ in 0..200 {
            cx.run_until_parked();
            if pane.shown(cx).1.starts_with("Nothing") {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{:?}", pane.shown(cx));
    }
}
