//! Multi-line prompt input for Rich Mode.
//!
//! Uses GPUI's `EntityInputHandler` for OS-level character input, IME
//! composition, and click-to-position — the same pattern as
//! `src/text_input.rs`, extended to multiple lines.
//!
//! All macOS text-editing conventions are declared as GPUI actions in
//! this file (see the `actions!` block below) and bound to keystrokes by
//! the `compose.*` rows of the command table (`src/commands.rs`).
//!
//! - Cursor movement: arrow keys, Option+arrow (word), Cmd+arrow (line)
//! - Selection: Shift+variants of all movement commands
//! - Deletion: Backspace, Delete, Option+Backspace (word), Cmd+Backspace (line)
//! - Clipboard: Cmd+C, Cmd+X, Cmd+V
//! - Newline: Enter
//! - Submit: Enter (or Cmd+Enter); Shift+Enter adds a line, as in Claude Code
//! - Character palette: Ctrl+Cmd+Space
//!
//! Action names use the `compose.*` namespace (dotted snake_case) in the
//! keymap — the dispatch table in `keymap.rs` maps those strings to the
//! concrete action structs declared here.

use crate::icon::{icon, name as icons};
use crate::theme::{theme, with_alpha};
use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    actions, fill, point, prelude::*, px, relative, size, AnyElement, App, AvailableSpace, Bounds,
    ClipboardEntry, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler,
    EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle, Focusable, GlobalElementId,
    KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    PathPromptOptions, Pixels, ScrollHandle, SharedString, Style, Task, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, Window,
};
use tracing::warn;
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

use super::attachments::{self, Attachment};
use super::completion::{self, Asked, Choice, Command};
use super::compose_rows::Rows;
use super::composer_model::{AttachmentChip, AttachmentKind, AttachmentState};

// ── Actions ───────────────────────────────────────────────────────

actions!(
    compose,
    [
        CursorLeft,
        CursorRight,
        CursorUp,
        CursorDown,
        CursorWordLeft,
        CursorWordRight,
        CursorLineStart,
        CursorLineEnd,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectWordLeft,
        SelectWordRight,
        SelectLineStart,
        SelectLineEnd,
        SelectAll,
        DeleteLeft,
        DeleteRight,
        DeleteWordLeft,
        DeleteWordRight,
        DeleteLineLeft,
        Copy,
        Cut,
        Paste,
        InsertNewline,
        Submit,
        ShowCharacterPalette,
        AttachFiles,
    ]
);

/// Key context gating compose-bar bindings; the command table binds the
/// `compose.*` rows in it. The render fn applies it via
/// `div().key_context(KEY_CONTEXT)` so bindings fire only when a compose
/// bar is focused.
pub(crate) const KEY_CONTEXT: &str = "ComposeBar";

// ── Colours (Catppuccin Mocha) ────────────────────────────────────

// ── Events ────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum ComposeBarEvent {
    /// User submitted a prompt (Enter or Send button).
    Submit {
        text: String,
        attachments: Vec<Attachment>,
    },
}

// ── View ──────────────────────────────────────────────────────────

pub struct ComposeBar {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    /// Selected range in byte offsets. Cursor is at `start` or `end`
    /// depending on `selection_reversed`.
    selected_range: Range<usize>,
    selection_reversed: bool,
    /// IME composition range.
    marked_range: Option<Range<usize>>,
    completion: Completion,
    /// Room below the box.
    clearance: f32,
    /// Layout state populated by the TextElement during paint.
    last_layout: Option<Rows>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    scroll: ScrollHandle,
    /// The caret, the text's length and its width when the caret was last
    /// scrolled into view, so scrolling away by hand is left alone.
    followed: Option<(usize, usize, Pixels)>,
    /// How far across Up and Down aim, through shorter rows.
    across: Option<Pixels>,
    busy: bool,
    font_size: f32,
    /// Namespaces attachment storage under `~/.allele/attachments/<session_id>/`.
    /// Constructor-injected and never mutated — if a future refactor needs
    /// to move attachments between sessions, that's a new API, not a setter.
    session_id: String,
    /// All mutations re-enter through `this.update(cx, ...)`, so GPUI's
    /// single-threaded per-window event loop is the concurrency guarantee.
    /// No `Arc<Mutex<...>>` needed. If this field ever gets touched from a
    /// background thread, that invariant breaks.
    attachments: Vec<Attachment>,
    /// How many images were pasted into this message. One that is taken out
    /// keeps its number to itself: the text may name the others already.
    pasted_images: u32,
    /// Attachments that failed to prepare, surfaced inline as dismissable
    /// error chips instead of vanishing silently (DEV-30/79). These are never
    /// submitted — they only inform the user.
    attachment_failures: Vec<AttachmentChip>,
    /// Transient banner for attach failures that aren't per-file copy errors —
    /// file-picker and pasted-image failures (DEV-27). Complements the per-file
    /// `attachment_failures` chips above.
    attachment_error: Option<String>,
    /// Chunks from large clipboard pastes, referenced by sentinel tokens
    /// (`⟪paste-N-K⟫`) embedded in `content`. Expanded back into the
    /// submitted prompt by `expand_paste_tokens`.
    pasted_chunks: Vec<PastedChunk>,
    /// Monotonic counter for new paste chunk ids.
    next_paste_id: u32,
    /// Files and images can be attached. Off for a session on another Mac
    /// until that Mac has said it takes them (DEV-2018).
    attachments_enabled: bool,
    /// The largest file that can go, if there is a limit.
    largest: Option<u64>,
    /// Why nothing can be sent right now, shown above the input in place of
    /// sending (DEV-1272): view only, the session is blocked, not connected.
    lock: Option<SharedString>,
}

/// A large paste that's been collapsed to a token in the visible content.
/// The line-count shown to the user is encoded in the token text itself,
/// so only `id` and `full_text` are needed to round-trip on submit.
#[derive(Debug, Clone)]
struct PastedChunk {
    id: u32,
    full_text: String,
}

impl PastedChunk {
    fn lines(&self) -> usize {
        self.full_text.lines().count().max(1)
    }

    fn token(&self) -> String {
        format!("⟪paste-{}-{}⟫", self.id, self.lines())
    }
}

/// Above and below the text in its box.
const PADDING: Pixels = px(8.0);

/// Line-count threshold at which a paste gets collapsed into a token.
const LONG_PASTE_THRESHOLD: usize = 20;

/// The side of the square an attached picture's preview fits in.
const PREVIEW: f32 = 36.0;

impl EventEmitter<ComposeBarEvent> for ComposeBar {}

impl ComposeBar {
    pub fn set_font_size(&mut self, font_size: f32, cx: &mut Context<Self>) {
        self.font_size = font_size;
        cx.notify();
    }

    pub fn new(cx: &mut Context<Self>, font_size: f32, session_id: String) -> Self {
        // Every change to the text or the cursor notifies.
        cx.observe_self(Self::update_choices).detach();
        Self {
            focus_handle: cx.focus_handle(),
            content: String::new(),
            placeholder: "Message Claude…   (⏎ to send, ⇧⏎ for a new line)".into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            scroll: ScrollHandle::new(),
            followed: None,
            across: None,
            busy: false,
            font_size,
            session_id,
            attachments: Vec::new(),
            pasted_images: 0,
            attachment_failures: Vec::new(),
            attachment_error: None,
            clearance: 28.0,
            completion: Completion::default(),
            pasted_chunks: Vec::new(),
            next_paste_id: 0,
            attachments_enabled: true,
            largest: None,
            lock: None,
        }
    }

    /// Files over `largest` bytes are refused.
    pub fn with_largest_file(mut self, largest: u64) -> Self {
        self.largest = Some(largest);
        self
    }

    /// Without: no 📎 button, dropped files and pasted images ignored.
    pub fn allow_attachments(&mut self, allow: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.attachments_enabled, allow) != allow {
            cx.notify();
        }
    }

    /// Put attachments back that did not go.
    pub fn restore_attachments(&mut self, back: Vec<Attachment>, cx: &mut Context<Self>) {
        let numbers = back.iter().filter_map(|a| a.number);
        self.pasted_images = numbers.fold(self.pasted_images, u32::max);
        self.attachments.splice(0..0, back);
        cx.notify();
    }

    /// Why a file of `bytes` can't go.
    fn too_large(&self, bytes: u64) -> Option<String> {
        let largest = self.largest.filter(|most| bytes > *most)?;
        Some(format!("over {} MB", largest >> 20))
    }

    /// For a parent that draws a line of its own below: that line is what
    /// keeps the box clear of the window's edge.
    pub fn above_a_line(mut self) -> Self {
        self.clearance = 6.0;
        self
    }

    /// The commands `/` offers.
    pub fn set_commands(&mut self, commands: Vec<Command>) {
        self.completion.commands = commands;
    }

    /// The folder whose files `@` offers.
    pub fn set_files_root(&mut self, root: std::path::PathBuf) {
        self.completion.root = Some(root);
    }

    /// Follow what is typed. Runs after every change to the box.
    fn update_choices(&mut self, cx: &mut Context<Self>) {
        let cursor = self.selected_range.is_empty() && self.marked_range.is_none();
        let asked = cursor
            .then(|| completion::asked(&self.content, self.cursor_offset()))
            .flatten();
        let completion = &mut self.completion;
        if asked == completion.asked {
            return;
        }
        // Escape closes the list for the word it was about.
        let start = |asked: &Option<Asked>| asked.as_ref().map(|a| (a.kind, a.range.start));
        if start(&asked) != start(&completion.asked) {
            completion.dismissed = false;
            completion.choices.clear();
        }
        completion.asked = asked.clone();
        completion.at = 0;
        completion.looking = None;
        cx.notify();
        let Some(asked) = asked else {
            completion.choices.clear();
            completion.files = None;
            return;
        };
        match asked.kind {
            completion::Kind::Command => {
                completion.choices = completion::commands(&asked.query, &completion.commands);
            }
            completion::Kind::File => {
                let Some(root) = completion.root.clone() else {
                    return;
                };
                // Listed once for each `@`, so a new file is there next time.
                let known = completion.files.clone();
                completion.looking = Some(cx.spawn(async move |this, cx| {
                    let found = cx.background_executor().spawn(async move {
                        let files = known
                            .unwrap_or_else(|| std::sync::Arc::new(completion::list_files(&root)));
                        (completion::files(&asked.query, &files), files)
                    });
                    let (choices, files) = found.await;
                    let _ = this.update(cx, |this, cx| {
                        this.completion.choices = choices;
                        this.completion.files = Some(files);
                        cx.notify();
                    });
                }));
            }
        }
    }

    fn choices(&self) -> &[Choice] {
        if self.completion.dismissed {
            &[]
        } else {
            &self.completion.choices
        }
    }

    /// Move through an open list. `false` when none is open.
    fn choose_next(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let count = self.choices().len() as isize;
        if count == 0 {
            return false;
        }
        self.completion.at = (self.completion.at as isize + by).rem_euclid(count) as usize;
        cx.notify();
        true
    }

    /// Put the chosen entry into the message. `false` when no list is open, or
    /// when the entry is typed out already: Enter then sends it, unless `tab`.
    fn accept_choice(&mut self, tab: bool, cx: &mut Context<Self>) -> bool {
        let Some(choice) = self.choices().get(self.completion.at).cloned() else {
            return false;
        };
        let Some(asked) = self.completion.asked.clone() else {
            return false;
        };
        if !tab && self.content[asked.range.clone()] == choice.text {
            return false;
        }
        let spaced = self.content[asked.range.end..].starts_with(char::is_whitespace);
        let text = format!("{}{}", choice.text, if spaced { "" } else { " " });
        self.selected_range = asked.range;
        self.replace_selection(&text, cx);
        true
    }

    fn dismiss_choices(&mut self, cx: &mut Context<Self>) -> bool {
        let open = !self.choices().is_empty();
        if open {
            self.completion.dismissed = true;
            cx.notify();
        }
        open
    }

    fn render_choices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choices = self.choices();
        if choices.is_empty() {
            return None;
        }
        let rows = choices.iter().enumerate().map(|(ix, choice)| {
            let chosen = ix == self.completion.at;
            gpui::div()
                .id(("compose-choice", ix))
                .flex()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(4.0))
                .cursor(CursorStyle::PointingHand)
                .when(chosen, |row| row.bg(theme().bg_hover))
                .child(
                    gpui::div()
                        .flex_shrink_0()
                        .text_color(theme().text_primary)
                        .child(choice.text.clone()),
                )
                .child(
                    gpui::div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(theme().text_dim)
                        .child(choice.about.clone()),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this: &mut Self, _event, _window, cx| {
                        cx.stop_propagation();
                        this.completion.at = ix;
                        this.accept_choice(true, cx);
                    }),
                )
        });
        let list = gpui::div()
            .occlude()
            .w_full()
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(theme().bg_surface)
            .border_1()
            .border_color(theme().border_default)
            .shadow_lg()
            .font_family(crate::theme::FONT_MONO)
            .text_size(px(self.font_size - 1.0))
            .children(rows);
        // Above the box, over the end of the conversation.
        let above = gpui::div()
            .absolute()
            .left(px(8.0))
            .right(px(8.0))
            .bottom(gpui::relative(1.0))
            .pb(px(4.0))
            .child(list);
        Some(gpui::deferred(above).into_any_element())
    }

    /// Lock sending, saying why, or unlock with `None`. Typing still works,
    /// so a prompt can be written while waiting.
    pub fn set_lock(&mut self, lock: Option<SharedString>, cx: &mut Context<Self>) {
        if self.lock != lock {
            self.lock = lock;
            cx.notify();
        }
    }

    /// Replace the hint shown while the input is empty.
    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>) {
        self.placeholder = placeholder.into();
    }

    /// Put text back in the input, when what was sent did not arrive.
    pub fn restore(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.content.is_empty() {
            self.content = text.to_string();
            self.selected_range = self.content.len()..self.content.len();
            self.selection_reversed = false;
            cx.notify();
        }
    }

    /// Write an answer you picked, below what you had written.
    pub fn write_answer(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.content.is_empty() && !self.content.ends_with('\n') {
            self.content.push('\n');
        }
        self.content.push_str(text);
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Whether Send would send now.
    pub fn can_send(&self) -> bool {
        !self.busy && self.lock.is_none()
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// What is unsent: the text as it will be sent, and the attached files.
    #[cfg(test)]
    pub fn unsent(&self) -> (String, usize) {
        let text = expand_paste_tokens(&self.content, &self.pasted_chunks);
        (text, self.attachments.len())
    }

    #[cfg(test)]
    pub fn write_for_test(&mut self, text: &str, file: &std::path::Path, cx: &mut Context<Self>) {
        self.replace_selection(text, cx);
        self.attachments.push(Attachment {
            id: Uuid::new_v4(),
            original_name: "loaf.png".into(),
            path: file.into(),
            is_image: true,
            picture: None,
            number: None,
        });
    }

    #[cfg(test)]
    pub fn send_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(&Submit, window, cx);
    }

    // ── Cursor / selection helpers ────────────────────────────────

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = offset.min(self.content.len());
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.across = None;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = offset.min(self.content.len());
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.across = None;
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    // ── Word boundary helpers ─────────────────────────────────────

    /// Previous word boundary from `offset` (Option+Left behaviour).
    fn previous_word_boundary(&self, offset: usize) -> usize {
        // Find all word boundaries preceding `offset`.
        // Use split_word_bound_indices to get positions.
        let mut last_start = 0usize;
        for (idx, word) in self.content.split_word_bound_indices() {
            if idx >= offset {
                break;
            }
            // Only stop at "real" word starts (skip whitespace-only segments).
            if word.chars().any(|c| c.is_alphanumeric() || c == '_') {
                last_start = idx;
            }
        }
        last_start
    }

    /// Next word boundary from `offset` (Option+Right behaviour).
    fn next_word_boundary(&self, offset: usize) -> usize {
        for (idx, word) in self.content.split_word_bound_indices() {
            let end = idx + word.len();
            if end <= offset {
                continue;
            }
            // Is this segment a "real" word?
            let is_word = word.chars().any(|c| c.is_alphanumeric() || c == '_');
            if is_word {
                return end;
            }
        }
        self.content.len()
    }

    // ── Line boundary helpers ─────────────────────────────────────

    fn line_start(&self, offset: usize) -> usize {
        self.content[..offset]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn line_end(&self, offset: usize) -> usize {
        self.content[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(self.content.len())
    }

    // ── Cursor up/down ────────────────────────────────────────────

    /// The offset a row up or down, and how far across to keep aiming.
    fn a_row_away(&self, by: isize) -> (usize, Option<Pixels>) {
        let from = self.cursor_offset();
        let past = if by < 0 { 0 } else { self.content.len() };
        // Typed since it was drawn: there are no rows to go by yet.
        let rows = self.last_layout.as_ref();
        let Some(rows) = rows.filter(|r| r.is_of(&self.content)) else {
            return (past, None);
        };
        let across = self.across.unwrap_or_else(|| rows.position(from).x);
        (rows.beside(from, across, by).unwrap_or(past), Some(across))
    }

    // ── Text replacement ──────────────────────────────────────────

    fn replace_selection(&mut self, new_text: &str, cx: &mut Context<Self>) {
        let range = self.selected_range.clone();
        self.content.replace_range(range.clone(), new_text);
        let new_cursor = range.start + new_text.len();
        self.selected_range = new_cursor..new_cursor;
        self.across = None;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    // ── Actions: cursor movement ──────────────────────────────────

    fn cursor_left(&mut self, _: &CursorLeft, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.move_to(self.selected_range.start, cx);
        } else {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        }
    }

    fn cursor_right(&mut self, _: &CursorRight, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.move_to(self.selected_range.end, cx);
        } else {
            self.move_to(self.next_boundary(self.cursor_offset()), cx);
        }
    }

    fn cursor_up(&mut self, _: &CursorUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.choose_next(-1, cx) {
            return;
        }
        let (target, across) = self.a_row_away(-1);
        self.move_to(target, cx);
        self.across = across;
    }

    fn cursor_down(&mut self, _: &CursorDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.choose_next(1, cx) {
            return;
        }
        let (target, across) = self.a_row_away(1);
        self.move_to(target, cx);
        self.across = across;
    }

    fn cursor_word_left(&mut self, _: &CursorWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.previous_word_boundary(self.cursor_offset());
        self.move_to(target, cx);
    }

    fn cursor_word_right(&mut self, _: &CursorWordRight, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.next_word_boundary(self.cursor_offset());
        self.move_to(target, cx);
    }

    fn cursor_line_start(&mut self, _: &CursorLineStart, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.line_start(self.cursor_offset());
        self.move_to(target, cx);
    }

    fn cursor_line_end(&mut self, _: &CursorLineEnd, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.line_end(self.cursor_offset());
        self.move_to(target, cx);
    }

    // ── Actions: selection ────────────────────────────────────────

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.previous_boundary(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.next_boundary(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_up(&mut self, _: &SelectUp, _: &mut Window, cx: &mut Context<Self>) {
        let (target, across) = self.a_row_away(-1);
        self.select_to(target, cx);
        self.across = across;
    }

    fn select_down(&mut self, _: &SelectDown, _: &mut Window, cx: &mut Context<Self>) {
        let (target, across) = self.a_row_away(1);
        self.select_to(target, cx);
        self.across = across;
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.previous_word_boundary(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.next_word_boundary(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_line_start(&mut self, _: &SelectLineStart, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.line_start(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_line_end(&mut self, _: &SelectLineEnd, _: &mut Window, cx: &mut Context<Self>) {
        let target = self.line_end(self.cursor_offset());
        self.select_to(target, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    // ── Actions: deletion ─────────────────────────────────────────

    fn delete_left(&mut self, _: &DeleteLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            self.selected_range = prev..self.cursor_offset();
        }
        self.replace_selection("", cx);
    }

    fn delete_right(&mut self, _: &DeleteRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            self.selected_range = self.cursor_offset()..next;
        }
        self.replace_selection("", cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let target = self.previous_word_boundary(self.cursor_offset());
            self.selected_range = target..self.cursor_offset();
        }
        self.replace_selection("", cx);
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let target = self.next_word_boundary(self.cursor_offset());
            self.selected_range = self.cursor_offset()..target;
        }
        self.replace_selection("", cx);
    }

    fn delete_line_left(&mut self, _: &DeleteLineLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let target = self.line_start(self.cursor_offset());
            self.selected_range = target..self.cursor_offset();
        }
        self.replace_selection("", cx);
    }

    // ── Actions: clipboard ────────────────────────────────────────

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.replace_selection("", cx);
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };

        // Prefer image payload when present — treat as an attachment instead
        // of as text. Fall back to text paste for non-image clipboards so the
        // existing Cmd+V behaviour is preserved when the clipboard is text.
        for entry in item.entries() {
            if let ClipboardEntry::Image(image) = entry {
                if !self.attachments_enabled {
                    // Fall through to any text on the clipboard.
                    continue;
                }
                if self.content.is_empty() && self.attachments.is_empty() {
                    self.pasted_images = 0;
                }
                let number = self.pasted_images + 1;
                let saved = match self.too_large(image.bytes.len() as u64) {
                    Some(why) => Err(std::io::Error::other(why)),
                    None => attachments::save_image(image, &self.session_id, number),
                };
                match saved {
                    Ok(attachment) => {
                        self.pasted_images = number;
                        self.attachments.push(attachment);
                        self.attachment_error = None;
                        cx.notify();
                    }
                    Err(e) => {
                        warn!("allele: failed to save pasted image: {e}");
                        self.attachment_error = Some(format!("Could not attach pasted image: {e}"));
                        cx.notify();
                    }
                }
                return;
            }
        }

        if let Some(text) = item.text() {
            let line_count = text.lines().count().max(1);
            if line_count > LONG_PASTE_THRESHOLD {
                let id = self.next_paste_id;
                self.next_paste_id = self.next_paste_id.wrapping_add(1);
                let chunk = PastedChunk {
                    id,
                    full_text: text,
                };
                let token = chunk.token();
                self.pasted_chunks.push(chunk);
                self.replace_selection(&token, cx);
            } else {
                self.replace_selection(&text, cx);
            }
        }
    }

    // ── Actions: newline / submit ─────────────────────────────────

    fn insert_newline(&mut self, _: &InsertNewline, _: &mut Window, cx: &mut Context<Self>) {
        self.replace_selection("\n", cx);
    }

    /// Enter. While an input method composes text, it ends that text instead.
    fn on_submit_key(&mut self, action: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_none() && !self.accept_choice(false, cx) {
            self.submit(action, window, cx);
        }
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send() {
            return;
        }
        let raw = self.content.trim().to_string();
        let expanded = expand_paste_tokens(&raw, &self.pasted_chunks);
        let text = expanded.trim().to_string();
        // Allow attachment-only submits: non-empty text OR at least one attachment.
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.pasted_images = 0;
        self.pasted_chunks.clear();
        self.attachment_failures.clear();
        cx.emit(ComposeBarEvent::Submit { text, attachments });
        self.content.clear();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    // ── Actions: attachments ──────────────────────────────────────

    /// Open the native file picker. Spawned async because
    /// `cx.prompt_for_paths` returns a `oneshot::Receiver`.
    fn attach_files(&mut self, _: &AttachFiles, _: &mut Window, cx: &mut Context<Self>) {
        if !self.attachments_enabled {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => return,
                Ok(Err(e)) => {
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        this.attachment_error = Some(format!("Could not open file picker: {e}"));
                        cx.notify();
                    });
                    return;
                }
                Err(e) => {
                    let _ = this.update(cx, |this: &mut Self, cx| {
                        this.attachment_error =
                            Some(format!("File picker closed unexpectedly: {e}"));
                        cx.notify();
                    });
                    return;
                }
            };
            this.update(cx, |this: &mut Self, cx| {
                this.add_paths(&paths, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Best-effort batch copy from the given paths into this session's
    /// attachments dir. Individual failures log to stderr and do not
    /// abort the remaining files — the user sees cards for what
    /// succeeded rather than an all-or-nothing failure dialog.
    fn add_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if !self.attachments_enabled {
            return;
        }
        let mut changed = false;
        for src in paths {
            let size = std::fs::metadata(src).map_or(0, |m| m.len());
            let copied = match self.too_large(size) {
                Some(why) => Err(std::io::Error::other(why)),
                None => attachments::copy_file(src, &self.session_id),
            };
            match copied {
                Ok(a) => {
                    self.attachments.push(a);
                    changed = true;
                }
                Err(e) => {
                    // Surface the failure inline instead of dropping it (DEV-79).
                    let name = src
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    self.attachment_failures.push(AttachmentChip {
                        name,
                        kind: attachment_kind_for(src),
                        state: AttachmentState::Failed(e.to_string()),
                    });
                    changed = true;
                    warn!("allele: failed to attach {}: {e}", src.display());
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Dismiss one inline attachment-failure chip (DEV-79).
    fn dismiss_failure(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachment_failures.len() {
            self.attachment_failures.remove(index);
            cx.notify();
        }
    }

    /// Remove one attachment card (and delete its on-disk file).
    fn remove_attachment(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if let Some(pos) = self.attachments.iter().position(|a| a.id == id) {
            let removed = self.attachments.remove(pos);
            if let Err(e) = std::fs::remove_file(&removed.path) {
                warn!(
                    "allele: failed to delete attachment file {}: {e}",
                    removed.path.display()
                );
            }
            cx.notify();
        }
    }

    /// Scroll the box when the caret moved out of it.
    fn follow_caret(&mut self, caret: Bounds<Pixels>, width: Pixels, cx: &mut Context<Self>) {
        let now = Some((self.cursor_offset(), self.content.len(), width));
        if self.followed == now {
            return;
        }
        self.followed = now;
        let seen = self.scroll.bounds();
        let (top, bottom) = (seen.top() + PADDING, seen.bottom() - PADDING);
        // Not drawn yet: there is nothing to scroll.
        if bottom <= top {
            self.followed = None;
            return;
        }
        let by = if caret.top() < top {
            top - caret.top()
        } else if caret.bottom() > bottom {
            bottom - caret.bottom()
        } else {
            return;
        };
        let offset = self.scroll.offset();
        self.scroll.set_offset(point(offset.x, offset.y + by));
        // This frame is laid out already, so it shows in the next.
        let this = cx.entity();
        cx.defer(move |cx| this.update(cx, |_, cx| cx.notify()));
    }

    // ── Long pastes ───────────────────────────────────────────────

    /// Put the text of a long paste in the box, in place of its token.
    fn show_paste(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(ix) = self.pasted_chunks.iter().position(|c| c.id == id) else {
            return;
        };
        let token = self.pasted_chunks[ix].token();
        if let Some(at) = self.content.find(&token) {
            let chunk = self.pasted_chunks.remove(ix);
            self.selected_range = at..at + token.len();
            self.replace_selection(&chunk.full_text, cx);
        }
    }

    // ── Mouse helpers ─────────────────────────────────────────────

    fn index_for_mouse_position(&self, position: gpui::Point<Pixels>) -> usize {
        match (&self.last_bounds, &self.last_layout) {
            (Some(bounds), Some(rows)) => rows.closest(position - bounds.origin),
            _ => 0,
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        let idx = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(idx, cx);
        } else {
            self.move_to(idx, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            let idx = self.index_for_mouse_position(event.position);
            self.select_to(idx, cx);
        }
    }

    // ── UTF-16 range helpers (for OS text input) ─────────────────

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }
}

// ── EntityInputHandler (OS text input pathway) ───────────────────

impl EntityInputHandler for ComposeBar {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        let new_cursor = range.start + new_text.len();
        self.selected_range = new_cursor..new_cursor;
        self.across = None;
        self.selection_reversed = false;
        self.marked_range.take();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| new_range.start + range.start..new_range.end + range.end)
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        // Use the start of the range for the bounds (good enough for IME popup).
        let at = bounds.origin + layout.position(range.start);
        Some(Bounds::new(at, size(px(0.0), layout.line_height)))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let idx = self.index_for_mouse_position(point);
        Some(self.offset_to_utf16(idx))
    }
}

impl Focusable for ComposeBar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

// ── Custom Element: multi-line text rendering ─────────────────────

struct TextElement {
    input: gpui::Entity<ComposeBar>,
}

struct PrepaintState {
    rows: Rows,
    cursor: PaintQuad,
    selection: Vec<PaintQuad>,
}

impl TextElement {
    /// What to draw: the text, or the placeholder in its place.
    fn text(&self, window: &Window, cx: &App) -> (SharedString, Vec<TextRun>, Pixels) {
        let input = self.input.read(cx);
        let (text, color) = if input.content.is_empty() {
            (input.placeholder.clone(), theme().text_secondary)
        } else {
            (input.content.clone().into(), theme().text_primary)
        };
        let style = window.text_style();
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match &input.marked_range {
            Some(marked) => build_line_runs(0, text.len(), marked, &run),
            None => vec![run],
        };
        (text, runs, style.font_size.to_pixels(window.rem_size()))
    }
}

impl IntoElement for TextElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (text, runs, font_size) = self.text(window, cx);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let line_height = window.line_height();
        let id = window.request_measured_layout(style, move |known, available, window, _| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let mut rows = Rows::new(text.clone(), &runs, font_size, width, window);
            // This is asked outside the element's own text style.
            rows.line_height = line_height;
            size(width.unwrap_or_default(), rows.height())
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (text, runs, font_size) = self.text(window, cx);
        let rows = Rows::new(text, &runs, font_size, Some(bounds.size.width), window);
        let input = self.input.read(cx);
        let caret = Bounds::new(
            bounds.origin + rows.position(input.cursor_offset()),
            size(px(1.5), rows.line_height),
        );
        let selected = &input.selected_range;
        let marked = if selected.is_empty() {
            Vec::new()
        } else {
            rows.marked(selected)
        };
        let selection = marked.into_iter().map(|(from, to)| {
            let to = point(to, from.y + rows.line_height);
            let edges = Bounds::from_corners(bounds.origin + from, bounds.origin + to);
            fill(edges, theme().selection)
        });
        let selection = selection.collect();
        self.input.update(cx, |input, cx| {
            input.follow_caret(caret, bounds.size.width, cx)
        });
        PrepaintState {
            rows,
            cursor: fill(caret, theme().accent),
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        // Selection backgrounds first (behind text)
        for quad in prepaint.selection.drain(..) {
            window.paint_quad(quad);
        }
        let rows = &prepaint.rows;
        for (y, line) in rows.lines() {
            let origin = bounds.origin + point(px(0.0), y);
            line.paint(origin, rows.line_height, TextAlign::Left, None, window, cx)
                .ok();
        }
        if focus_handle.is_focused(window) {
            window.paint_quad(prepaint.cursor.clone());
        }
        // So mouse and arrow keys can find their way in it.
        let empty = Rows::new("".into(), &[], px(1.0), None, window);
        let rows = std::mem::replace(&mut prepaint.rows, empty);
        self.input.update(cx, |input, _| {
            input.last_layout = Some(rows);
            input.last_bounds = Some(bounds);
        });
    }
}

fn build_line_runs(
    line_start: usize,
    line_len: usize,
    marked: &Range<usize>,
    base: &TextRun,
) -> Vec<TextRun> {
    // If marked range doesn't overlap this line, single run
    let line_end = line_start + line_len;
    if marked.end <= line_start || marked.start >= line_end {
        return vec![base.clone()];
    }
    let overlap_start = marked.start.max(line_start) - line_start;
    let overlap_end = marked.end.min(line_end) - line_start;
    let mut runs = Vec::new();
    if overlap_start > 0 {
        runs.push(TextRun {
            len: overlap_start,
            ..base.clone()
        });
    }
    runs.push(TextRun {
        len: overlap_end - overlap_start,
        underline: Some(UnderlineStyle {
            color: Some(base.color),
            thickness: px(1.0),
            wavy: false,
        }),
        ..base.clone()
    });
    if overlap_end < line_len {
        runs.push(TextRun {
            len: line_len - overlap_end,
            ..base.clone()
        });
    }
    runs
}

// ── Render ────────────────────────────────────────────────────────

impl Render for ComposeBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font_size = self.font_size;
        let can_send = !self.content.trim().is_empty() && self.can_send();
        let send_color = if can_send {
            theme().accent
        } else {
            with_alpha(theme().text_secondary, 0.5)
        };
        let send_label = if self.busy { "…" } else { "Send" };

        // Vertical padding accounted for: 16px total (py 8 top + bottom).
        // Outer bar has its own p(8). Text area shows up to 8 lines tall.
        let line_h = crate::terminal::line_height(font_size);
        let visible_lines = 8.0_f32;
        let max_h = visible_lines * line_h + 16.0; // + py
        let min_h = line_h + 16.0;

        let text_area = gpui::div()
            .id("compose-text-area")
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .w_full()
            .max_h(px(max_h))
            .min_h(px(min_h))
            .py(PADDING)
            .px(px(12.0))
            .cursor(CursorStyle::IBeam)
            // Not a flex box: that squeezes the text to its own height, and
            // then there is nothing to scroll.
            .font_family(crate::theme::FONT_MONO)
            .text_size(px(font_size))
            .line_height(px(line_h))
            .child(TextElement { input: cx.entity() });

        let send_button = gpui::div()
            .id("compose-send-btn")
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(with_alpha(theme().bg_hover, 0.6))
            .cursor(if can_send {
                CursorStyle::PointingHand
            } else {
                CursorStyle::default()
            })
            .child(
                gpui::div()
                    .text_size(px(font_size - 1.0))
                    .text_color(send_color)
                    .child(send_label),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _event, window, cx| {
                    this.submit(&Submit, window, cx);
                }),
            );

        // 📎 attach button — opens the native file picker.
        let attach_button = gpui::div()
            .id("compose-attach-btn")
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(with_alpha(theme().bg_hover, 0.4))
            .cursor(CursorStyle::PointingHand)
            .child(icon(
                icons::PAPERCLIP,
                font_size + 1.0,
                theme().text_secondary,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this: &mut Self, _event, window, cx| {
                    this.attach_files(&AttachFiles, window, cx);
                }),
            );

        // Right column: Send (top) + Attach (bottom).
        let mut right_column = gpui::div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(send_button);
        if self.attachments_enabled {
            right_column = right_column.child(attach_button);
        }
        // A long paste is a token in the text. This puts all of it there.
        let folded = self.pasted_chunks.iter();
        let folded = folded.filter(|c| self.content.contains(&c.token()));
        let pastes: Vec<_> = folded
            .map(|chunk| {
                let id = chunk.id;
                gpui::div()
                    .flex()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .pt(px(6.0))
                    .text_size(px(font_size - 2.0))
                    .text_color(theme().text_secondary)
                    .child(format!("Pasted {} lines", chunk.lines()))
                    .child(
                        gpui::div()
                            .id(("compose-show-paste", id as usize))
                            .debug_selector(|| "show-paste".to_string())
                            .cursor(CursorStyle::PointingHand)
                            .text_color(theme().accent)
                            .child("Show")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut Self, _event, _window, cx| {
                                    this.show_paste(id, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    )
            })
            .collect();
        let lock = self.lock.clone().map(|reason| {
            gpui::div()
                .id("compose-lock")
                .px(px(8.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(with_alpha(theme().attention, 0.35))
                .bg(with_alpha(theme().attention, 0.07))
                .text_size(px(font_size - 2.0))
                .text_color(theme().text_secondary)
                .child(reason)
        });

        // Attachment cards — one row, wraps. Rendered above the text input when
        // there are attachments. Each card shows filename + ✕ remove button,
        // and a ⚠ warning icon for binary-unreadable formats (PRD D7).
        // Failed attachments (DEV-79) render as dismissable red error chips.
        let attachments_row = if self.attachments.is_empty() && self.attachment_failures.is_empty()
        {
            None
        } else {
            let mut row = gpui::div()
                .flex()
                .flex_wrap()
                .gap(px(4.0))
                .px(px(8.0))
                .py(px(4.0))
                .border_b_1()
                .border_color(with_alpha(theme().bg_hover, 0.5));
            for attachment in &self.attachments {
                let id = attachment.id;
                let label = attachment.display_label();
                let is_image = attachment.is_image;
                let warn = attachment.is_binary_unreadable();
                let kind_icon = if warn {
                    icons::ALERT_TRIANGLE
                } else if is_image {
                    icons::IMAGE
                } else {
                    icons::FILE_TEXT
                };
                let card = gpui::div()
                    .id(ElementId::Name(format!("attachment-card-{id}").into()))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().bg_hover, 0.5))
                    .child(match &attachment.picture {
                        Some(picture) => {
                            super::tool_output::scaled(picture.clone(), (PREVIEW, PREVIEW))
                                .size(px(PREVIEW))
                                .object_fit(gpui::ObjectFit::Contain)
                                .rounded(px(3.0))
                                .into_any_element()
                        }
                        None => icon(kind_icon, font_size - 2.0, theme().text_secondary)
                            .into_any_element(),
                    })
                    .child(
                        gpui::div()
                            .text_size(px(font_size - 2.0))
                            .text_color(if warn {
                                with_alpha(theme().text_primary, 0.9)
                            } else {
                                theme().text_primary
                            })
                            .child(label.clone()),
                    )
                    .child(
                        gpui::div()
                            .id(ElementId::Name(format!("attachment-x-{id}").into()))
                            .cursor(CursorStyle::PointingHand)
                            .child(icon(icons::X, font_size - 2.0, theme().text_secondary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut Self, _event, _window, cx| {
                                    this.remove_attachment(id, cx);
                                }),
                            ),
                    );
                row = row.child(card);
            }
            // DEV-79: inline failure chips (⚠ name — reason  ✕).
            for (index, chip) in self.attachment_failures.iter().enumerate() {
                let reason = chip.failure().unwrap_or("failed to attach").to_string();
                let fail_card = gpui::div()
                    .id(ElementId::Name(format!("attachment-fail-{index}").into()))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().danger, 0.12))
                    .child(icon(icons::ALERT_TRIANGLE, font_size - 2.0, theme().danger))
                    .child(
                        gpui::div()
                            .text_size(px(font_size - 2.0))
                            .text_color(theme().danger)
                            .child(format!("{} — {reason}", chip.name)),
                    )
                    .child(
                        gpui::div()
                            .id(ElementId::Name(format!("attachment-fail-x-{index}").into()))
                            .cursor(CursorStyle::PointingHand)
                            .child(icon(icons::X, font_size - 2.0, theme().danger))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this: &mut Self, _event, _window, cx| {
                                    this.dismiss_failure(index, cx);
                                }),
                            ),
                    );
                row = row.child(fail_card);
            }
            Some(row)
        };

        let attachment_error = self.attachment_error.as_ref().map(|message| {
            gpui::div()
                .px(px(8.0))
                .py(px(5.0))
                .border_b_1()
                .border_color(with_alpha(theme().danger, 0.35))
                .bg(with_alpha(theme().danger, 0.08))
                .text_size(px(font_size - 2.0))
                .text_color(theme().danger)
                .child(message.clone())
        });

        gpui::div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            // ⌘Enter → send. The multi-line input registers an OS text-input
            // handler (`window.handle_input`) which claims the Return keystroke
            // for newline insertion before the `cmd-enter → compose.submit`
            // keybinding can dispatch — so we intercept ⌘Enter here at the
            // key-down level (ahead of the input handler) and submit directly,
            // stopping propagation so no stray newline is inserted (DEV-74).
            .on_key_down(
                cx.listener(|this: &mut Self, event: &KeyDownEvent, window, cx| {
                    let mods = &event.keystroke.modifiers;
                    let taken = !mods.modified()
                        && match event.keystroke.key.as_str() {
                            "tab" => this.accept_choice(true, cx),
                            "escape" => this.dismiss_choices(cx),
                            _ => false,
                        };
                    if taken {
                        cx.stop_propagation();
                        return;
                    }
                    if event.keystroke.key.as_str() == "enter" && mods.platform {
                        this.submit(&Submit, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            // Cursor movement
            .on_action(cx.listener(Self::cursor_left))
            .on_action(cx.listener(Self::cursor_right))
            .on_action(cx.listener(Self::cursor_up))
            .on_action(cx.listener(Self::cursor_down))
            .on_action(cx.listener(Self::cursor_word_left))
            .on_action(cx.listener(Self::cursor_word_right))
            .on_action(cx.listener(Self::cursor_line_start))
            .on_action(cx.listener(Self::cursor_line_end))
            // Selection
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_line_start))
            .on_action(cx.listener(Self::select_line_end))
            .on_action(cx.listener(Self::select_all))
            // Deletion
            .on_action(cx.listener(Self::delete_left))
            .on_action(cx.listener(Self::delete_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::delete_line_left))
            // Clipboard
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            // Newline / submit
            .on_action(cx.listener(Self::insert_newline))
            .on_action(cx.listener(Self::on_submit_key))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::attach_files))
            // External file drop → batch-copy into attachments dir
            .on_drop::<ExternalPaths>(cx.listener(
                |this: &mut Self, paths: &ExternalPaths, _window, cx| {
                    this.add_paths(paths.paths(), cx);
                },
            ))
            // Mouse selection
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .flex_shrink_0()
            .p(px(8.0))
            // Clear of the window's edge (DEV-1932).
            .pb(px(self.clearance))
            .border_t_1()
            .border_color(with_alpha(theme().bg_hover, 0.5))
            .bg(theme().bg_sunken)
            .relative()
            .children(self.render_choices(cx))
            .flex()
            .gap(px(8.0))
            // The text starts level with Send, whatever the buttons' height.
            .items_start()
            .child({
                // Text-input column: optional attachments row on top, then
                // the multi-line text area in a shared rounded container.
                let mut input_col = gpui::div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .rounded(px(6.0))
                    .bg(with_alpha(theme().bg_raised, 0.6))
                    .border_1()
                    .border_color(with_alpha(theme().bg_hover, 0.5))
                    .overflow_hidden();
                if let Some(row) = attachments_row {
                    input_col = input_col.child(row);
                }
                if let Some(error) = attachment_error {
                    input_col = input_col.child(error);
                }
                if let Some(lock) = lock {
                    input_col = input_col.child(lock);
                }
                input_col.children(pastes).child(text_area)
            })
            .child(right_column)
    }
}

/// Replace every `⟪paste-{id}-{n}⟫` sentinel in `content` with the matching
/// chunk's `full_text`. Non-matching sentinels (e.g. user typed one, or the
/// chunk was already consumed) are left as-is.
///
/// Pure function — no GPUI. Tested directly.
/// Classify a path as image vs file by extension, for a failure chip's icon.
fn attachment_kind_for(path: &std::path::Path) -> AttachmentKind {
    let is_image = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "heic"
            )
        })
        .unwrap_or(false);
    if is_image {
        AttachmentKind::Image
    } else {
        AttachmentKind::File
    }
}

/// The list that `/` and `@` open.
#[derive(Default)]
struct Completion {
    commands: Vec<Command>,
    root: Option<PathBuf>,
    asked: Option<Asked>,
    choices: Vec<Choice>,
    /// The chosen one.
    at: usize,
    /// Closed with Escape, until another word asks.
    dismissed: bool,
    files: Option<std::sync::Arc<Vec<String>>>,
    looking: Option<Task<()>>,
}

fn expand_paste_tokens(content: &str, chunks: &[PastedChunk]) -> String {
    // Fast path: no chunks tracked → no substitution possible.
    if chunks.is_empty() {
        return content.to_string();
    }

    let mut out = String::with_capacity(content.len());
    let mut rest = content;

    while let Some(start) = rest.find("⟪paste-") {
        out.push_str(&rest[..start]);
        // Look for the closing `⟫` after the start marker.
        let after_open = &rest[start..];
        if let Some(close) = after_open.find('⟫') {
            let token = &after_open[..close + '⟫'.len_utf8()];
            // Extract the id between "⟪paste-" and the next "-".
            let inner = &token["⟪paste-".len()..token.len() - '⟫'.len_utf8()];
            let id = inner.split('-').next().and_then(|s| s.parse::<u32>().ok());
            match id.and_then(|id| chunks.iter().find(|c| c.id == id)) {
                Some(chunk) => out.push_str(&chunk.full_text),
                None => out.push_str(token),
            }
            rest = &after_open[close + '⟫'.len_utf8()..];
        } else {
            // Malformed / truncated — bail and append the rest as-is.
            out.push_str(after_open);
            return out;
        }
    }

    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_list_takes_the_keys_only_while_it_is_open(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            for command in crate::commands::COMMANDS {
                for key in command.default_keys {
                    cx.bind_keys([command.binding(key, command.context)]);
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("oven.md"), "x").unwrap();
        let (bar, cx) = cx.add_window_view(|_, cx| {
            let mut bar = ComposeBar::new(cx, 13.0, String::new());
            bar.set_commands(completion::built_in().collect());
            bar.set_files_root(dir.path().into());
            bar
        });
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = sent.clone();
        cx.update(|window, cx| {
            let focus = bar.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.subscribe(&bar, move |_, event: &ComposeBarEvent, _| match event {
                ComposeBarEvent::Submit { text, .. } => log.borrow_mut().push(text.clone()),
            })
            .detach();
        });
        let content =
            |cx: &mut gpui::VisualTestContext| bar.read_with(cx, |b, _| b.content.clone());

        cx.simulate_input("/comp");
        cx.simulate_keystrokes("enter");
        assert_eq!(content(cx), "/compact ", "Enter took the first choice");
        assert!(sent.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), ["/compact"]);

        // Typed out in full, one Enter sends it.
        cx.simulate_input("/compact");
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.borrow().len(), 2);

        cx.simulate_input("/c");
        let first = bar.read_with(cx, |b, _| b.choices()[0].text.clone());
        cx.simulate_keystrokes("down");
        cx.simulate_keystrokes("tab");
        assert_ne!(content(cx).trim(), first);
        bar.update(cx, |b, cx| {
            b.content.clear();
            b.selected_range = 0..0;
            cx.notify();
        });

        cx.simulate_input("/zebra");
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.borrow().last().unwrap(), "/zebra", "nothing to choose");

        cx.simulate_input("/comp");
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            sent.borrow().last().unwrap(),
            "/comp",
            "closed, Enter sends"
        );

        cx.simulate_input("read @ov");
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        assert_eq!(content(cx), "read @oven.md ");
    }

    #[gpui::test]
    fn enter_sends_and_shift_enter_adds_a_line(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            for command in crate::commands::COMMANDS {
                for key in command.default_keys {
                    cx.bind_keys([command.binding(key, command.context)]);
                }
            }
        });
        let (bar, cx) = cx.add_window_view(|_, cx| ComposeBar::new(cx, 13.0, String::new()));
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = sent.clone();
        cx.update(|window, cx| {
            let focus = bar.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            cx.subscribe(&bar, move |_, event: &ComposeBarEvent, _| match event {
                ComposeBarEvent::Submit { text, .. } => log.borrow_mut().push(text.clone()),
            })
            .detach();
        });
        cx.simulate_input("one");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("two");
        assert!(sent.borrow().is_empty(), "a new line sends nothing");
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), ["one\ntwo"]);
        cx.simulate_input("three");
        cx.simulate_keystrokes("cmd-enter");
        assert_eq!(*sent.borrow(), ["one\ntwo", "three"], "the old key works");

        // An input method still composes: Enter is its own.
        bar.update_in(cx, |bar, window, cx| {
            bar.replace_and_mark_text_in_range(None, "に", None, window, cx)
        });
        cx.dispatch_action(Submit);
        assert_eq!(sent.borrow().len(), 2);
    }

    /// A box in a window of its own, with the keys bound.
    fn narrow(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<ComposeBar>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            for command in crate::commands::COMMANDS {
                for key in command.default_keys {
                    cx.bind_keys([command.binding(key, command.context)]);
                }
            }
        });
        let (bar, cx) = cx.add_window_view(|_, cx| ComposeBar::new(cx, 13.0, String::new()));
        cx.simulate_resize(size(px(400.0), px(600.0)));
        cx.update(|window, cx| window.focus(&bar.read(cx).focus_handle.clone(), cx));
        (bar, cx)
    }

    fn write(bar: &gpui::Entity<ComposeBar>, cx: &mut gpui::VisualTestContext, text: &str) {
        bar.update(cx, |bar, cx| bar.replace_selection(text, cx));
        cx.run_until_parked();
    }

    /// The caret and the box around it, in the window.
    fn caret(
        bar: &gpui::Entity<ComposeBar>,
        cx: &mut gpui::VisualTestContext,
    ) -> (gpui::Point<Pixels>, Bounds<Pixels>) {
        bar.read_with(cx, |bar, _| {
            let rows = bar.last_layout.as_ref().unwrap();
            let at = bar.last_bounds.unwrap().origin + rows.position(bar.cursor_offset());
            (at, bar.scroll.bounds())
        })
    }

    #[gpui::test]
    fn a_long_line_wraps_and_the_box_stops_at_eight_rows(cx: &mut gpui::TestAppContext) {
        let (bar, cx) = narrow(cx);
        let line = px(crate::terminal::line_height(13.0));
        write(&bar, cx, "bread");
        assert_eq!(caret(&bar, cx).1.size.height, line + PADDING * 2.0);

        write(&bar, cx, &" bread".repeat(19));
        let (at, seen) = caret(&bar, cx);
        let rows = seen.size.height - PADDING * 2.0;
        assert!(rows > line * 2.0 && rows < line * 8.0, "{rows:?}");
        assert!(at.x < seen.right(), "{at:?} {seen:?}");

        write(&bar, cx, &" bread".repeat(300));
        let (at, seen) = caret(&bar, cx);
        assert_eq!(seen.size.height, line * 8.0 + PADDING * 2.0);
        assert!(at.y > seen.top() && at.y + line <= seen.bottom(), "{at:?}");

        // Back at the start, and it is there to see.
        bar.update(cx, |bar, cx| bar.move_to(0, cx));
        cx.run_until_parked();
        let (at, seen) = caret(&bar, cx);
        assert!(at.y >= seen.top() && at.y + line <= seen.bottom(), "{at:?}");
    }

    #[gpui::test]
    fn up_and_down_go_by_what_is_on_screen(cx: &mut gpui::TestAppContext) {
        let (bar, cx) = narrow(cx);
        write(&bar, cx, &"bread ".repeat(30));
        write(&bar, cx, "\nrye\n");
        write(&bar, cx, &"wheat ".repeat(30));
        bar.update(cx, |bar, cx| bar.move_to(20, cx));
        cx.run_until_parked();
        let start = caret(&bar, cx).0;
        let mut seen = vec![start];
        let rows = bar.read_with(cx, |b, _| b.last_layout.as_ref().unwrap().height());
        let line = px(crate::terminal::line_height(13.0));
        let rows = (rows / line).round() as usize;
        let (mut offsets, offset) = (Vec::new(), |b: &ComposeBar| b.cursor_offset());
        for _ in 1..rows {
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
            offsets.push(bar.read_with(cx, |b, _| offset(b)));
            seen.push(caret(&bar, cx).0);
        }
        assert!(offsets.windows(2).all(|w| w[0] < w[1]), "{offsets:?}");
        // The same distance across again, after the short row between.
        let last = seen.last().unwrap();
        assert!((last.x - start.x).abs() < px(8.0), "{seen:?}");
        for _ in 1..rows {
            cx.simulate_keystrokes("up");
            cx.run_until_parked();
        }
        assert_eq!(bar.read_with(cx, |b, _| offset(b)), 20);
        cx.simulate_keystrokes("up");
        assert_eq!(bar.read_with(cx, |b, _| offset(b)), 0);
    }

    #[gpui::test]
    fn a_click_lands_where_it_was_made(cx: &mut gpui::TestAppContext) {
        let (bar, cx) = narrow(cx);
        write(&bar, cx, &"bread ".repeat(30));
        let half = px(crate::terminal::line_height(13.0) * 0.5);
        for offset in [0, 3, 58, 100, 131, 180] {
            bar.update(cx, |bar, cx| bar.move_to(offset, cx));
            cx.run_until_parked();
            let (at, _) = caret(&bar, cx);
            bar.update(cx, |bar, cx| bar.move_to(7, cx));
            cx.run_until_parked();
            cx.simulate_click(at + point(px(0.5), half), Default::default());
            assert_eq!(bar.read_with(cx, |b, _| b.cursor_offset()), offset);
        }
    }

    #[gpui::test]
    fn the_caret_stays_on_the_row_it_was_put_on(cx: &mut gpui::TestAppContext) {
        let (bar, cx) = narrow(cx);
        write(&bar, cx, &"bread ".repeat(30));
        bar.update(cx, |bar, cx| bar.move_to(0, cx));
        cx.run_until_parked();
        let (first, seen) = caret(&bar, cx);
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let second = caret(&bar, cx).0;
        assert_eq!(second.x, first.x, "the start of the second row");
        assert!(second.y > first.y);

        // Past the end of the first row, which goes on in the second.
        let past = point(seen.right() - px(14.0), first.y + px(4.0));
        cx.simulate_click(past, Default::default());
        cx.run_until_parked();
        let end = caret(&bar, cx).0;
        assert_eq!(end.y, first.y);
        assert!(end.x > first.x + px(200.0), "{end:?}");
    }

    #[gpui::test]
    fn a_long_paste_can_be_shown_and_edited(cx: &mut gpui::TestAppContext) {
        let (bar, cx) = narrow(cx);
        let long: Vec<_> = (0..45).map(|n| format!("loaf {n}")).collect();
        let long = long.join("\n");
        write(&bar, cx, "See: ");
        cx.write_to_clipboard(ClipboardItem::new_string(long.clone()));
        bar.update_in(cx, |bar, window, cx| bar.paste(&Paste, window, cx));
        write(&bar, cx, " ok?");
        assert!(bar.read_with(cx, |b, _| b.content.len()) < 40);
        let show = cx.debug_bounds("show-paste").expect("a way to see it");
        cx.simulate_click(show.center(), Default::default());
        let text = bar.read_with(cx, |b, _| b.content.clone());
        assert_eq!(text, format!("See: {long} ok?"));
        assert!(bar.read_with(cx, |b, _| b.pasted_chunks.is_empty()));
    }

    #[gpui::test]
    fn pasted_images_are_numbered_within_their_message(cx: &mut gpui::TestAppContext) {
        let session = format!("test-paste-{}", Uuid::new_v4());
        let id = session.clone();
        let (bar, cx) = cx.add_window_view(|_, cx| ComposeBar::new(cx, 13.0, id));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 2)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.into_inner());
        let paste = |cx: &mut gpui::VisualTestContext| {
            cx.write_to_clipboard(ClipboardItem::new_image(&image));
            bar.update_in(cx, |bar, window, cx| bar.paste(&Paste, window, cx));
        };
        let names = |cx: &mut gpui::VisualTestContext| {
            bar.read_with(cx, |bar, _| {
                let names = bar.attachments.iter().map(|a| a.original_name.clone());
                names.collect::<Vec<_>>()
            })
        };
        paste(cx);
        paste(cx);
        assert_eq!(names(cx), ["Image 1", "Image 2"]);
        bar.read_with(cx, |bar, _| {
            let second = &bar.attachments[1];
            assert_eq!(second.picture.as_ref().map(|p| p.width), Some(4));
            // The agent hears the same number, next to the file.
            let path = second.path.display();
            assert_eq!(second.mention(), format!("Image 2: @{path}"));
        });

        // The text may say "Image 2" by now, so it stays Image 2.
        bar.update(cx, |bar, cx| {
            let first = bar.attachments[0].id;
            bar.remove_attachment(first, cx);
        });
        paste(cx);
        assert_eq!(names(cx), ["Image 2", "Image 3"]);

        bar.update_in(cx, |bar, window, cx| bar.submit(&Submit, window, cx));
        paste(cx);
        assert_eq!(names(cx), ["Image 1"], "a new message starts again");
        attachments::cleanup_session(&session);
    }

    #[test]
    fn expansion_no_chunks_returns_verbatim() {
        let chunks: Vec<PastedChunk> = vec![];
        assert_eq!(expand_paste_tokens("hello world", &chunks), "hello world");
        assert_eq!(expand_paste_tokens("", &chunks), "");
    }

    #[test]
    fn attachment_kind_classifies_images_by_extension() {
        use std::path::Path;
        assert_eq!(
            attachment_kind_for(Path::new("/tmp/shot.PNG")),
            AttachmentKind::Image
        );
        assert_eq!(
            attachment_kind_for(Path::new("a/b/pic.jpeg")),
            AttachmentKind::Image
        );
        assert_eq!(
            attachment_kind_for(Path::new("notes.md")),
            AttachmentKind::File
        );
        assert_eq!(
            attachment_kind_for(Path::new("no_ext")),
            AttachmentKind::File
        );
    }

    #[test]
    fn expansion_replaces_matching_token() {
        let chunks = vec![PastedChunk {
            id: 0,
            full_text: "line1\nline2\nline3".to_string(),
        }];
        let input = "Look at this: ⟪paste-0-3⟫ please.";
        let out = expand_paste_tokens(input, &chunks);
        assert_eq!(out, "Look at this: line1\nline2\nline3 please.");
    }

    #[test]
    fn expansion_handles_multiple_tokens() {
        let chunks = vec![
            PastedChunk {
                id: 0,
                full_text: "FIRST".into(),
            },
            PastedChunk {
                id: 1,
                full_text: "SECOND".into(),
            },
        ];
        let input = "A ⟪paste-0-1⟫ B ⟪paste-1-1⟫ C";
        assert_eq!(expand_paste_tokens(input, &chunks), "A FIRST B SECOND C");
    }

    #[test]
    fn expansion_leaves_unknown_id_intact() {
        let chunks = vec![PastedChunk {
            id: 0,
            full_text: "KNOWN".into(),
        }];
        let input = "X ⟪paste-0-1⟫ Y ⟪paste-99-1⟫ Z";
        assert_eq!(
            expand_paste_tokens(input, &chunks),
            "X KNOWN Y ⟪paste-99-1⟫ Z"
        );
    }

    #[test]
    fn expansion_tolerates_malformed_token() {
        let chunks = vec![PastedChunk {
            id: 0,
            full_text: "OK".into(),
        }];
        // Missing close bracket — we emit what we have and return.
        let input = "before ⟪paste-0-1 tail";
        assert_eq!(
            expand_paste_tokens(input, &chunks),
            "before ⟪paste-0-1 tail"
        );
    }

    #[test]
    fn threshold_constant_is_20() {
        assert_eq!(LONG_PASTE_THRESHOLD, 20);
    }
}
