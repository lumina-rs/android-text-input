//! Host unit tests for the editor state machine.
//!
//! `check` wraps every scenario with the mirror property: applying the emitted
//! events (via `EditorState::apply`) to a copy of the initial state must
//! reproduce the machine's final state exactly. That property is what makes
//! the event stream a sound protocol, so it is asserted everywhere, not in one
//! dedicated test.

use super::*;
use crate::types::{EditorState, ImeAction, InputEvent, Key};

fn state(text: &str, selection: Range<usize>) -> EditorState {
    EditorState {
        text: text.to_owned(),
        selection,
        compose_region: None,
    }
}

/// Runs `ops` against an editor over `initial`, asserts the mirror property,
/// and returns `(final_state, events)`.
fn check(initial: EditorState, ops: impl FnOnce(&mut Editor)) -> (EditorState, Vec<InputEvent>) {
    let mut editor = Editor::new(initial.clone());
    ops(&mut editor);
    let events = editor.drain_events();
    let mut mirror = initial;
    mirror.normalize();
    for event in &events {
        mirror.apply(event);
    }
    assert_eq!(
        &mirror,
        editor.state(),
        "mirror diverged after applying {events:#?}"
    );
    (editor.state().clone(), events)
}

// --- commitText ------------------------------------------------------------

#[test]
fn commit_into_empty() {
    let (state, events) = check(state("", 0..0), |e| {
        assert!(e.commit_text("hello", 1));
    });
    assert_eq!(state.text, "hello");
    assert_eq!(state.selection, 5..5);
    assert_eq!(state.compose_region, None);
    assert_eq!(events.len(), 1);
}

#[test]
fn commit_replaces_selection() {
    let (state, _) = check(state("hello world", 6..11), |e| {
        e.commit_text("there", 1);
    });
    assert_eq!(state.text, "hello there");
    assert_eq!(state.selection, 11..11);
}

#[test]
fn commit_replaces_compose_region_not_selection() {
    let mut initial = state("hello world", 0..0);
    initial.compose_region = Some(6..11);
    let (state, _) = check(initial, |e| {
        e.commit_text("there", 1);
    });
    assert_eq!(state.text, "hello there");
    assert_eq!(state.compose_region, None);
    assert_eq!(state.selection, 11..11);
}

#[test]
fn commit_cursor_position_zero_lands_before_text() {
    let (state, _) = check(state("ab", 1..1), |e| {
        e.commit_text("XY", 0);
    });
    assert_eq!(state.text, "aXYb");
    assert_eq!(state.selection, 1..1);
}

#[test]
fn commit_cursor_position_negative_and_clamped() {
    let (state, _) = check(state("ab", 1..1), |e| {
        e.commit_text("XY", -5);
    });
    assert_eq!(state.text, "aXYb");
    assert_eq!(state.selection, 0..0); // clamped to start
}

#[test]
fn commit_cursor_position_beyond_end_clamps() {
    let (state, _) = check(state("ab", 1..1), |e| {
        e.commit_text("XY", 99);
    });
    assert_eq!(state.text, "aXYb");
    assert_eq!(state.selection, 4..4);
}

#[test]
fn commit_cursor_position_counts_utf16_units() {
    // newCursorPosition=2 → one UTF-16 unit past the end of the insert.
    // The unit after the insert is half of 😀, so the cursor floors to before it.
    let (state, _) = check(state("😀", 0..0), |e| {
        e.commit_text("x", 2);
    });
    assert_eq!(state.text, "x😀");
    assert_eq!(state.selection, 1..1);
}

// --- setComposingText -------------------------------------------------------

#[test]
fn compose_then_extend_then_commit() {
    let (state, events) = check(state("", 0..0), |e| {
        e.set_composing_text("h", 1);
        e.set_composing_text("he", 1);
        e.commit_text("hey", 1);
    });
    assert_eq!(state.text, "hey");
    assert_eq!(state.selection, 3..3);
    assert_eq!(state.compose_region, None);
    assert_eq!(events.len(), 3);
    // The second compose replaces the first compose region, not the selection.
    assert!(matches!(
        &events[1],
        InputEvent::Compose { region, text, .. } if *region == (0..1) && text == "he"
    ));
}

#[test]
fn compose_over_selection() {
    let (state, _) = check(state("hello world", 6..11), |e| {
        e.set_composing_text("W", 1);
    });
    assert_eq!(state.text, "hello W");
    assert_eq!(state.compose_region, Some(6..7));
    assert_eq!(state.selection, 7..7);
}

#[test]
fn compose_empty_text_clears_region() {
    let (state, _) = check(state("", 0..0), |e| {
        e.set_composing_text("hi", 1);
        e.set_composing_text("", 1);
    });
    assert_eq!(state.text, "");
    assert_eq!(state.compose_region, None);
    assert_eq!(state.selection, 0..0);
}

// --- setComposingRegion / finishComposingText -------------------------------

#[test]
fn autocorrect_flow_recompose_word() {
    // Gboard autocorrect: mark an existing word as composing, then replace it.
    let (state, events) = check(state("helo world", 10..10), |e| {
        e.set_composing_region(0, 4);
        e.set_composing_text("hello", 1);
    });
    assert_eq!(state.text, "hello world");
    assert_eq!(state.compose_region, Some(0..5));
    assert_eq!(state.selection, 5..5);
    assert!(matches!(&events[0], InputEvent::ComposeRegion { region: Some(r) } if *r == (0..4)));
}

#[test]
fn composing_region_swaps_and_clamps() {
    let (state, _) = check(state("abc", 0..0), |e| {
        e.set_composing_region(99, 1); // reversed and out of range
    });
    assert_eq!(state.compose_region, Some(1..3));
}

#[test]
fn composing_region_empty_clears() {
    let mut initial = state("abc", 0..0);
    initial.compose_region = Some(0..2);
    let (state, events) = check(initial, |e| {
        e.set_composing_region(1, 1);
    });
    assert_eq!(state.compose_region, None);
    assert_eq!(events.len(), 1);
}

#[test]
fn finish_composing_keeps_text_and_selection() {
    let mut initial = state("hello", 2..2);
    initial.compose_region = Some(0..5);
    let (state, events) = check(initial, |e| {
        e.finish_composing_text();
        e.finish_composing_text(); // second call is a no-op
    });
    assert_eq!(state.text, "hello");
    assert_eq!(state.selection, 2..2);
    assert_eq!(state.compose_region, None);
    assert_eq!(events.len(), 1);
}

// --- deleteSurroundingText ---------------------------------------------------

#[test]
fn delete_surrounding_before_and_after() {
    let (state, events) = check(state("abcdef", 3..3), |e| {
        e.delete_surrounding_text(2, 2);
    });
    assert_eq!(state.text, "af");
    assert_eq!(state.selection, 1..1);
    // After-range first, so sequential application stays valid.
    assert!(matches!(&events[0], InputEvent::ReplaceRange { range, .. } if *range == (3..5)));
    assert!(matches!(&events[1], InputEvent::ReplaceRange { range, .. } if *range == (1..3)));
}

#[test]
fn delete_surrounding_clamps_at_edges() {
    let (state, _) = check(state("ab", 1..1), |e| {
        e.delete_surrounding_text(10, 10);
    });
    assert_eq!(state.text, "");
    assert_eq!(state.selection, 0..0);
}

#[test]
fn delete_surrounding_keeps_selection_content() {
    // 'c' selected: deletes 'b' (before) and 'd' (after), never the selection.
    let (state, _) = check(state("abcde", 2..3), |e| {
        e.delete_surrounding_text(1, 1);
    });
    assert_eq!(state.text, "ace");
    assert_eq!(state.selection, 1..2);
    assert_eq!(&state.text[state.selection.clone()], "c");
}

#[test]
fn delete_surrounding_excludes_compose_region() {
    // Compose region beyond the selection extends the protected zone.
    let mut initial = state("abcdef", 1..1);
    initial.compose_region = Some(3..5);
    let (state, _) = check(initial, |e| {
        e.delete_surrounding_text(1, 1);
    });
    // Protected zone is 1..5; deletes 'a' (before 1) and 'f' (after 5).
    assert_eq!(state.text, "bcde");
    assert_eq!(state.selection, 0..0);
    assert_eq!(state.compose_region, Some(2..4));
}

#[test]
fn delete_surrounding_utf16_units_never_split_surrogates() {
    // 😀 is 2 UTF-16 units. Deleting 1 unit before the cursor removes the
    // whole emoji rather than corrupting it.
    let (state, _) = check(state("a😀", 5..5), |e| {
        e.delete_surrounding_text(1, 0);
    });
    assert_eq!(state.text, "a");
    assert_eq!(state.selection, 1..1);
}

#[test]
fn delete_surrounding_utf16_counts_emoji_as_two() {
    let (state, _) = check(state("a😀b", 6..6), |e| {
        // 'b' is 1 unit, 😀 is 2: deleting 3 units removes both, keeps 'a'.
        e.delete_surrounding_text(3, 0);
    });
    assert_eq!(state.text, "a");
}

#[test]
fn delete_surrounding_code_points_counts_emoji_as_one() {
    let (state, _) = check(state("a😀b", 6..6), |e| {
        e.delete_surrounding_text_in_code_points(2, 0);
    });
    assert_eq!(state.text, "a");
}

#[test]
fn delete_zwj_emoji_by_code_points_removes_scalars() {
    // 👨‍👩‍👧 = 5 code points (3 emoji + 2 ZWJ), 18 bytes. Deleting 5 code
    // points removes it entirely.
    let family = "👨\u{200D}👩\u{200D}👧";
    let (all_deleted, _) = check(state(family, 18..18), |e| {
        e.delete_surrounding_text_in_code_points(5, 0);
    });
    assert_eq!(all_deleted.text, "");
    // Deleting 1 code point removes only the trailing scalar (👧), leaving a
    // dangling ZWJ — grapheme-aware deletion is the IME's job, not ours.
    let (one_deleted, _) = check(state(family, 18..18), |e| {
        e.delete_surrounding_text_in_code_points(1, 0);
    });
    assert_eq!(one_deleted.text, "👨\u{200D}👩\u{200D}");
}

// --- setSelection ------------------------------------------------------------

#[test]
fn set_selection_normalizes_reversed() {
    let (state, _) = check(state("hello", 0..0), |e| {
        e.set_selection(4, 1);
    });
    assert_eq!(state.selection, 1..4);
}

#[test]
fn set_selection_out_of_bounds_ignored() {
    let (state, events) = check(state("hello", 2..2), |e| {
        assert!(e.set_selection(0, 99));
        assert!(e.set_selection(-1, 3));
    });
    assert_eq!(state.selection, 2..2);
    assert!(events.is_empty());
}

#[test]
fn set_selection_utf16_indices() {
    let (state, _) = check(state("😀b", 0..0), |e| {
        e.set_selection(2, 3); // selects 'b'
    });
    assert_eq!(state.selection, 4..5);
}

#[test]
fn set_selection_keeps_compose_region() {
    let mut initial = state("hello", 0..0);
    initial.compose_region = Some(0..5);
    let (state, _) = check(initial, |e| {
        e.set_selection(1, 1);
    });
    assert_eq!(state.compose_region, Some(0..5));
}

// --- getters -----------------------------------------------------------------

#[test]
fn text_before_and_after_cursor() {
    let editor = Editor::new(state("hello world", 5..6));
    assert_eq!(editor.text_before_cursor(3), "llo");
    assert_eq!(editor.text_before_cursor(99), "hello");
    assert_eq!(editor.text_after_cursor(3), "wor");
    assert_eq!(editor.text_after_cursor(0), "");
}

#[test]
fn text_before_cursor_floors_surrogate_boundary() {
    // 1 unit before the cursor lands inside 😀; the start boundary floors, so
    // the whole emoji is returned — never half a pair, and never a dropped
    // character the IME asked to see.
    let editor = Editor::new(state("a😀", 5..5));
    assert_eq!(editor.text_before_cursor(1), "😀");
    assert_eq!(editor.text_before_cursor(2), "😀");
    assert_eq!(editor.text_before_cursor(3), "a😀");
}

#[test]
fn selected_text_none_when_empty() {
    assert_eq!(Editor::new(state("hi", 1..1)).selected_text(), None);
    assert_eq!(
        Editor::new(state("hi", 0..2)).selected_text().as_deref(),
        Some("hi")
    );
}

#[test]
fn surrounding_text_window_and_offsets() {
    let editor = Editor::new(state("hello world", 6..8)); // "wo" selected
    let (text, head, end, offset) = editor.surrounding_text(3, 3);
    assert_eq!(text, "lo world");
    assert_eq!(offset, 3);
    assert_eq!(head, 3);
    assert_eq!(end, 5);
}

#[test]
fn surrounding_text_with_surrogates() {
    let editor = Editor::new(state("😀😀", 4..4)); // cursor between the emoji
    let (text, head, end, offset) = editor.surrounding_text(1, 1);
    // Both window edges land mid-pair and floor: the before side widens to the
    // whole first emoji, the after side excludes the second.
    assert_eq!(text, "😀");
    assert_eq!((head, end), (2, 2));
    assert_eq!(offset, 0);
}

#[test]
fn compose_info_reports_utf16_start_and_text() {
    // No composing → None.
    assert_eq!(Editor::new(state("abc", 0..0)).compose_info(), None);
    // Composing region reported with UTF-16 start (past a surrogate pair).
    let mut initial = state("😀ab", 0..0);
    initial.compose_region = Some(4..6); // "ab", starting after 😀 (2 units)
    let editor = Editor::new(initial);
    assert_eq!(editor.compose_info(), Some((2, "ab".to_owned())));
}

#[test]
fn selection_report_utf16() {
    let mut initial = state("😀bc", 4..5);
    initial.compose_region = Some(0..4);
    let editor = Editor::new(initial);
    assert_eq!(editor.selection_report(), (2, 3, 0, 2));
    let editor = Editor::new(state("ab", 1..1));
    assert_eq!(editor.selection_report(), (1, 1, -1, -1));
}

// --- caps mode -----------------------------------------------------------------

#[test]
fn caps_mode_characters_always_when_requested() {
    let editor = Editor::new(state("abc", 3..3));
    assert_eq!(
        editor.cursor_caps_mode(CAP_MODE_CHARACTERS),
        CAP_MODE_CHARACTERS
    );
}

#[test]
fn caps_mode_words_and_sentences_at_start() {
    let editor = Editor::new(state("", 0..0));
    let req = CAP_MODE_WORDS | CAP_MODE_SENTENCES;
    assert_eq!(editor.cursor_caps_mode(req), CAP_MODE_WORDS);
}

#[test]
fn caps_mode_after_sentence_end() {
    let editor = Editor::new(state("Done. ", 6..6));
    assert_eq!(
        editor.cursor_caps_mode(CAP_MODE_SENTENCES),
        CAP_MODE_SENTENCES
    );
    // No space after the period yet → not a new sentence.
    let editor = Editor::new(state("Done.", 5..5));
    assert_eq!(editor.cursor_caps_mode(CAP_MODE_SENTENCES), 0);
}

#[test]
fn caps_mode_abbreviation_not_sentence() {
    let editor = Editor::new(state("e.g. ", 5..5));
    assert_eq!(editor.cursor_caps_mode(CAP_MODE_SENTENCES), 0);
}

#[test]
fn caps_mode_words_after_space_mid_sentence() {
    let editor = Editor::new(state("hello ", 6..6));
    assert_eq!(editor.cursor_caps_mode(CAP_MODE_WORDS), CAP_MODE_WORDS);
    let editor = Editor::new(state("hel", 3..3));
    assert_eq!(editor.cursor_caps_mode(CAP_MODE_WORDS), 0);
}

// --- actions and keys -----------------------------------------------------------

#[test]
fn editor_action_mapped() {
    let (_, events) = check(state("", 0..0), |e| {
        e.perform_editor_action(IME_ACTION_SEARCH);
        e.perform_editor_action(9999);
    });
    assert_eq!(events[0], InputEvent::Action(ImeAction::Search));
    assert_eq!(events[1], InputEvent::Action(ImeAction::None));
}

#[test]
fn key_events_mapped() {
    let (_, events) = check(state("", 0..0), |e| {
        e.send_key_event(KEYCODE_DEL, ACTION_DOWN);
        e.send_key_event(KEYCODE_DEL, ACTION_UP);
        e.send_key_event(1234, ACTION_DOWN);
    });
    assert_eq!(
        events[0],
        InputEvent::KeyEvent {
            key: Key::Backspace,
            pressed: true
        }
    );
    assert_eq!(
        events[1],
        InputEvent::KeyEvent {
            key: Key::Backspace,
            pressed: false
        }
    );
    assert_eq!(
        events[2],
        InputEvent::KeyEvent {
            key: Key::Other(1234),
            pressed: true
        }
    );
}

// --- batch edits ------------------------------------------------------------------

#[test]
fn batch_groups_events() {
    let (state, events) = check(state("typo ", 5..5), |e| {
        // Typical autocorrect: batch of region + recompose.
        assert!(e.begin_batch_edit());
        e.set_composing_region(0, 4);
        e.set_composing_text("type", 1);
        e.finish_composing_text();
        assert!(!e.end_batch_edit());
    });
    assert_eq!(state.text, "type ");
    assert_eq!(events.len(), 1);
    let InputEvent::Batch(inner) = &events[0] else {
        panic!("expected Batch, got {events:#?}");
    };
    assert_eq!(inner.len(), 3);
}

#[test]
fn batch_with_single_event_unwraps() {
    let (_, events) = check(state("", 0..0), |e| {
        e.begin_batch_edit();
        e.commit_text("x", 1);
        e.end_batch_edit();
    });
    assert!(matches!(&events[0], InputEvent::Commit { .. }));
}

#[test]
fn nested_batches_flatten() {
    let (_, events) = check(state("", 0..0), |e| {
        e.begin_batch_edit();
        e.commit_text("a", 1);
        assert!(e.begin_batch_edit());
        e.commit_text("b", 1);
        assert!(e.end_batch_edit()); // still inside outer batch
        e.commit_text("c", 1);
        assert!(!e.end_batch_edit());
    });
    assert_eq!(events.len(), 1);
    let InputEvent::Batch(inner) = &events[0] else {
        panic!("expected Batch");
    };
    assert_eq!(inner.len(), 3);
    assert!(inner.iter().all(|e| matches!(e, InputEvent::Commit { .. })));
}

#[test]
fn unbalanced_end_batch_ignored() {
    let (_, events) = check(state("", 0..0), |e| {
        assert!(!e.end_batch_edit());
        e.commit_text("x", 1);
    });
    assert_eq!(events.len(), 1);
}

// --- state entry points -------------------------------------------------------------

#[test]
#[allow(clippy::reversed_empty_ranges)] // the reversed selection is the input under test
fn new_normalizes_invalid_initial_state() {
    let editor = Editor::new(EditorState {
        text: "a😀".to_owned(),
        selection: 99..2, // reversed, out of range, mid-char
        compose_region: Some(3..3),
    });
    assert_eq!(editor.state().selection, 1..5);
    assert_eq!(editor.state().compose_region, None);
}

#[test]
fn set_state_replaces_without_events() {
    let mut editor = Editor::new(state("", 0..0));
    editor.set_state(state("hello", 5..5));
    assert_eq!(editor.state().text, "hello");
    assert!(editor.drain_events().is_empty());
}

#[test]
fn extreme_query_lengths_saturate_without_overflow() {
    let editor = Editor::new(state("hello 😀 world", 6..10));
    assert_eq!(editor.text_before_cursor(i32::MAX), "hello ");
    assert_eq!(editor.text_after_cursor(i32::MAX), " world");
    assert_eq!(editor.text_before_cursor(i32::MIN), "");
    assert_eq!(editor.text_after_cursor(i32::MIN), "");
    assert_eq!(
        editor.surrounding_text(i32::MAX, i32::MAX),
        ("hello 😀 world".to_owned(), 6, 8, 0)
    );
    assert_eq!(
        editor.surrounding_text(i32::MIN, i32::MIN),
        ("😀".to_owned(), 0, 2, 6)
    );
}

#[test]
fn editor_config_builders_and_public_types() {
    use crate::{ContentType, EditorConfig, Error, ImeAction, Rect};

    let cfg = EditorConfig::new()
        .content_type(ContentType::Email)
        .action(ImeAction::Next)
        .autocorrect(false)
        .multiline(true);
    assert_eq!(cfg.content_type, ContentType::Email);
    assert_eq!(cfg.action, ImeAction::Next);
    assert!(!cfg.autocorrect);
    assert!(cfg.multiline);

    let rect = Rect::new(1.0, 2.0, 3.0, 4.0);
    assert_eq!(rect.left, 1.0);
    assert_eq!(rect.bottom, 4.0);

    assert_eq!(Error::SessionActive, Error::SessionActive);
    assert_ne!(Error::SessionActive, Error::Jni("x".into()));
}
