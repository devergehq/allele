//! Finished work folds into one line (DEV-2048).
//!
//! What stands between a message and the reply to it (calls, notes, thoughts)
//! is worth seeing while it happens, and rarely after.

use std::collections::BTreeSet;

use super::document::{Block, BlockId, BlockKind, RichDocument};
use crate::stream::Said;

/// One stretch of finished work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worked {
    /// The first block after it.
    pub end: BlockId,
    /// Seconds, when both ends say when they were.
    pub took: Option<u64>,
    pub calls: usize,
    pub notes: usize,
    pub files: usize,
    pub failed: usize,
}

impl Worked {
    /// What it says on the line, apart from failures.
    pub fn line(&self) -> String {
        let count = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
        };
        let worked = match self.took {
            Some(secs) => format!("Worked {}", crate::catch_up::facts::duration_short(secs)),
            None => "Worked".to_string(),
        };
        let parts = [
            Some(worked),
            count(self.calls, "call", "calls"),
            count(self.notes, "note", "notes"),
            count(self.files, "file changed", "files changed"),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Whether a block is work, and not something to keep in sight.
fn folds(document: &RichDocument, block: &Block) -> bool {
    match &block.kind {
        BlockKind::Thinking { .. } | BlockKind::Diff { .. } => true,
        BlockKind::Text { .. } => {
            block.parent_agent_id.is_some() || document.said(block.id) == Said::Note
        }
        BlockKind::ToolCall {
            tool_name,
            input_full,
            result,
            ..
        } => {
            let pictures = result.as_ref().map(|r| r.output.pictures.len());
            // What you were sent, asked and answered.
            pictures.unwrap_or_default() == 0
                && super::sent_files::sending(tool_name, input_full).is_none()
                && !matches!(tool_name.as_str(), "AskUserQuestion" | "ExitPlanMode")
        }
        _ => false,
    }
}

/// The stretches of work that end with the reply `reply`, each by its first
/// block.
pub fn before(document: &RichDocument, reply: BlockId) -> Vec<(BlockId, Worked)> {
    let Some(end) = document.index_of(reply) else {
        return Vec::new();
    };
    let blocks = &document.blocks()[..end];
    let is_reply = |b: &Block| {
        matches!(b.kind, BlockKind::Text { .. })
            && b.parent_agent_id.is_none()
            && document.said(b.id) == Said::Reply
    };
    let from = blocks.iter().rposition(is_reply).map_or(0, |ix| ix + 1);
    let mut found = Vec::new();
    let mut started = None;
    let mut run: Vec<&Block> = Vec::new();
    for block in &document.blocks()[from..=end] {
        if block.id != reply && (document.is_left_out(block.id) || folds(document, block)) {
            run.push(block);
            continue;
        }
        let at = document.when(block.id);
        let took = at
            .zip(started)
            .map(|(end, start)| end.saturating_sub(start));
        found.extend(summed(document, &run, block.id, took));
        run.clear();
        started = at;
    }
    found
}

fn summed(
    document: &RichDocument,
    run: &[&Block],
    end: BlockId,
    took: Option<u64>,
) -> Option<(BlockId, Worked)> {
    let seen = || run.iter().filter(|b| !document.is_left_out(b.id));
    let start = seen().next()?.id;
    // One card is one line already.
    if seen().count() < 2 {
        return None;
    }
    let mut worked = Worked {
        end,
        took,
        calls: 0,
        notes: 0,
        files: 0,
        failed: 0,
    };
    let mut files: BTreeSet<&str> = BTreeSet::new();
    for block in seen() {
        let result = match &block.kind {
            BlockKind::ToolCall {
                tool_name,
                input_full,
                result,
                ..
            } => {
                let file = input_full.get("file_path").and_then(|v| v.as_str());
                let edits = super::tool_rail::classify_tool(tool_name).is_prominent();
                files.extend(file.filter(|_| edits));
                files.extend(document.written_by(block.id));
                result
            }
            BlockKind::Diff {
                file_path, result, ..
            } => {
                files.insert(file_path);
                result
            }
            BlockKind::Text { .. } => {
                worked.notes += 1;
                continue;
            }
            _ => continue,
        };
        worked.calls += 1;
        worked.failed += usize::from(result.as_ref().is_some_and(|r| r.is_error));
    }
    worked.files = files.len();
    Some((start, worked))
}

#[cfg(test)]
mod tests {
    use gpui::{px, size, Entity, ListOffset, Modifiers, TestAppContext, VisualTestContext};

    use super::Worked;
    use crate::rich::document::BlockId;
    use crate::rich::{Conversation, RichView};
    use crate::stream::{Prompt, RichEvent, Said, Sender};
    use crate::transcript::TranscriptEvent;

    enum Then {
        You(u64),
        Note,
        Ran(&'static str, bool),
        Pictures,
        Reply(u64),
    }
    use Then::*;
    use TranscriptEvent::Rich;

    fn events(all: Vec<Then>) -> Vec<TranscriptEvent> {
        let mut made = Vec::new();
        let said = |text: &str, said| RichEvent::TextBlock {
            text: text.into(),
            said,
            parent_agent_id: None,
        };
        for (n, then) in all.into_iter().enumerate() {
            let call = |name: &str, input| RichEvent::ToolUse {
                tool_use_id: n.to_string(),
                tool_name: name.into(),
                input,
                parent_agent_id: None,
            };
            match then {
                You(at) => made.push(TranscriptEvent::UserPrompt(Prompt {
                    at: Some(at),
                    ..Prompt::from("bake")
                })),
                Note => made.push(Rich(said("I'll knead.", Said::Note))),
                Ran(command, is_error) => {
                    let input = serde_json::json!({ "command": command });
                    made.push(Rich(call("Bash", input)));
                    made.push(Rich(RichEvent::ToolResult {
                        tool_use_id: n.to_string(),
                        output: "crumbs".into(),
                        is_error,
                        parent_agent_id: None,
                    }));
                }
                Pictures => {
                    let input = serde_json::json!({ "files": ["loaf.png"] });
                    made.push(Rich(call("SendUserFile", input)));
                }
                Reply(at) => {
                    made.push(TranscriptEvent::At(Some(at)));
                    made.push(Rich(said("It is baked.", Said::Reply)));
                }
            }
        }
        made
    }

    fn told(all: Vec<Then>) -> Conversation {
        let mut conversation = Conversation::new(Default::default());
        conversation.add(events(all));
        conversation
    }

    fn work(conversation: &Conversation) -> Vec<(BlockId, Worked)> {
        let mut found: Vec<_> = conversation
            .document
            .blocks()
            .iter()
            .filter_map(|b| conversation.document.worked_at(b.id))
            .map(|(start, worked)| (start, worked.clone()))
            .collect();
        found.dedup();
        found
    }

    #[test]
    fn finished_work_is_summed_up() {
        let c = told(vec![
            You(1000),
            Note,
            Ran("sed -i '' 's/rye/wheat/' src/loaf.rs", false),
            Ran("echo x >> src/loaf.rs; echo y > oven.md", false),
            Ran("cat nowhere", true),
            Reply(1720),
        ]);
        let work = work(&c);
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].0, 1);
        assert_eq!(work[0].1.failed, 1);
        let line = work[0].1.line();
        assert_eq!(line, "Worked 12m · 3 calls · 1 note · 2 files changed");
    }

    #[test]
    fn what_goes_on_is_not_folded() {
        let c = told(vec![You(0), Note, Ran("ls", false), Note]);
        assert!(work(&c).is_empty());
        let c = told(vec![
            You(0),
            Note,
            Ran("ls", false),
            Reply(9),
            Ran("ls", false),
            Note,
        ]);
        assert_eq!(work(&c).len(), 1, "only what the reply ended");
    }

    #[test]
    fn what_you_were_sent_and_what_you_said_stay() {
        let c = told(vec![
            You(0),
            Note,
            Ran("ls", false),
            Pictures,
            Note,
            Ran("ls", false),
            You(60),
            Ran("ls", false),
            Reply(120),
        ]);
        let folded: Vec<_> = c
            .document
            .blocks()
            .iter()
            .map(|b| c.document.worked_at(b.id).map(|(start, _)| start))
            .collect();
        // One call alone is one line already.
        let expected = [
            None,
            Some(1),
            Some(1),
            None,
            Some(4),
            Some(4),
            None,
            None,
            None,
        ];
        assert_eq!(folded, expected);
    }

    fn window(cx: &mut TestAppContext) -> (Entity<RichView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = crate::settings::AgentKind::Claude;
            RichView::new(cx, "s".into(), 13.0, Default::default(), kind)
        });
        cx.simulate_resize(size(px(700.0), px(500.0)));
        (view, cx)
    }

    fn tell(view: &Entity<RichView>, all: Vec<Then>, cx: &mut VisualTestContext) {
        view.update(cx, |view, cx| {
            for event in events(all) {
                view.add(event, cx);
            }
        });
        cx.run_until_parked();
    }

    fn is_closed(view: &Entity<RichView>, id: BlockId, cx: &mut VisualTestContext) -> bool {
        cx.read(|cx| view.read(cx).closed_work(id).is_some())
    }

    #[gpui::test]
    fn a_click_opens_and_closes_it_and_a_jump_opens_it(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        tell(
            &view,
            vec![You(0), Note, Ran("ls", true), Note, Reply(60)],
            cx,
        );
        assert!(is_closed(&view, 2, cx));
        for closed in [false, true] {
            let at = cx.debug_bounds("worked-1").unwrap();
            cx.simulate_click(at.center(), Modifiers::default());
            cx.run_until_parked();
            assert_eq!(is_closed(&view, 2, cx), closed);
        }
        view.update(cx, |view, cx| view.show_block(2, cx));
        assert!(!is_closed(&view, 2, cx), "opened by going there");
    }

    #[gpui::test]
    fn work_you_are_reading_does_not_fold_away(cx: &mut TestAppContext) {
        for (reads, folds) in [(true, false), (false, true)] {
            let (view, cx) = window(cx);
            let mut all = vec![You(0)];
            all.extend((0..40).flat_map(|_| [Note, Ran("ls", true)]));
            tell(&view, all, cx);
            if reads {
                view.update(cx, |view, cx| {
                    view.list_state().scroll_to(ListOffset {
                        item_ix: 20,
                        offset_in_item: px(0.0),
                    });
                    cx.notify();
                });
                cx.run_until_parked();
            }
            tell(&view, vec![Reply(60)], cx);
            assert_eq!(is_closed(&view, 20, cx), folds);
            let top = cx.read(|cx| view.read(cx).list_state().logical_scroll_top().item_ix);
            assert!(!reads || top == 20);
        }
    }

    #[test]
    fn a_message_of_another_session_ends_a_stretch_too() {
        let mut c = told(vec![You(0), Note, Ran("ls", false)]);
        c.push_user_prompt(Prompt {
            sender: Sender::Session(None),
            at: Some(180),
            ..Prompt::from("flour is here")
        });
        c.add(events(vec![Reply(200)]));
        assert_eq!(work(&c)[0].1.took, Some(180));
    }
}
