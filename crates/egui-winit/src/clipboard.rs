use raw_window_handle::RawDisplayHandle;

/// A system clipboard supplied by the application, used by every [`Clipboard`] on Android.
///
/// egui-winit has no Android clipboard backend of its own (arboard does not support Android,
/// and egui-winit deliberately carries no JNI). An application that can reach the Android
/// `ClipboardManager` implements this trait and installs it once with
/// [`set_external_clipboard`]; from then on copy/cut (`OutputCommand::CopyText`), Ctrl+V /
/// `Key::Paste` and `ViewportCommand::RequestPaste` of EVERY viewport go through it, so they
/// reach the system clipboard and are shared between windows.
///
/// Implementations are called on the thread that runs the egui-winit `State` (the event-loop
/// thread), only when the user copies or pastes, never per frame. They must be quick and must
/// handle their own errors (log them); they never panic.
#[cfg(target_os = "android")]
pub trait ExternalClipboard: Send + Sync {
    /// Returns the clipboard text, or `None` when the clipboard holds no text or could not be
    /// read. Called only on an explicit paste.
    fn get_text(&self) -> Option<String>;

    /// Replaces the clipboard content with `text`.
    fn set_text(&self, text: &str);
}

/// The process-wide external clipboard; `None` until [`set_external_clipboard`] runs.
#[cfg(target_os = "android")]
static EXTERNAL_CLIPBOARD: std::sync::RwLock<Option<Box<dyn ExternalClipboard>>> =
    std::sync::RwLock::new(None);

/// Installs the process-wide external clipboard used by every [`Clipboard`] on Android.
///
/// A later call replaces the earlier backend (an Android process may run `android_main` again
/// for a re-created Activity; installing again is harmless). Until a backend is installed,
/// [`Clipboard`] keeps the in-process fallback that only works within one window.
#[cfg(target_os = "android")]
pub fn set_external_clipboard(backend: Box<dyn ExternalClipboard>) {
    // A poisoned lock only means a backend panicked while being called; the slot itself
    // holds no invariant, so recover it and replace the backend.
    let mut slot = EXTERNAL_CLIPBOARD
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(backend);
}

/// Runs `f` with the installed external clipboard, or returns `None` when none is installed.
#[cfg(target_os = "android")]
fn with_external_clipboard<R>(f: impl FnOnce(&dyn ExternalClipboard) -> R) -> Option<R> {
    let slot = EXTERNAL_CLIPBOARD
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    slot.as_deref().map(f)
}

/// Handles interfacing with the OS clipboard.
///
/// If the "clipboard" feature is off, or we cannot connect to the OS clipboard,
/// then a fallback clipboard that just works within the same app is used instead.
///
/// On Android the OS clipboard is the application-supplied [`ExternalClipboard`]
/// (see [`set_external_clipboard`]); without one the fallback is used.
pub struct Clipboard {
    #[cfg(all(
        not(any(target_os = "android", target_os = "ios")),
        feature = "arboard",
    ))]
    arboard: Option<arboard::Clipboard>,

    #[cfg(all(
        any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ),
        feature = "smithay-clipboard"
    ))]
    smithay: Option<smithay_clipboard::Clipboard>,

    /// Fallback manual clipboard.
    clipboard: String,
}

impl Clipboard {
    /// Construct a new instance
    pub fn new(_raw_display_handle: Option<RawDisplayHandle>) -> Self {
        Self {
            #[cfg(all(
                not(any(target_os = "android", target_os = "ios")),
                feature = "arboard",
            ))]
            arboard: init_arboard(),

            #[cfg(all(
                any(
                    target_os = "linux",
                    target_os = "dragonfly",
                    target_os = "freebsd",
                    target_os = "netbsd",
                    target_os = "openbsd"
                ),
                feature = "smithay-clipboard"
            ))]
            smithay: init_smithay_clipboard(_raw_display_handle),

            clipboard: Default::default(),
        }
    }

    pub fn get(&mut self) -> Option<String> {
        #[cfg(target_os = "android")]
        if let Some(text) = with_external_clipboard(|external| external.get_text()) {
            return text;
        }

        #[cfg(all(
            any(
                target_os = "linux",
                target_os = "dragonfly",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd"
            ),
            feature = "smithay-clipboard"
        ))]
        if let Some(clipboard) = &mut self.smithay {
            match clipboard.load() {
                Ok(text) => return Some(text),
                Err(err) => {
                    log::error!("smithay paste error: {err}");
                }
            }
        }

        #[cfg(all(
            not(any(target_os = "android", target_os = "ios")),
            feature = "arboard",
        ))]
        if let Some(clipboard) = &mut self.arboard {
            return match clipboard.get_text() {
                Ok(text) => Some(text),
                Err(err) => {
                    log::error!("arboard paste error: {err}");
                    None
                }
            };
        }

        Some(self.clipboard.clone())
    }

    pub fn set_text(&mut self, text: String) {
        #[cfg(target_os = "android")]
        if with_external_clipboard(|external| external.set_text(&text)).is_some() {
            return;
        }

        #[cfg(all(
            any(
                target_os = "linux",
                target_os = "dragonfly",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd"
            ),
            feature = "smithay-clipboard"
        ))]
        if let Some(clipboard) = &mut self.smithay {
            clipboard.store(text);
            return;
        }

        #[cfg(all(
            not(any(target_os = "android", target_os = "ios")),
            feature = "arboard",
        ))]
        if let Some(clipboard) = &mut self.arboard {
            if let Err(err) = clipboard.set_text(text) {
                log::error!("arboard copy/cut error: {err}");
            }
            return;
        }

        self.clipboard = text;
    }

    pub fn set_image(&mut self, image: &egui::ColorImage) {
        #[cfg(all(
            not(any(target_os = "android", target_os = "ios")),
            feature = "arboard",
        ))]
        if let Some(clipboard) = &mut self.arboard {
            if let Err(err) = clipboard.set_image(arboard::ImageData {
                width: image.width(),
                height: image.height(),
                bytes: std::borrow::Cow::Borrowed(bytemuck::cast_slice(&image.pixels)),
            }) {
                log::error!("arboard copy/cut error: {err}");
            }
            log::debug!("Copied image to clipboard");
            return;
        }

        log::error!(
            "Copying images is not supported. Enable the 'clipboard' feature of `egui-winit` to enable it."
        );
        _ = image;
    }
}

#[cfg(all(
    not(any(target_os = "android", target_os = "ios")),
    feature = "arboard",
))]
fn init_arboard() -> Option<arboard::Clipboard> {
    profiling::function_scope!();

    log::trace!("Initializing arboard clipboard…");
    match arboard::Clipboard::new() {
        Ok(clipboard) => Some(clipboard),
        Err(err) => {
            log::warn!("Failed to initialize arboard clipboard: {err}");
            None
        }
    }
}

#[cfg(all(
    any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    ),
    feature = "smithay-clipboard"
))]
fn init_smithay_clipboard(
    raw_display_handle: Option<RawDisplayHandle>,
) -> Option<smithay_clipboard::Clipboard> {
    #![expect(clippy::undocumented_unsafe_blocks)]

    profiling::function_scope!();

    if let Some(RawDisplayHandle::Wayland(display)) = raw_display_handle {
        log::trace!("Initializing smithay clipboard…");
        #[expect(unsafe_code)]
        Some(unsafe { smithay_clipboard::Clipboard::new(display.display.as_ptr()) })
    } else {
        #[cfg(feature = "wayland")]
        log::debug!("Cannot init smithay clipboard without a Wayland display handle");
        #[cfg(not(feature = "wayland"))]
        log::debug!(
            "Cannot init smithay clipboard: the 'wayland' feature of 'egui-winit' is not enabled"
        );
        None
    }
}
