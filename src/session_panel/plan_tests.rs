use super::*;
use gpui::{AppContext as _, TestAppContext};

const BREAD: &str = "# Bake **bread**\n\nFor Friday,\nand no later.\n\n## Steps\n\
    1. Mix the flour.\n2. Heat the oven,\n   to 220.\n  - Not the small one\n\n\
    ```sh\nbake --now\n```\n---\n## For you\n- Rye or wheat?\n";

fn bread() -> Plan {
    Plan {
        path: "/plans/bread.md".into(),
        written_at: 100,
        text: BREAD.into(),
        problem: None,
    }
}

fn texts(plan: &str) -> Vec<String> {
    lines(plan).into_iter().map(|l| l.text).collect()
}

#[test]
fn a_plan_is_read_line_by_line() {
    let found = lines(BREAD);
    let item = |marker: &str, depth| Kind::Item {
        marker: marker.into(),
        depth,
    };
    let expected = [
        (Kind::Title, "Bake **bread**"),
        (Kind::Text, "For Friday, and no later."),
        (Kind::Heading, "Steps"),
        (item("1.", 0), "Mix the flour."),
        (item("2.", 0), "Heat the oven, to 220."),
        (item("•", 1), "Not the small one"),
        (Kind::Code, "bake --now"),
        (Kind::Heading, "For you"),
        (item("•", 0), "Rye or wheat?"),
    ];
    let found: Vec<_> = found.into_iter().map(|l| (l.kind, l.text)).collect();
    let expected = expected.map(|(kind, text)| (kind, text.to_string()));
    assert_eq!(found, expected);
}

#[test]
fn a_plan_is_summed_up_by_its_steps_and_questions() {
    let of = |plan: &str| summary(&lines(plan));
    let bread = lines(BREAD);
    assert_eq!(title(&bread), "Bake bread");
    let both = "2 steps, 1 question for you";
    assert_eq!(summary(&bread).as_deref(), Some(both));
    // Numbered headings are the steps, whatever is numbered below them.
    let headed = "# P\n## 1. Mix\n1. a\n2. b\n## 2. Bake\n1. c\n## 3. Eat\n";
    assert_eq!(of(headed).as_deref(), Some("3 steps"));
    assert_eq!(of("Just bake it"), None);
    // A year or a version is no step.
    assert_eq!(of("# P\n2026 was good\n1.2 is out"), None);
}

fn said(at: u64, text: &str) -> Milestone {
    Milestone {
        id: 0,
        at: Some(at),
        what: What::Prompt(text.into()),
    }
}

/// Where a plan written at 100 stands. `messages` are oldest first.
fn after(messages: &[(u64, &str)], works: bool) -> Stage {
    let said: Vec<_> = messages.iter().rev().map(|(at, t)| said(*at, t)).collect();
    let wants = match works {
        true => WantsNow::Working {
            activity: None,
            since: 0,
        },
        false => WantsNow::default(),
    };
    stage(100, &said, &wants)
}

#[test]
fn where_a_plan_stands_is_read_from_the_conversation() {
    let ask = (90, "Plan the bread");
    let comment = "My comments on the plan in /p.md:\n\n> a\nb\n\nDon't start the plan yet.";
    let both = "My comments on the plan in /p.md:\n\n> a\nb\n\nThen:\nStart the plan";
    let started = |at| Stage::Started { at };

    assert_eq!(after(&[], false), Stage::Left, "not read yet");
    assert_eq!(after(&[ask], false), Stage::Waiting);
    assert_eq!(after(&[ask, (110, START)], false), started(110));
    assert_eq!(after(&[ask, (110, both)], true), started(110));
    assert_eq!(after(&[ask, (110, comment)], true), Stage::Commented);
    let unchanged = after(&[ask, (110, comment)], false);
    assert_eq!(unchanged, Stage::Waiting, "answered without a change");
    let old = after(&[ask, (110, "And now the cake")], false);
    assert_eq!(old, Stage::Left, "an old plan is not a new one");

    // Still started when you talk, and when Claude ticks things off in it.
    let talked = [ask, (110, START), (120, "How is it going?")];
    assert_eq!(after(&talked, false), started(110));
    assert_eq!(after(&[ask, (95, START)], false), started(95));
    // Another plan after one that was started.
    let another = [(50, START), (90, "Plan the cake")];
    assert_eq!(after(&another, false), Stage::Waiting);
    // Only talk about starting is no start.
    let talk = [ask, (110, "Start the plan tomorrow")];
    assert_eq!(after(&talk, false), Stage::Left);
}

#[test]
fn only_what_waits_for_you_is_pointed_to() {
    let messages = [said(90, "Plan the bread")];
    let idle = WantsNow::default();
    let works = WantsNow::Working {
        activity: None,
        since: 0,
    };
    let plan = bread();
    let shown = card(Some(&plan), &messages, &idle).unwrap();
    assert_eq!(shown.title, "Bake bread");
    assert_eq!(shown.summary, "Plan, 2 steps, 1 question for you");
    assert_eq!(card(Some(&plan), &messages, &works), None, "still writing");
    assert_eq!(card(None, &messages, &idle), None);
}

#[test]
fn only_new_words_count_as_a_change() {
    let marked = |before: &str, now: &str| -> Vec<String> {
        let now = lines(now);
        let which = changed(&lines(before), &now);
        let both = now.into_iter().zip(which);
        both.filter(|(_, c)| *c).map(|(l, _)| l.text).collect()
    };
    let before = "# P\n1. Mix\n2. Bake\n3. Eat";
    assert_eq!(marked(before, before), Vec::<String>::new());
    let now = "# P\n1. Mix\n2. Rest\n3. Bake\n4. Eat all";
    assert_eq!(marked(before, now), ["Rest", "Eat all"]);
}

fn typed(cx: &mut TestAppContext) -> gpui::Entity<TextInput> {
    cx.new(|cx| TextInput::new(cx, "", ""))
}

#[gpui::test]
fn comments_quote_their_lines_in_the_order_of_the_plan(cx: &mut TestAppContext) {
    let plan = bread();
    let mut draft = Draft::default();
    assert_eq!(draft.message(&plan, true).as_deref(), Some(START));
    assert_eq!(draft.message(&plan, false), None, "nothing to say");

    let input = typed(cx);
    draft.type_on(8, "Rye or wheat?", None, input.clone());
    draft.keep(" Rye ");
    draft.type_on(3, "Mix the flour.", None, input.clone());
    draft.keep("Sift it");
    draft.type_on(3, "Mix the flour.", None, input);
    draft.keep("  ");
    assert_eq!(draft.comments.len(), 2, "an empty one is none");

    let head = "My comments on the plan in /plans/bread.md:\n\n\
        > Mix the flour.\nSift it\n\n> Rye or wheat?\nRye\n\n";
    let wait = draft.message(&plan, false).unwrap();
    let rest = "Change that file only where a comment calls for it. Don't start the plan yet.";
    assert_eq!(wait, format!("{head}{rest}"));
    let start = draft.message(&plan, true).unwrap();
    assert!(start.starts_with(head) && start.ends_with(&format!("\n{START}")));
    // What it sends is what it recognises in the transcript.
    assert!(starts(&start) && !starts(&wait) && wait.starts_with(COMMENTS));
}

#[gpui::test]
fn a_comment_can_be_changed_removed_and_given_back(cx: &mut TestAppContext) {
    let plan = bread();
    let input = typed(cx);
    let mut draft = Draft::default();
    for text in ["one", "two"] {
        draft.type_on(3, "Mix the flour.", None, input.clone());
        draft.keep(text);
    }
    draft.type_on(3, "Mix the flour.", Some(0), input.clone());
    draft.keep("uno");
    let all = |d: &Draft| {
        d.comments
            .iter()
            .map(|c| c.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(all(&draft), ["uno", "two"]);
    draft.type_on(3, "Mix the flour.", Some(1), input.clone());
    draft.keep("");
    assert_eq!(all(&draft), ["uno"], "emptied is removed");

    let was = draft.clone();
    draft.went(&plan);
    assert!(draft.comments.is_empty() && draft.on_its_way());
    assert_eq!(draft.before.as_ref().unwrap().comments, 1);
    draft.type_on(8, "Rye or wheat?", None, input);
    draft.keep("written since");
    draft.give_back(was);
    assert_eq!(all(&draft), ["uno", "written since"]);
    assert!(draft.before.is_none() && !draft.on_its_way());
}

#[test]
fn a_comment_follows_its_line() {
    let comment = |ix| Comment {
        line: "Bake".into(),
        ix,
        text: String::new(),
    };
    let twice = lines("Bake\n\nMix\n\nBake");
    assert_eq!(comment(4).place(&twice), Some(0));
    assert_eq!(comment(2).place(&twice), Some(2), "its own of two");
    assert_eq!(comment(0).place(&lines("Mix\n\nRest\n\nBake")), Some(2));
    assert_eq!(comment(0).place(&lines("Mix")), None);
}

#[test]
fn a_plan_that_cannot_be_read_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plan.md");
    assert_eq!(read(&path), None, "no plan");
    std::fs::write(&path, " \n").unwrap();
    assert_eq!(read(&path), None, "being written");
    std::fs::write(&path, "Bake").unwrap();
    let plan = read(&path).unwrap();
    assert_eq!((plan.text.as_str(), plan.problem), ("Bake", None));
    assert!(plan.written_at > 1_700_000_000);

    let problem = |path: &Path| read(path).unwrap().problem.unwrap();
    std::fs::write(&path, vec![b'a'; LARGEST as usize + 1]).unwrap();
    assert!(problem(&path).contains("too large"));
    assert_eq!(problem(dir.path()), "it is not a file");
}

#[test]
fn a_session_id_names_no_other_folder() {
    assert!(file_of("66bb9430-615e").is_some());
    for id in ["", "../x", "a/b", "a.b"] {
        assert_eq!(file_of(id), None, "{id}");
    }
}

#[test]
fn no_line_is_lost_from_a_plan_with_everything() {
    let plan = "Intro\n* star\n+ plus\n10) ten\n| a | b |\n#hashtag\n**bold**";
    // A line right below an item belongs to it.
    let all = [
        "Intro",
        "star",
        "plus",
        "ten",
        "| a | b |",
        "#hashtag **bold**",
    ];
    assert_eq!(texts(plan), all);
}
