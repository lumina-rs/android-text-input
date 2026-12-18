# Agent Context for android-text-input

`android-text-input` is a **standalone Rust crate** providing soft-keyboard text input
for self-rendered Android apps — the apps that have no `EditText` and therefore nothing
the IME can talk to. It implements the client (editor) side of Android's input-method
framework: a hidden focusable `View`, an `InputConnection`, and the
`InputMethodManager` calls, exposed to Rust as an **event-shaped API**.

Think of it as *GameTextInput without GameActivity*: the same capability Google's
library provides, but activity-flavor-agnostic, gradle-free, and emitting edit
operations as events instead of a shadow buffer to diff.

## Scope Boundary — Read This First

This crate is **toolkit-agnostic**. It must never depend on or name lumina, lumina-ui,
or any UI toolkit. Its event vocabulary is *Android's* (compose regions,
surrounding-text deletes, editor actions) — not any toolkit's IME abstraction.
Consumers (e.g. lumina's `AndroidIme` driver) translate at their own layer. If a type
in this crate starts looking like a toolkit's event enum, the boundary has been
violated.

The layering precedent is `android-activity` below winit: focused Android glue,
consumed by engines, useful to anyone.

**Non-goals:**
- Rendering anything. The harness app verifies via `adb logcat`, not pixels.
- Window insets / keyboard-height observation (consumers handle layout).
- Helping anyone *write* an IME. We are the editor side, not the keyboard side.
- Hardware-keyboard key events (winit already delivers those).

## Architecture

```
┌──────────────────────────────────────────────────────┐
│ Consumer (lumina AndroidIme driver, other engines)   │
├──────────────────────────────────────────────────────┤
│ Rust API: TextInputSession, EditorState, InputEvent  │
├──────────────────────────────────────────────────────┤
│ JNI bridge (jni 0.22 + android-activity)             │
├──────────────────────────────────────────────────────┤
│ Embedded DEX: TextInputView + InputConnection shim   │
│ (Java, compiled by build.rs, loaded at runtime via   │
│  InMemoryDexClassLoader)                             │
├──────────────────────────────────────────────────────┤
│ Android IMF: InputMethodManager ↔ the user's IME     │
└──────────────────────────────────────────────────────┘
```

Core design decisions (rationale in `docs/IMPLEMENTATION_PLAN.md`):

1. **Rust owns the editor state.** `EditorState { text, selection, compose_region }`
   lives in Rust. The Java shim is a marshaling layer only — it holds no buffer. Every
   `InputConnection` getter reads Rust state synchronously; every mutator forwards to
   Rust and emits an `InputEvent`.
2. **Event-shaped, not sync-shaped.** We deliberately do NOT subclass
   `BaseInputConnection` with an `Editable` and diff it — that would reproduce
   GameTextInput's shadow-buffer model, which is the thing this crate exists to avoid.
3. **The activity comes from `android-activity`.** `TextInputSession::begin` and
   `self_test` take `&AndroidApp`, so the crate works under either of its backends
   (NativeActivity or GameActivity); the app picks the backend feature. A custom
   activity outside android-activity is not supported: turning a raw activity pointer
   into a JNI object is `unsafe`, and the crate exports no `unsafe fn`.
4. **UI-thread discipline.** View attachment, focus, and IMM calls run on the Android
   main thread (posted via the Java helper). InputConnection callbacks arrive on the
   main thread; getters must return without blocking on app logic.

## Build Requirements

- `ANDROID_HOME` (or `ANDROID_SDK_ROOT`) pointing at an SDK with `d8` and a JDK with
  `javac`. `build.rs` compiles `java/` → DEX and embeds the bytes — only when
  `target_os = "android"`; every other target builds with no SDK present.
- Target: `aarch64-linux-android` (check), physical device or emulator (verify).

```bash
cargo clippy --target aarch64-linux-android --features android-activity/native-activity  # CI gate
cargo test                                       # host-side unit tests (state machine)
# Harness app: see harness/README.md — install, then `adb logcat -s TextInputHarness`
```

## Code Standards

- **No panicking APIs.** Return `Option`/`Result` on anything caller-triggerable. JNI
  failures on the callback path log and degrade; they never abort.
- **One `unsafe` call, no `unsafe` API.** `unsafe_code = "deny"` crate-wide; the single
  exception is `dex::activity_of` turning `AndroidApp::activity_as_ptr()` into a JNI
  object, under android-activity's documented validity contract. Natives are declared
  with jni's `bind_java_type!`, which type-checks each Rust implementation against its
  Java signature and registers it — never hand-written `RegisterNatives` pointers.
- **The editor state machine is a pure, host-testable module.** Every
  InputConnection semantics decision (compose-region edge cases, batch edits, code-point
  vs UTF-16 deletes) gets a unit test that runs on the host — on-device testing is for
  keyboard behavior, not our logic.
- **Log at decision points.** Every InputConnection call and every state push is
  `trace`-logged; keyboard-matrix debugging is done by reading these logs, so they are
  load-bearing, not decoration.
- Document public items (`#![warn(missing_docs)]`). Keep modules under 1000 lines.

## Testing

Host unit tests cover the editor state machine exhaustively. Device verification uses
the harness app (`harness/`) — a minimal NativeActivity binary that logs every
`InputEvent` — driven manually against the keyboard matrix in
`docs/IMPLEMENTATION_PLAN.md` (Gboard, Samsung Keyboard, SwiftKey, Japanese, Pinyin,
Korean, emoji, voice input). The matrix checklist is the definition of done for
composition work; "types English" is not.

## Relationship to Lumina

This crate is the path of record for Phase 4 of
`../lumina/docs/implementation_plans/ANDROID_SUPPORT_PLAN.md` (soft keyboard / IME; lumina is a sibling checkout);
GameTextInput is that plan's fallback. Lumina's side is a
`src/platform/android/ime.rs` driver (days of glue) translating `InputEvent` →
`ImeEvent`, and because this crate is activity-flavor-agnostic, lumina's packaging
stays on the gradle-less NativeActivity path. Decisions about lumina belong in
lumina's plan doc, not here.

## References

- Google GameTextInput (the capability benchmark): https://developer.android.com/games/agdk/add-support-for-text-input
- Slint's Android backend (prior art for the DEX-embedding technique): `SlintAndroidJavaHelper` / `SlintInputView`
- android-activity #18 (maintainers on custom InputConnection): https://github.com/rust-mobile/android-activity/issues/18
- winit #1823 / #2766 (why winit can't be waited on): https://github.com/rust-windowing/winit/issues/1823
- `InputConnection` docs (the contract we implement): https://developer.android.com/reference/android/view/inputmethod/InputConnection

## Commits

No `Co-Authored-By:` or `Claude-Session:` trailers on commits in this repo. A session
URL is account-scoped metadata that does not belong in a public history. Write the
message as the author of the change.

Keep `CHANGELOG.md` `## [Unreleased]` current: every user-visible feature, fix, or
breaking change gets a bullet under `## [Unreleased]` (`### Breaking`, `### Added`,
`### Changed`, or `### Fixed`) in the same commit. Skip purely internal chores, CI
tweaks, and refactors.
