//! The editor state machine: InputConnection semantics as a pure, host-testable
//! module.
//!
//! Every mutator applies to [`EditorState`] **first** and emits the matching
//! [`InputEvent`] second — getters issued mid-batch must already see the edit
//! (Risk #4 in the plan). Indices arrive in UTF-16 code units (or code points
//! for the `InCodePoints` variants), exactly as the IMF delivers them; all
//! conversion happens here via [`crate::utf16`]. Semantics follow AOSP's
//! `BaseInputConnection`, the de-facto contract IMEs are tested against.

#[cfg(test)]
mod tests;

use std::ops::Range;

use crate::types::{EditorState, ImeAction, InputEvent, Key};
use crate::utf16::{byte_for_utf16, utf16_for_byte, utf16_len};

/// `TextUtils.CAP_MODE_*` == `InputType.TYPE_TEXT_FLAG_CAP_*`.
const CAP_MODE_CHARACTERS: i32 = 0x1000;
const CAP_MODE_WORDS: i32 = 0x2000;
const CAP_MODE_SENTENCES: i32 = 0x4000;

/// Android `KeyEvent` constants (stable API).
const ACTION_DOWN: i32 = 0;
const ACTION_UP: i32 = 1;
const KEYCODE_ENTER: i32 = 66;
const KEYCODE_DEL: i32 = 67;
const KEYCODE_FORWARD_DEL: i32 = 112;
const KEYCODE_NUMPAD_ENTER: i32 = 160;
const KEYCODE_TAB: i32 = 61;
const KEYCODE_DPAD_UP: i32 = 19;
const KEYCODE_DPAD_DOWN: i32 = 20;
const KEYCODE_DPAD_LEFT: i32 = 21;
const KEYCODE_DPAD_RIGHT: i32 = 22;

/// `EditorInfo.IME_ACTION_*`.
const IME_ACTION_NONE: i32 = 1;
const IME_ACTION_GO: i32 = 2;
const IME_ACTION_SEARCH: i32 = 3;
const IME_ACTION_SEND: i32 = 4;
const IME_ACTION_NEXT: i32 = 5;
const IME_ACTION_DONE: i32 = 6;
const IME_ACTION_PREVIOUS: i32 = 7;

/// Saturating conversion from `usize` to JNI `i32` (`jint`).
fn usize_to_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// Saturating conversion from `usize` to `i64` for cursor arithmetic.
fn usize_to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Clamping conversion from JNI `i32` (`jint`) to `usize`; negative values clamp to 0.
fn i32_to_usize(n: i32) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// Clamping conversion from `i64` to `usize`; negative values clamp to 0.
fn i64_to_usize(n: i64) -> usize {
    usize::try_from(n).unwrap_or(0)
}

/// The state machine behind one text-input session.
pub(crate) struct Editor {
    state: EditorState,
    batch_depth: u32,
    batch: Vec<InputEvent>,
    pending: Vec<InputEvent>,
}

impl Editor {
    pub fn new(mut initial: EditorState) -> Self {
        initial.normalize();
        Self {
            state: initial,
            batch_depth: 0,
            batch: Vec::new(),
            pending: Vec::new(),
        }
    }

    pub fn state(&self) -> &EditorState {
        &self.state
    }

    /// App-side state push (`set_state`). Emits no events: the consumer already
    /// knows about its own edit.
    pub fn set_state(&mut self, mut state: EditorState) {
        state.normalize();
        self.state = state;
    }

    /// Drains events for the consumer, in emission order.
    pub fn drain_events(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.pending)
    }

    /// Whether any completed events are queued awaiting [`drain_events`](Self::drain_events).
    pub fn has_pending_events(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn in_batch(&self) -> bool {
        self.batch_depth > 0
    }

    /// `(selStart, selEnd, candidatesStart, candidatesEnd)` in UTF-16 units,
    /// as `InputMethodManager.updateSelection` wants them.
    pub fn selection_report(&self) -> (i32, i32, i32, i32) {
        let text = &self.state.text;
        let sel_start = usize_to_i32(utf16_for_byte(text, self.state.selection.start));
        let sel_end = usize_to_i32(utf16_for_byte(text, self.state.selection.end));
        let (cand_start, cand_end) = match &self.state.compose_region {
            Some(r) => (
                usize_to_i32(utf16_for_byte(text, r.start)),
                usize_to_i32(utf16_for_byte(text, r.end)),
            ),
            None => (-1, -1),
        };
        (sel_start, sel_end, cand_start, cand_end)
    }

    /// `(composeStart in UTF-16 units, composing text)` for
    /// `CursorAnchorInfo.Builder.setComposingText`, if composing.
    pub fn compose_info(&self) -> Option<(i32, String)> {
        self.state.compose_region.as_ref().and_then(|r| {
            let slice = self.state.text.get(r.clone())?;
            Some((
                usize_to_i32(utf16_for_byte(&self.state.text, r.start)),
                slice.to_owned(),
            ))
        })
    }

    fn emit(&mut self, event: InputEvent) {
        if self.batch_depth > 0 {
            self.batch.push(event);
        } else {
            self.pending.push(event);
        }
    }

    // --- batch edits ------------------------------------------------------

    pub fn begin_batch_edit(&mut self) -> bool {
        self.batch_depth = self.batch_depth.saturating_add(1);
        true
    }

    /// Returns true while a batch is still open (nested), matching the
    /// `InputConnection.endBatchEdit` contract.
    pub fn end_batch_edit(&mut self) -> bool {
        if self.batch_depth == 0 {
            return false; // Unbalanced call; ignore.
        }
        self.batch_depth -= 1;
        if self.batch_depth == 0 {
            let events = std::mem::take(&mut self.batch);
            match events.len() {
                0 => {}
                1 => self.pending.extend(events),
                _ => self.pending.push(InputEvent::Batch(events)),
            }
        }
        self.batch_depth > 0
    }

    // --- text mutation ----------------------------------------------------

    /// The range an insert-style operation replaces: the compose region when
    /// one exists, else the selection.
    fn replace_target(&self) -> Range<usize> {
        self.state
            .compose_region
            .clone()
            .unwrap_or_else(|| self.state.selection.clone())
    }

    /// Replaces `region` with `insert` and returns the byte cursor implied by
    /// `newCursorPosition` (UTF-16 units: > 0 counts from the end of the
    /// inserted text minus one, <= 0 from its start; clamped to the text).
    fn splice(&mut self, region: Range<usize>, insert: &str, new_cursor_position: i32) -> usize {
        let insert_start_u16 = usize_to_i64(utf16_for_byte(&self.state.text, region.start));
        let insert_len_u16 = usize_to_i64(utf16_len(insert));
        self.state.text.replace_range(region, insert);
        let total_u16 = usize_to_i64(utf16_len(&self.state.text));
        let cursor_u16 = if new_cursor_position > 0 {
            insert_start_u16
                .saturating_add(insert_len_u16)
                .saturating_add(i64::from(new_cursor_position))
                .saturating_sub(1)
        } else {
            insert_start_u16.saturating_add(i64::from(new_cursor_position))
        }
        .clamp(0, total_u16);
        byte_for_utf16(&self.state.text, i64_to_usize(cursor_u16))
    }

    pub fn commit_text(&mut self, text: &str, new_cursor_position: i32) -> bool {
        let region = self.replace_target();
        let cursor = self.splice(region.clone(), text, new_cursor_position);
        self.state.compose_region = None;
        self.state.selection = cursor..cursor;
        self.emit(InputEvent::Commit {
            region,
            text: text.to_owned(),
            cursor,
        });
        true
    }

    pub fn set_composing_text(&mut self, text: &str, new_cursor_position: i32) -> bool {
        let region = self.replace_target();
        let cursor = self.splice(region.clone(), text, new_cursor_position);
        self.state.compose_region = if text.is_empty() {
            None
        } else {
            Some(region.start..region.start + text.len())
        };
        self.state.selection = cursor..cursor;
        self.emit(InputEvent::Compose {
            region,
            text: text.to_owned(),
            cursor,
        });
        true
    }

    pub fn set_composing_region(&mut self, start_u16: i32, end_u16: i32) -> bool {
        let text = &self.state.text;
        let a = byte_for_utf16(text, i32_to_usize(start_u16));
        let b = byte_for_utf16(text, i32_to_usize(end_u16));
        let region = a.min(b)..a.max(b);
        let region = (!region.is_empty()).then_some(region);
        if region != self.state.compose_region {
            self.state.compose_region = region.clone();
            self.emit(InputEvent::ComposeRegion { region });
        }
        true
    }

    pub fn finish_composing_text(&mut self) -> bool {
        if self.state.compose_region.take().is_some() {
            self.emit(InputEvent::ComposeRegion { region: None });
        }
        true
    }

    /// Shared body of the two `deleteSurroundingText` variants: lengths count
    /// UTF-16 code units or Unicode code points.
    fn delete_surrounding(&mut self, before: i32, after: i32, utf16_units: bool) -> bool {
        // Deletion is relative to the union of selection and compose region:
        // BaseInputConnection expands the excluded zone to cover both.
        let sel = self.state.selection.clone();
        let zone = match &self.state.compose_region {
            Some(c) => sel.start.min(c.start)..sel.end.max(c.end),
            None => sel,
        };

        // Walks `units` units from `from`, stopping at the text edge. A
        // surrogate pair counts as 2 UTF-16 units but is never split: the whole
        // character is consumed even if it overshoots the count by one unit.
        let walk = |text: &str, from: usize, units: i32, forward: bool| -> usize {
            let mut remaining = units.max(0);
            let mut pos = from;
            while remaining > 0 {
                let c = if forward {
                    text.get(pos..).and_then(|s| s.chars().next())
                } else {
                    text.get(..pos).and_then(|s| s.chars().next_back())
                };
                let Some(c) = c else { break };
                pos = if forward {
                    pos.saturating_add(c.len_utf8())
                } else {
                    pos.saturating_sub(c.len_utf8())
                };
                let step = if utf16_units {
                    usize_to_i32(c.len_utf16())
                } else {
                    1
                };
                remaining = remaining.saturating_sub(step);
            }
            pos
        };

        let after_range = zone.end..walk(&self.state.text, zone.end, after, true);
        let before_range = walk(&self.state.text, zone.start, before, false)..zone.start;

        // Emit the higher range first so both ranges are valid when the
        // consumer applies them sequentially.
        if !after_range.is_empty() {
            self.state.text.replace_range(after_range.clone(), "");
            self.emit(InputEvent::ReplaceRange {
                range: after_range,
                text: String::new(),
            });
        }
        if !before_range.is_empty() {
            let deleted = before_range.len();
            self.state.text.replace_range(before_range.clone(), "");
            let shift = |offset: usize| offset - deleted;
            self.state.selection =
                shift(self.state.selection.start)..shift(self.state.selection.end);
            self.state.compose_region = self
                .state
                .compose_region
                .as_ref()
                .map(|r| shift(r.start)..shift(r.end));
            self.emit(InputEvent::ReplaceRange {
                range: before_range,
                text: String::new(),
            });
        }
        true
    }

    pub fn delete_surrounding_text(&mut self, before_u16: i32, after_u16: i32) -> bool {
        self.delete_surrounding(before_u16, after_u16, true)
    }

    pub fn delete_surrounding_text_in_code_points(
        &mut self,
        before_cp: i32,
        after_cp: i32,
    ) -> bool {
        self.delete_surrounding(before_cp, after_cp, false)
    }

    pub fn set_selection(&mut self, start_u16: i32, end_u16: i32) -> bool {
        let total = usize_to_i32(utf16_len(&self.state.text));
        if start_u16 < 0 || end_u16 < 0 || start_u16 > total || end_u16 > total {
            // Out of bounds: ignore, per BaseInputConnection (the IME is
            // probably out of sync and about to be restarted anyway).
            return true;
        }
        let a = byte_for_utf16(&self.state.text, i32_to_usize(start_u16));
        let b = byte_for_utf16(&self.state.text, i32_to_usize(end_u16));
        let selection = a.min(b)..a.max(b);
        if selection != self.state.selection {
            self.state.selection = selection.clone();
            self.emit(InputEvent::SetSelection { selection });
        }
        true
    }

    // --- queries ----------------------------------------------------------

    pub fn text_before_cursor(&self, n_u16: i32) -> String {
        let text = &self.state.text;
        let end_u16 = utf16_for_byte(text, self.state.selection.start);
        let start_u16 = end_u16.saturating_sub(i32_to_usize(n_u16));
        let start = byte_for_utf16(text, start_u16);
        text.get(start..self.state.selection.start)
            .unwrap_or_default()
            .to_owned()
    }

    pub fn text_after_cursor(&self, n_u16: i32) -> String {
        let text = &self.state.text;
        let start_u16 = utf16_for_byte(text, self.state.selection.end);
        let end_u16 = start_u16.saturating_add(i32_to_usize(n_u16));
        let end = byte_for_utf16(text, end_u16);
        text.get(self.state.selection.end..end)
            .unwrap_or_default()
            .to_owned()
    }

    pub fn selected_text(&self) -> Option<String> {
        if self.state.selection.is_empty() {
            None
        } else {
            self.state
                .text
                .get(self.state.selection.clone())
                .map(str::to_owned)
        }
    }

    /// `(text, selectionHead, selectionEnd, offset)` for
    /// `InputConnection.getSurroundingText`: a window of up to `before`/`after`
    /// UTF-16 units around the selection, head/end relative to the window, and
    /// the window's offset in the whole text — all in UTF-16 units.
    pub fn surrounding_text(&self, before_u16: i32, after_u16: i32) -> (String, i32, i32, i32) {
        let text = &self.state.text;
        let sel_start_u16 = utf16_for_byte(text, self.state.selection.start);
        let sel_end_u16 = utf16_for_byte(text, self.state.selection.end);
        let window_start_u16 = sel_start_u16.saturating_sub(i32_to_usize(before_u16));
        let window_end_u16 = sel_end_u16.saturating_add(i32_to_usize(after_u16));
        let window_start = byte_for_utf16(text, window_start_u16);
        let window_end = byte_for_utf16(text, window_end_u16);
        // Recompute after flooring so the reported offsets match the window.
        let window_start_u16 = utf16_for_byte(text, window_start);
        (
            text.get(window_start..window_end)
                .unwrap_or_default()
                .to_owned(),
            usize_to_i32(sel_start_u16.saturating_sub(window_start_u16)),
            usize_to_i32(sel_end_u16.saturating_sub(window_start_u16)),
            usize_to_i32(window_start_u16),
        )
    }

    /// Port of `TextUtils.getCapsMode` over the text before the selection.
    ///
    /// Divergence from AOSP: START/END_PUNCTUATION membership uses a small
    /// common subset instead of full Unicode category tables.
    pub fn cursor_caps_mode(&self, req_modes: i32) -> i32 {
        let text = self
            .state
            .text
            .get(..self.state.selection.start)
            .unwrap_or_default();
        let mut mode = 0;
        if req_modes & CAP_MODE_CHARACTERS != 0 {
            mode |= CAP_MODE_CHARACTERS;
        }
        if req_modes & (CAP_MODE_WORDS | CAP_MODE_SENTENCES) == 0 {
            return mode;
        }

        let is_start_punct = |c: char| matches!(c, '(' | '[' | '{' | '‚' | '„' | '"' | '\'');
        let is_end_punct = |c: char| matches!(c, ')' | ']' | '}' | '"' | '\'');

        // Back over allowed opening punctuation.
        let mut chars: Vec<char> = text.chars().collect();
        while matches!(chars.last(), Some(&c) if is_start_punct(c)) {
            chars.pop();
        }
        let i = chars.len();

        // Start of paragraph, with optional whitespace.
        let mut j = i;
        while j > 0 && matches!(chars.get(j - 1), Some(' ' | '\t')) {
            j -= 1;
        }
        if j == 0 || matches!(chars.get(j - 1), Some('\n')) {
            return mode | CAP_MODE_WORDS;
        }

        // Or start of word if we are that style.
        if req_modes & CAP_MODE_SENTENCES == 0 {
            if i != j {
                mode |= CAP_MODE_WORDS;
            }
            return mode;
        }

        // There must be a space if not the start of paragraph.
        if i == j {
            return mode;
        }

        // Back over allowed closing punctuation.
        while j > 0 && matches!(chars.get(j - 1), Some(&c) if is_end_punct(c)) {
            j -= 1;
        }
        if let Some(&c) = j.checked_sub(1).and_then(|idx| chars.get(idx))
            && matches!(c, '.' | '?' | '!')
        {
            // A period after a word that contains another period is an
            // abbreviation ("e.g.") — do not capitalize.
            if c == '.' {
                for &prev in chars
                    .get(..j.saturating_sub(1))
                    .unwrap_or_default()
                    .iter()
                    .rev()
                {
                    if prev == '.' {
                        return mode;
                    }
                    if !prev.is_alphabetic() {
                        break;
                    }
                }
            }
            return mode | CAP_MODE_SENTENCES;
        }
        mode
    }

    // --- actions and keys ---------------------------------------------------

    pub fn perform_editor_action(&mut self, action_code: i32) -> bool {
        let action = match action_code {
            IME_ACTION_NONE => ImeAction::None,
            IME_ACTION_GO => ImeAction::Go,
            IME_ACTION_SEARCH => ImeAction::Search,
            IME_ACTION_SEND => ImeAction::Send,
            IME_ACTION_NEXT => ImeAction::Next,
            IME_ACTION_DONE => ImeAction::Done,
            IME_ACTION_PREVIOUS => ImeAction::Previous,
            _ => ImeAction::None,
        };
        self.emit(InputEvent::Action(action));
        true
    }

    pub fn send_key_event(&mut self, key_code: i32, action: i32) -> bool {
        let pressed = match action {
            ACTION_DOWN => true,
            ACTION_UP => false,
            _ => return true, // ACTION_MULTIPLE etc.: acknowledged, not modeled.
        };
        let key = match key_code {
            KEYCODE_DEL => Key::Backspace,
            KEYCODE_FORWARD_DEL => Key::Delete,
            KEYCODE_ENTER | KEYCODE_NUMPAD_ENTER => Key::Enter,
            KEYCODE_TAB => Key::Tab,
            KEYCODE_DPAD_LEFT => Key::Left,
            KEYCODE_DPAD_RIGHT => Key::Right,
            KEYCODE_DPAD_UP => Key::Up,
            KEYCODE_DPAD_DOWN => Key::Down,
            other => Key::Other(other),
        };
        self.emit(InputEvent::KeyEvent { key, pressed });
        true
    }
}
