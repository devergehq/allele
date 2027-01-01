//! A file the session names, opened from the other Mac (DEV-2198).
//!
//! Text shows here, in place of the conversation, since the Reader is for
//! sessions on this Mac. A picture opens in its app. Anything else is only
//! pointed at in Finder, as for a file outside a local session's folder: an
//! agent wrote the link, and opening a script or an app would run it.

use std::path::{Path, PathBuf};

use gpui::*;

use super::conversation::ConversationPane;
use crate::reader::deeplink::{is_picture, DeepLink};
use crate::reader::is_markdown;
use crate::remote::conversation_client::ConversationPhase;
use crate::remote::fetch::Fetched;
use crate::rich::markdown::{self, LinkSink, TypeStyle};
use crate::syntax::{self, HlLine};
use crate::theme::theme;

/// More text than this is shown in Finder, as the Reader shows none of it.
const LARGEST_TEXT: u64 = 512 * 1024;

/// What a click on a file is waiting for.
#[derive(Debug)]
pub(super) struct Wanted {
    asked: String,
    line: Option<usize>,
}

/// The file on screen.
pub(super) struct OpenFile {
    asked: String,
    /// The copy on this Mac.
    copy: PathBuf,
    text: SharedString,
    body: Body,
}

enum Body {
    Markdown(ScrollHandle),
    Lines { lines: Vec<HlLine>, list: ListState },
}

/// What to do with a file that came.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Text(String),
    InItsApp,
    InFinder,
}

fn how(copy: &Path) -> Shown {
    if is_picture(copy) {
        return Shown::InItsApp;
    }
    let small = copy.metadata().is_ok_and(|m| m.len() <= LARGEST_TEXT);
    let bytes = small.then(|| std::fs::read(copy).ok()).flatten();
    let text = bytes.and_then(|bytes| String::from_utf8(bytes).ok());
    match text.filter(|text| !text.contains('\0')) {
        Some(text) => Shown::Text(text),
        None => Shown::InFinder,
    }
}

fn lines(copy: &Path, text: &str, colors: syntax::TokenColors) -> Vec<HlLine> {
    let ending = copy.extension().unwrap_or_default().to_string_lossy();
    syntax::highlight(text, &ending.to_lowercase(), colors)
}

/// The path that a link in the file at `from` names on the other Mac.
fn beside(from: &str, path: &Path) -> PathBuf {
    let rooted = path.is_absolute() || path.starts_with("~");
    match Path::new(from).parent().filter(|_| !rooted) {
        Some(folder) => folder.join(path),
        None => path.to_path_buf(),
    }
}

impl ConversationPane {
    /// A click on a link, in the conversation or, with `from`, in the file of
    /// that path.
    pub(super) fn open_link(&mut self, url: &str, from: Option<&str>, cx: &mut Context<Self>) {
        let (path, line) = match DeepLink::parse(url) {
            Some(DeepLink::External(url)) => return cx.open_url(&url),
            Some(DeepLink::File { path, line, .. } | DeepLink::Diff { path, line }) => (path, line),
            Some(DeepLink::Transcript { .. } | DeepLink::Pr { .. }) | None => {
                let text = format!("{url} is on {}, so it can't open here.", self.host_name);
                return self.show_notice(text, cx);
            }
        };
        let path = from.map_or(path.clone(), |from| beside(from, &path));
        let asked = path.to_string_lossy().into_owned();
        // Never the file at the same path on this Mac: it could be another.
        let went = match self.cannot_fetch() {
            Some(why) => Err(why),
            None => self.conversation.fetch(&asked).map_err(|e| e.to_string()),
        };
        match went {
            Ok(()) => self.wanted = Some(Wanted { asked, line }),
            Err(why) => self.show_notice(format!("Didn't open {asked}: {why}."), cx),
        }
        cx.notify();
    }

    fn cannot_fetch(&self) -> Option<String> {
        let host = &self.host_name;
        if self.conversation.phase() != ConversationPhase::Live {
            Some(format!("not connected to {host}"))
        } else if !self.can_control {
            Some(format!(
                "{host} hasn't given this Mac control, which opening its files needs"
            ))
        } else if !self.conversation.offers_fetch() {
            Some(format!(
                "Allele on {host} is too old to send files. Update it there"
            ))
        } else {
            None
        }
    }

    /// Show the files that came since the last look.
    pub(super) fn take_files(&mut self, cx: &mut Context<Self>) {
        for Fetched { asked, file } in self.conversation.take_fetched() {
            let wanted = self.wanted.take_if(|w| w.asked == asked);
            match file {
                Ok(copy) => self.show_copy(asked, wanted.and_then(|w| w.line), copy, cx),
                Err(why) => {
                    let text = format!("Didn't open {asked} from {}: {why}.", self.host_name);
                    self.show_notice(text, cx);
                }
            }
        }
    }

    fn show_copy(
        &mut self,
        asked: String,
        line: Option<usize>,
        copy: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let colors = syntax::theme_colors();
        let read = cx.background_executor().spawn(async move {
            let shown = how(&copy);
            let lines = match &shown {
                Shown::Text(text) if !is_markdown(&copy) => Some(lines(&copy, text, colors)),
                _ => None,
            };
            (copy, shown, lines)
        });
        // Replaced, and so stopped, by a later file.
        self._reading = cx.spawn(async move |this, cx| {
            let (copy, shown, lines) = read.await;
            let _ = this.update(cx, |this, cx| {
                let text = match shown {
                    Shown::Text(text) => text,
                    Shown::InItsApp => return cx.open_with_system(&copy),
                    Shown::InFinder => {
                        cx.reveal_path(&copy);
                        let text = format!("{asked} can't show here, so its copy is in Finder.");
                        return this.show_notice(text, cx);
                    }
                };
                let body = match lines {
                    None => Body::Markdown(ScrollHandle::new()),
                    Some(lines) => {
                        let list = ListState::new(lines.len(), ListAlignment::Top, px(400.0));
                        // A few lines above it say where it is.
                        list.scroll_to(ListOffset {
                            item_ix: line.unwrap_or(0).saturating_sub(4),
                            offset_in_item: px(0.0),
                        });
                        Body::Lines { lines, list }
                    }
                };
                this.file = Some(OpenFile {
                    asked,
                    copy,
                    text: text.into(),
                    body,
                });
                cx.notify();
            });
        });
    }

    pub(super) fn close_file(&mut self, cx: &mut Context<Self>) {
        self.file = None;
        cx.notify();
    }

    /// The file, in place of the conversation.
    pub(super) fn render_file(&self, font_size: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let file = self.file.as_ref()?;
        let body = match &file.body {
            _ if file.text.is_empty() => div()
                .p(px(20.0))
                .text_color(theme().text_faint)
                .child("This file is empty.")
                .into_any_element(),
            Body::Markdown(scroll) => {
                let (pane, from) = (cx.entity().downgrade(), file.asked.clone());
                let sink: LinkSink = std::rc::Rc::new(move |url, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.open_link(url, Some(&from), cx));
                });
                let style = TypeStyle::Document { size: font_size };
                let text = markdown::render(
                    &file.text,
                    theme().text_primary,
                    style,
                    FILE_SEED,
                    Some(sink),
                );
                div()
                    .id("remote-file-markdown")
                    .track_scroll(scroll)
                    .size_full()
                    .overflow_y_scroll()
                    .px(px(20.0))
                    .py(px(14.0))
                    .child(text)
                    .into_any_element()
            }
            Body::Lines { list: state, .. } => list(state.clone(), cx.processor(Self::render_line))
                .size_full()
                .py(px(6.0))
                .into_any_element(),
        };
        Some(
            div()
                .debug_selector(|| "remote-file".into())
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_file_header(file, cx))
                .child(div().flex_1().min_h(px(0.0)).overflow_hidden().child(body))
                .into_any_element(),
        )
    }

    fn render_line(&mut self, ix: usize, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        let Some(OpenFile {
            body: Body::Lines { lines, .. },
            ..
        }) = &self.file
        else {
            return Empty.into_any_element();
        };
        let Some(line) = lines.get(ix) else {
            return Empty.into_any_element();
        };
        // GPUI ends the app if the two don't add up.
        let adds_up = line.runs.iter().map(|r| r.len).sum::<usize>() == line.text.len();
        let text = StyledText::new(line.text.clone());
        let text = match adds_up {
            true => text.with_runs(line.runs.clone()),
            false => text,
        };
        let gutter = lines.len().to_string().len().max(2) as f32 * 8.0 + 16.0;
        div()
            .w_full()
            .flex()
            .items_start()
            .px(px(4.0))
            .text_size(px(12.0))
            .font(syntax::mono_font())
            .child(
                div()
                    .w(px(gutter))
                    .flex_shrink_0()
                    .text_color(theme().text_ghost)
                    .child((ix + 1).to_string()),
            )
            .child(div().flex_1().min_w(px(0.0)).child(text))
            .into_any_element()
    }

    fn render_file_header(&self, file: &OpenFile, cx: &mut Context<Self>) -> Div {
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_shrink_0()
                .cursor_pointer()
                .text_color(theme().info)
                .hover(|s| s.underline())
                .child(label)
        };
        let (text, copy) = (file.text.clone(), file.copy.clone());
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(14.0))
            .px(px(12.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(theme().border_subtle)
            .text_size(px(12.0))
            .child(
                button("remote-file-back", "‹ Conversation")
                    .debug_selector(|| "remote-file-back".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_file(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(theme().text_secondary)
                    .child(format!("{} on {}", file.asked, self.host_name)),
            )
            .child(
                button("remote-file-copy", "Copy").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()))
                }),
            )
            .child(
                button("remote-file-finder", "Show in Finder")
                    .on_click(move |_, _, cx| cx.reveal_path(&copy)),
            )
    }
}

/// Keeps what scrolls in the file apart from the conversation's.
const FILE_SEED: u64 = u64::MAX;

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's own `test` would come with it.
    use std::path::{Path, PathBuf};

    use gpui::{px, size, AppContext as _, Modifiers, TestAppContext};

    use super::{beside, how, Body, ConversationPane, Shown, LARGEST_TEXT};
    use crate::remote::conversation_client::RemoteConversation;

    /// Markdown and code both take the conversation's place, and the way back
    /// brings it again.
    #[gpui::test]
    fn a_file_shows_in_place_of_the_conversation(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_links, none) = tokio::sync::watch::channel(None);
        let remote = RemoteConversation::open(runtime.handle(), none, "s");
        let (pane, cx) = cx.add_window_view(|_, cx| {
            ConversationPane::new(remote, "Studio".into(), 13.0, Default::default(), cx)
        });
        cx.executor().allow_parking();
        cx.simulate_resize(size(px(900.0), px(700.0)));
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("loaf.md", "# Loaf\n\n| a | b |\n|---|---|\n| 1 | 2 |"),
            ("loaf.rs", "fn main() {}\n"),
        ] {
            let copy = dir.path().join(name);
            std::fs::write(&copy, text).unwrap();
            pane.update(cx, |pane, cx| {
                pane.show_copy(format!("~/{name}"), Some(1), copy, cx)
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("remote-file").is_some(), "{name}");
            let formatted = pane.read_with(cx, |pane, _| {
                let file = pane.file.as_ref().unwrap();
                matches!(file.body, Body::Markdown(_))
            });
            assert_eq!(formatted, name == "loaf.md");
            let back = cx.debug_bounds("remote-file-back").unwrap();
            cx.simulate_click(back.center(), Modifiers::none());
            cx.run_until_parked();
            // GPUI keeps the bounds of what is no longer drawn.
            assert!(pane.read_with(cx, |pane, _| pane.file.is_none()), "{name}");
        }
    }

    /// Nothing is asked for, and nothing on this Mac opens in its place.
    #[gpui::test]
    fn without_a_link_a_click_says_why(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_links, none) = tokio::sync::watch::channel(None);
        let remote = RemoteConversation::open(runtime.handle(), none, "s");
        let pane = cx
            .new(|cx| ConversationPane::new(remote, "Studio".into(), 13.0, Default::default(), cx));
        pane.update(cx, |pane, cx| {
            pane.open_link("/etc/hosts", None, cx);
            assert!(pane.wanted.is_none() && pane.file.is_none());
            assert!(pane.cannot_fetch().unwrap().contains("not connected"));
        });
    }

    #[test]
    fn only_text_and_pictures_open() {
        let dir = tempfile::tempdir().unwrap();
        let shown = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            how(&path)
        };
        assert_eq!(shown("a.md", b"# Loaf"), Shown::Text("# Loaf".into()));
        assert_eq!(shown("a.png", b"\x89PNG"), Shown::InItsApp);
        // A script is read, not run.
        let script = shown("a.command", b"rm -rf ~");
        assert_eq!(script, Shown::Text("rm -rf ~".into()));
        for (name, bytes) in [("a.pkg", b"xar!\0".as_slice()), ("a.bin", b"\xff\xfe")] {
            assert_eq!(shown(name, bytes), Shown::InFinder, "{name}");
        }
        let long = vec![b'a'; LARGEST_TEXT as usize + 1];
        assert_eq!(shown("a.log", &long), Shown::InFinder);
    }

    #[test]
    fn a_link_in_a_file_starts_from_that_file() {
        let from = "~/notes/PRD.md";
        let to = |path: &str| beside(from, Path::new(path));
        assert_eq!(to("a.md"), PathBuf::from("~/notes/a.md"));
        assert_eq!(to("/b/a.md"), PathBuf::from("/b/a.md"));
        assert_eq!(to("~/a.md"), PathBuf::from("~/a.md"));
    }
}
