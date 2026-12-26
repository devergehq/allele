//! The one settings row (DEV-1511, frame S1).
//!
//! Every row in an Allele-scope pane reads the same way, left to right:
//!
//! ```text
//! | Label                       | control | source chip      | Reset |
//! | help text under the label   |         | "Default" / …    |       |
//! ```
//!
//! What the setting does, the control, whether the value is still the
//! default, and a way back to it. The help text sits directly under its own
//! label rather than in a paragraph between cards.
//!
//! Search (DEV-1513) shows these same rows as its results: a pane describes
//! each row once as a [`SettingSpec`] and builds it with [`SettingRow::of`],
//! and a result adds a breadcrumb and marks the words that matched. A row
//! opened from a result is highlighted and scrolled to through [`PaneFocus`].
//!
//! At Allele scope a pane's [`Source`] says *default* or *changed*. At a
//! workspace or project scope (DEV-1512) the row works out its own source from
//! its key and the scope being shown ([`with_scope`], [`super::scope::RowState`]):
//! "From LightHouse", "Overrides Allele: 24 hours", "From allele.json",
//! "Allele only". Reset then returns the key to the scope above, whatever
//! the pane's own Reset would have done; an overridden row gets an accent bar;
//! and any row can open its chain, Allele to project, to show which value
//! wins. Like the search highlight, this is applied here, once: a pane on
//! rows gets it free.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;

use super::scope::{Lock, RowState, ScopeView, Target};
use super::search::{highlight_ranges, SettingSpec};
use crate::theme::{theme, with_alpha, FONT_MONO, TEXT_SM, TEXT_XS};
use crate::workspace::resolve::{Scope, ADDITIVE};

/// Width of the source-chip column, so chips line up down a pane.
const CHIP_COLUMN: f32 = 176.0;
/// Width of the Reset column, kept even when a row has nothing to reset.
const RESET_COLUMN: f32 = 44.0;

/// Where a row's value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// Allele's default, untouched.
    Default,
    /// Set to something other than Allele's default. Carries the default,
    /// worded as the chip shows it ("Off", "13 pt", "24 hours").
    Changed { default: SharedString },
}

/// How a source chip is drawn. A tone, not a source, so new sources can share
/// the existing looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChipTone {
    /// Faint text, no fill: nothing to notice.
    Plain,
    /// Accent fill: this value was chosen here.
    Accent,
    /// Teal fill: the value comes from a versioned file in the repo.
    Teal,
    /// Danger fill: the value's source is broken.
    Danger,
}

impl Source {
    /// `Default` when `value == default`, otherwise `Changed`, with the
    /// default worded by `describe`.
    pub(crate) fn of<T: PartialEq + ?Sized>(
        value: &T,
        default: &T,
        describe: impl FnOnce(&T) -> String,
    ) -> Self {
        if value == default {
            Source::Default
        } else {
            Source::Changed {
                default: describe(default).into(),
            }
        }
    }

    /// For an on/off setting.
    pub(crate) fn of_bool(value: bool, default: bool) -> Self {
        Self::of(&value, &default, |d| on_off(*d).to_string())
    }

    /// The words on the chip.
    pub(crate) fn chip_text(&self) -> SharedString {
        match self {
            Source::Default => "Default".into(),
            Source::Changed { default } => format!("Changed \u{b7} default {default}").into(),
        }
    }

    pub(crate) fn tone(&self) -> ChipTone {
        match self {
            Source::Default => ChipTone::Plain,
            Source::Changed { .. } => ChipTone::Accent,
        }
    }

    /// Whether Reset has somewhere to go.
    pub(crate) fn is_changed(&self) -> bool {
        matches!(self, Source::Changed { .. })
    }
}

/// "On" / "Off", as chips and readouts word a switch.
pub(crate) fn on_off(value: bool) -> &'static str {
    if value {
        "On"
    } else {
        "Off"
    }
}

type ResetHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

/// One settings row. Build it, then use it as an element.
pub(crate) struct SettingRow {
    id: ElementId,
    label: SharedString,
    help: Option<SharedString>,
    key: Option<&'static str>,
    new_here: bool,
    control: Option<AnyElement>,
    body: Option<AnyElement>,
    chip: Option<(SharedString, ChipTone)>,
    changed: bool,
    on_reset: Option<ResetHandler>,
    breadcrumb: Option<AnyElement>,
    query: Option<String>,
    selected: bool,
}

impl SettingRow {
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            help: None,
            key: None,
            new_here: false,
            control: None,
            body: None,
            chip: None,
            changed: false,
            on_reset: None,
            breadcrumb: None,
            query: None,
            selected: false,
        }
    }

    /// The row `spec` describes: its id, label, help and key. Panes on rows
    /// build every row this way, so search and the pane say the same thing.
    pub(crate) fn of(spec: &'static SettingSpec) -> Self {
        let row = Self::new(spec.id, spec.label).help(spec.help);
        match spec.key {
            Some(key) => row.key(key),
            None => row,
        }
    }

    /// Where the row lives ("Sessions › Archives"), above the label. Search
    /// results carry one, since they are shown away from their pane.
    pub(crate) fn breadcrumb(mut self, breadcrumb: impl IntoElement) -> Self {
        self.breadcrumb = Some(breadcrumb.into_any_element());
        self
    }

    /// Mark the words of `query` (normalised) in the label and help.
    pub(crate) fn matching(mut self, query: &str) -> Self {
        self.query = Some(query.to_string());
        self
    }

    /// Draw the row as the keyboard's current result.
    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// One or two sentences under the label: what it does, not how.
    pub(crate) fn help(mut self, help: impl Into<SharedString>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// The `settings.json` key, shown small under the help so a row can be
    /// matched to the file.
    pub(crate) fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }

    /// Tag a setting that had no UI before this pane gave it a row.
    pub(crate) fn new_here(mut self) -> Self {
        self.new_here = true;
        self
    }

    /// The control, in the column after the label.
    pub(crate) fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }

    /// Full-width content under the label and help (a list of paths, a
    /// preview), for controls too wide for the control column.
    pub(crate) fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    /// Where the value comes from. Rows without one (an action, a read-only
    /// fact) leave the chip column empty.
    pub(crate) fn source(mut self, source: Source) -> Self {
        self.changed = source.is_changed();
        self.chip = Some((source.chip_text(), source.tone()));
        self
    }

    /// A chip that is not a value's source, such as a project's summary
    /// ("3 of its own"). Reset stays hidden.
    pub(crate) fn chip(mut self, text: impl Into<SharedString>, tone: ChipTone) -> Self {
        self.chip = Some((text.into(), tone));
        self
    }

    /// What Reset does. Shown only while the source says the value changed.
    pub(crate) fn on_reset(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_reset = Some(Box::new(handler));
        self
    }

    /// Whether "Show only overrides" keeps this row: at Allele scope, a
    /// value changed from its default; below it, one set at this scope.
    /// Always, when the toggle is off.
    pub(crate) fn shown(&self) -> bool {
        let Some(view) = current_scope() else {
            return true;
        };
        if !view.only_overrides {
            return true;
        }
        match view.state(self.key, pane_allele_only()) {
            Some(state) => state.is_own(),
            None if view.scope() == Scope::Allele => self.changed,
            None => false,
        }
    }

    fn build(mut self) -> Stateful<Div> {
        let view = current_scope();
        let state = view
            .as_ref()
            .and_then(|v| v.state(self.key, pane_allele_only()));
        let row_id = element_id_text(&self.id);
        // Below Allele the scope, not the pane, says where the value comes
        // from and what Reset does.
        let mut action: Option<AnyElement> = None;
        let mut expandable = false;
        if let (Some(view), Some(state)) = (&view, &state) {
            self.chip = Some((state.chip_text().into(), tone_of(state)));
            self.changed = state.is_own();
            self.on_reset = None;
            if let (true, Some(key)) = (state.is_own(), self.key) {
                let window = view.window.clone();
                self.on_reset = Some(Box::new(move |_, _, cx| {
                    window
                        .update(cx, |this, cx| this.reset_scoped(key, cx))
                        .ok();
                }));
            }
            action = scope_action(view, state, &row_id);
            if state.is_locked() {
                self.control = self.control.map(locked);
                self.body = self.body.map(locked);
            }
            expandable = self.key.is_some() && !matches!(state, RowState::Locked(_));
        }
        let open = expandable && view.as_ref().is_some_and(|v| v.expanded.contains(&row_id));
        if open {
            if let (Some(view), Some(key)) = (&view, self.key) {
                let chain = chain_view(view, key, &row_id);
                self.body = Some(match self.body.take() {
                    Some(body) => div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(body)
                        .child(chain)
                        .into_any_element(),
                    None => chain.into_any_element(),
                });
            }
        }
        // At Allele scope, a value something overrides says who follows it.
        let impact = view
            .as_ref()
            .filter(|v| v.scope() == Scope::Allele)
            .zip(self.key)
            .and_then(|(v, key)| {
                v.impact
                    .get(key)
                    .and_then(|i| i.line(ADDITIVE.contains(&key)))
            });
        let own = state.as_ref().is_some_and(RowState::is_own);
        let dimmed = state
            .as_ref()
            .is_some_and(|s| matches!(s, RowState::Locked(_)));

        let query = self.query.as_deref();
        let mut title = div().flex().flex_row().items_center().gap(px(6.0)).child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(theme().text_primary)
                .child(marked(self.label, query)),
        );
        if self.new_here {
            title = title.child(tag("new here"));
        }

        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(2.0))
            .children(self.breadcrumb)
            .child(title);
        if let Some(help) = self.help {
            text = text.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_muted)
                    .child(marked(help, query)),
            );
        }
        if let Some(key) = self.key {
            text = text.child(
                div()
                    .text_size(px(10.0))
                    .font_family(FONT_MONO)
                    .text_color(theme().text_ghost)
                    .child(marked(key.into(), query)),
            );
        }
        if let Some(impact) = impact {
            text = text.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().accent)
                    .child(impact),
            );
        }

        let changed = self.changed;
        let chip_id = SharedString::from(format!("{row_id}-chip"));
        let toggle = view
            .as_ref()
            .filter(|_| expandable)
            .map(|v| (v.window.clone(), row_id.clone()));
        let chip_column = div()
            .id(chip_id)
            .w(px(CHIP_COLUMN))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .children(self.chip.map(|(text, tone)| chip(text, tone)))
            .when_some(toggle, |d, (window, id)| {
                d.cursor_pointer()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme().text_faint)
                            .child(if open { "\u{2303}" } else { "\u{2304}" }),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        let id = id.clone();
                        window
                            .update(cx, |this, cx| this.toggle_expanded(id, cx))
                            .ok();
                    })
            });
        let reset_id = SharedString::from(format!("{}-reset", element_id_text(&self.id)));
        let reset = div()
            .w(px(RESET_COLUMN))
            .flex_shrink_0()
            .flex()
            .justify_end();
        let reset = match (changed, self.on_reset, action) {
            (_, _, Some(action)) => reset.child(action),
            (true, Some(handler), None) => reset.child(
                div()
                    .id(reset_id.clone())
                    .debug_selector(move || reset_id.to_string())
                    .cursor_pointer()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_muted)
                    .hover(|s| s.text_color(theme().text_primary))
                    .child("Reset")
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        cx.stop_propagation();
                        handler(event, window, cx);
                    }),
            ),
            _ => reset,
        };

        let top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(text)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .children(self.control),
            )
            .child(chip_column)
            .child(reset);

        let focused = PANE_FOCUS.with(|focus| {
            let focus = focus.borrow();
            focus
                .as_ref()
                .filter(|f| {
                    f.row.as_ref().map(|r| r.as_ref()) == Some(element_id_text(&self.id).as_str())
                })
                .map(|f| f.anchor.clone())
        });
        // Opened from search: stronger than the keyboard cursor's tint, and
        // no border, so nothing shifts when the highlight fades.
        let tint = if focused.is_some() {
            Some(0.18)
        } else if self.selected {
            Some(0.10)
        } else {
            None
        };

        let selector = format!("row-{row_id}");
        div()
            .id(self.id)
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(10.0))
            .when_some(tint, |d, alpha| d.bg(with_alpha(theme().accent, alpha)))
            .anchor_scroll(focused)
            .when(own, |d| {
                d.border_l_2()
                    .border_color(theme().accent)
                    .when(tint.is_none(), |d| d.bg(with_alpha(theme().accent, 0.06)))
            })
            .when(dimmed, |d| d.opacity(0.6))
            .child(top)
            .children(self.body)
    }
}

/// The chip's look for a scope state.
fn tone_of(state: &RowState) -> ChipTone {
    match state {
        RowState::Overrides { .. } | RowState::SetHere { .. } | RowState::Adds { .. } => {
            ChipTone::Accent
        }
        RowState::FromRepo => ChipTone::Teal,
        RowState::Inherited { .. } | RowState::NotSet | RowState::Locked(_) => ChipTone::Plain,
    }
}

/// What sits in the Reset column of a row this scope cannot change: Open ›
/// to the scope that can, or Repo › to the repo's allele.json.
fn scope_action(view: &ScopeView, state: &RowState, row_id: &str) -> Option<AnyElement> {
    let target = match state {
        RowState::Locked(Lock::AlleleOnly) => Some(Target::Allele),
        RowState::Locked(Lock::WorkspaceOnly) => view
            .target
            .workspace()
            .map(|file| Target::Workspace(file.to_path_buf())),
        RowState::FromRepo => None,
        _ => return None,
    };
    let window = view.window.clone();
    let (label, suffix) = match target {
        Some(_) => ("Open \u{203a}", "open"),
        None => ("Repo \u{203a}", "repo"),
    };
    let id = format!("{row_id}-{suffix}");
    Some(
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id)
            .cursor_pointer()
            .text_size(px(TEXT_XS))
            .text_color(theme().accent)
            .hover(|s| s.text_color(theme().lavender))
            .child(label)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                let target = target.clone();
                window
                    .update(cx, |this, cx| match target {
                        Some(target) => this.set_target(target, cx),
                        None => this.open_repo_file(cx),
                    })
                    .ok();
            })
            .into_any_element(),
    )
}

/// `element`, shown but not usable: the scope cannot change it.
fn locked(element: AnyElement) -> AnyElement {
    div()
        .relative()
        .child(element)
        .child(div().absolute().top_0().left_0().size_full().occlude())
        .into_any_element()
}

/// The whole chain for `key`: each scope's value, which one is in use, and a
/// way to that scope (S8, "Where this value comes from").
fn chain_view(view: &ScopeView, key: &'static str, row_id: &str) -> Div {
    let scope = view.scope();
    let links: Vec<_> = super::scope::chain(&view.resolution, key)
        .into_iter()
        .filter(|l| l.scope <= scope || (l.scope == Scope::Repo && l.value.is_some()))
        .collect();
    let winner = links
        .iter()
        .rposition(|l| l.value.is_some())
        .unwrap_or_default();
    let additive = ADDITIVE.contains(&key);
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));
    for (i, link) in links.iter().enumerate() {
        if i > 0 {
            row = row.child(
                div()
                    .text_size(px(TEXT_XS))
                    .text_color(theme().text_ghost)
                    .child("\u{2192}"),
            );
        }
        let used = if additive {
            link.value.is_some()
        } else {
            i == winner
        };
        let value = match &link.value {
            Some(v) => super::scope::describe(key, Some(v)),
            None => "not set".into(),
        };
        let go = match link.scope {
            Scope::Allele if scope != Scope::Allele => Some(Target::Allele),
            Scope::Workspace if scope == Scope::Project => view
                .target
                .workspace()
                .map(|f| Target::Workspace(f.to_path_buf())),
            _ => None,
        };
        let note = match (&go, used) {
            (Some(_), true) => "in use \u{b7} go there \u{203a}",
            (Some(_), false) => "go there \u{203a}",
            (None, true) if link.scope == scope => "in use \u{b7} set here",
            (None, true) => "in use",
            (None, false) if link.scope == scope => "inherits",
            (None, false) => "",
        };
        let window = view.window.clone();
        let step_id = format!("{row_id}-chain-{}", link.scope as usize);
        let mut step = div()
            .id(SharedString::from(step_id.clone()))
            .debug_selector(move || step_id)
            .flex()
            .flex_col()
            .gap(px(1.0))
            .min_w(px(120.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if used {
                theme().accent
            } else {
                with_alpha(theme().border_subtle, 0.8)
            })
            .bg(if used {
                with_alpha(theme().accent, 0.08)
            } else {
                theme().bg_sunken
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(TEXT_XS))
                            .text_color(theme().text_primary)
                            .child(view.name(link.scope)),
                    )
                    .child(
                        div()
                            .text_size(px(TEXT_XS))
                            .font_family(FONT_MONO)
                            .text_color(if link.value.is_some() {
                                theme().text_secondary
                            } else {
                                theme().text_ghost
                            })
                            .child(value),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(if used {
                        theme().accent
                    } else {
                        theme().text_faint
                    })
                    .child(note),
            );
        if let Some(target) = go {
            step = step
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    let target = target.clone();
                    window
                        .update(cx, |this, cx| this.set_target(target, cx))
                        .ok();
                });
        }
        row = row.child(step);
    }
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(10.0))
                .text_color(theme().text_faint)
                .child("Where this value comes from"),
        )
        .child(row)
}

/// `text` with the words of `query` marked, or plain when there is no query.
fn marked(text: SharedString, query: Option<&str>) -> AnyElement {
    let ranges = query
        .map(|q| highlight_ranges(&text, q))
        .unwrap_or_default();
    if ranges.is_empty() {
        return text.into_any_element();
    }
    let style = HighlightStyle {
        background_color: Some(with_alpha(theme().warning, 0.4)),
        color: Some(theme().text_primary),
        ..Default::default()
    };
    StyledText::new(text)
        .with_highlights(ranges.into_iter().map(|r| (r, style)))
        .into_any_element()
}

/// A row a pane should highlight and scroll to, set while that pane renders.
///
/// Opening a search result shows the row's pane with the row highlighted
/// (DEV-1513). Every pane builds its rows with [`SettingRow`] and its frame
/// with [`pane`], so the highlight is applied here, once, rather than threaded
/// through each pane's `render`: a pane that moves onto rows gets it free.
#[derive(Clone)]
pub(crate) struct PaneFocus {
    /// The scroll state of the pane the row is in.
    pub scroll: ScrollHandle,
    /// Where the highlighted row was last laid out, to scroll it into view.
    pub anchor: ScrollAnchor,
    /// The highlighted row's element id, while the highlight lasts.
    pub row: Option<SharedString>,
}

impl PaneFocus {
    pub(crate) fn new(row: &'static str) -> Self {
        let scroll = ScrollHandle::new();
        Self {
            anchor: ScrollAnchor::for_handle(scroll.clone()),
            scroll,
            row: Some(row.into()),
        }
    }
}

thread_local! {
    static PANE_FOCUS: RefCell<Option<PaneFocus>> = const { RefCell::new(None) };
    static SCOPE: RefCell<Option<Rc<ScopeView>>> = const { RefCell::new(None) };
    static PANE_ALLELE_ONLY: Cell<bool> = const { Cell::new(false) };
}

/// Run `render` with rows drawn at `view`'s scope (DEV-1512).
pub(crate) fn with_scope<R>(view: Rc<ScopeView>, render: impl FnOnce() -> R) -> R {
    struct Reset(Option<Rc<ScopeView>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let previous = self.0.take();
            SCOPE.with(|s| *s.borrow_mut() = previous);
        }
    }
    let previous = SCOPE.with(|s| s.borrow_mut().replace(view));
    let _reset = Reset(previous);
    render()
}

/// Run `render` with its rows belonging to a pane about this Mac, so a row
/// with no key is Allele-only too (Machines, Sync, Browser, Infrastructure).
pub(crate) fn with_pane_allele_only<R>(allele_only: bool, render: impl FnOnce() -> R) -> R {
    let previous = PANE_ALLELE_ONLY.with(|c| c.replace(allele_only));
    let result = render();
    PANE_ALLELE_ONLY.with(|c| c.set(previous));
    result
}

fn current_scope() -> Option<Rc<ScopeView>> {
    SCOPE.with(|s| s.borrow().clone())
}

fn pane_allele_only() -> bool {
    PANE_ALLELE_ONLY.with(Cell::get)
}

/// Run `render` with `focus` applied to the pane and rows it builds.
pub(crate) fn with_focus<R>(focus: Option<&PaneFocus>, render: impl FnOnce() -> R) -> R {
    struct Reset(Option<PaneFocus>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let previous = self.0.take();
            PANE_FOCUS.with(|f| *f.borrow_mut() = previous);
        }
    }
    let previous = PANE_FOCUS.with(|f| std::mem::replace(&mut *f.borrow_mut(), focus.cloned()));
    let _reset = Reset(previous);
    render()
}

impl IntoElement for SettingRow {
    type Element = Stateful<Div>;

    fn into_element(self) -> Self::Element {
        self.build()
    }
}

fn element_id_text(id: &ElementId) -> String {
    match id {
        ElementId::Name(name) => name.to_string(),
        other => format!("{other:?}"),
    }
}

/// A chip in `tone`: plain text, or a tinted pill.
pub(crate) fn chip(text: impl Into<SharedString>, tone: ChipTone) -> Div {
    let text = text.into();
    let color = match tone {
        ChipTone::Plain => {
            return div()
                .text_size(px(TEXT_XS))
                .text_color(theme().text_faint)
                .child(text)
        }
        ChipTone::Accent => theme().accent,
        ChipTone::Teal => theme().teal,
        ChipTone::Danger => theme().danger,
    };
    div()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(with_alpha(color, 0.18))
        .text_size(px(TEXT_XS))
        .text_color(color)
        .child(text)
}

/// Small green tag beside a label or nav item ("new here", "new").
pub(crate) fn tag(text: &'static str) -> Div {
    div()
        .px(px(5.0))
        .rounded_full()
        .bg(with_alpha(theme().success, 0.16))
        .text_size(px(9.0))
        .text_color(theme().success)
        .child(text)
}

/// A group of rows under an uppercase heading, in one card with a divider
/// between rows.
pub(crate) fn group(heading: &'static str, rows: Vec<AnyElement>) -> Div {
    group_with(heading.to_uppercase(), None, rows)
}

/// [`group`] with any heading text, and something on the heading's right
/// (the file a scope's results are saved in, or "peers.json").
pub(crate) fn group_with(
    heading: impl Into<SharedString>,
    extra: Option<AnyElement>,
    rows: Vec<AnyElement>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme().text_faint)
                        .child(heading.into()),
                )
                .children(extra),
        )
        .child(rows_card(rows))
}

/// Rows in one card with a divider between them.
pub(crate) fn rows_card(rows: Vec<AnyElement>) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .rounded(px(crate::theme::RADIUS_LG))
        .bg(with_alpha(theme().bg_raised, 0.4))
        .border_1()
        .border_color(with_alpha(theme().border_subtle, 0.6));
    for (i, row) in rows.into_iter().enumerate() {
        card = card.child(
            div()
                .when(i > 0, |d| {
                    d.border_t_1()
                        .border_color(with_alpha(theme().border_subtle, 0.6))
                })
                .child(row),
        );
    }
    card
}

/// A clickable on/off switch for a row's control column.
pub(crate) fn switch(
    id: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.to_string();
    div()
        .id(id.clone())
        .debug_selector(|| selector)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        .child(super::widgets::toggle_switch(format!("{id}-knob"), enabled))
}

/// Every option side by side, the chosen one filled.
pub(crate) fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, &'static str)],
    chosen: T,
    on_choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> Div {
    let on_choose = Rc::new(on_choose);
    let mut bar = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_sunken)
        .overflow_hidden();
    for (i, (value, label)) in options.iter().copied().enumerate() {
        let on_choose = on_choose.clone();
        let option = div()
            .id(SharedString::from(format!("{id}-{i}")))
            .debug_selector(|| format!("{id}-{i}"))
            .cursor_pointer()
            .h(px(22.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .whitespace_nowrap()
            .text_size(px(TEXT_XS))
            .child(label)
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                cx.stop_propagation();
                on_choose(value, w, cx);
            });
        bar = bar.child(if value == chosen {
            option.bg(theme().accent).text_color(theme().text_on_accent)
        } else {
            option
                .text_color(theme().text_secondary)
                .hover(|s| s.bg(theme().bg_raised))
        });
    }
    bar
}

/// `−  readout  +`, each button live only when it can move the value.
pub(crate) fn stepper(
    id: &'static str,
    readout: impl Into<SharedString>,
    can_decrease: bool,
    can_increase: bool,
    on_decrease: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    on_increase: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let button = |suffix: &str, label: &'static str, enabled: bool| {
        let base = div()
            .id(SharedString::from(format!("{id}-{suffix}")))
            .debug_selector(|| format!("{id}-{suffix}"))
            .w(px(24.0))
            .h(px(22.0))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .text_color(if enabled {
                theme().text_primary
            } else {
                theme().text_dim
            })
            .child(label);
        if enabled {
            base.cursor_pointer().hover(|s| s.bg(theme().bg_raised))
        } else {
            base
        }
    };
    let minus = button("minus", "\u{2212}", can_decrease);
    let minus = if can_decrease {
        minus.on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_decrease(e, w, cx);
        })
    } else {
        minus
    };
    let plus = button("plus", "+", can_increase);
    let plus = if can_increase {
        plus.on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_increase(e, w, cx);
        })
    } else {
        plus
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_sunken)
        .overflow_hidden()
        .child(minus)
        .child(
            div()
                .min_w(px(72.0))
                .h(px(22.0))
                .px(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_r_1()
                .border_color(theme().border_default)
                .text_size(px(TEXT_SM))
                .text_color(theme().text_primary)
                .child(readout.into()),
        )
        .child(plus)
}

/// A small bordered button for a row's control column.
pub(crate) fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .cursor_pointer()
        .px(px(10.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme().border_default)
        .bg(theme().bg_sunken)
        .text_size(px(TEXT_XS))
        .text_color(theme().text_primary)
        .hover(|s| s.bg(theme().bg_raised))
        .child(label.into())
        .on_mouse_down(MouseButton::Left, move |e, w, cx| {
            cx.stop_propagation();
            on_click(e, w, cx);
        })
}

/// A text field sized for a row's control column. A bare `input_frame` is
/// `flex_1` with a zero basis, so it collapses without a sized parent.
pub(crate) fn text_field(input: Entity<crate::text_input::TextInput>) -> Div {
    div()
        .w(px(180.0))
        .flex()
        .child(super::widgets::input_frame(input))
}

/// `pane` with one group per heading of `specs`, each row built by `build`
/// (the pane's `setting`). A row `build` declines is left out, and so is a
/// group left with none.
pub(crate) fn spec_groups(
    pane: Stateful<Div>,
    specs: &'static [SettingSpec],
    mut build: impl FnMut(&'static SettingSpec) -> Option<SettingRow>,
) -> Stateful<Div> {
    super::search::grouped(specs)
        .into_iter()
        .fold(pane, |pane, (heading, specs)| {
            let rows: Vec<AnyElement> = specs
                .into_iter()
                .filter_map(&mut build)
                .filter(SettingRow::shown)
                .map(IntoElement::into_any_element)
                .collect();
            if rows.is_empty() {
                pane
            } else {
                pane.child(group(heading, rows))
            }
        })
}

/// The next value on `ladder` above (`up`) or below the current one. A value
/// that is not on the ladder (a hand edit) moves to its nearest neighbour in
/// that direction; past either end it stays put.
pub(crate) fn step_ladder(ladder: &[u64], current: u64, up: bool) -> u64 {
    if up {
        ladder
            .iter()
            .copied()
            .find(|v| *v > current)
            .unwrap_or(current)
    } else {
        ladder
            .iter()
            .rev()
            .copied()
            .find(|v| *v < current)
            .unwrap_or(current)
    }
}

/// The scroll contract every pane shares (DEV-399), with the title and a
/// one-line description of what the pane is for.
pub(crate) fn pane(
    id: &'static str,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    file: Option<AnyElement>,
) -> Stateful<Div> {
    let scroll = PANE_FOCUS.with(|f| f.borrow().as_ref().map(|f| f.scroll.clone()));
    div()
        .id(id)
        .when_some(scroll, |d, scroll| d.track_scroll(&scroll))
        // Fill and scroll inside the window. Without `min_h`, `min-height:
        // auto` stops this flex item shrinking below its content, leaving the
        // lower rows clipped and unreachable (DEV-399).
        .h_full()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .overflow_x_hidden()
        .overflow_y_scroll()
        .p(px(20.0))
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(super::widgets::section_title(title.into()))
                        .children(file),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(theme().text_secondary)
                        .child(description.into()),
                )
                .children(scope_line()),
        )
}

/// Under a pane's description below Allele: whose values these are, and
/// where the rest come from.
fn scope_line() -> Option<Div> {
    let view = current_scope()?;
    let line = match view.scope() {
        Scope::Allele => return None,
        Scope::Workspace => format!(
            "Showing {}'s values. Anything not set here comes from Allele.",
            view.name(Scope::Workspace)
        ),
        Scope::Project | Scope::Repo => format!(
            "Showing {}'s values. Anything not set here comes from {}.",
            view.name(Scope::Project),
            match view.target.workspace() {
                Some(_) => view.name(Scope::Workspace),
                None => "Allele".into(),
            }
        ),
    };
    Some(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(TEXT_XS))
            .text_color(theme().accent)
            .child(div().size(px(6.0)).rounded_full().bg(theme().accent))
            .child(line),
    )
}

/// The file the scope being shown is saved in, when it is not Allele's.
pub(crate) fn scope_file() -> Option<Option<std::path::PathBuf>> {
    let view = current_scope()?;
    Some(match &view.target {
        Target::Allele
        | Target::Project {
            workspace: None, ..
        } => None,
        Target::Workspace(file)
        | Target::Project {
            workspace: Some(file),
            ..
        } => Some(file.clone()),
    })
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings in `gpui::test`, which shadows `#[test]`.
    use super::{step_ladder, ChipTone, Source};

    #[test]
    fn a_value_equal_to_its_default_is_default() {
        assert_eq!(Source::of_bool(true, true), Source::Default);
        assert_eq!(Source::of(&24u64, &24, |d| format!("{d}")), Source::Default);
    }

    #[test]
    fn a_changed_value_names_the_default_it_replaced() {
        let source = Source::of_bool(false, true);
        assert!(source.is_changed());
        assert_eq!(source.chip_text().as_ref(), "Changed \u{b7} default On");
        assert_eq!(source.tone(), ChipTone::Accent);
    }

    #[test]
    fn the_default_chip_is_plain() {
        assert_eq!(Source::Default.chip_text().as_ref(), "Default");
        assert_eq!(Source::Default.tone(), ChipTone::Plain);
        assert!(!Source::Default.is_changed());
    }

    #[test]
    fn the_ladder_steps_to_its_neighbours() {
        let ladder = [0, 1, 2, 4, 8];
        assert_eq!(step_ladder(&ladder, 2, true), 4);
        assert_eq!(step_ladder(&ladder, 2, false), 1);
    }

    #[test]
    fn the_ladder_stops_at_its_ends() {
        let ladder = [0, 1, 2];
        assert_eq!(step_ladder(&ladder, 0, false), 0);
        assert_eq!(step_ladder(&ladder, 2, true), 2);
    }

    #[test]
    fn a_hand_edited_value_steps_to_its_nearest_rung() {
        let ladder = [0, 4, 8, 12];
        assert_eq!(step_ladder(&ladder, 6, true), 8);
        assert_eq!(step_ladder(&ladder, 6, false), 4);
        // Above the top, down lands on the top rung, up stays put.
        assert_eq!(step_ladder(&ladder, 40, false), 12);
        assert_eq!(step_ladder(&ladder, 40, true), 40);
    }
}
