//! The side panel of the Session tab (DEV-1914): what needs the user, what the
//! session is for and where it is, and what it has made so far.
//!
//! The panel asks the tools about the session it shows and only while it is
//! shown. What it draws comes from [`made`], which knows nothing about windows.

pub(crate) mod draw;
pub(crate) mod facts;
mod floor;
pub(crate) mod made;
mod now;
pub(crate) mod watched;

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::actions::SessionCursor;
use crate::app_state::{AppState, MainTab};
use crate::decisions::Decision;
use crate::dispatch::server::AnswerOutcome;
use crate::rich::compose_bar::ComposeBar;
use crate::rich::working::Working;
use crate::rich::RichView;
use crate::session::{Session, SessionStatus};
use crate::terminal::question_menu;
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::theme;
use draw::{Edit, PanelHost, Shown, Ui};
use facts::{Made, OpenMenu, PanelFacts};
use made::{Asked, Opens};

const WIDTH: f32 = 320.0;

/// How old an answer may get while the panel is on screen.
const ASK_AGAIN: Duration = Duration::from_secs(30);

/// What the tools were asked about one session, and what they said.
#[derive(Default)]
struct Answers {
    /// What was last asked, and when.
    asked: Option<(Asked, Instant)>,
    /// Whether an answer to `asked` is on its way.
    waiting: bool,
    /// The answer, and the session it is about.
    made: Option<(String, Made)>,
}

impl Answers {
    /// Whether to ask now. If so, it counts as asked.
    fn ask(&mut self, asking: &Asked, now: Instant) -> bool {
        let due = due(self.asked.as_ref(), self.waiting, asking, now);
        if due {
            self.asked = Some((asking.clone(), now));
            self.waiting = true;
        }
        due
    }

    fn answered(&mut self, asked: Asked, made: Made) {
        // Another session, or another pull request, has been asked about
        // since: that answer is the one to show.
        if self.asked.as_ref().is_some_and(|(last, _)| *last == asked) {
            self.waiting = false;
            self.made = Some((asked.session_id, made));
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionPanelState {
    answers: Answers,
    /// The same for each session that another Mac is looking at.
    watched: std::collections::HashMap<String, Answers>,
    ui: Ui,
    /// The session that `ui` is about.
    ui_of: String,
    /// The purpose being typed, and the session it is for.
    typing: Option<(String, Entity<TextInput>)>,
}

/// Whether to ask now.
fn due(last: Option<&(Asked, Instant)>, waiting: bool, asking: &Asked, now: Instant) -> bool {
    match last {
        None => true,
        Some((asked, at)) => asked != asking || (!waiting && now >= *at + ASK_AGAIN),
    }
}

/// Whether `width` holds the panel and still leaves the conversation enough
/// room to read.
pub(crate) fn fits(width: f32, font_size: f32) -> bool {
    let conversation = f32::from(crate::rich::column::terminal_room(font_size));
    width - WIDTH >= conversation + 24.0
}

/// Ask again now and then while a panel is on screen, also when nothing else
/// redraws the window.
pub(crate) fn spawn_poller(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(Duration::from_secs(5)).await;
        let polled = this.update(cx, |state: &mut AppState, cx| {
            // Nobody is looking while another app is in front.
            if cx.active_window().is_some() {
                state.ensure_session_panel_fresh(cx);
            }
        });
        if polled.is_err() {
            break;
        }
    })
    .detach();
}

impl AppState {
    /// Width of the main column: what the side bars leave.
    pub(crate) fn main_column_width(&self, window: &Window) -> f32 {
        let mut width = f32::from(window.viewport_size().width);
        if self.sidebar.visible {
            width -= self.sidebar.width;
        }
        if self.right_panel.visible {
            width -= self.right_panel.width;
        }
        width
    }

    /// What to ask for the active session, or `None` while the panel is not
    /// what the user is looking at.
    fn session_panel_asks(&self, cx: &App) -> Option<Asked> {
        if self.main_tab != MainTab::Session || !self.user_settings.session_panel_visible {
            return None;
        }
        let session = self.active_session()?;
        let view = self.rich_view_at(self.active?)?;
        Some(Asked {
            session_id: session.id.clone(),
            claude_session_id: session.claude_session_id().to_string(),
            clone: session.clone_path.clone(),
            pull_requests: view.read(cx).pull_requests().to_vec(),
        })
    }

    /// Ask the tools about the active session, unless a recent answer is
    /// there or on its way.
    fn ensure_session_panel_fresh(&mut self, cx: &mut Context<Self>) {
        let Some(asking) = self.session_panel_asks(cx) else {
            return;
        };
        if !self.session_panel.answers.ask(&asking, Instant::now()) {
            return;
        }
        self.refresh_changes(cx);
        cx.spawn(async move |this, cx| {
            let (asked, made) = cx
                .background_executor()
                .spawn(async move {
                    let made = made::gather(&asking);
                    (asking, made)
                })
                .await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.session_panel.answers.answered(asked, made);
                cx.notify();
            });
        })
        .detach();
    }

    /// What a session has asked and nobody has answered. The same record the
    /// decisions list shows, so an answer given in either place clears both.
    fn questions_from(&self, session_id: &str) -> Vec<Decision> {
        let decisions = self.decisions.borrow();
        let open = decisions.book.open().into_iter();
        open.filter(|d| d.session_id == session_id)
            .cloned()
            .collect()
    }

    /// What only this Mac knows of a session's panel.
    fn panel_facts(&self, session: &Session, made: Option<Made>) -> PanelFacts {
        let context = session.attention_context.as_ref();
        PanelFacts {
            purpose: session.purpose.clone(),
            ended: matches!(
                session.status,
                SessionStatus::Suspended | SessionStatus::Done
            ),
            working: Working::of_session(session).filter(|w| w.since.is_some()),
            menu: context.and_then(|c| {
                Some(OpenMenu {
                    prompt_id: c.prompt_id,
                    menu: c.menu.clone()?,
                })
            }),
            questions: self.questions_from(&session.id),
            made,
        }
    }

    /// Pick an option of the menu Claude has open in the session at `at`,
    /// unless that menu is not what its terminal shows.
    fn pick_from_menu(
        &mut self,
        at: SessionCursor,
        prompt_id: u64,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> AnswerOutcome {
        let project = self.projects.get_mut(at.project_idx);
        let Some(session) = project.and_then(|p| p.sessions.get_mut(at.session_idx)) else {
            return AnswerOutcome::Gone;
        };
        let context = session.attention_context.as_ref();
        // Another answer got there first.
        let Some(context) = context.filter(|c| c.prompt_id == prompt_id) else {
            return AnswerOutcome::Stale;
        };
        let terminal = session.terminal_view.clone();
        let key = context.menu.as_ref().zip(terminal.as_ref());
        let key = key.and_then(|(menu, terminal)| {
            let pty = terminal.read(cx).pty()?;
            let term = pty.term.lock();
            question_menu::key(&term, menu, ix)
        });
        let (Some(key), Some(terminal)) = (key, terminal) else {
            return AnswerOutcome::NotOnScreen;
        };
        terminal.read(cx).send_input(&[key]);
        session.resolve_permission_prompt(true);
        cx.notify();
        AnswerOutcome::Answered
    }

    /// The panel, or `None` when it is hidden or `width` is too narrow.
    pub(crate) fn render_session_panel(
        &mut self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.shows_session_panel(width) {
            return None;
        }
        self.ensure_session_panel_fresh(cx);
        let session = self.active_session()?;
        let id = session.id.clone();
        let made = self.session_panel.answers.made.as_ref();
        let made = made.filter(|(of, _)| *of == id).map(|(_, made)| made);
        let facts = self.panel_facts(session, made.cloned());
        let wants = crate::catch_up::gather::wants_from_session(session);
        let changes = &self.changes;
        let files = (changes.repo_dir == session.clone_path)
            .then(|| made::files_changed(&changes.files, &changes.stats, changes.error.as_deref()))
            .flatten();
        let typing = self.session_panel.typing.as_ref();
        let typing = typing.filter(|(of, _)| *of == id);
        let typing = typing.map(|(_, input)| input.clone());
        let conversation = self.conversation();
        let panel = &mut self.session_panel;
        if panel.ui_of != id {
            panel.ui_of = id;
            panel.ui.opened();
        }
        let shown = Shown {
            facts: &facts,
            wants: &wants,
            conversation,
            ui: panel.ui.clone(),
            cannot: None,
            files,
            typing,
        };
        Some(draw::render_panel(shown, cx))
    }

    /// Whether the user wants the panel and `width` has room for it.
    pub(crate) fn shows_session_panel(&self, width: f32) -> bool {
        self.user_settings.session_panel_visible && fits(width, self.user_settings.font_size)
    }

    /// Let the user type what the active session is for.
    fn type_purpose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session() else {
            return;
        };
        let id = session.id.clone();
        let view = self.active.and_then(|at| self.rich_view_at(at));
        let frame = view.and_then(|view| view.read(cx).agent_status().cloned());
        let current = now::purpose(session.purpose.as_deref(), frame.as_ref());
        let current = current.map(|p| p.text).unwrap_or_default();
        let input = cx.new(|cx| TextInput::new(cx, current, "What is this session for?"));
        cx.subscribe(&input, |this: &mut Self, _input, event, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                this.keep_typed_purpose(cx);
            }
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);
        self.session_panel.typing = Some((id, input));
        cx.notify();
    }

    fn keep_typed_purpose(&mut self, cx: &mut Context<Self>) {
        if let Some((id, input)) = self.session_panel.typing.take() {
            let text = input.read(cx).text().to_string();
            self.set_purpose(&id, &text);
        }
        cx.notify();
    }

    /// An empty one hands the purpose back to the agent.
    fn set_purpose(&mut self, session_id: &str, text: &str) {
        let text = text.trim();
        let mut sessions = self.projects.iter_mut().flat_map(|p| &mut p.sessions);
        if let Some(session) = sessions.find(|s| s.id == session_id) {
            session.purpose = (!text.is_empty()).then(|| text.to_string());
            self.mark_state_dirty();
        }
    }

    /// Shows or hides the panel, from the tab strip.
    pub(crate) fn render_session_panel_toggle(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.main_tab != MainTab::Session || self.active_session().is_none() {
            return None;
        }
        let shown = self.user_settings.session_panel_visible;
        let fits = fits(width, self.user_settings.font_size);
        let view = self.active.and_then(|at| self.rich_view_at(at));
        let asks = view.is_some_and(|view| !view.read(cx).asks().open().is_empty());
        let label = self.session_panel_label(width, asks);
        let usable = fits || !shown;
        Some(
            div()
                .id("session-panel-toggle")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .text_size(px(11.0))
                .text_color(theme().text_secondary)
                .child(label)
                .when(usable, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme().bg_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this: &mut Self, _e, _w, cx| {
                                this.toggle_session_panel();
                                cx.notify();
                            }),
                        )
                })
                .into_any_element(),
        )
    }

    /// What the button that shows or hides the panel says. `asks` when Claude
    /// asked something that only the panel would show.
    pub(crate) fn session_panel_label(&self, width: f32, asks: bool) -> &'static str {
        let shown = self.user_settings.session_panel_visible;
        match (shown, fits(width, self.user_settings.font_size), asks) {
            (true, true, _) => "Hide panel",
            (true, false, false) => "Panel needs a wider window",
            (true, false, true) => "Needs you: widen the window",
            (false, _, false) => "Show panel",
            (false, _, true) => "Needs you: show panel",
        }
    }

    pub(crate) fn toggle_session_panel(&mut self) {
        let shown = &mut self.user_settings.session_panel_visible;
        *shown = !*shown;
        self.session_panel.ui.opened();
        self.mark_settings_dirty();
    }
}

impl PanelHost for AppState {
    const TERMINAL: &'static str = "in the Claude tab";
    const EDITS_PURPOSE: bool = true;

    fn ui(&mut self) -> &mut Ui {
        &mut self.session_panel.ui
    }

    fn conversation(&self) -> Option<Entity<RichView>> {
        self.rich_view_at(self.active?)
    }

    fn message_box(&self, cx: &App) -> Option<Entity<ComposeBar>> {
        Some(self.conversation()?.read(cx).compose_bar().clone())
    }

    fn allow(&mut self, allow: bool, cx: &mut Context<Self>) {
        self.answer_active_permission(allow, cx);
    }

    fn pick(&mut self, prompt_id: u64, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.active else { return };
        // Go there instead of typing into something else.
        if self.pick_from_menu(at, prompt_id, ix, cx) == AnswerOutcome::NotOnScreen {
            self.open_active_terminal(window, cx);
        }
        cx.notify();
    }

    fn answer_question(&mut self, id: &str, ix: usize, cx: &mut Context<Self>) {
        self.answer_decision(id, ix, cx);
    }

    fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_active_terminal(window, cx);
    }

    fn open_made(&mut self, opens: &Opens, cx: &mut Context<Self>) {
        match opens {
            Opens::Url(url) => self.platform.shell.open_url(url),
            Opens::ChangesPanel => {
                self.right_panel.visible = true;
                self.mark_settings_dirty();
                self.refresh_changes(cx);
            }
        }
        cx.notify();
    }

    fn purpose(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        match edit {
            Edit::Start => self.type_purpose(window, cx),
            Edit::Save => self.keep_typed_purpose(cx),
            Edit::Cancel => {
                self.session_panel.typing = None;
                cx.notify();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{due, fits, made::Row, made::Tone, Asked, Made, PanelHost as _, ASK_AGAIN};
    use crate::actions::SessionCursor;
    use crate::app_state::MainTab;
    use crate::app_state::{fixture::Fixture, AppState};
    use crate::decisions::PostRequest;
    use crate::dispatch::protocol::Request;
    use crate::project::Project;
    use crate::session::SessionStatus;
    use crate::session::{Orchestration, Session};
    use crate::terminal::question_menu;
    use gpui::{Context, TestAppContext, Window};
    use std::time::{Duration, Instant, SystemTime};

    fn asked(session: &str, pulls: usize) -> Asked {
        Asked {
            session_id: session.into(),
            claude_session_id: session.into(),
            clone: None,
            pull_requests: vec!["https://github.com/o/r/pull/1".into(); pulls],
        }
    }

    fn row(value: &str) -> Row {
        Row {
            label: "Pull request 1".into(),
            value: value.into(),
            tone: Tone::Plain,
            opens: None,
            items: Vec::new(),
        }
    }

    #[test]
    fn it_asks_when_something_changed_or_time_passed() {
        let start = Instant::now();
        let last = (asked("a", 1), start);
        let later = start + ASK_AGAIN;
        assert!(due(None, false, &asked("a", 1), start));
        assert!(!due(Some(&last), false, &asked("a", 1), start));
        assert!(due(Some(&last), false, &asked("a", 1), later));
        assert!(!due(Some(&last), true, &asked("a", 1), later), "still busy");
        assert!(due(Some(&last), true, &asked("a", 2), start));
        assert!(due(Some(&last), true, &asked("b", 1), start));
    }

    #[test]
    fn a_narrow_window_keeps_the_conversation() {
        assert!(fits(1150.0, 13.0));
        assert!(!fits(990.0, 13.0));
        // Larger type needs more room for the same measure.
        assert!(!fits(1150.0, 18.0));
    }

    #[gpui::test]
    fn a_late_answer_about_another_session_is_dropped(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        fx.update(cx, |state, _w, _cx| {
            let answers = &mut state.session_panel.answers;
            let made = |value| Made {
                rows: vec![row(value)],
                posts: super::floor::Posts::NotInstalled,
            };
            assert!(answers.ask(&asked("b", 0), Instant::now()));
            answers.answered(asked("a", 0), made("Merged"));
            assert!(answers.made.is_none() && answers.waiting);
            answers.answered(asked("b", 0), made("Closed"));
            let (id, made) = answers.made.as_ref().unwrap();
            assert_eq!((id.as_str(), made.rows[0].value.as_str()), ("b", "Closed"));
        });
    }

    #[gpui::test]
    fn hiding_the_panel_is_saved(cx: &mut TestAppContext) {
        let fx = Fixture::new(cx);
        assert!(fx.settings.snapshot().session_panel_visible);
        fx.update(cx, |state, _w, _cx| state.toggle_session_panel());
        fx.checkpoint(cx);
        assert!(!fx.settings.snapshot().session_panel_visible);
    }

    fn session(id: &str) -> Session {
        let now = SystemTime::now();
        let whole = Orchestration::Full;
        Session::suspended_from_persisted(
            id.into(),
            id.into(),
            now,
            now,
            Duration::ZERO,
            None,
            whole,
        )
    }

    fn two_sessions(cx: &mut TestAppContext) -> Fixture {
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        project.sessions = vec![session("a"), session("b")];
        Fixture::with_projects(vec![project], cx)
    }

    const FIRST: SessionCursor = SessionCursor {
        project_idx: 0,
        session_idx: 0,
    };

    #[gpui::test]
    fn a_question_leaves_the_panel_when_it_is_answered(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let ask =
            |state: &mut AppState, from: &str, window: &mut Window, cx: &mut Context<AppState>| {
                let request = Request::DecisionsPost(PostRequest {
                    question: format!("From {from}?"),
                    options: vec!["Yes".into(), "No".into()],
                    assumed: 0,
                    unblocks: Vec::new(),
                    caller_session_id: Some(from.into()),
                });
                crate::dispatch::handler::handle(request, None, state, window, cx);
            };
        fx.update(cx, |state, window, cx| {
            ask(state, "a", window, cx);
            ask(state, "b", window, cx);
            let asked = state.questions_from("a");
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].question, "From a?");
            state.answer_decision(&asked[0].id, 1, cx);
            assert!(state.questions_from("a").is_empty());
            assert_eq!(state.questions_from("b").len(), 1);
        });
    }

    /// Nothing may be typed when the menu is not on screen: the Claude tab
    /// opens instead, and the session still waits.
    #[gpui::test]
    fn a_menu_that_is_not_on_screen_opens_the_claude_tab(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let asked = serde_json::json!({"questions": [{"question": "Which bread?",
            "options": [{"label": "Rye"}, {"label": "Wheat"}]}]});
        fx.update(cx, |state, window, cx| {
            state.active = Some(FIRST);
            state.main_tab = MainTab::Session;
            let session = &mut state.projects[0].sessions[0];
            session.status = SessionStatus::AwaitingInput;
            session.attention_context = Some(crate::session::AttentionContext {
                kind: crate::session::AttentionKind::Question,
                tool_name: Some("AskUserQuestion".into()),
                tool_input_summary: None,
                message: None,
                request: None,
                menu: question_menu::menu("AskUserQuestion", &asked),
                prompt_id: 5,
            });
            assert!(state.render_session_panel(1500.0, cx).is_some());

            state.pick(4, 0, window, cx);
            assert!(state.main_tab == MainTab::Session, "an earlier menu");
            state.pick(5, 0, window, cx);
            assert!(state.main_tab == MainTab::Claude);
            let session = &state.projects[0].sessions[0];
            assert_eq!(session.status, SessionStatus::AwaitingInput);
        });
    }

    #[gpui::test]
    fn a_typed_purpose_is_saved_for_its_session_and_can_be_cleared(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let saved = |fx: &Fixture| {
            let sessions = fx.state.snapshot().sessions;
            sessions
                .iter()
                .map(|s| s.purpose.clone())
                .collect::<Vec<_>>()
        };
        fx.update(cx, |state, window, cx| {
            state.active = Some(FIRST);
            state.type_purpose(window, cx);
            let (_, input) = state.session_panel.typing.clone().unwrap();
            input.update(cx, |input, cx| input.set_text_silent("  Bake bread ", cx));
            // Looking at another session meanwhile changes nothing.
            state.active = Some(SessionCursor {
                project_idx: 0,
                session_idx: 1,
            });
            state.keep_typed_purpose(cx);
        });
        fx.checkpoint(cx);
        assert_eq!(saved(&fx), [Some("Bake bread".into()), None]);
        // A second save this soon would wait its turn, so only what it would save.
        fx.update(cx, |state, _w, _cx| {
            state.state_dirty = false;
            state.set_purpose("a", " ");
            assert_eq!(state.projects[0].sessions[0].purpose, None);
            assert!(state.state_dirty);
        });
    }

    #[gpui::test]
    fn the_conversation_follows_its_session_not_its_place_in_the_list(cx: &mut TestAppContext) {
        // The transcripts are read on a real thread, which may answer at any time.
        cx.executor().allow_parking();
        let fx = two_sessions(cx);
        fx.update(cx, |state, _w, cx| {
            state.active = Some(FIRST);
            let first = state.ensure_rich_view(cx).unwrap();
            assert_eq!(state.ensure_rich_view(cx).as_ref(), Some(&first), "kept");

            // "b" moves up into the place "a" had.
            state.projects[0].sessions.remove(0);
            assert!(state.rich_view_at(FIRST).is_none());
            let second = state.ensure_rich_view(cx).unwrap();
            assert_ne!(first, second);

            // The same session on to another conversation, as after /clear.
            state.projects[0].sessions[0].claude_session_id = Some("later".into());
            assert_ne!(state.ensure_rich_view(cx).unwrap(), second);
        });
    }

    #[gpui::test]
    fn an_unsent_message_waits_in_its_own_session(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let fx = two_sessions(cx);
        const SECOND: SessionCursor = SessionCursor {
            project_idx: 0,
            session_idx: 1,
        };
        fx.update(cx, |state, window, cx| {
            let message_box = |state: &mut AppState, at, cx: &mut Context<AppState>| {
                state.active = Some(at);
                let view = state.ensure_rich_view(cx).unwrap();
                view.read(cx).compose_bar().clone()
            };
            let unsent = |state: &mut AppState, at, cx: &mut Context<AppState>| {
                message_box(state, at, cx).read(cx).unsent()
            };
            let empty = (String::new(), 0);
            let picture = std::path::Path::new("/nowhere/loaf.png");

            message_box(state, FIRST, cx).update(cx, |b, cx| {
                b.write_for_test("How is this loaf?", picture, cx)
            });
            assert_eq!(unsent(state, SECOND, cx), empty, "not in another session");
            message_box(state, SECOND, cx)
                .update(cx, |b, cx| b.write_for_test("And this?", picture, cx));
            let first = ("How is this loaf?".to_string(), 1);
            assert_eq!(unsent(state, FIRST, cx), first, "still there");

            // Another conversation in the same session, as after /clear.
            state.projects[0].sessions[0].claude_session_id = Some("later".into());
            assert_eq!(unsent(state, FIRST, cx), first, "still there after /clear");

            message_box(state, FIRST, cx).update(cx, |b, cx| b.send_for_test(window, cx));
            assert_eq!(unsent(state, FIRST, cx), empty, "sent");
            assert_eq!(unsent(state, SECOND, cx), ("And this?".to_string(), 1));

            // A session that is gone takes its message with it.
            state.projects[0].sessions.remove(0);
            state.rich.shows = None;
            unsent(state, FIRST, cx);
            assert_eq!(state.rich.message_boxes.len(), 1);
        });
    }
}
