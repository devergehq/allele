//! Finding the web addresses and files a text names, so a click can open them
//! (DEV-1942). Only the shape is looked at here, on every draw; whether a file
//! exists, and where it may open, is decided at the click.

use std::ops::Range;
use std::rc::Rc;

use gpui::*;

use super::markdown::LinkSink;
use super::rich_view::{RichView, RichViewEvent};
use super::selection;
use crate::terminal::parse_line_col_suffix;
use crate::terminal::path_decor::{is_truncated, row_tokens, url_ranges};
use crate::theme::{theme, with_alpha};

/// Endings that make a name without a folder a file, and not a web site, a
/// version or an abbreviation.
const FILE_ENDINGS: &[&str] = &[
    "bash", "bmp", "c", "cc", "conf", "cpp", "cs", "css", "csv", "diff", "ex", "exs", "gif", "go",
    "gql", "graphql", "h", "heic", "hpp", "html", "ini", "java", "jpeg", "jpg", "js", "json",
    "jsonl", "jsx", "kt", "lock", "log", "lua", "m", "md", "mdx", "mjs", "patch", "pdf", "pen",
    "php", "plist", "png", "py", "rb", "rs", "scss", "sh", "sql", "svg", "swift", "tiff", "toml",
    "ts", "tsv", "tsx", "txt", "vue", "wasm", "webp", "xml", "yaml", "yml", "zsh",
];

pub(super) type Found = Vec<(Range<usize>, SharedString)>;

/// The addresses and files in `text`, in order, each with what to open. `code`
/// is where the text is set as code.
pub(super) fn find(text: &str, files: bool, code: &[Range<usize>]) -> Found {
    if !text.contains(['/', '.']) {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut at: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    at.push(text.len());

    let urls = url_ranges(&chars);
    let mut found: Found = urls
        .iter()
        .map(|url| {
            let bytes = at[url.start]..at[url.end];
            (bytes.clone(), text[bytes].to_string().into())
        })
        .collect();
    if files {
        for (bytes, target) in with_spaces(text, code) {
            if !overlaps(&found, &bytes) {
                found.push((bytes, target));
            }
        }
        for token in row_tokens(&chars) {
            if overlaps(&found, &(at[token.raw_start]..at[token.raw_end + 1])) {
                continue;
            }
            // "@src/main.rs" is how a message names a file.
            let start = token.start + usize::from(chars[token.start] == '@');
            let bytes = at[start]..at[token.end + 1];
            if let Some(target) = file(&text[bytes.clone()]) {
                found.push((bytes, target.into()));
            }
        }
        found.sort_by_key(|(range, _)| range.start);
    }
    found
}

fn overlaps(found: &Found, bytes: &Range<usize>) -> bool {
    let mut all = found.iter();
    all.any(|(at, _)| at.start < bytes.end && bytes.start < at.end)
}

/// The files whose path has a space in it (DEV-2196). Only quotes and code say
/// where such a path begins and ends.
fn with_spaces(text: &str, code: &[Range<usize>]) -> Found {
    let mut found = Found::new();
    if !text.contains(' ') || !text.contains('/') {
        return found;
    }
    let mut add = |bytes: Range<usize>, rooted: bool| {
        let target = spaced_file(&text[bytes.clone()], rooted);
        found.extend(target.map(|target| (bytes, target.into())));
    };
    for bytes in code {
        add(bytes.clone(), true);
    }
    let mut before = None;
    for (at, c) in text.char_indices() {
        let opens = !before.replace(c).is_some_and(char::is_alphanumeric);
        let close = match c {
            '"' | '\'' | '`' => c,
            '“' => '”',
            '‘' => '’',
            _ => continue,
        };
        if opens {
            let from = at + c.len_utf8();
            let end = text[from..].find([close, '\n']).map(|len| from + len);
            if let Some(end) = end.filter(|end| text[*end..].starts_with(close)) {
                add(from..end, c == '`');
            }
        }
    }
    found
}

/// The file that all of `text` names, when it has a space in it. In code it
/// has to be `rooted`: what else has a space there is mostly a command.
fn spaced_file(text: &str, rooted: bool) -> Option<String> {
    let (path, line) = parse_line_col_suffix(text);
    let known = |c: char| c.is_alphanumeric() || "/._-~+@ ()&,'".contains(c);
    if !path.contains(' ') || path.trim() != path || is_truncated(path) || path.contains("//") {
        return None;
    }
    let from_root = path.starts_with('/') || path.starts_with("~/");
    // "see docs/a.md" is words before a path.
    let (first, _) = path.split_once('/')?;
    if !path.chars().all(known) || (rooted && !from_root) || first.contains(' ') {
        return None;
    }
    let (_, ending) = path.rsplit('/').next()?.rsplit_once('.')?;
    let is_ending = |e: &str| {
        (1..=8).contains(&e.len())
            && e.chars().all(char::is_alphanumeric)
            && e.chars().any(|c| c.is_ascii_alphabetic())
    };
    // "/bin/cat a.md", "run.sh docs/a.md" and "/x/go -v ./a.md" are commands.
    let (program, rest) = path.split_once(' ')?;
    let names_a_file = |word: &str| {
        let ending = word.trim_end_matches(',').rsplit_once('.');
        ending.is_some_and(|(_, ending)| FILE_ENDINGS.contains(&ending))
    };
    let is_argument = |word: &str| word.len() > 1 && word.starts_with(['-', '/', '~', '.']);
    let mut words: Vec<&str> = path.split(' ').collect();
    words.pop();
    if !is_ending(ending)
        || program
            .split('/')
            .any(|folder| matches!(folder, "bin" | ".bin"))
        || rest.split(' ').any(is_argument)
        || words.into_iter().any(names_a_file)
    {
        return None;
    }
    Some(match line {
        Some((line, _)) => format!("{path}:{line}"),
        None => path.to_string(),
    })
}

/// The file that `token` names, as `path` or `path:line`.
fn file(token: &str) -> Option<String> {
    let (path, line) = parse_line_col_suffix(token);
    let plain = |c: char| c.is_alphanumeric() || "/._-~+@".contains(c);
    if is_truncated(path) || path.contains("//") || !path.chars().all(plain) {
        return None;
    }
    let rooted = ["/", "~/", "./", "../"]
        .iter()
        .find_map(|root| path.strip_prefix(root));
    let name = path.rsplit('/').next()?;
    let ending = name
        .rsplit_once('.')
        .map(|(_, ending)| ending)
        .filter(|e| e.len() <= 8 && e.chars().any(|c| c.is_ascii_alphabetic()));
    let is_file = match rooted {
        // "/compact" is a command.
        Some(rest) if path.starts_with('/') => rest.contains('/') || ending.is_some(),
        Some(rest) => rest.chars().any(char::is_alphanumeric),
        // "and/or" is not a path.
        None if path.contains('/') => ending.is_some(),
        None => ending.is_some_and(|e| FILE_ENDINGS.contains(&e) && name.len() > e.len() + 1),
    };
    is_file.then(|| match line {
        Some((line, _)) => format!("{path}:{line}"),
        None => path.to_string(),
    })
}

/// What a click on a link in the conversation does.
pub(super) fn sink(cx: &mut Context<RichView>) -> LinkSink {
    let view = cx.entity().downgrade();
    Rc::new(move |url, _window, cx| {
        let url = url.to_string();
        let _ = view.update(cx, |this, cx| {
            // A drag that ends on the link it began on selects it.
            if !this.selection.any() {
                cx.emit(RichViewEvent::OpenLink { url });
            }
        });
    })
}

/// `text` in the style around it, with its links underlined and live. `id` is
/// unique in the conversation.
pub(super) fn text(id: String, text: String, cx: &mut Context<RichView>) -> AnyElement {
    let found = find(&text, true, &[]);
    if found.is_empty() {
        return selection::text(text);
    }
    let line = HighlightStyle {
        underline: Some(UnderlineStyle {
            color: Some(with_alpha(theme().accent, 0.7)),
            thickness: px(1.0),
            wavy: false,
        }),
        ..Default::default()
    };
    let lines: Vec<_> = found.iter().map(|(at, _)| (at.clone(), line)).collect();
    let text = SharedString::from(text);
    let styled = StyledText::new(text.clone()).with_highlights(lines);
    live(ElementId::Name(id.into()), text, styled, found, sink(cx))
}

/// `label` as a link to the file at `path`. Whatever a click on what is around
/// it does, a click on the link does not.
pub(super) fn to_file(
    id: String,
    label: String,
    path: String,
    cx: &mut Context<RichView>,
) -> AnyElement {
    let sink = sink(cx);
    let target = SharedString::from(path.clone());
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(|| "link-to-file".into())
        .min_w_0()
        .truncate()
        .cursor_pointer()
        .underline()
        .text_decoration_color(with_alpha(theme().accent, 0.7))
        .child(selection::text(label))
        .tooltip(move |_window, cx| {
            let text = target.clone();
            cx.new(|_| crate::SimpleTooltip { text }).into()
        })
        .on_click(move |_event, window, cx| {
            cx.stop_propagation();
            sink(&path, window, cx);
        })
        .into_any_element()
}

/// `styled` with `links` to click, each showing on hover where it goes.
pub(super) fn live(
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    links: Found,
    sink: LinkSink,
) -> AnyElement {
    let layout = styled.layout().clone();
    let (ranges, targets): (Vec<_>, Vec<_>) = links.into_iter().unzip();
    let targets = Rc::new(targets);
    let shown = targets.clone();
    let tip_ranges = ranges.clone();
    let live = InteractiveText::new(id, styled)
        .on_click(ranges, move |at, window, cx| {
            if let Some(target) = targets.get(at) {
                sink(target, window, cx);
            }
        })
        .tooltip(move |at, _window, cx| {
            let text = link_at(&tip_ranges, &shown, at)?;
            Some(cx.new(|_| crate::SimpleTooltip { text }).into())
        })
        .into_any_element();
    selection::around(text, layout, live)
}

/// The destination of the link covering byte `at`, if any.
pub(super) fn link_at(
    ranges: &[Range<usize>],
    targets: &[SharedString],
    at: usize,
) -> Option<SharedString> {
    let link = ranges.iter().position(|range| range.contains(&at))?;
    targets.get(link).cloned()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's own `test` would come with it.
    use super::find;

    fn targets(text: &str) -> Vec<String> {
        let found = find(text, true, &[]);
        found.into_iter().map(|(_, to)| to.to_string()).collect()
    }

    #[test]
    fn addresses_end_where_the_sentence_goes_on() {
        let text = "é See https://a.b/pull/393. Or (http://x.y/z?q=1), `https://c.d`";
        assert_eq!(
            targets(text),
            ["https://a.b/pull/393", "http://x.y/z?q=1", "https://c.d"]
        );
        let (at, to) = find(text, false, &[]).remove(0);
        assert_eq!(&text[at], to.as_ref());
    }

    #[test]
    fn files_are_found_with_their_line() {
        let text = "Update(src/a.rs) and `src/b.rs:12:5`, main.rs:3 @docs/x.md ~/.zshrc /etc/hosts";
        assert_eq!(
            targets(text),
            [
                "src/a.rs",
                "src/b.rs:12",
                "main.rs:3",
                "docs/x.md",
                "~/.zshrc",
                "/etc/hosts"
            ]
        );
    }

    #[test]
    fn quotes_hold_a_path_with_spaces_together() {
        for (text, wanted) in [
            (r#"Open "docs/My Notes/a.md" now"#, "docs/My Notes/a.md"),
            ("in 'src/My App/main.rs:12:3'.", "src/My App/main.rs:12"),
            ("é “~/My Docs (old)/b, c.pdf”", "~/My Docs (old)/b, c.pdf"),
            ("`/Users/me/My Docs/a.md`", "/Users/me/My Docs/a.md"),
        ] {
            assert_eq!(targets(text), [wanted], "{text}");
        }
        let text = r#"é "docs/My Notes/a.md""#;
        let (at, _) = find(text, true, &[]).remove(0);
        assert_eq!(&text[at], "docs/My Notes/a.md");
    }

    #[test]
    fn code_holds_a_path_with_spaces_together() {
        let text = "See /Users/me/My Docs/a.md:7 and src/b.rs";
        let code = 4..28;
        assert_eq!(&text[code.clone()], "/Users/me/My Docs/a.md:7");
        let found = find(text, true, &[code]);
        let to: Vec<_> = found.iter().map(|(_, to)| to.as_ref()).collect();
        assert_eq!(to, ["/Users/me/My Docs/a.md:7", "src/b.rs"]);
    }

    #[test]
    fn a_command_is_not_a_path_with_spaces() {
        for (command, wanted) in [
            ("/usr/bin/cat src/a.md", vec!["/usr/bin/cat", "src/a.md"]),
            ("cat src/a.md", vec!["src/a.md"]),
            ("/x/run.sh docs/a.md", vec!["/x/run.sh", "docs/a.md"]),
            ("/x/go -v b/a.md", vec!["/x/go", "b/a.md"]),
            ("/x/go ./b/a.md", vec!["/x/go", "./b/a.md"]),
        ] {
            let all = 0..command.len();
            let found = find(command, true, &[all]);
            let to: Vec<_> = found.iter().map(|(_, to)| to.as_ref()).collect();
            assert_eq!(to, wanted, "{command}");
            assert_eq!(targets(&format!("`{command}`")), wanted, "{command}");
        }
    }

    #[test]
    fn quoted_words_are_not_a_path() {
        for (text, wanted) in [
            (r#""x/.bin/run all b/a.md""#, vec!["b/a.md"]),
            (r#""see docs/a.md""#, vec!["docs/a.md"]),
            (r#""src/a.rs and src/b.rs""#, vec!["src/a.rs", "src/b.rs"]),
            (r#""this and/or that""#, vec![]),
            ("it's in docs/a.md, isn't it", vec!["docs/a.md"]),
            ("\"docs/My\nNotes/a.md\"", vec!["Notes/a.md"]),
            (r#""https://a.b/c d/e.md""#, vec!["https://a.b/c", "d/e.md"]),
        ] {
            assert_eq!(targets(text), wanted, "{text}");
        }
    }

    #[test]
    fn words_that_only_look_like_files_are_left_alone() {
        for text in [
            "and/or",
            "/compact",
            "e.g. this",
            "v0.18.0",
            "github.com",
            "1930/1932",
            "src/…/a.rs",
            "src/*.rs",
            "a // b.rs/",
            "+1/-2",
            ".rs",
        ] {
            assert_eq!(targets(text), Vec::<String>::new(), "{text}");
        }
    }
}

#[cfg(test)]
mod click_tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{point, px, size, Modifiers, TestAppContext};

    use crate::rich::{RichView, RichViewEvent};
    use crate::stream::{NoticeKind, Prompt, RichEvent, Sender, ToolOutput};

    /// What clicks all over a view of `events` and `prompt` open.
    fn clicked(
        cx: &mut TestAppContext,
        prompt: Option<Prompt>,
        events: Vec<RichEvent>,
    ) -> Vec<String> {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = crate::settings::AgentKind::Claude;
            RichView::new(cx, "s".into(), 13.0, Default::default(), kind).without_compose()
        });
        cx.simulate_resize(size(px(700.0), px(260.0)));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let log = opened.clone();
        view.update(cx, |view, cx| {
            if let Some(prompt) = prompt {
                view.push_user_prompt(prompt, cx);
            }
            for event in events {
                view.apply_event(event, cx);
            }
        });
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &RichViewEvent, _| {
                if let RichViewEvent::OpenLink { url } = event {
                    if log.borrow().last() != Some(url) {
                        log.borrow_mut().push(url.clone());
                    }
                }
            })
            .detach();
        });
        cx.run_until_parked();
        if let Some(link) = cx.debug_bounds("link-to-file") {
            cx.simulate_click(link.center(), Modifiers::default());
        } else {
            // Column by column, from the bottom: folded work is then open for
            // every other column, and shut for the rest.
            for x in (10..690).step_by(20) {
                for y in (30..260).rev().step_by(8) {
                    cx.simulate_click(point(px(x as f32), px(y as f32)), Modifiers::default());
                }
            }
        }
        let opened = opened.borrow().clone();
        opened
    }

    fn text(text: &str) -> RichEvent {
        RichEvent::TextBlock {
            text: text.into(),
            said: Default::default(),
            parent_agent_id: None,
        }
    }

    const ADDRESS: &str = "https://a.b/some/long/page";

    #[gpui::test]
    fn a_click_opens_what_a_reply_names(cx: &mut TestAppContext) {
        let said = |cx: &mut TestAppContext, t: &str| clicked(cx, None, vec![text(t)]);
        assert_eq!(said(cx, &format!("See {ADDRESS} now")), [ADDRESS]);
        assert_eq!(
            said(cx, "In `src/some/file.rs:12:3`"),
            ["src/some/file.rs:12"]
        );
        assert_eq!(
            said(cx, "In **the** `/w/My Docs/a.md:12` file"),
            ["/w/My Docs/a.md:12"]
        );
        assert_eq!(said(cx, &format!("[the page]({ADDRESS})")), [ADDRESS]);
        assert_eq!(said(cx, &format!("```\nsaved {ADDRESS}\n```")), [ADDRESS]);
        assert!(said(cx, "this and/or that").is_empty());
    }

    #[gpui::test]
    fn a_click_opens_links_outside_replies_too(cx: &mut TestAppContext) {
        let words = format!("See {ADDRESS} now");
        let thinking = RichEvent::ThinkingBlock {
            thinking: words.clone(),
            parent_agent_id: None,
        };
        assert_eq!(clicked(cx, None, vec![thinking]), [ADDRESS]);

        let yours = Prompt::from(words.as_str());
        assert_eq!(clicked(cx, Some(yours.clone()), vec![]), [ADDRESS]);
        let from_floor = Prompt {
            sender: Sender::Floor,
            mid_turn: true,
            ..yours
        };
        assert_eq!(clicked(cx, Some(from_floor), vec![]), [ADDRESS]);

        let notice = RichEvent::Notice {
            kind: NoticeKind::PullRequest,
            text: "Opened a pull request".into(),
            parent_agent_id: None,
            link: Some(ADDRESS.into()),
        };
        assert_eq!(clicked(cx, None, vec![notice]), [ADDRESS]);
    }

    #[gpui::test]
    fn a_click_opens_the_file_of_a_tool_call(cx: &mut TestAppContext) {
        let edit = RichEvent::EditDiff {
            tool_use_id: "t".into(),
            file_path: "/w/src/some/file.rs".into(),
            old_string: "a".into(),
            new_string: "b".into(),
            parent_agent_id: None,
        };
        assert_eq!(clicked(cx, None, vec![edit]), ["/w/src/some/file.rs"]);

        let run = RichEvent::ToolUse {
            tool_use_id: "t".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({ "command": "make" }),
            parent_agent_id: None,
        };
        let failed = RichEvent::ToolResult {
            tool_use_id: "t".into(),
            output: ToolOutput {
                text: format!("see {ADDRESS}"),
                ..Default::default()
            },
            is_error: true,
            parent_agent_id: None,
        };
        assert_eq!(clicked(cx, None, vec![run, failed]), [ADDRESS]);
    }
}
