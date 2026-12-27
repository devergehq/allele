//! Files the agent sends the user, shown in the conversation as what they are:
//! pictures as pictures, anything else as a card with its name (DEV-1966).
//!
//! The transcript holds only their paths, so they are read from disk, away from
//! the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::*;

use super::document::{BlockId, BlockKind};
use super::tool_output::render_pictures;
use super::{links, selection, RichView};
use crate::stream::{Picture, ToolPicture};
use crate::theme::{theme, with_alpha};

/// The box a sent picture fits in, in points: large enough to read a
/// screenshot, since it was sent to be looked at.
const SENT: (f32, f32) = (640.0, 400.0);

/// A larger file is only named.
const LARGEST_PICTURE: u64 = 30 * 1024 * 1024;

/// What one call sends.
pub(super) struct Sending<'a> {
    pub caption: Option<&'a str>,
    pub files: Vec<&'a str>,
}

/// What a call to `tool_name` with `input` sends, if it is one that does.
pub(super) fn sending<'a>(tool_name: &str, input: &'a serde_json::Value) -> Option<Sending<'a>> {
    if tool_name != "SendUserFile" {
        return None;
    }
    let files = input.get("files")?.as_array()?;
    let files: Vec<&str> = files.iter().filter_map(|file| file.as_str()).collect();
    let caption = input.get("caption").and_then(|v| v.as_str());
    let caption = caption.map(str::trim).filter(|said| !said.is_empty());
    (!files.is_empty()).then_some(Sending { caption, files })
}

fn name(path: &str) -> &str {
    path.rsplit('/').find(|s| !s.is_empty()).unwrap_or(path)
}

impl Sending<'_> {
    /// One line that stands for the call, and what a search finds it by.
    pub fn summary(&self) -> String {
        let names = self.files.iter().map(|file| name(file));
        let names = names.collect::<Vec<_>>().join(", ");
        match self.caption {
            Some(caption) => format!("{caption} ({names})"),
            None => names,
        }
    }
}

/// A file as it was when its call was first drawn. The call is part of the key:
/// the same path is often sent again with something new in it.
#[derive(Clone, Hash)]
struct SentFile {
    tool_use_id: String,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
enum OnDisk {
    Picture(Arc<Picture>),
    Other,
    Missing,
}

fn look(path: &Path) -> OnDisk {
    let Ok(about) = path.metadata() else {
        return OnDisk::Missing;
    };
    let ending = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let drawn = ["png", "jpg", "jpeg", "gif", "webp"]
        .iter()
        .any(|kind| ending.eq_ignore_ascii_case(kind));
    // A pipe or a device would never end.
    if !drawn || !about.is_file() || about.len() > LARGEST_PICTURE {
        return OnDisk::Other;
    }
    let picture = std::fs::read(path).ok().and_then(Picture::read);
    picture.map_or(OnDisk::Other, |picture| OnDisk::Picture(Arc::new(picture)))
}

enum LookAtFile {}

impl Asset for LookAtFile {
    type Source = SentFile;
    type Output = OnDisk;

    // Runs on a background thread, like `DecodeScaled`.
    #[allow(clippy::manual_async_fn)]
    fn load(
        source: SentFile,
        _cx: &mut App,
    ) -> impl std::future::Future<Output = Self::Output> + Send + 'static {
        async move { look(&source.path) }
    }
}

/// The files `kind` sends, or `None` if it is another kind of block. A call that
/// failed sent nothing, and is drawn as any other failure.
///
/// `folder` is where the session works. `None` means it is on another Mac, where
/// the same path can be another file, so nothing is read here.
pub(super) fn render(
    block: BlockId,
    kind: &BlockKind,
    folder: Option<&Path>,
    font_size: f32,
    window: &mut Window,
    cx: &mut Context<RichView>,
) -> Option<Div> {
    let BlockKind::ToolCall {
        tool_use_id,
        tool_name,
        input_full,
        result,
        ..
    } = kind
    else {
        return None;
    };
    if result.as_ref().is_some_and(|r| r.is_error) {
        return None;
    }
    let sent = sending(tool_name, input_full)?;

    let mut pictures = Vec::new();
    let mut cards = Vec::new();
    for (ix, file) in sent.files.iter().enumerate() {
        let found = folder.and_then(|folder| {
            let source = SentFile {
                tool_use_id: tool_use_id.clone(),
                path: folder.join(file),
            };
            window.use_asset::<LookAtFile>(&source, cx)
        });
        match found {
            Some(OnDisk::Picture(picture)) => pictures.push(ToolPicture::Picture(picture)),
            Some(OnDisk::Missing) => cards.push(card(block, ix, file, true, font_size, cx)),
            Some(OnDisk::Other) | None => cards.push(card(block, ix, file, false, font_size, cx)),
        }
    }

    // In line with what the agent says.
    let mut drawn = div().w_full().min_w_0().px(px(10.0));
    if let Some(caption) = sent.caption {
        drawn = drawn.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(font_size))
                .text_color(theme().text_body)
                .child(selection::text(caption.to_string())),
        );
    }
    if !pictures.is_empty() {
        drawn = drawn.child(render_pictures(block, &pictures, SENT, font_size, cx));
    }
    Some(drawn.children(cards))
}

fn card(
    block: BlockId,
    ix: usize,
    file: &str,
    missing: bool,
    font_size: f32,
    cx: &mut Context<RichView>,
) -> Div {
    let label = name(file).to_string();
    let label = if missing {
        div()
            .debug_selector(|| "sent-file-missing".into())
            .min_w_0()
            .truncate()
            .child(selection::text(format!("{label} is no longer there")))
            .into_any_element()
    } else {
        links::to_file(
            format!("links-{block}-sent-{ix}"),
            label,
            file.to_string(),
            cx,
        )
    };
    div()
        .mt(px(8.0))
        .max_w_full()
        .flex()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(with_alpha(theme().bg_raised, 0.6))
        .text_size(px(font_size - 1.0))
        .text_color(if missing {
            theme().text_faint
        } else {
            theme().accent
        })
        .child(label)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's own `test` would come with it.
    use std::path::Path;

    use gpui::{px, size, Modifiers, TestAppContext, VisualTestContext};
    use serde_json::json;

    use super::{look, sending, OnDisk};
    use crate::rich::{RichView, RichViewEvent};
    use crate::stream::RichEvent;

    fn write_picture(path: &Path) {
        image::RgbImage::new(8, 4).save(path).unwrap();
    }

    /// A view of a session in `folder` whose agent sent `files`.
    fn sent<'a>(
        cx: &'a mut TestAppContext,
        folder: Option<&Path>,
        files: &[&str],
        failed: bool,
    ) -> (gpui::Entity<RichView>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        let folder = folder.map(Path::to_path_buf);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = crate::settings::AgentKind::Claude;
            let view = RichView::new(cx, "s".into(), 13.0, Default::default(), kind);
            match folder {
                Some(folder) => view.without_compose().with_files_in(folder),
                None => view.without_compose(),
            }
        });
        cx.simulate_resize(size(px(700.0), px(500.0)));
        view.update(cx, |view, cx| {
            view.apply_event(
                RichEvent::ToolUse {
                    tool_use_id: "t".into(),
                    tool_name: "SendUserFile".into(),
                    input: json!({ "files": files, "caption": "Two loaves" }),
                    parent_agent_id: None,
                },
                cx,
            );
            view.apply_event(
                RichEvent::ToolResult {
                    tool_use_id: "t".into(),
                    output: "said".into(),
                    is_error: failed,
                    parent_agent_id: None,
                },
                cx,
            );
        });
        cx.run_until_parked();
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn sent_pictures_show_without_a_click(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let far = tempfile::tempdir().unwrap();
        write_picture(&folder.path().join("a.png"));
        write_picture(&far.path().join("b.png"));
        let far = far.path().join("b.png");
        let files = ["a.png", far.to_str().unwrap()];
        let (_view, cx) = sent(cx, Some(folder.path()), &files, false);
        assert!(cx.debug_bounds("picture-0").is_some(), "in the folder");
        assert!(cx.debug_bounds("picture-1").is_some(), "outside it");
        assert!(cx.debug_bounds("link-to-file").is_none());
    }

    #[gpui::test]
    fn another_file_is_a_card_that_opens(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("page.html"), "hi").unwrap();
        let (view, cx) = sent(cx, Some(folder.path()), &["page.html"], false);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
        let log = opened.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &RichViewEvent, _| {
                if let RichViewEvent::OpenLink { url } = event {
                    *log.borrow_mut() = Some(url.clone());
                }
            })
            .detach();
        });
        let card = cx.debug_bounds("link-to-file").expect("a card");
        cx.simulate_click(card.center(), Modifiers::default());
        assert_eq!(opened.borrow().as_deref(), Some("page.html"));
    }

    #[gpui::test]
    fn a_file_that_is_gone_says_so(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let (_view, cx) = sent(cx, Some(folder.path()), &["gone.png"], false);
        assert!(cx.debug_bounds("sent-file-missing").is_some());
        assert!(cx.debug_bounds("link-to-file").is_none());
    }

    #[gpui::test]
    fn a_path_of_another_mac_is_not_read_here(cx: &mut TestAppContext) {
        let here = tempfile::tempdir().unwrap();
        let same = here.path().join("a.png");
        write_picture(&same);
        let (_view, cx) = sent(cx, None, &[same.to_str().unwrap()], false);
        assert!(cx.debug_bounds("picture-0").is_none());
        assert!(cx.debug_bounds("link-to-file").is_some(), "only its name");
    }

    #[gpui::test]
    fn a_failed_call_is_drawn_as_a_failure(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        write_picture(&folder.path().join("a.png"));
        let (_view, cx) = sent(cx, Some(folder.path()), &["a.png"], true);
        assert!(cx.debug_bounds("picture-0").is_none());
    }

    #[test]
    fn only_real_pictures_are_read() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        write_picture(&at("a.png"));
        assert!(matches!(look(&at("a.png")), OnDisk::Picture(p) if p.width == 8));
        std::fs::write(at("b.png"), "not a picture").unwrap();
        std::fs::create_dir(at("c.png")).unwrap();
        std::fs::rename(at("a.png"), at("a.txt")).unwrap();
        for name in ["b.png", "c.png", "a.txt"] {
            assert_eq!(look(&at(name)), OnDisk::Other, "{name}");
        }
        assert_eq!(look(&at("d.png")), OnDisk::Missing);
    }

    #[test]
    fn a_call_is_known_by_its_caption_and_names() {
        let input = json!({ "files": ["/x/a.png", "b.md"], "caption": " Two loaves " });
        let all = sending("SendUserFile", &input).unwrap();
        assert_eq!(all.summary(), "Two loaves (a.png, b.md)");
        let input = json!({ "files": ["/x/a.png"], "caption": "" });
        let bare = sending("SendUserFile", &input).unwrap();
        assert_eq!(bare.summary(), "a.png");
        assert!(sending("Read", &input).is_none());
        assert!(sending("SendUserFile", &json!({ "files": [] })).is_none());
    }
}
