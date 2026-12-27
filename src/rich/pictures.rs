//! Opening a picture from the conversation in the Mac's own image app, where
//! it can be read at full size (DEV-1937).
//!
//! A picture is only data inside the transcript, so it is written to a file
//! first. The files are private to the user and go after a week.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::*;

use super::RichView;
use crate::stream::Picture;
use crate::theme::theme;

const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The right-click menu, and why the last picture did not open.
#[derive(Default)]
pub(super) struct Pictures {
    menu: Option<(Arc<Picture>, Point<Pixels>)>,
    problem: Option<SharedString>,
}

#[derive(Clone, Copy)]
enum Show {
    InItsApp,
    InFinder,
}

/// Write `picture` into `dir`, once however often it is opened.
fn write(dir: &Path, picture: &Picture) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let kind = image::guess_format(&picture.bytes).ok();
    let extension = kind
        .and_then(|kind| kind.extensions_str().first().copied())
        .unwrap_or("png");
    let path = dir.join(format!("picture-{:016x}.{extension}", picture.id()));
    // Written whole under another name first: an app may be reading it.
    let part = path.with_extension("part");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&part)?;
    std::io::Write::write_all(&mut file, &picture.bytes)?;
    std::fs::rename(&part, &path)?;
    Ok(path)
}

fn remove_old(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let written = entry.metadata().and_then(|m| m.modified());
        let old = written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEPT_FOR));
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn show(picture: &Picture, how: Show) -> Result<(), String> {
    let dir = crate::paths::pictures_dir().ok_or("there is no home folder")?;
    remove_old(&dir);
    let path = write(&dir, picture).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new("/usr/bin/open");
    if matches!(how, Show::InFinder) {
        command.arg("-R");
    }
    let done = command.arg(&path).output().map_err(|e| e.to_string())?;
    if done.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&done.stderr).trim().to_string();
    Err(if why.is_empty() {
        "macOS could not open it".into()
    } else {
        why
    })
}

fn copy(picture: &Picture, cx: &mut App) -> Result<(), String> {
    use image::ImageFormat as Kind;
    let format = match image::guess_format(&picture.bytes) {
        Ok(Kind::Png) => ImageFormat::Png,
        Ok(Kind::Jpeg) => ImageFormat::Jpeg,
        Ok(Kind::Gif) => ImageFormat::Gif,
        Ok(Kind::WebP) => ImageFormat::Webp,
        Ok(Kind::Bmp) => ImageFormat::Bmp,
        Ok(Kind::Tiff) => ImageFormat::Tiff,
        _ => return Err("this kind of picture can't be copied".into()),
    };
    let image = Image::from_bytes(format, picture.bytes.clone());
    cx.write_to_clipboard(ClipboardItem::new_image(&image));
    Ok(())
}

impl RichView {
    pub(super) fn open_picture(&mut self, picture: Arc<Picture>, cx: &mut Context<Self>) {
        self.show_picture(picture, Show::InItsApp, cx);
    }

    pub(super) fn open_picture_menu(
        &mut self,
        picture: Arc<Picture>,
        at: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.pictures.menu = Some((picture, at));
        cx.notify();
    }

    fn show_picture(&mut self, picture: Arc<Picture>, how: Show, cx: &mut Context<Self>) {
        self.pictures = Pictures::default();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let shown = cx
                .background_executor()
                .spawn(async move { show(&picture, how) })
                .await;
            let _ = this.update(cx, |this, cx| this.picture_result("opened", shown, cx));
        })
        .detach();
    }

    fn picture_result(&mut self, what: &str, result: Result<(), String>, cx: &mut Context<Self>) {
        if let Err(why) = result {
            tracing::warn!("picture not {what}: {why}");
            self.pictures.problem = Some(format!("The picture was not {what}: {why}").into());
            cx.notify();
        }
    }

    /// Why a picture did not open, until it is clicked away.
    pub(super) fn render_picture_problem(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let problem = self.pictures.problem.clone()?;
        Some(
            div()
                .id("picture-problem")
                .flex_shrink_0()
                .px(px(14.0))
                .py(px(6.0))
                .text_size(px(self.font_size() - 1.0))
                .text_color(theme().danger)
                .cursor_pointer()
                .child(problem)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.pictures.problem = None;
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_picture_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (picture, at) = self.pictures.menu.clone()?;
        let item = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .debug_selector(|| id.to_string())
                .px(px(14.0))
                .py(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme().bg_hover))
                .child(label)
        };
        let shows = |id, label, how, picture: Arc<Picture>, cx: &mut Context<Self>| {
            item(id, label).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.show_picture(picture.clone(), how, cx);
                }),
            )
        };
        let menu = div()
            .occlude()
            .flex()
            .flex_col()
            .min_w(px(180.0))
            .py(px(4.0))
            .bg(theme().bg_surface)
            .border_1()
            .border_color(theme().border_default)
            .rounded(px(6.0))
            .shadow_lg()
            .text_size(px(12.0))
            .text_color(theme().text_primary)
            .child(shows(
                "picture-open",
                "Open",
                Show::InItsApp,
                picture.clone(),
                cx,
            ))
            .child(shows(
                "picture-finder",
                "Show in Finder",
                Show::InFinder,
                picture.clone(),
                cx,
            ))
            .child(item("picture-copy", "Copy").on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.pictures = Pictures::default();
                    let copied = copy(&picture, cx);
                    this.picture_result("copied", copied, cx);
                    cx.notify();
                }),
            ))
            .on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
                this.pictures.menu = None;
                cx.notify();
            }));
        let menu = anchored().position(at).snap_to_window().child(menu);
        Some(deferred(menu).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's own `test` would come with it.
    use super::{remove_old, write, KEPT_FOR};
    use crate::stream::Picture;

    fn picture() -> Picture {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        Picture::read(bytes.into_inner()).unwrap()
    }

    #[test]
    fn a_picture_becomes_one_private_file_of_its_kind() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("pictures");
        let picture = picture();
        let path = write(&dir, &picture).unwrap();
        assert_eq!(write(&dir, &picture).unwrap(), path);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(std::fs::read(&path).unwrap(), picture.bytes);
        let mode = |path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(&dir)), (0o600, 0o700));
    }

    #[test]
    fn only_old_ones_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.png"), dir.path().join("new.png"));
        std::fs::write(&new, "x").unwrap();
        let file = std::fs::File::create(&old).unwrap();
        file.set_modified(std::time::SystemTime::now() - KEPT_FOR * 2)
            .unwrap();
        remove_old(dir.path());
        assert!(new.exists() && !old.exists());
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_an_error() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(write(&file.path().join("pictures"), &picture()).is_err());
    }
}
