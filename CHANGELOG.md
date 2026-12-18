# Changelog

All notable changes to `android-text-input` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
this crate adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-17

### Added
- `TextInputSession` managing a hidden focusable Android `View`, custom
  `InputConnection`, and `InputMethodManager` lifecycle via embedded DEX
  (`InMemoryDexClassLoader`, min API 26, Gradle-free).
- Event-shaped, UTF-8 byte-offset API (`EditorState`, `EditorState::apply`,
  `EditorConfig`, `ContentType`, `ImeAction`, `InputEvent`, `Key`, `Rect`,
  `Error`) with host-testable UTF-16 ⇄ UTF-8 conversion and state machine.
- Composition and IME protocol support: `setComposingText`, `commitText`,
  `setComposingRegion`, `finishComposingText`, `deleteSurroundingText` (UTF-16
  and code points), `beginBatchEdit`/`endBatchEdit` (non-nesting),
  `getSurroundingText`, `getCursorCapsMode`, `CursorAnchorInfo` caret anchoring
  (`set_cursor_rect`), and fullscreen extract mode (`getExtractedText`).
- `TextInputSession::set_on_event` / `clear_on_event` wake callback hook for
  sleeping event loops.
- `self_test` runtime diagnostic for verifying DEX loading and JNI round-trip.
