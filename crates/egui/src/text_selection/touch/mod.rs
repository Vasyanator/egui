//! Touch text selection for [`crate::TextEdit`] (`ManhwaStudio` fork, behaviour on Android only).
//!
//! On Android a finger on a `TextEdit` behaves like a native text field: a tap places the caret,
//! a long press selects the word under the finger (keeping the finger down extends it by words),
//! and after the release two teardrop handles and a floating Cut / Copy / Paste / Select all bar
//! edit the selection. A finger drag that did not start with a long press scrolls the parent
//! [`crate::ScrollArea`] instead of selecting. Mouse input, and a stylus routed as a mouse, keep
//! egui's desktop behaviour; every other platform compiles none of this.
//!
//! Layout:
//! - this file: [`TouchSelectionLabels`], the bar's labels the application injects (plain data,
//!   compiled everywhere so a cross-platform caller needs no `cfg`);
//! - `rules`: the pure rules (finger-press classifier, long-press timer, word extension, handle
//!   and bar geometry, bar items), host-tested;
//! - `driver`: the per-frame state machine, handles and bar, called from `TextEdit::show`
//!   (Android only).

#[cfg(any(test, target_os = "android"))]
pub(crate) mod rules;

#[cfg(target_os = "android")]
pub(crate) mod driver;

use crate::{Context, Id};

/// The labels of the touch selection action bar.
///
/// egui has no localization, so the application stores its translated labels once (and again
/// after a language switch) with [`Self::store`]; until then the English defaults are used.
/// Only Android shows the bar, but storing labels is valid on every platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TouchSelectionLabels {
    /// Label of the "cut the selection to the clipboard" action.
    pub cut: String,

    /// Label of the "copy the selection to the clipboard" action.
    pub copy: String,

    /// Label of the "paste the clipboard text" action.
    pub paste: String,

    /// Label of the "select the whole text" action.
    pub select_all: String,
}

impl Default for TouchSelectionLabels {
    fn default() -> Self {
        Self {
            cut: "Cut".to_owned(),
            copy: "Copy".to_owned(),
            paste: "Paste".to_owned(),
            select_all: "Select all".to_owned(),
        }
    }
}

impl TouchSelectionLabels {
    /// The key of the labels in the context's temporary data.
    fn data_id() -> Id {
        Id::new("egui_touch_selection_labels")
    }

    /// Stores these labels in `ctx` (temporary data: not persisted, replaced by the next call).
    pub fn store(self, ctx: &Context) {
        ctx.data_mut(|data| data.insert_temp(Self::data_id(), self));
    }

    /// The labels stored with [`Self::store`], or the English defaults.
    pub fn load(ctx: &Context) -> Self {
        ctx.data(|data| data.get_temp::<Self>(Self::data_id()))
            .unwrap_or_default()
    }
}
