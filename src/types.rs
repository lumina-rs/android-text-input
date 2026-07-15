//! Public API types: editor state, configuration, and the event vocabulary.
//!
//! All offsets in these types are **UTF-8 byte offsets** into the current text
//! and always lie on `char` boundaries; conversion to and from the IMF's UTF-16
//! indices happens inside the crate. Events carry explicit byte ranges so that
//! applying them is fully deterministic — a consumer that starts from the same
//! `EditorState` and applies every event in order (see [`EditorState::apply`])
//! reproduces the crate's state exactly, with no inference required.

#![deny(unsafe_code)]

use std::ops::Range;

use crate::utf16::floor_char_boundary;

/// A snapshot of the editor the IME sees: text, selection, and compose region.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditorState {
    /// The full text of the field.
    pub text: String,
    /// Selection as byte offsets into `text`; empty (`start == end`) is a
    /// cursor. Always normalized to `start <= end`.
    pub selection: Range<usize>,
    /// The region the IME is currently composing (candidate text), if any.
    /// Consumers typically render it underlined. Never empty when `Some`.
    pub compose_region: Option<Range<usize>>,
}

impl EditorState {
    /// Clamps ranges into the text, floors offsets to `char` boundaries,
    /// normalizes ordering, and drops an empty compose region. Applied to every
    /// state that enters the crate, so internal invariants hold by construction.
    pub(crate) fn normalize(&mut self) {
        self.selection = self.clamped(&self.selection.clone());
        let compose = self
            .compose_region
            .clone()
            .map(|r| self.clamped(&r))
            .filter(|r| !r.is_empty());
        self.compose_region = compose;
    }

    /// Applies one event to this state, mirroring the edit the crate applied to
    /// its own state when it emitted the event.
    ///
    /// Apply events in emission order to a state that matches what the crate
    /// held when the event was emitted (i.e. the `initial` passed to `begin`
    /// plus every earlier event). Out-of-range events are clamped rather than
    /// panicking, but a clamped apply means the states had already diverged —
    /// push corrected state via `set_state` if the consumer edits text itself.
    pub fn apply(&mut self, event: &InputEvent) {
        match event {
            InputEvent::Compose { region, text, cursor } => {
                let region = self.clamped(region);
                self.text.replace_range(region.clone(), text);
                self.compose_region = if text.is_empty() {
                    None
                } else {
                    Some(region.start..region.start + text.len())
                };
                let cursor = floor_char_boundary(&self.text, *cursor);
                self.selection = cursor..cursor;
            }
            InputEvent::Commit { region, text, cursor } => {
                let region = self.clamped(region);
                self.text.replace_range(region, text);
                self.compose_region = None;
                let cursor = floor_char_boundary(&self.text, *cursor);
                self.selection = cursor..cursor;
            }
            InputEvent::ComposeRegion { region } => {
                self.compose_region = region.clone();
                self.normalize();
            }
            InputEvent::ReplaceRange { range, text } => {
                let range = self.clamped(range);
                self.text.replace_range(range.clone(), text);
                let adjust = |offset: usize| -> usize {
                    if offset <= range.start {
                        offset
                    } else if offset >= range.end {
                        offset - range.len() + text.len()
                    } else {
                        range.start + text.len().min(offset - range.start)
                    }
                };
                self.selection = adjust(self.selection.start)..adjust(self.selection.end);
                self.compose_region = self
                    .compose_region
                    .as_ref()
                    .map(|r| adjust(r.start)..adjust(r.end));
                self.normalize();
            }
            InputEvent::SetSelection { selection } => {
                self.selection = selection.clone();
                self.normalize();
            }
            InputEvent::Action(_) | InputEvent::KeyEvent { .. } => {}
            InputEvent::Batch(events) => {
                for event in events {
                    self.apply(event);
                }
            }
        }
    }

    fn clamped(&self, r: &Range<usize>) -> Range<usize> {
        let start = floor_char_boundary(&self.text, r.start);
        let end = floor_char_boundary(&self.text, r.end);
        start.min(end)..start.max(end)
    }
}

/// A caret rectangle in window coordinates (the same pixel space the app
/// renders its surface in). Passed to
/// [`set_cursor_rect`](crate::TextInputSession::set_cursor_rect) so IMEs can
/// position candidate/popup windows at the caret instead of the screen edge —
/// load-bearing for CJK input.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left edge (also used as the insertion-marker x position).
    pub left: f32,
    /// Top of the caret line.
    pub top: f32,
    /// Right edge.
    pub right: f32,
    /// Bottom of the caret line (also used as the text baseline).
    pub bottom: f32,
}

/// How the keyboard should be configured for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorConfig {
    /// What kind of content the field holds (keyboard layout, learning policy).
    pub content_type: ContentType,
    /// The action advertised on the IME's action key.
    pub action: ImeAction,
    /// Whether the IME may autocorrect and suggest. Ignored (forced off) for
    /// [`ContentType::Password`].
    pub autocorrect: bool,
    /// Whether Enter inserts a newline instead of performing `action`.
    pub multiline: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            content_type: ContentType::Text,
            action: ImeAction::Done,
            autocorrect: true,
            multiline: false,
        }
    }
}

/// Content type of the edited field, mapped to `EditorInfo.inputType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContentType {
    /// Free-form text (sentence capitalization on).
    Text,
    /// Password: no autocorrect, no suggestions, no IME learning.
    Password,
    /// Numeric input.
    Number,
    /// Phone-number input.
    Phone,
    /// Email address (no auto-capitalization).
    Email,
    /// URI (no auto-capitalization).
    Uri,
}

/// The action key advertised to (and reported by) the IME.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImeAction {
    /// No specific action.
    None,
    /// "Done" — typically closes the keyboard.
    Done,
    /// "Go".
    Go,
    /// Focus the next field.
    Next,
    /// Focus the previous field.
    Previous,
    /// "Search".
    Search,
    /// "Send".
    Send,
}

/// Keys some IMEs deliver as raw key events instead of edit operations
/// (`sendKeyEvent`): backspace and Enter most commonly, d-pad arrows for
/// cursor movement on a few keyboards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Key {
    /// `KEYCODE_DEL` — delete backward.
    Backspace,
    /// `KEYCODE_FORWARD_DEL` — delete forward.
    Delete,
    /// `KEYCODE_ENTER` / `KEYCODE_NUMPAD_ENTER`.
    Enter,
    /// `KEYCODE_TAB`.
    Tab,
    /// `KEYCODE_DPAD_LEFT`.
    Left,
    /// `KEYCODE_DPAD_RIGHT`.
    Right,
    /// `KEYCODE_DPAD_UP`.
    Up,
    /// `KEYCODE_DPAD_DOWN`.
    Down,
    /// Any other Android keycode, passed through verbatim.
    Other(i32),
}

/// One edit operation from the IME, in the order it happened.
///
/// Ranges are byte offsets into the text *as it was when the event was
/// emitted* (i.e. after applying all earlier events); `cursor` fields are byte
/// offsets into the text *after* this event's edit. [`EditorState::apply`]
/// implements these rules — most consumers should mirror state through it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputEvent {
    /// `setComposingText`: replace `region` with `text`; `text` becomes the new
    /// compose region (no region if empty); the selection collapses to `cursor`.
    Compose {
        /// Bytes replaced (the previous compose region, or the selection).
        region: Range<usize>,
        /// The new composing text.
        text: String,
        /// Post-edit byte offset the selection collapses to.
        cursor: usize,
    },
    /// `commitText` (and IME edits that finalize text): replace `region` with
    /// `text`; no compose region remains; the selection collapses to `cursor`.
    Commit {
        /// Bytes replaced (the previous compose region, or the selection).
        region: Range<usize>,
        /// The committed text.
        text: String,
        /// Post-edit byte offset the selection collapses to.
        cursor: usize,
    },
    /// `setComposingRegion` / `finishComposingText`: mark existing text as
    /// composing (`Some`) or stop composing (`None`). Text and selection are
    /// unchanged.
    ComposeRegion {
        /// The new compose region over the existing text, if any.
        region: Option<Range<usize>>,
    },
    /// `deleteSurroundingText` and friends: replace `range` with `text` (empty
    /// for plain deletion). Never intersects the selection; selection and
    /// compose offsets shift mechanically (see [`EditorState::apply`]).
    ReplaceRange {
        /// Bytes replaced.
        range: Range<usize>,
        /// Replacement text (usually empty).
        text: String,
    },
    /// `setSelection`: the IME moved the cursor/selection.
    SetSelection {
        /// The new selection (normalized `start <= end`).
        selection: Range<usize>,
    },
    /// `performEditorAction`: the user pressed the IME action key.
    Action(ImeAction),
    /// `sendKeyEvent`: a raw key from the IME. `pressed` is true for down.
    KeyEvent {
        /// Which key.
        key: Key,
        /// True on key-down, false on key-up.
        pressed: bool,
    },
    /// A `beginBatchEdit`/`endBatchEdit` group (autocorrect is typically
    /// delete + commit). Consumers that don't care can flatten; consumers with
    /// undo stacks get the grouping for free. Never nests: nested batches are
    /// flattened into one.
    Batch(Vec<InputEvent>),
}
