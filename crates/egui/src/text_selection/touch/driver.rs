//! Per-frame driver of touch text selection in [`crate::TextEdit`] (`ManhwaStudio` fork,
//! Android only): the state machine over finger presses, the two selection handles and the
//! action bar.
//!
//! `TextEdit::show` calls [`keep_focus_for_overlay_press`] before it allocates its response and
//! [`run`] once its galley position is known (before it paints the text). The state lives in the
//! context's temporary data under the field's id, so `TextEditState` is unchanged.
//!
//! States (finger presses only; a mouse or a stylus routed as a mouse keeps egui's path):
//! - `Idle` -> finger press on the field -> `Pending` (unless the field is unfocused and opted
//!   out with `TextEdit::touch_select_when_unfocused(false)`);
//! - `Pending` -> released early: a tap (caret at the finger, focus); moved: a scroll of the
//!   parent; held [`rules::LONG_PRESS_SECS`]: the word under the finger is selected, the field
//!   takes the drag from the parent `ScrollArea` -> `LongPressDrag`;
//! - `LongPressDrag` -> the held finger extends the selection by words; release -> `Selected`;
//! - `Selected` -> handles and the bar are shown; grabbing a handle -> `HandleDrag`, released ->
//!   `Selected`;
//! - focus loss, a text change, a tap, a mouse press, Cut / Copy / Paste -> `Idle`.
//!
//! IME: focus is requested once per gesture (tap, long press), never per frame; the end of a
//! selection gesture and the bar's Cut / Paste / Select all interrupt the IME once, which is
//! what resynchronizes the Android keyboard's text buffer with the field.

use core::time::Duration;

use emath::{Pos2, Rect, TSTransform, Vec2, vec2};
use epaint::text::{Galley, cursor::CCursor};

use super::TouchSelectionLabels;
use super::rules::{
    self as rules, BarAction, HandleRole, PendingVerdict, bar_actions, bar_position, drag_handle,
    extend_by_words, handle_circle_center, handle_hit_rect, handle_target, handle_tip,
    pending_verdict, word_at,
};
use crate::{
    Area, Button, Frame, Id, Order, Response, Sense, Ui, ViewportCommand, containers::AreaState,
    response,
    text_selection::{CCursorRange, TextCursorState, text_cursor_state::cursor_rect},
};

/// Height, in points, of the action bar's buttons (a comfortable touch target).
const BAR_BUTTON_HEIGHT: f32 = 44.0;

/// Where a field is in the touch selection gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    /// No touch gesture; no handles, no bar.
    #[default]
    Idle,

    /// A finger is down on the field, neither a tap, a scroll nor a long press yet.
    Pending {
        /// `InputState::time` of the press.
        press_time: f64,

        /// The field was `Selected` before this press: a scroll keeps that selection.
        resume_selected: bool,
    },

    /// After a long press, the held finger extends the selection from `anchor` by words.
    LongPressDrag { anchor: CCursorRange },

    /// A selection (possibly empty: a caret after a long press on blank space) with its
    /// handles and the action bar.
    Selected,

    /// A handle is dragged.
    HandleDrag {
        /// The id key of the grabbed handle widget; it keeps this id while the handle crosses
        /// the other end, so egui's drag continues.
        grabbed: HandleRole,

        /// The end that does not move.
        fixed: CCursor,

        /// `pointer - tip` at the grab, in the field's layer coordinates.
        grab_offset: Vec2,
    },
}

/// The touch selection state of one field, stored as temporary data.
#[derive(Clone, Debug, Default)]
struct TouchState {
    phase: Phase,

    /// Screen rectangles of the handles' targets and of the bar shown last pass: a press there
    /// keeps the field focused ([`keep_focus_for_overlay_press`]).
    overlay_rects: Vec<Rect>,

    /// The current press began on `overlay_rects` while the field was focused: the field keeps
    /// its focus until the pass that releases it ([`rules::overlay_press_latch`]).
    overlay_press: bool,
}

/// Key of a field's [`TouchState`].
fn state_id(field_id: Id) -> Id {
    field_id.with("ms_touch_selection")
}

/// Id of a handle widget (its area id doubles as the widget id salt).
fn handle_id(field_id: Id, key: HandleRole) -> Id {
    field_id.with(("ms_touch_handle", key == HandleRole::Start))
}

/// Keeps the field focused during every pass of a press that began on its handles or bar
/// (separate widgets on a foreground layer, which egui would treat as a press elsewhere),
/// including the release pass: egui's default `SurrenderFocusOn::Clicks` surrenders focus on the
/// click, and the bar's buttons act on that same pass only while the field is still focused.
/// Call before the field's response is created.
pub(crate) fn keep_focus_for_overlay_press(ui: &Ui, field_id: Id) {
    let mut state = ui
        .data(|data| data.get_temp::<TouchState>(state_id(field_id)))
        .unwrap_or_default();
    let latched = if ui.memory(|mem| mem.has_focus(field_id)) {
        let (pressed, press_origin, down) = ui.input(|i| {
            (
                i.pointer.any_pressed(),
                i.pointer.press_origin(),
                i.pointer.any_down(),
            )
        });
        let new_press = pressed.then(|| {
            press_origin.is_some_and(|at| state.overlay_rects.iter().any(|rect| rect.contains(at)))
        });
        let latch = rules::overlay_press_latch(state.overlay_press, new_press, down);
        if latch.keep_focus {
            ui.memory_mut(|mem| mem.keep_focus_on_press(field_id));
        }
        latch.latched
    } else {
        // An unfocused field has nothing to keep; a stale latch must not outlive the focus.
        false
    };
    if latched != state.overlay_press {
        state.overlay_press = latched;
        ui.data_mut(|data| data.insert_temp(state_id(field_id), state));
    }
}

/// The field facts [`run`] needs.
pub(crate) struct TouchField<'a> {
    /// The field's response (its id is the field id).
    pub response: &'a mut Response,

    /// The laid-out text.
    pub galley: &'a Galley,

    /// Where the galley's coordinate origin lies, in the field's layer coordinates.
    pub galley_origin: Pos2,

    /// The visible part of the text area, in layer coordinates: handles outside it are hidden.
    pub visible_rect: Rect,

    /// Height of one text row, in points.
    pub row_height: f32,

    /// Whether the buffer can be edited (Cut and Paste are offered).
    pub mutable: bool,

    /// Whether the field hides its text (Cut and Copy are never offered).
    pub password: bool,

    /// `TextEdit::touch_select_when_unfocused`: whether a long press on the UNFOCUSED field
    /// selects (`false` leaves the long press to the caller's `Response::long_touched`).
    pub select_when_unfocused: bool,
}

/// Runs one pass of touch selection for a field. Returns `true` when it changed the field's
/// cursor or selection (the caller then refreshes its cursor output and blink timer).
///
/// Also strips `LONG_TOUCHED` from the response while a long press of this module is in
/// progress, so callers never see one gesture twice.
pub(crate) fn run(ui: &Ui, cursor: &mut TextCursorState, field: &mut TouchField<'_>) -> bool {
    let id = field.response.id;
    let ctx = ui.ctx();
    let mut state = ui
        .data(|data| data.get_temp::<TouchState>(state_id(id)))
        .unwrap_or_default();
    let to_global = ctx
        .layer_transform_to_global(field.response.layer_id)
        .unwrap_or_default();
    let from_global = to_global.inverse();
    let (now, any_pressed, finger_press, primary_down, moved_too_much, pointer, press_time) =
        ui.input(|i| {
            (
                i.time,
                i.pointer.any_pressed(),
                i.pointer.is_touch_press(),
                i.pointer.primary_down(),
                i.pointer.has_moved_too_much_for_a_click,
                i.pointer.interact_pos().map(|pos| from_global * pos),
                i.pointer.press_start_time(),
            )
        });
    let (galley, galley_origin) = (field.galley, field.galley_origin);
    let cursor_at = move |pos: Pos2| galley.cursor_from_pos(pos - galley_origin);
    let focused = ui.memory(|mem| mem.has_focus(id));
    let mut changed = false;

    // Dismissals: a text change (typing, Cut, Paste), focus loss, a mouse press.
    if field.response.changed()
        || (!focused && matches!(state.phase, Phase::Selected | Phase::HandleDrag { .. }))
        || (any_pressed && !finger_press && !pressed_on_overlay(ui, &state))
    {
        state.phase = Phase::Idle;
    }

    // A finger press on the field starts a gesture.
    if any_pressed
        && finger_press
        && field.response.is_pointer_button_down_on()
        && (focused || field.select_when_unfocused)
    {
        state.phase = Phase::Pending {
            press_time: press_time.unwrap_or(now),
            resume_selected: state.phase == Phase::Selected,
        };
    }

    if let Phase::Pending {
        press_time,
        resume_selected,
    } = state.phase
    {
        let after = if resume_selected {
            Phase::Selected
        } else {
            Phase::Idle
        };
        match pending_verdict(press_time, now, primary_down, moved_too_much) {
            PendingVerdict::Wait { remaining_secs } => {
                ctx.request_repaint_after(Duration::from_secs_f64(remaining_secs));
            }
            PendingVerdict::Moved | PendingVerdict::Released => state.phase = after,
            PendingVerdict::LongPress => {
                if let Some(pointer) = pointer {
                    let at = cursor_at(pointer);
                    let anchor = word_at(field.galley.text(), at).unwrap_or_else(|| CCursorRange::one(at));
                    cursor.set_char_range(Some(anchor));
                    changed = true;
                    // Once per gesture: shows the keyboard on an unfocused field.
                    ui.memory_mut(|mem| mem.request_focus(id));
                    // The held finger now drags this field, not the parent ScrollArea, and egui's
                    // own long touch (0.8 s, a context menu) must not fire for this press.
                    ctx.set_dragged_id(id);
                    ui.memory_mut(|mem| mem.interaction_mut().potential_click_id = None);
                    state.phase = Phase::LongPressDrag { anchor };
                } else {
                    state.phase = after;
                }
            }
        }
    }

    // A finger tap (the release of a press that stayed a click).
    if field.response.clicked() && finger_press {
        let at = pointer.map(cursor_at);
        let word = at.and_then(|at| word_at(field.galley.text(), at));
        if field.response.double_clicked()
            && let Some(word) = word
        {
            cursor.set_char_range(Some(word));
            state.phase = Phase::Selected;
        } else if let Some(at) = at {
            cursor.set_char_range(Some(CCursorRange::one(at)));
            state.phase = Phase::Idle;
        }
        changed = true;
        ui.memory_mut(|mem| mem.request_focus(id));
    }

    match state.phase {
        Phase::LongPressDrag { anchor } => {
            field.response.flags -= response::Flags::LONG_TOUCHED;
            if primary_down {
                if let Some(pointer) = pointer {
                    let extended = extend_by_words(field.galley.text(), anchor, cursor_at(pointer));
                    if cursor.char_range() != Some(extended) {
                        cursor.set_char_range(Some(extended));
                        changed = true;
                    }
                }
            } else {
                ui.memory_mut(|mem| mem.interrupt_ime());
                state.phase = Phase::Selected;
            }
        }
        Phase::HandleDrag {
            fixed, grab_offset, ..
        } => {
            if primary_down {
                if let (Some(pointer), Some(range)) = (pointer, cursor.range(field.galley)) {
                    let target = handle_target(pointer, grab_offset, field.row_height);
                    let dragged = drag_handle(fixed, cursor_at(target), range.primary);
                    if dragged != range {
                        cursor.set_char_range(Some(dragged));
                        changed = true;
                    }
                }
            } else {
                ui.memory_mut(|mem| mem.interrupt_ime());
                state.phase = Phase::Selected;
            }
        }
        Phase::Idle | Phase::Pending { .. } | Phase::Selected => {}
    }

    state.overlay_rects.clear();
    if focused && matches!(state.phase, Phase::Selected | Phase::HandleDrag { .. }) {
        changed |= show_overlay(ui, cursor, field, to_global, &mut state);
    }

    ui.data_mut(|data| data.insert_temp(state_id(id), state));
    changed
}

/// Whether this pass's press lies on the handles or bar shown last pass.
fn pressed_on_overlay(ui: &Ui, state: &TouchState) -> bool {
    ui.input(|i| i.pointer.press_origin())
        .is_some_and(|at| state.overlay_rects.iter().any(|rect| rect.contains(at)))
}

/// Shows the handles (and, while not dragging, the action bar) of a `Selected` / `HandleDrag`
/// field, applies a grab or a bar action, and records the overlay rectangles. Returns `true`
/// when the selection changed.
fn show_overlay(
    ui: &Ui,
    cursor: &mut TextCursorState,
    field: &TouchField<'_>,
    to_global: TSTransform,
    state: &mut TouchState,
) -> bool {
    let Some(range) = cursor.range(field.galley) else {
        state.phase = Phase::Idle;
        return false;
    };
    let id = field.response.id;
    let ctx = ui.ctx();
    let end_rect = |end: CCursor| {
        cursor_rect(field.galley, &end, field.row_height).translate(field.galley_origin.to_vec2())
    };
    let [start, end] = range.sorted_cursors();
    let visible = |end: CCursor| field.visible_rect.contains(handle_tip(end_rect(end)));
    let mut changed = false;

    if !range.is_empty() {
        for (role, at) in [(HandleRole::Start, start), (HandleRole::End, end)] {
            if !visible(at) {
                continue;
            }
            // While dragging, the moving end keeps the grabbed widget's id across a crossing.
            let key = match state.phase {
                Phase::HandleDrag { grabbed, .. } if at == range.primary => grabbed,
                Phase::HandleDrag { grabbed, .. } => grabbed.other(),
                Phase::Idle | Phase::Pending { .. } | Phase::LongPressDrag { .. } | Phase::Selected => role,
            };
            let tip = handle_tip(end_rect(at));
            let hit = to_global * handle_hit_rect(tip, role);
            let circle = to_global * handle_circle_center(tip, role);
            let tip_global = to_global * tip;
            let scale = to_global.scaling;
            let grab = Area::new(handle_id(id, key))
                .order(Order::Foreground)
                .fixed_pos(hit.min)
                .constrain(false)
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    let (rect, grab) = ui.allocate_exact_size(hit.size(), Sense::drag());
                    let color = ui.visuals().text_cursor.stroke.color;
                    let painter = ui.painter_at(rect);
                    let radius = rules::HANDLE_RADIUS * scale;
                    painter.circle_filled(circle, radius, color);
                    // The square quarter that turns the circle into a teardrop pointing at the tip.
                    let corner = Rect::from_two_pos(tip_global, circle);
                    painter.rect_filled(corner, 0.0, color);
                    grab
                })
                .inner;
            state.overlay_rects.push(hit);
            if state.phase == Phase::Selected
                && grab.drag_started()
                && let Some(pointer) = grab.interact_pointer_pos()
            {
                let fixed = match role {
                    HandleRole::Start => end,
                    HandleRole::End => start,
                };
                let pointer = to_global.inverse() * pointer;
                state.phase = Phase::HandleDrag {
                    grabbed: role,
                    fixed,
                    grab_offset: pointer - tip,
                };
                // The grabbed end becomes primary, so the field scrolls after it.
                cursor.set_char_range(Some(CCursorRange {
                    primary: at,
                    secondary: fixed,
                    h_pos: None,
                }));
                changed = true;
            }
        }
    }

    if state.phase == Phase::Selected && (visible(start) || visible(end)) {
        changed |= show_bar(ui, cursor, field, range, to_global, state);
    }
    changed
}

/// Shows the action bar above the selection and applies a pressed action. Returns `true` when
/// the selection changed (Select all).
fn show_bar(
    ui: &Ui,
    cursor: &mut TextCursorState,
    field: &TouchField<'_>,
    range: CCursorRange,
    to_global: TSTransform,
    state: &mut TouchState,
) -> bool {
    let ctx = ui.ctx();
    let id = field.response.id;
    let bar_id = id.with("ms_touch_bar");
    let galley = field.galley;
    let all = CCursorRange::select_all(galley);
    let actions = bar_actions(range, all, field.mutable, field.password);
    if actions.is_empty() {
        return false;
    }
    let [start, end] = range.sorted_cursors();
    let selection = to_global
        * cursor_rect(galley, &start, field.row_height)
            .union(cursor_rect(galley, &end, field.row_height))
            .translate(field.galley_origin.to_vec2());
    let below_extent = if range.is_empty() {
        0.0
    } else {
        rules::HANDLE_HIT_SIZE * to_global.scaling
    };
    // The bar's size is known from the previous pass (an Area measures itself once, invisibly).
    let bar_size = AreaState::load(ctx, bar_id)
        .and_then(|area| area.size)
        .unwrap_or_else(|| vec2(4.0 * 80.0, BAR_BUTTON_HEIGHT + 8.0));
    let pos = bar_position(selection, below_extent, bar_size, ctx.content_rect());
    let labels = TouchSelectionLabels::load(ctx);
    let pressed = Area::new(bar_id)
        .order(Order::Foreground)
        .fixed_pos(pos)
        .constrain(false)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            Frame::menu(ui.style())
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let mut pressed = None;
                        for action in actions {
                            let label = match action {
                                BarAction::Cut => &labels.cut,
                                BarAction::Copy => &labels.copy,
                                BarAction::Paste => &labels.paste,
                                BarAction::SelectAll => &labels.select_all,
                            };
                            let button = Button::new(label.as_str())
                                .frame(false)
                                .min_size(vec2(0.0, BAR_BUTTON_HEIGHT));
                            if ui.add(button).clicked() {
                                pressed = Some(action);
                            }
                        }
                        pressed
                    })
                    .inner
                })
                .inner
        });
    state.overlay_rects.push(pressed.response.rect);
    let Some(action) = pressed.inner else {
        return false;
    };
    // Copy / Cut / Paste go through the integration's clipboard (on Android the
    // `ExternalClipboard` hook) and come back as `Event::Copy` / `Cut` / `Paste` in a later pass
    // (eframe queues them for the pass after the next one), which the still-focused field
    // handles with its undo and password rules. Going `Idle` only hides the overlay: the
    // selection stays in the cursor until that event uses it.
    match action {
        BarAction::Cut => {
            ctx.send_viewport_cmd(ViewportCommand::RequestCut);
            ui.memory_mut(|mem| mem.interrupt_ime());
            state.phase = Phase::Idle;
            false
        }
        BarAction::Copy => {
            ctx.send_viewport_cmd(ViewportCommand::RequestCopy);
            state.phase = Phase::Idle;
            false
        }
        BarAction::Paste => {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
            ui.memory_mut(|mem| mem.interrupt_ime());
            state.phase = Phase::Idle;
            false
        }
        BarAction::SelectAll => {
            cursor.set_char_range(Some(all));
            ui.memory_mut(|mem| mem.interrupt_ime());
            true
        }
    }
}
