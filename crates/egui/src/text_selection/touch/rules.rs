//! Pure core of touch text selection (`ManhwaStudio` fork): the finger-press classifier, the
//! long-press timer verdict, word-granular extension, handle drags, handle and action-bar
//! geometry, the bar's item rule and the focus latch of a press on the handles or bar.
//!
//! No `Context`, `Ui` or painting here, so every rule is unit-tested on the host. The module is
//! compiled for `cfg(any(test, target_os = "android"))` and called only from Android code
//! (`PointerState::begin_pass` and the `driver` module); every item is therefore used either by
//! the Android driver or by the tests below, and no desktop build compiles it.

use emath::{Pos2, Rect, Vec2, pos2, vec2};
use epaint::text::cursor::CCursor;

use crate::Event;
use crate::text_selection::{
    CCursorRange,
    text_cursor_state::{is_word_char, select_word_at, slice_char_range},
};

/// Hold time, in seconds, after which a still finger on a text field selects the word under it.
///
/// Equal to `ManhwaStudio`'s canvas long press (`ms_input::touch::LONG_PRESS_ARM_S`) and shorter
/// than egui's `max_click_duration` (0.8 s), so egui's own long touch never fires first.
pub(crate) const LONG_PRESS_SECS: f64 = 0.45;

/// Radius, in points, of the round part of a selection handle.
pub(crate) const HANDLE_RADIUS: f32 = 11.0;

/// Side, in points, of a handle's square touch target (Android's 48 dp minimum touch target,
/// with egui points close to dp after the UI scale).
pub(crate) const HANDLE_HIT_SIZE: f32 = 44.0;

/// Gap, in points, between the selection (or its handles) and the action bar.
pub(crate) const BAR_GAP: f32 = 8.0;

/// Max distance, in points, between a `Touch` event and the simulated pointer event egui-winit
/// emits for it. egui-winit computes both from the same winit position, so they are equal; the
/// tolerance only absorbs float noise. Same value as `ms_input::touch`'s adjacency rule.
const SAME_POS_EPS: f32 = 0.01;

/// What one simulated pointer event tells about its source device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerSource {
    /// A `PointerMoved`; `from_touch` when a finger produced it.
    Moved { from_touch: bool },

    /// A `PointerButton { pressed: true }`; `from_touch` when a finger produced it.
    Pressed { from_touch: bool },
}

/// Classifies the pointer events of ONE pass by whether a finger produced them.
///
/// egui-winit emulates the mouse for one finger by pushing `Event::Touch` first and then
/// `PointerMoved` / `PointerButton` at the same position (`on_touch`). A pointer event at the
/// position of the latest `Touch` event of the same pass therefore came from that finger; a
/// mouse, or a stylus routed as a mouse, produces pointer events without a `Touch` before them.
/// Create one tracker per pass: the adjacency only holds inside one `RawInput`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PointerSourceTracker {
    /// Position of the latest `Touch` event not yet consumed by a press.
    last_touch_pos: Option<Pos2>,
}

impl PointerSourceTracker {
    /// Feeds the next event of the pass, in order. Returns the source of a `PointerMoved` or of a
    /// press, `None` for every other event (releases included).
    pub(crate) fn classify(&mut self, event: &Event) -> Option<PointerSource> {
        match event {
            Event::Touch { pos, .. } => {
                self.last_touch_pos = Some(*pos);
                None
            }
            Event::PointerMoved(pos) => Some(PointerSource::Moved {
                from_touch: self.follows_touch(*pos),
            }),
            Event::PointerButton {
                pos, pressed: true, ..
            } => {
                let from_touch = self.follows_touch(*pos);
                // One touch emulates at most one press.
                self.last_touch_pos = None;
                Some(PointerSource::Pressed { from_touch })
            }
            _ => None,
        }
    }

    /// Whether `pos` is where the latest unconsumed `Touch` event was.
    fn follows_touch(&self, pos: Pos2) -> bool {
        self.last_touch_pos
            .is_some_and(|touch_pos| touch_pos.distance(pos) <= SAME_POS_EPS)
    }
}

/// What a finger held on a text field has become, see [`pending_verdict`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PendingVerdict {
    /// Still undecided: ask for a repaint in `remaining_secs`.
    Wait { remaining_secs: f64 },

    /// Held still for [`LONG_PRESS_SECS`]: select the word under the finger.
    LongPress,

    /// The finger moved beyond the click distance: it is a scroll, not a selection gesture.
    Moved,

    /// The finger was lifted before the long press (the caller checks whether it was a tap).
    Released,
}

/// Decides a finger press on a text field that is neither a tap nor a long press yet.
///
/// `press_time` and `now` are `InputState::time` values (seconds); `still_down` is whether the
/// primary button is down; `moved_too_much` is egui's "moved beyond `max_click_dist`" flag.
pub(crate) fn pending_verdict(
    press_time: f64,
    now: f64,
    still_down: bool,
    moved_too_much: bool,
) -> PendingVerdict {
    if moved_too_much {
        PendingVerdict::Moved
    } else if !still_down {
        PendingVerdict::Released
    } else {
        let held = now - press_time;
        if held >= LONG_PRESS_SECS {
            PendingVerdict::LongPress
        } else {
            PendingVerdict::Wait {
                remaining_secs: LONG_PRESS_SECS - held,
            }
        }
    }
}

/// The word under `at`, or `None` when there is no word character there (whitespace,
/// punctuation, an empty field): the long press then only places the caret.
pub(crate) fn word_at(text: &str, at: CCursor) -> Option<CCursorRange> {
    let range = select_word_at(text, at);
    let has_word_char = !range.is_empty()
        && slice_char_range(text, range.as_sorted_char_range())
            .chars()
            .any(is_word_char);
    has_word_char.then_some(range)
}

/// The selection of a long press that keeps dragging: the `anchor` word (from [`word_at`], or
/// an empty range at the press) grown by whole words to the word under `at`.
///
/// The end nearest the finger is `primary`, so egui's scroll-to-cursor follows the finger.
pub(crate) fn extend_by_words(text: &str, anchor: CCursorRange, at: CCursor) -> CCursorRange {
    let [anchor_min, anchor_max] = anchor.sorted_cursors();
    let [word_min, word_max] = word_at(text, at)
        .unwrap_or_else(|| CCursorRange::one(at))
        .sorted_cursors();
    if at.index < anchor_min.index {
        CCursorRange {
            primary: word_min,
            secondary: anchor_max,
            h_pos: None,
        }
    } else if at.index > anchor_max.index {
        CCursorRange {
            primary: word_max,
            secondary: anchor_min,
            h_pos: None,
        }
    } else {
        anchor
    }
}

/// The selection while a handle is dragged: `fixed` is the other end, `moving` the cursor under
/// the dragged handle, `previous_moving` its position on the last step.
///
/// The dragged end becomes `primary` (so the field scrolls after it) and may cross `fixed`; it
/// never lands ON `fixed`, which would collapse the selection and drop the handles.
pub(crate) fn drag_handle(fixed: CCursor, moving: CCursor, previous_moving: CCursor) -> CCursorRange {
    let primary = if moving.index == fixed.index {
        previous_moving
    } else {
        moving
    };
    CCursorRange {
        primary,
        secondary: fixed,
        h_pos: None,
    }
}

/// Which end of a selection a handle marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandleRole {
    /// The first character of the selection; the teardrop hangs to the left of its tip.
    Start,

    /// The end of the selection; the teardrop hangs to the right of its tip.
    End,
}

impl HandleRole {
    /// The other end.
    pub(crate) fn other(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::End => Self::Start,
        }
    }
}

/// The tip of a handle: the bottom centre of the cursor rectangle it marks (any coordinates).
pub(crate) fn handle_tip(cursor_rect: Rect) -> Pos2 {
    pos2(cursor_rect.center().x, cursor_rect.bottom())
}

/// Centre of a handle's round part for a tip: one radius below the tip, one radius to the left
/// (start) or right (end), so the teardrop's corner points at the text.
pub(crate) fn handle_circle_center(tip: Pos2, role: HandleRole) -> Pos2 {
    let side = match role {
        HandleRole::Start => -HANDLE_RADIUS,
        HandleRole::End => HANDLE_RADIUS,
    };
    tip + vec2(side, HANDLE_RADIUS)
}

/// A handle's touch target: a [`HANDLE_HIT_SIZE`] square whose top edge is the tip, centred
/// horizontally on the round part, so the finger grabbing it covers no text.
pub(crate) fn handle_hit_rect(tip: Pos2, role: HandleRole) -> Rect {
    let center_x = handle_circle_center(tip, role).x;
    Rect::from_min_size(
        pos2(center_x - 0.5 * HANDLE_HIT_SIZE, tip.y),
        Vec2::splat(HANDLE_HIT_SIZE),
    )
}

/// Where the text under a dragged handle is looked up.
///
/// `grab_offset` is `pointer - tip` at the grab, so the tip keeps its distance to the finger;
/// half a row above the tip is the middle of the marked line (the tip sits on the line's
/// bottom), so the finger below the handle never hides the text it selects.
pub(crate) fn handle_target(pointer: Pos2, grab_offset: Vec2, row_height: f32) -> Pos2 {
    pointer - grab_offset - vec2(0.0, 0.5 * row_height)
}

/// Top-left corner of the action bar.
///
/// `selection` bounds both ends' cursor rectangles; `below_extent` is how far the handles reach
/// below `selection` (0 without handles). The bar is centred over the selection and placed above
/// it; it flips below the handles when it does not fit above, and is finally clamped into
/// `content` (which already excludes the soft keyboard). All rectangles in one coordinate space.
pub(crate) fn bar_position(selection: Rect, below_extent: f32, bar_size: Vec2, content: Rect) -> Pos2 {
    let above = selection.top() - BAR_GAP - bar_size.y;
    let y = if above >= content.top() {
        above
    } else {
        selection.bottom() + below_extent + BAR_GAP
    };
    let y = y.min(content.bottom() - bar_size.y).max(content.top());
    let x = selection.center().x - 0.5 * bar_size.x;
    let x = x.min(content.right() - bar_size.x).max(content.left());
    pos2(x, y)
}

/// One action of the action bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// The bar's actions for `selection` in a text whose full range is `whole`, in Android's order
/// (Cut, Copy, Paste, Select all).
///
/// Cut and Copy need a non-empty selection and are never offered for a password; Cut and Paste
/// need a mutable buffer; Select all is hidden when everything is selected already.
pub(crate) fn bar_actions(
    selection: CCursorRange,
    whole: CCursorRange,
    mutable: bool,
    password: bool,
) -> Vec<BarAction> {
    let can_copy = !selection.is_empty() && !password;
    [
        (BarAction::Cut, can_copy && mutable),
        (BarAction::Copy, can_copy),
        (BarAction::Paste, mutable),
        (BarAction::SelectAll, !selection.contains(whole)),
    ]
    .into_iter()
    .filter_map(|(action, shown)| shown.then_some(action))
    .collect()
}

/// The answer of [`overlay_press_latch`] for one pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OverlayPressLatch {
    /// The focused field keeps its focus this pass although the press is not on its response.
    pub keep_focus: bool,

    /// The latch carried into the next pass.
    pub latched: bool,
}

/// Decides, for one pass, whether a focused field keeps its focus because the current press
/// began on its own handles or action bar.
///
/// egui surrenders focus on the press pass (`SurrenderFocusOn::Presses`) or on the release pass
/// that makes it a click (`SurrenderFocusOn::Clicks`, the default), so the latch holds for EVERY
/// pass of such a press, the release pass included, and is dropped only after it. `latched` is
/// the previous pass's latch; `new_press` is `Some(on_overlay)` when a press started this pass
/// (whether its origin lies in the overlay rectangles shown last pass), `None` otherwise; `down`
/// is whether a pointer button is still down at the end of this pass (a press and its release
/// in one pass give `new_press.is_some() && !down`).
pub(crate) fn overlay_press_latch(latched: bool, new_press: Option<bool>, down: bool) -> OverlayPressLatch {
    // A new press replaces whatever the previous one decided.
    let on_overlay = new_press.unwrap_or(latched);
    OverlayPressLatch {
        keep_focus: on_overlay,
        latched: on_overlay && down,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

    fn touch(phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(0),
            phase,
            pos,
            force: None,
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn range(secondary: usize, primary: usize) -> CCursorRange {
        CCursorRange {
            primary: CCursor::new(primary),
            secondary: CCursor::new(secondary),
            h_pos: None,
        }
    }

    #[test]
    fn finger_press_follows_its_touch_event() {
        let at = pos2(10.0, 20.0);
        let mut tracker = PointerSourceTracker::default();
        assert_eq!(tracker.classify(&touch(TouchPhase::Start, at)), None);
        assert_eq!(
            tracker.classify(&Event::PointerMoved(at)),
            Some(PointerSource::Moved { from_touch: true })
        );
        assert_eq!(
            tracker.classify(&button(at, true)),
            Some(PointerSource::Pressed { from_touch: true })
        );
        assert_eq!(tracker.classify(&button(at, false)), None);
    }

    #[test]
    fn mouse_press_without_touch_event_is_not_a_finger() {
        let mut tracker = PointerSourceTracker::default();
        let at = pos2(3.0, 4.0);
        assert_eq!(
            tracker.classify(&Event::PointerMoved(at)),
            Some(PointerSource::Moved { from_touch: false })
        );
        assert_eq!(
            tracker.classify(&button(at, true)),
            Some(PointerSource::Pressed { from_touch: false })
        );
    }

    #[test]
    fn press_elsewhere_after_a_touch_is_not_a_finger() {
        // A second finger's touch (no emulated press) followed by a mouse press elsewhere.
        let mut tracker = PointerSourceTracker::default();
        tracker.classify(&touch(TouchPhase::Start, pos2(100.0, 100.0)));
        assert_eq!(
            tracker.classify(&button(pos2(5.0, 5.0), true)),
            Some(PointerSource::Pressed { from_touch: false })
        );
    }

    #[test]
    fn a_touch_emulates_only_one_press() {
        let at = pos2(1.0, 1.0);
        let mut tracker = PointerSourceTracker::default();
        tracker.classify(&touch(TouchPhase::Start, at));
        tracker.classify(&button(at, true));
        assert_eq!(
            tracker.classify(&button(at, true)),
            Some(PointerSource::Pressed { from_touch: false })
        );
    }

    #[test]
    fn pending_verdicts() {
        assert_eq!(
            pending_verdict(1.0, 1.5, true, false),
            PendingVerdict::LongPress
        );
        assert_eq!(pending_verdict(1.0, 2.0, true, true), PendingVerdict::Moved);
        assert_eq!(
            pending_verdict(1.0, 1.1, false, false),
            PendingVerdict::Released
        );
        match pending_verdict(1.0, 1.2, true, false) {
            PendingVerdict::Wait { remaining_secs } => {
                assert!(
                    (remaining_secs - (LONG_PRESS_SECS - 0.2)).abs() < 1e-9,
                    "remaining {remaining_secs}"
                );
            }
            other => panic!("expected Wait, got {other:?}"),
        }
    }

    #[test]
    fn word_at_selects_words_and_skips_blanks() {
        let text = "hello  world";
        assert_eq!(word_at(text, CCursor::new(2)), Some(range(0, 5)));
        assert_eq!(word_at(text, CCursor::new(9)), Some(range(7, 12)));
        assert_eq!(word_at("", CCursor::new(0)), None);
        assert_eq!(word_at("  ,  ", CCursor::new(2)), None);
    }

    #[test]
    fn extension_grows_by_whole_words_towards_the_finger() {
        let text = "one two three four";
        let anchor = range(4, 7); // "two"
        // Inside the anchor: unchanged.
        assert_eq!(extend_by_words(text, anchor, CCursor::new(5)), anchor);
        // Forward into "four": primary at the end of "four".
        assert_eq!(extend_by_words(text, anchor, CCursor::new(15)), range(4, 18));
        // Backward into "one": primary at the start of "one", secondary at the anchor's end.
        assert_eq!(extend_by_words(text, anchor, CCursor::new(1)), range(7, 0));
    }

    #[test]
    fn handle_drag_may_cross_but_never_collapses() {
        let fixed = CCursor::new(5);
        assert_eq!(
            drag_handle(fixed, CCursor::new(9), CCursor::new(8)),
            range(5, 9)
        );
        assert_eq!(
            drag_handle(fixed, CCursor::new(2), CCursor::new(8)),
            range(5, 2)
        );
        assert_eq!(
            drag_handle(fixed, CCursor::new(5), CCursor::new(6)),
            range(5, 6)
        );
    }

    #[test]
    fn handle_geometry() {
        let tip = handle_tip(Rect::from_min_max(pos2(9.0, 0.0), pos2(11.0, 20.0)));
        assert_eq!(tip, pos2(10.0, 20.0));
        assert_eq!(
            handle_circle_center(tip, HandleRole::Start),
            pos2(10.0 - HANDLE_RADIUS, 20.0 + HANDLE_RADIUS)
        );
        let hit = handle_hit_rect(tip, HandleRole::End);
        assert_eq!(hit.size(), Vec2::splat(HANDLE_HIT_SIZE));
        assert_eq!(hit.top(), tip.y);
        assert_eq!(hit.center().x, tip.x + HANDLE_RADIUS);
        assert!(hit.contains(handle_circle_center(tip, HandleRole::End)), "round part inside the target");
        assert_eq!(HandleRole::Start.other(), HandleRole::End);
        assert_eq!(HandleRole::End.other(), HandleRole::Start);
        // Grabbed 30 pt below the tip: the text is looked up half a row above the tip.
        assert_eq!(
            handle_target(pos2(50.0, 130.0), vec2(0.0, 30.0), 20.0),
            pos2(50.0, 90.0)
        );
    }

    #[test]
    fn bar_sits_above_flips_below_and_stays_inside_content() {
        let content = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 300.0));
        let bar = vec2(200.0, 40.0);
        // Room above: centred over the selection, BAR_GAP above it.
        let selection = Rect::from_min_max(pos2(100.0, 100.0), pos2(200.0, 120.0));
        assert_eq!(
            bar_position(selection, 30.0, bar, content),
            pos2(50.0, 100.0 - BAR_GAP - 40.0)
        );
        // No room above: below the handles.
        let selection = Rect::from_min_max(pos2(100.0, 10.0), pos2(200.0, 30.0));
        assert_eq!(
            bar_position(selection, 30.0, bar, content),
            pos2(50.0, 30.0 + 30.0 + BAR_GAP)
        );
        // Near the right edge and near the bottom: clamped into the content rect.
        let selection = Rect::from_min_max(pos2(380.0, 5.0), pos2(390.0, 290.0));
        let pos = bar_position(selection, 30.0, bar, content);
        assert_eq!(pos, pos2(200.0, 260.0));
    }

    #[test]
    fn bar_items_follow_selection_mutability_and_password() {
        use BarAction::{Copy, Cut, Paste, SelectAll};
        let whole = range(0, 10);
        let part = range(2, 5);
        let caret = range(3, 3);
        assert_eq!(
            bar_actions(part, whole, true, false),
            vec![Cut, Copy, Paste, SelectAll]
        );
        assert_eq!(bar_actions(caret, whole, true, false), vec![Paste, SelectAll]);
        // Reversed full selection, read-only text.
        assert_eq!(bar_actions(range(10, 0), whole, false, false), vec![Copy]);
        assert_eq!(bar_actions(part, whole, true, true), vec![Paste, SelectAll]);
    }

    /// Runs `overlay_press_latch` over a sequence of `(new_press, down)` passes from an
    /// unlatched start and returns each pass's `keep_focus`.
    fn keep_focus_per_pass(passes: &[(Option<bool>, bool)]) -> Vec<bool> {
        let mut latched = false;
        passes
            .iter()
            .map(|&(new_press, down)| {
                let answer = overlay_press_latch(latched, new_press, down);
                latched = answer.latched;
                answer.keep_focus
            })
            .collect()
    }

    #[test]
    fn press_on_overlay_keeps_focus_through_its_release() {
        // Press pass, a held pass, the release (click) pass, then an idle pass.
        assert_eq!(
            keep_focus_per_pass(&[
                (Some(true), true),
                (None, true),
                (None, false),
                (None, false),
            ]),
            vec![true, true, true, false]
        );
        // Press and release in the same pass.
        assert_eq!(
            keep_focus_per_pass(&[(Some(true), false), (None, false)]),
            vec![true, false]
        );
    }

    #[test]
    fn press_elsewhere_never_keeps_focus() {
        assert_eq!(
            keep_focus_per_pass(&[(Some(false), true), (None, true), (None, false)]),
            vec![false, false, false]
        );
        // A new press elsewhere replaces a still-latched overlay press.
        assert_eq!(
            keep_focus_per_pass(&[(Some(true), true), (Some(false), true), (None, false)]),
            vec![true, false, false]
        );
    }
}
