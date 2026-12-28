use super::*;
use crate::rich::conversation::Conversation;
use crate::settings::AgentKind;
use crate::transcript::{LineFeeds, TranscriptEvent};
use serde_json::{json, Value};

/// 2026-12-28, 10:00 UTC.
const TEN: u64 = 1_798_452_000;

fn stamp(minute: u64) -> String {
    format!("2026-12-28T10:{minute:02}:00.000Z")
}

fn you(minute: u64, text: &str) -> Value {
    json!({"type": "user", "timestamp": stamp(minute), "message": {"role": "user", "content": text}})
}

fn says(minute: u64, text: &str) -> Value {
    json!({"type": "assistant", "timestamp": stamp(minute),
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
}

/// A call and what came back.
fn call(minute: u64, id: &str, name: &str, input: Value, output: &str, error: bool) -> [Value; 2] {
    [
        json!({"type": "assistant", "timestamp": stamp(minute), "message": {"role": "assistant",
            "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}}),
        json!({"type": "user", "timestamp": stamp(minute + 1), "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": id, "content": output,
                "is_error": error}]}}),
    ]
}

fn bash(minute: u64, id: &str, command: &str, output: &str) -> [Value; 2] {
    call(
        minute,
        id,
        "Bash",
        json!({ "command": command }),
        output,
        false,
    )
}

fn read(lines: &[Value]) -> Conversation {
    let mut feeds = LineFeeds::new(AgentKind::Claude);
    let mut conversation = Conversation::new(Default::default());
    for line in lines {
        for event in feeds.apply("", &line.to_string(), None) {
            match event {
                TranscriptEvent::Rich(event) => conversation.apply_event(event),
                TranscriptEvent::UserPrompt(prompt) => conversation.push_user_prompt(prompt),
                TranscriptEvent::At(at) => conversation.set_clock(at),
                TranscriptEvent::Vitals(_) => {}
            }
        }
    }
    conversation
}

fn whats(lines: &[Value]) -> Vec<What> {
    let found = read(lines).milestones();
    found.iter().map(|m| m.what.clone()).collect()
}

fn asked(text: &str) -> What {
    What::Question {
        text: text.into(),
        answer: None,
    }
}

fn subjects(script: &str) -> Vec<Option<String>> {
    commits(script)
}

fn one(subject: &str) -> Vec<Option<String>> {
    vec![Some(subject.to_string())]
}

const FLOOR: &str = "[From the Floor, the agents' message board. Not from the user.]\n#7 bread: \"The oven is hot\"";

#[test]
fn the_newest_is_first_each_with_its_own_time() {
    let mut lines = vec![you(0, "Bake bread")];
    lines.extend(bash(5, "c", "git commit -qm 'Add yeast'", ""));
    let mut untimed = you(9, "And butter");
    untimed.as_object_mut().unwrap().remove("timestamp");
    // A time inside the line is not the line's own.
    untimed["quoted"] = json!({"timestamp": stamp(1)});
    lines.push(untimed);
    let found = read(&lines).milestones();
    let found: Vec<_> = found.iter().map(|m| (m.at, m.what.clone())).collect();
    assert_eq!(
        found,
        [
            (None, What::Prompt("And butter".into())),
            (Some(TEN + 300), What::Commit(Some("Add yeast".into()))),
            (Some(TEN), What::Prompt("Bake bread".into())),
        ]
    );
}

#[test]
fn ordinary_calls_and_quiet_notices_are_not_listed() {
    let mut lines = vec![you(0, "Bake bread")];
    lines.extend(bash(1, "a", "ls -la", "flour"));
    lines.extend(call(
        2,
        "b",
        "Read",
        json!({"file_path": "/x"}),
        "12 passed, 0 failed",
        false,
    ));
    lines.push(you(3, FLOOR));
    lines.push(says(3, "Nothing here concerns this work."));
    assert_eq!(whats(&lines), [What::Prompt("Bake bread".into())]);

    lines.push(you(4, FLOOR));
    lines.extend(call(
        5,
        "c",
        "Write",
        json!({"file_path": "/x", "content": ""}),
        "ok",
        false,
    ));
    assert_eq!(
        whats(&lines)[0],
        What::Floor("#7 bread: \"The oven is hot\"".into())
    );
    assert_eq!(whats(&lines).len(), 2, "only the one that led to something");

    // Nobody can tell what came of one that arrives during other work.
    lines.push(
        json!({"type": "attachment", "timestamp": stamp(7), "attachment": {
        "type": "queued_command", "prompt": FLOOR, "origin": {"kind": "human"}}}),
    );
    let read = read(&lines);
    assert_eq!(read.document.floor_came().last(), Some(&Came::DuringWork));
    assert_eq!(read.milestones().len(), 2, "nor one during other work");
}

#[test]
fn a_subagents_commit_and_an_interruption_are_not_listed() {
    let mut feeds = LineFeeds::new(AgentKind::Claude);
    let mut conversation = Conversation::new(Default::default());
    for line in bash(1, "a", "git commit -m x", "") {
        for event in feeds.apply("agent-a1.jsonl", &line.to_string(), None) {
            if let TranscriptEvent::Rich(event) = event {
                conversation.apply_event(event);
            }
        }
    }
    assert!(conversation.document.block_count() > 0);
    assert!(conversation.milestones().is_empty());
    for stopped in [
        "[Request interrupted by user]",
        "[Request interrupted by user for tool use]",
    ] {
        assert_eq!(whats(&[you(0, stopped)]), []);
    }
}

#[test]
fn a_question_is_listed_with_the_answer_it_got() {
    let input = json!({"questions": [{"question": "Which bread?"}, {"question": "Salt?"}]});
    let result =
        "Your questions have been answered: \"Which bread?\"=\"Rye\". You can now continue.";
    let lines = call(1, "q", "AskUserQuestion", input, result, false);
    let rye = What::Question {
        text: "Which bread?".into(),
        answer: Some("Rye".into()),
    };
    assert_eq!(whats(&lines), [asked("Salt?"), rye]);
    assert_eq!(whats(&lines[..1]).len(), 2, "also before it is answered");
}

#[test]
fn the_question_a_reply_ends_with_is_listed_once_until_you_answer() {
    let lines = [
        you(0, "Bake bread"),
        says(1, "Is it hot? I'll look."),
        says(2, "It is.\n\nShall I put it in?"),
        you(3, FLOOR),
        says(4, "Nothing for me.\n\nShall I put it in?"),
        you(5, "yes"),
        says(6, "Done.\n\nShall I put it in?"),
    ];
    let question = asked("Shall I put it in?");
    let bake = What::Prompt("Bake bread".into());
    assert_eq!(whats(&lines[..5]), [question.clone(), bake.clone()]);
    let yes = What::Prompt("yes".into());
    assert_eq!(whats(&lines), [question.clone(), yes, question, bake]);

    // Also when that turn did something, so that its reply is shown.
    let mut lines = lines[..4].to_vec();
    lines.extend(bash(4, "a", "ls", "flour"));
    lines.push(says(5, "Looked.\n\nShall I put it in?"));
    let found = whats(&lines);
    let asks = found.iter().filter(|w| **w == asked("Shall I put it in?"));
    assert_eq!(asks.count(), 1);

    lines.push(says(6, "Merging that waits for you."));
    assert_eq!(whats(&lines), found, "waits for you, but asks nothing");
}

#[test]
fn a_session_someone_else_started_begins_with_its_brief() {
    let from = |minute, text: &str| {
        let mut line = you(minute, text);
        line["origin"] = json!({"kind": "peer", "name": "baker"});
        line
    };
    let lines = [
        from(0, "Bake bread"),
        from(1, "Hurry"),
        you(2, "Take your time"),
    ];
    let expected = [
        What::Prompt("Take your time".into()),
        What::Brief("Bake bread".into()),
    ];
    assert_eq!(whats(&lines), expected);
}

#[test]
fn a_commit_is_named_by_its_first_line_however_it_is_written() {
    for script in [
        "git commit -m 'Add yeast'",
        "git add -A && git commit -qam \"Add yeast\" -m 'More words'",
        "cd /x; GIT_EDITOR=true git -C /x -c a.b=c commit -S --message='Add yeast'",
        "if true; then git commit -q -F - <<'E'\n\nAdd yeast\n\nIt's \"needed\"\nE\nfi",
        "git commit -m \"$(cat <<'EOF'\nAdd yeast\n\nIt's \"needed\"; git commit -m no\nEOF\n)\" && git push",
        "# it's done, git commit -m no\ngit commit \\\n  -m Add\\ yeast",
    ] {
        assert_eq!(subjects(script), one("Add yeast"), "{script}");
    }
    assert_eq!(
        subjects("git commit -F msg.txt; git commit -m \"$M\""),
        [None, None]
    );
}

#[test]
fn text_about_a_commit_is_not_one() {
    for script in [
        "echo 'git commit -m x'",
        "echo \"a; git commit -m x\"",
        "cat > s.sh <<E\ngit commit -m x\nE\nls",
        "# git commit -m x",
        "git log --grep commit; git commit-tree abc -m x",
        "git commit --amend --no-edit; git commit --dry-run -m x",
        "grep -n git commit",
        "git",
        "git commit -m x' \"$(cat <<",
    ] {
        let found = subjects(script);
        let broken = script.ends_with("<<");
        assert!(broken || found.is_empty(), "{script}: {found:?}");
    }
}

#[test]
fn a_commit_that_did_not_happen_is_not_listed() {
    let git = json!({"command": "git commit -m x"});
    let running = &call(1, "a", "Bash", git.clone(), "", false)[..1];
    assert_eq!(whats(running), [], "not finished");
    assert_eq!(whats(&call(1, "a", "Bash", git.clone(), "", true)), []);
    let clean = "nothing to commit, working tree clean";
    assert_eq!(whats(&call(1, "a", "Bash", git, clean, false)), []);
}

#[test]
fn test_runs_are_read_from_what_the_runners_print() {
    for (output, passed, failed) in [
        (
            "test result: ok. 14 passed; 0 failed; 1 ignored\ntest result: ok. 2 passed; 0 failed",
            16,
            0,
        ),
        (
            "  Tests:    2 failed, 1,204 passed (3000 assertions)",
            1204,
            2,
        ),
        ("Tests:       1 failed, 4 passed, 5 total", 4, 1),
        ("      Tests  5 passed (5)", 5, 0),
        ("===== 1 failed, 7 passed in 0.12s =====", 7, 1),
        (" 12 pass\n 1 fail\n 30 expect() calls", 12, 1),
    ] {
        assert_eq!(
            tests(output),
            Some(What::Tests { passed, failed }),
            "{output}"
        );
    }
    for output in [
        "test result: ok. 0 passed; 0 failed; 9 filtered out",
        "3 failed attempts to sign in",
        "it says 4 passed here",
        "",
    ] {
        assert_eq!(tests(output), None, "{output}");
    }
}

#[test]
fn test_runs_with_nothing_in_between_are_one() {
    let mut lines = Vec::new();
    for (at, output) in [(0, "1 passed, 2 failed"), (2, "3 passed, 0 failed")] {
        lines.extend(bash(at, &format!("t{at}"), "make test", output));
    }
    lines.push(you(5, "Again"));
    lines.extend(bash(6, "t6", "make test", "3 passed, 0 failed"));
    let tests = What::Tests {
        passed: 3,
        failed: 0,
    };
    let again = What::Prompt("Again".into());
    assert_eq!(whats(&lines), [tests.clone(), again, tests]);
}

#[test]
fn they_are_looked_for_again_only_when_something_is_added() {
    let mut conversation = read(&[you(0, "Bake bread")]);
    let first = conversation.milestones();
    assert!(std::sync::Arc::ptr_eq(&first, &conversation.milestones()));
    conversation.push_user_prompt("And butter".into());
    assert_eq!(conversation.milestones().len(), 2);
}

#[test]
fn text_shown_as_one_piece_is_drawn_by_its_first_block() {
    let mut lines = vec![you(0, "Bake bread")];
    lines.extend(bash(1, "a", "ls", ""));
    lines.extend(bash(2, "b", "git commit -qm x", ""));
    lines.extend([says(3, "One."), says(4, "Two.")]);
    let document = read(&lines).document;
    let drawn: Vec<_> = (0..5).map(|ix| document.drawn_at(ix)).collect();
    assert_eq!(drawn, [0, 1, 2, 3, 3]);
}

/// The real conversations on this Mac: `MILESTONES=<transcript> cargo test
/// real_transcript -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_transcript() {
    let path = std::env::var("MILESTONES").unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    let lines = text.lines().filter_map(|l| serde_json::from_str(l).ok());
    let conversation = read(&lines.collect::<Vec<Value>>());
    let start = std::time::Instant::now();
    let found = conversation.milestones();
    let took = start.elapsed();
    for m in found.iter() {
        let line = format!("{:?} {:?}", m.at, m.what).replace("\\n", " ");
        println!("{}", line.chars().take(150).collect::<String>());
    }
    let blocks = conversation.document.block_count();
    println!("{} of {blocks} blocks in {took:?}", found.len());
}
