//! The panel of a session that another Mac is looking at (DEV-1920): this
//! Mac's half. It gathers what the panel shows, and takes the answers given
//! there through the same code as its own.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::Context;

use super::facts::{Made, PanelAnswer, PanelFacts};
use super::floor::Posts;
use super::made::{self, Asked, Opens, Row};
use crate::app_state::AppState;
use crate::decisions::DecisionState;
use crate::dispatch::server::AnswerOutcome;

/// How long what was gathered is kept once nobody looks any more.
const KEEP: Duration = Duration::from_secs(10 * 60);

impl AppState {
    /// What another Mac's panel shows of `session_id`, as far as only this
    /// Mac knows it. Asks the tools again now and then.
    pub(crate) fn watched_panel(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<PanelFacts> {
        let (at, session) = self.find_session(session_id)?;
        let project = self.projects.get(at.project_idx)?;
        let cwd = session.clone_path.as_ref().unwrap_or(&project.source_path);
        let claude_session_id = session.claude_session_id().to_string();
        let transcript = crate::transcript::expected_session_jsonl(cwd, &claude_session_id);
        let asking = Asked {
            session_id: session_id.to_string(),
            claude_session_id,
            clone: session.clone_path.clone(),
            // Read from the transcript, away from the UI thread.
            pull_requests: Vec::new(),
        };
        let now = Instant::now();
        let watched = &mut self.session_panel.watched;
        if !watched.contains_key(session_id) {
            watched.retain(|_, w| w.asked.as_ref().is_some_and(|(_, at)| *at + KEEP > now));
        }
        let answers = watched.entry(session_id.to_string()).or_default();
        if answers.ask(&asking, now) {
            let asking = asking.clone();
            cx.spawn(async move |this, cx| {
                let (asked, made) = cx
                    .background_executor()
                    .spawn(async move {
                        let made = gather(&asking, transcript);
                        (asking, made)
                    })
                    .await;
                let _ = this.update(cx, |this: &mut Self, _cx| {
                    if let Some(w) = this.session_panel.watched.get_mut(&asked.session_id) {
                        w.answered(asked, made);
                    }
                });
            })
            .detach();
        }
        let made = self.session_panel.watched.get(session_id);
        let made = made.and_then(|w| w.made.as_ref()).map(|(_, m)| m.clone());
        let claude = asking.claude_session_id;
        let plan = self.plan_of(session_id, &claude, cx);
        let (_, session) = self.find_session(session_id)?;
        Some(self.panel_facts(session, made, plan))
    }

    /// An answer given in another Mac's panel. That it may control this one
    /// was checked on the way in; here, that it is still about what
    /// `session_id` waits for.
    pub(crate) fn answer_watched_panel(
        &mut self,
        session_id: &str,
        answer: PanelAnswer,
        cx: &mut Context<Self>,
    ) -> AnswerOutcome {
        let Some((at, _)) = self.find_session(session_id) else {
            return AnswerOutcome::Gone;
        };
        match answer {
            PanelAnswer::Menu { prompt_id, option } => {
                self.pick_from_menu(at, prompt_id, option, cx)
            }
            PanelAnswer::Question { id, choice } => {
                let waits = self
                    .decisions
                    .borrow()
                    .book
                    .for_session(session_id)
                    .iter()
                    .any(|d| {
                        d.id == id && d.state == DecisionState::Open && choice < d.options.len()
                    });
                if !waits {
                    return AnswerOutcome::Stale;
                }
                // A note being typed on this Mac belongs to an answer here.
                self.answer_decision_with(&id, choice, None, cx);
                AnswerOutcome::Answered
            }
        }
    }
}

fn gather(asked: &Asked, transcript: Option<PathBuf>) -> Made {
    let named = transcript.map(|path| made::pull_requests_in(&path));
    let asked = Asked {
        pull_requests: named.unwrap_or_default(),
        ..asked.clone()
    };
    let (mut found, files) = std::thread::scope(|scope| {
        let files = scope.spawn(|| files_in(&asked));
        (made::gather(&asked), files.join().ok().flatten())
    });
    made::add_files(&mut found.rows, files);
    for_another_mac(found)
}

fn files_in(asked: &Asked) -> Option<Row> {
    let clone = asked.clone.as_deref()?;
    if !crate::git::is_git_repo(clone) {
        return None;
    }
    match crate::git::status_changes(clone) {
        Ok(files) => {
            let stats = crate::git::line_stats(clone, &files);
            made::files_changed(&files, &stats, None)
        }
        Err(e) => made::files_changed(&[], &Default::default(), Some(&e.to_string())),
    }
}

/// Without what only means something on this Mac. A desk's address names
/// this Mac's own port, and would open the other Mac's desk.
fn for_another_mac(mut found: Made) -> Made {
    for row in &mut found.rows {
        if !row.opens.as_ref().is_some_and(opens_anywhere) {
            row.opens = None;
        }
        for item in &mut row.items {
            if !item.opens.as_ref().is_some_and(opens_anywhere) {
                item.opens = None;
            }
        }
    }
    if let Posts::Known { newest, .. } = &mut found.posts {
        for post in newest {
            // The panel shows no more than this, and a post can be long.
            post.body = super::floor::short(&post.body);
        }
    }
    found
}

/// Whether something that one Mac offers to open is the same on another.
pub(crate) fn opens_anywhere(opens: &Opens) -> bool {
    matches!(opens, Opens::Url(url) if url.starts_with("https://"))
}

#[cfg(test)]
mod tests {
    use super::super::draw::PanelHost as _;
    use super::super::floor::{Post, Posts};
    use super::super::made::{pull_requests_in, Item, Opens, Row, Tone};
    use super::*;
    use crate::app_state::fixture::Fixture;
    use crate::project::Project;
    use crate::session::{Orchestration, Session, SessionStatus};
    use gpui::{AppContext as _, TestAppContext};
    use std::time::SystemTime;

    fn two_sessions(cx: &mut TestAppContext) -> Fixture {
        let mut project = Project::new("alpha".into(), "/nowhere/alpha".into());
        let now = SystemTime::now();
        project.sessions = ["a", "b"]
            .map(|id| {
                let whole = Orchestration::Full;
                let age = Duration::ZERO;
                Session::suspended_from_persisted(id.into(), id.into(), now, now, age, None, whole)
            })
            .into();
        Fixture::with_projects(vec![project], cx)
    }

    fn row(opens: Option<Opens>) -> Row {
        Row {
            label: "Desk".into(),
            value: "1 to confirm".into(),
            tone: Tone::Plain,
            opens: opens.clone(),
            items: vec![Item {
                title: "1".into(),
                value: "Open".into(),
                tone: Tone::Plain,
                note: None,
                opens,
            }],
        }
    }

    #[test]
    fn only_what_is_the_same_everywhere_can_be_opened_from_another_mac() {
        let url = |url: &str| Some(Opens::Url(url.into()));
        let pull = url("https://github.com/o/r/pull/1");
        let made = Made {
            rows: vec![
                row(pull.clone()),
                row(url("http://127.0.0.1:7341/sessions/bread")),
                row(url("file:///etc/hosts")),
                row(Some(Opens::ChangesPanel)),
            ],
            posts: Posts::Known {
                count: 1,
                newest: vec![Post {
                    id: 1,
                    kind: "Post".into(),
                    body: "bread ".repeat(500),
                }],
            },
        };
        let sent = for_another_mac(made);
        let of_items = sent.rows.iter().map(|r| r.items[0].opens.clone());
        assert_eq!(
            of_items.collect::<Vec<_>>(),
            [pull.clone(), None, None, None]
        );
        let opens: Vec<_> = sent.rows.into_iter().map(|r| r.opens).collect();
        assert_eq!(opens, [pull, None, None, None]);
        let Posts::Known { newest, .. } = sent.posts else {
            panic!()
        };
        assert!(newest[0].body.chars().count() < 100);
    }

    #[test]
    fn the_pull_requests_of_a_transcript_are_read_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let link = |n: u32| {
            format!(
                r#"{{"type":"pr-link","prNumber":{n},"prUrl":"https://github.com/o/r/pull/{n}"}}"#
            )
        };
        // One that only talks about such a record is not one.
        let quoted =
            r#"{"type":"user","message":{"content":"{\"type\":\"pr-link\"}"},"prUrl":"https://x"}"#;
        let all = [link(2), quoted.into(), link(1), link(2)].join("\n");
        std::fs::write(&path, all).unwrap();
        let named = pull_requests_in(&path);
        let named: Vec<_> = named.iter().map(|url| &url[27..]).collect();
        assert_eq!(named, ["/2", "/1"]);
        assert!(pull_requests_in(&dir.path().join("none")).is_empty());
    }

    #[gpui::test]
    fn a_question_is_answered_only_through_its_own_session(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        fx.update(cx, |state, window, cx| {
            let ask = crate::decisions::PostRequest {
                question: "Salt?".into(),
                options: vec!["Yes".into(), "No".into()],
                assumed: 0,
                unblocks: Vec::new(),
                caller_session_id: Some("a".into()),
            };
            let ask = crate::dispatch::protocol::Request::DecisionsPost(ask);
            crate::dispatch::handler::handle(ask, None, state, window, cx);
            let note = cx.new(|cx| crate::text_input::TextInput::new(cx, "half a", ""));
            state.decisions.borrow_mut().note = Some(note.clone());

            let shown = state.watched_panel("a", cx).unwrap();
            assert!(shown.ended && shown.menu.is_none());
            let id = shown.questions[0].id.clone();
            assert!(state.watched_panel("b", cx).unwrap().questions.is_empty());

            let mut answer = |state: &mut AppState, session: &str, choice| {
                let id = id.clone();
                state.answer_watched_panel(session, PanelAnswer::Question { id, choice }, cx)
            };
            assert_eq!(answer(state, "b", 1), AnswerOutcome::Stale);
            assert_eq!(answer(state, "gone", 1), AnswerOutcome::Gone);
            assert_eq!(
                answer(state, "a", 2),
                AnswerOutcome::Stale,
                "no such option"
            );
            assert_eq!(answer(state, "a", 1), AnswerOutcome::Answered);
            assert_eq!(answer(state, "a", 0), AnswerOutcome::Stale, "too late");
            let decisions = state.decisions.borrow();
            let given = decisions.book.for_session("a")[0].answer.clone().unwrap();
            assert_eq!((given.choice, given.note), (1, None));
            assert_eq!(note.read(cx).text(), "half a", "still being typed here");
        });
    }

    #[gpui::test]
    fn a_menu_that_is_not_on_screen_is_not_answered_from_afar(cx: &mut TestAppContext) {
        let fx = two_sessions(cx);
        let asked = serde_json::json!({"questions": [{"question": "Which bread?",
            "options": [{"label": "Rye"}, {"label": "Wheat"}]}]});
        fx.update(cx, |state, _w, cx| {
            let session = &mut state.projects[0].sessions[1];
            session.status = SessionStatus::AwaitingInput;
            session.attention_context = Some(crate::session::AttentionContext {
                kind: crate::session::AttentionKind::Question,
                tool_name: Some("AskUserQuestion".into()),
                tool_input_summary: None,
                message: None,
                request: None,
                menu: crate::terminal::question_menu::menu("AskUserQuestion", &asked),
                prompt_id: 5,
            });
            let menu = state.watched_panel("b", cx).unwrap().menu.unwrap();
            assert_eq!((menu.prompt_id, menu.menu.options.len()), (5, 2));
            let mut pick = |state: &mut AppState, prompt_id| {
                let answer = PanelAnswer::Menu {
                    prompt_id,
                    option: 0,
                };
                state.answer_watched_panel("b", answer, cx)
            };
            assert_eq!(pick(state, 4), AnswerOutcome::Stale);
            assert_eq!(pick(state, 5), AnswerOutcome::NotOnScreen);
            assert!(state.conversation().is_none(), "nothing is opened here");
            let session = &state.projects[0].sessions[1];
            assert_eq!(session.status, SessionStatus::AwaitingInput);
        });
    }
}
