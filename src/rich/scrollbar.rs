//! The conversation's scroll bar: a handle to drag, and a track to click
//! (DEV-2017).
//!
//! The list knows the height only of blocks it has drawn, and a long
//! conversation is mostly blocks it has not. So the handle says how many
//! blocks are above, not how many pixels, and is always the same size.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::*;

use super::rich_view::RichView;
use crate::theme::{theme, with_alpha};

const TRACK: Pixels = px(14.0);
const HANDLE: Pixels = px(48.0);

/// A handle being dragged.
#[derive(Clone, Copy)]
struct Drag {
    /// How far below the handle's top it was taken.
    held: Pixels,
    /// Where the mouse has put it, 0 at the start and 1 at the end.
    place: f32,
    /// How many blocks filled the window when it was taken.
    shown: f32,
}

#[derive(Clone, Default)]
pub(super) struct ScrollBar(Rc<RefCell<Option<Drag>>>);

/// The end is shown, and will be as more is added.
pub(super) fn is_at_end(list: &ListState) -> bool {
    list.logical_scroll_top().item_ix >= list.item_count()
}

pub(super) fn to_end(list: &ListState) {
    // Past the most it can be, which is how the list is told to stay there.
    list.set_offset_from_scrollbar(point(px(0.0), -px(1e9)));
}

/// More than fits.
pub(super) fn is_needed(list: &ListState) -> bool {
    list.max_offset_for_scrollbar().height > px(0.0)
}

/// How many blocks fill the window. 0 at the end, where the list doesn't say.
fn shown(list: &ListState) -> f32 {
    let window = list.viewport_bounds();
    let mut blocks = 0.0;
    for ix in list.logical_scroll_top().item_ix..list.item_count() {
        let Some(at) = list.bounds_for_item(ix) else {
            break;
        };
        if at.top() >= window.bottom() {
            break;
        }
        let seen = at.bottom().min(window.bottom()) - at.top().max(window.top());
        blocks += if at.size.height > px(0.0) {
            (seen / at.size.height).clamp(0.0, 1.0)
        } else {
            1.0
        };
    }
    blocks
}

/// Where the list is, 0 at the start and 1 at the end.
fn place(list: &ListState) -> f32 {
    if is_at_end(list) {
        return 1.0;
    }
    let top = list.logical_scroll_top();
    let into = list
        .bounds_for_item(top.item_ix)
        .filter(|at| at.size.height > px(0.0))
        .map_or(0.0, |at| top.offset_in_item / at.size.height);
    let most = (list.item_count() as f32 - shown(list)).max(1.0);
    ((top.item_ix as f32 + into) / most).clamp(0.0, 1.0)
}

fn go(list: &ListState, drag: Drag) {
    if drag.place >= 1.0 {
        return to_end(list);
    }
    let most = (list.item_count() as f32 - drag.shown).max(0.0);
    let at = drag.place * most;
    let item_ix = at as usize;
    // Its height is known only if it was drawn; else it starts at its top.
    let height = list.bounds_for_item(item_ix).map(|b| b.size.height);
    list.scroll_to(ListOffset {
        item_ix,
        offset_in_item: height.unwrap_or_default() * at.fract(),
    });
}

/// Where the handle is drawn on `track`.
fn handle(track: Bounds<Pixels>, place: f32) -> Bounds<Pixels> {
    let height = HANDLE.min(track.size.height * 0.5);
    let top = track.top() + (track.size.height - height) * place;
    Bounds::new(point(track.left(), top), size(track.size.width, height))
}

impl Drag {
    fn start(track: Bounds<Pixels>, at: Point<Pixels>, list: &ListState) -> Self {
        let place = place(list);
        let handle = handle(track, place);
        let held = match handle.contains(&at) {
            true => at.y - handle.top(),
            // The track: the handle comes to the mouse.
            false => handle.size.height * 0.5,
        };
        Self {
            held,
            place,
            shown: shown(list),
        }
        .to(track, at)
    }

    fn to(self, track: Bounds<Pixels>, at: Point<Pixels>) -> Self {
        let room = track.size.height - handle(track, 0.0).size.height;
        let place = ((at.y - self.held - track.top()) / room).clamp(0.0, 1.0);
        Self { place, ..self }
    }
}

/// How near a mark a click goes to it.
const NEAR: Pixels = px(4.0);

/// Where the block at `ix` is marked: the middle of the handle, once that
/// block is at the top. Without how many blocks are shown, which changes all
/// the time and would make the marks tremble.
fn mark(track: Bounds<Pixels>, ix: usize, count: usize) -> Pixels {
    let place = ix as f32 / count.max(1) as f32;
    handle(track, place).center().y
}

/// The mark a click at `y` is meant for.
fn marked(track: Bounds<Pixels>, y: Pixels, marks: &[usize], count: usize) -> Option<usize> {
    let off = |ix: usize| (f32::from(mark(track, ix, count)) - f32::from(y)).abs();
    let near = marks.iter().copied();
    let near = near.filter(|ix| off(*ix) <= f32::from(NEAR));
    near.min_by(|a, b| off(*a).total_cmp(&off(*b)))
}

/// `marks` are the blocks with a line on the track, in order.
pub(super) fn render(
    bar: &ScrollBar,
    list: &ListState,
    marks: Vec<usize>,
    cx: &mut Context<RichView>,
) -> impl IntoElement {
    let (bar, list) = (bar.0.clone(), list.clone());
    let view = cx.entity().downgrade();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::BlockMouseExceptScroll),
        move |track, hitbox, window, _| {
            let dragged = *bar.borrow();
            let at = dragged.map_or_else(|| place(&list), |drag| drag.place);
            let strength = match (dragged.is_some(), hitbox.is_hovered(window)) {
                (true, _) => 0.6,
                (_, true) => 0.45,
                _ => 0.25,
            };
            for ix in &marks {
                let y = mark(track, *ix, list.item_count());
                let line = Bounds::new(
                    point(track.left() + px(2.0), y - px(1.0)),
                    size(px(11.0), px(2.0)),
                );
                window.paint_quad(fill(line, theme().accent));
            }
            let mut drawn = handle(track, at);
            drawn.origin.x += px(4.0);
            drawn.size.width = px(7.0);
            let colour = with_alpha(theme().text_primary, strength);
            window.paint_quad(fill(drawn, colour).corner_radii(px(3.5)));

            window.on_mouse_event({
                let (bar, list, view) = (bar.clone(), list.clone(), view.clone());
                let hitbox = hitbox.clone();
                move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                    {
                        return;
                    }
                    let y = event.position.y;
                    let on_handle = handle(track, place(&list)).contains(&event.position);
                    let at = marked(track, y, &marks, list.item_count());
                    if let Some(item_ix) = at.filter(|_| !on_handle) {
                        list.scroll_to(ListOffset {
                            item_ix,
                            offset_in_item: px(0.0),
                        });
                        cx.stop_propagation();
                        let _ = view.update(cx, |_, cx| cx.notify());
                        return;
                    }
                    let drag = Drag::start(track, event.position, &list);
                    *bar.borrow_mut() = Some(drag);
                    go(&list, drag);
                    cx.stop_propagation();
                    let _ = view.update(cx, |_, cx| cx.notify());
                }
            });
            window.on_mouse_event({
                let (bar, view) = (bar.clone(), view.clone());
                let over = std::cell::Cell::new(hitbox.is_hovered(window));
                // In the capture phase: the mouse may be over anything by now.
                move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(drag) = *bar.borrow() else {
                        if over.replace(hitbox.is_hovered(window)) != over.get() {
                            let _ = view.update(cx, |_, cx| cx.notify());
                        }
                        return;
                    };
                    let held = event.pressed_button == Some(MouseButton::Left);
                    let drag = drag.to(track, event.position);
                    *bar.borrow_mut() = held.then_some(drag);
                    if held {
                        go(&list, drag);
                    }
                    let _ = view.update(cx, |_, cx| cx.notify());
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                let left = event.button == MouseButton::Left;
                if phase == DispatchPhase::Capture && left && bar.borrow_mut().take().is_some() {
                    let _ = view.update(cx, |_, cx| cx.notify());
                }
            });
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right_0()
    .w(TRACK)
}

#[cfg(test)]
mod tests {
    use gpui::{
        point, px, size, Bounds, Entity, ListOffset, ListState, MouseButton, Pixels,
        TestAppContext, VisualTestContext,
    };

    // Named: gpui's glob hides `#[test]`.
    use super::{handle, is_at_end, is_needed, mark, marked, place, RichView, TRACK};
    use crate::rich::Conversation;
    use crate::settings::AgentKind;
    use crate::stream::RichEvent;

    const COUNT: usize = 400;

    fn window(cx: &mut TestAppContext) -> (Entity<RichView>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| {
            let kind = AgentKind::Claude;
            RichView::new(cx, "s".into(), 13.0, Default::default(), kind)
        });
        view.update(cx, |view, cx| {
            let mut c = Conversation::new(Default::default());
            for n in 0..COUNT {
                c.push_user_prompt(crate::stream::Prompt::from(format!("loaf {n}").as_str()));
                c.apply_event(RichEvent::TextBlock {
                    text: "baked\n\n".repeat(1 + n % 7),
                    said: Default::default(),
                    parent_agent_id: None,
                });
            }
            view.replace(c, None, cx);
        });
        cx.simulate_resize(size(px(800.0), px(600.0)));
        cx.run_until_parked();
        (view, cx)
    }

    fn list(view: &Entity<RichView>, cx: &mut VisualTestContext) -> ListState {
        cx.read(|cx| view.read(cx).list_state().clone())
    }

    fn track(list: &ListState) -> Bounds<Pixels> {
        let all = list.viewport_bounds();
        let left = all.right() - TRACK;
        Bounds::from_corners(point(left, all.top()), all.bottom_right())
    }

    fn top(list: &ListState) -> usize {
        list.logical_scroll_top().item_ix
    }

    #[gpui::test]
    fn the_handle_drags_to_the_start_the_middle_and_the_end(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        let list = list(&view, cx);
        assert!(is_needed(&list) && is_at_end(&list));
        let track = track(&list);
        let held = handle(track, 1.0).center();
        cx.simulate_mouse_down(held, MouseButton::Left, Default::default());
        assert!(is_at_end(&list), "taking hold of it moves nothing");
        // Beside the bar, as a hand strays.
        let to = |y| point(track.left() - px(200.0), y);
        cx.simulate_mouse_move(to(track.center().y), MouseButton::Left, Default::default());
        let middle = top(&list);
        assert!((COUNT - 40..COUNT + 40).contains(&middle), "{middle}");
        cx.simulate_mouse_move(to(track.top()), MouseButton::Left, Default::default());
        assert_eq!(top(&list), 0);
        cx.simulate_mouse_move(to(track.bottom()), MouseButton::Left, Default::default());
        assert!(is_at_end(&list));
        cx.simulate_mouse_up(to(track.bottom()), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to(track.top()), None, Default::default());
        assert!(is_at_end(&list), "it was let go");

        // Let go where the window couldn't see it, as over another app.
        cx.simulate_mouse_down(held, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to(track.bottom()), None, Default::default());
        cx.simulate_mouse_move(to(track.top()), MouseButton::Left, Default::default());
        assert!(is_at_end(&list), "it was let go outside");
    }

    #[gpui::test]
    fn a_click_on_a_mark_goes_to_that_message(cx: &mut TestAppContext) {
        let bar = Bounds::new(point(px(0.0), px(0.0)), size(TRACK, px(600.0)));
        let y = mark(bar, 40, 200);
        assert_eq!(marked(bar, y + px(3.0), &[10, 40, 90], 200), Some(40));
        assert_eq!(marked(bar, y + px(9.0), &[10, 40, 90], 200), None);

        let (view, cx) = window(cx);
        let list = list(&view, cx);
        // Half of the 800 blocks are yours, so every place is near one.
        let track = track(&list);
        let at = point(track.center().x, mark(track, 200, 2 * COUNT));
        cx.simulate_click(at, Default::default());
        assert_eq!(top(&list), 200);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.0));
    }

    #[gpui::test]
    fn a_click_on_the_track_goes_there(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        let list = list(&view, cx);
        let track = track(&list);
        let quarter = track.top() + track.size.height * 0.25;
        cx.simulate_click(point(track.center().x, quarter), Default::default());
        let at = top(&list);
        assert!((COUNT / 2 - 80..COUNT / 2 + 20).contains(&at), "{at}");
        // And the handle is where the mouse is.
        let drawn = handle(track, place(&list)).center().y;
        assert!((drawn - quarter).abs() < px(8.0), "{drawn} {quarter}");
    }

    #[gpui::test]
    fn latest_goes_to_the_end_and_stays_there(cx: &mut TestAppContext) {
        let (view, cx) = window(cx);
        let list = list(&view, cx);
        assert!(cx.debug_bounds("latest").is_none(), "it is there already");
        list.scroll_to(ListOffset::default());
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let button = cx.debug_bounds("latest").expect("a way back");
        cx.simulate_click(button.center(), Default::default());
        assert!(is_at_end(&list));
        view.update(cx, |view, cx| {
            view.push_user_prompt("one more".into(), cx);
        });
        cx.run_until_parked();
        assert!(is_at_end(&list));
        let gone = view.update(cx, |view, cx| view.render_latest(cx).is_none());
        assert!(gone);
    }
}
