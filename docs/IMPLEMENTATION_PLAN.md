# android-text-input Implementation Plan

> **Problem:** Self-rendered Android apps (one native `Surface`, no `View` hierarchy)
> have nothing the soft keyboard can attach to. Android's IME talks to a focused `View`
> through an `InputConnection`; without one there is no composition, no autocorrect, no
> swipe typing, no CJK input — modern soft keyboards barely emit key events at all.
>
> **Goal:** A standalone, toolkit-agnostic crate implementing the editor side of
> Android's input-method framework, exposing an event-shaped Rust API. The capability
> benchmark is Google's GameTextInput; the packaging benchmark is `android-activity`
> (no Gradle, no AAR, one crate).

Status: **Phase 4 in progress** (2026-07-14) — composition APIs implemented and
Gboard Pinyin verified on-device; remaining matrix rows need their keyboards
installed. 53 host unit tests. Added: `set_cursor_rect` → `CursorAnchorInfo`
(via `requestCursorUpdates` monitoring), `getExtractedText` + monitor
(fullscreen landscape), password/number/email content types.

Key on-device finding (Pixel 9, Gboard): **Gboard Pinyin never sends the pinyin
as inline composing text** — it holds pinyin in its own floating box near the
keyboard and only `commitText`s the chosen hanzi. Confirmed this is Gboard's
behavior, not a bug in the crate: a native `EditText` (Settings search,
`inputType=0x300001`) shows the identical floating box and receives no inline
pinyin either. So the crate's field is indistinguishable from a real EditText
here. Consequences:
- The `Compose` event stream is exercised by autocorrect (`ComposeRegion`) and
  will be by Japanese; Pinyin exercises the `Commit` path only.
- `CursorAnchorInfo` is sent and valid (verified: `updateCursorAnchorInfo`
  succeeds with rect + window→screen matrix on session start), but this Gboard
  version docks Pinyin candidates to the keyboard, so it isn't *visually*
  exercised by Pinyin — Japanese inline conversion would show it moving.
- `getExtractedText` verified: rotating to landscape put Gboard in fullscreen
  extract mode and its `ExtractEditText` correctly rendered the committed hanzi
  from our state, then stayed in sync via `updateExtractedText` monitor pushes.

There was a real bug found and fixed here: `requestCursorUpdates(MONITOR)`
arrives *after* `begin()` returns, so pushing the initial anchor only on
`IMMEDIATE` meant CJK keyboards never got a first `CursorAnchorInfo`. Now we
also push when MONITOR is enabled and a rect is already stored.

Decisions and findings so far (details in `harness/README.md` and code docs):

- Phase 1: build-time `javac`+`d8` (SDK required to build); revisit if consumer
  friction shows up. 16 KB-page devices reject 4 KB-aligned ELF segments — consumers
  (and the harness) must link with `-Wl,-z,max-page-size=16384` until NDK r28+.
- Phase 2: the activity comes from `android-activity` — `begin(&AndroidApp, ..)`.
  (`ndk-context` holds the **Application** under android-activity, never the
  Activity.) The JavaVM is jni 0.22's `JavaVM::singleton()`, which android-activity
  initializes. After begin the activity is always re-derived from
  `view.getContext()`, never cached. Main-thread
  hops use a generic trampoline (`postTask`/`nativeRunTask`) so all logic stays in
  Rust. The view's `onCreateInputConnection` currently returns a placeholder
  `BaseInputConnection` — replaced in Phase 3.
Relationship to lumina: path of record for `ANDROID_SUPPORT_PLAN.md` Phase 4 (see CLAUDE.md).

---

## Design Principles

1. **Event-shaped, end to end.** The IME's calls *are* events: `setComposingText` →
   `Compose`, `commitText` → `Commit`, `deleteSurroundingText` → a range delete. The
   crate forwards them as they happen. It never maintains a Java-side buffer that gets
   diffed after the fact — that is GameTextInput's model, and avoiding it is this
   crate's reason to exist.
2. **Rust owns the editor state.** A single `EditorState { text, selection,
   compose_region }` in Rust is the source of truth the IME sees. Synchronous
   `InputConnection` getters (`getTextBeforeCursor` etc.) read it; mutators update it
   *and* emit events. The consumer mirrors state by applying events; if the consumer
   diverges (input filters, programmatic edits), it pushes corrected state back and the
   crate calls `restartInput`/`updateSelection`.
3. **Java is marshaling only.** The shim classes convert JNI types and hop threads.
   Zero logic lives in Java — logic in Java can't be unit-tested from `cargo test` and
   rots invisibly.
4. **Activity via `android-activity`.** Works under both of its backends (NativeActivity,
   GameActivity). Custom activities outside android-activity are out of scope: taking a
   raw activity pointer would put `unsafe` in the public API.
5. **Host-testable semantics.** Every compose/commit/delete/batch edge case is a host
   unit test against the state machine. Devices are for discovering keyboard behavior,
   not for verifying our logic.

---

## Prior Art (why we believe this works)

| Project | What it proves | What we do differently |
|---------|----------------|------------------------|
| Slint (`SlintInputView` + `SlintAndroidJavaHelper`) | build.rs `javac`+`d8` → embedded DEX → `InMemoryDexClassLoader` is production-viable | Their input view is toolkit-internal and state-sync-flavored; ours is standalone and event-shaped |
| GameTextInput | The full capability surface (IME options, compose spans, state access) | State-sync shadow buffer; requires GameActivity + Jetpack AAR + Gradle |
| android-ime-rs (MatrixDev) | Minimal InputConnection-over-JNI glue is feasible | Proof-of-concept scope; never published; no composition state machine |

winit upstream (#1823, #2766) has no Android IME path and no timeline — not a plan.

---

## Public API Sketch

```rust
/// One text-editing session: keyboard shown, IME bound to a field.
pub struct TextInputSession { /* JNI handles + state */ }

pub struct EditorState {
    pub text: String,                     // UTF-8; API converts to/from UTF-16 indices
    pub selection: Range<usize>,          // byte offsets into `text`
    pub compose_region: Option<Range<usize>>,
}

pub struct EditorConfig {
    pub content_type: ContentType,        // Text, Number, Password, Email, Uri…
    pub action: ImeAction,                // Done, Next, Search, Send, Go
    pub autocorrect: bool,
    pub multiline: bool,
}

pub enum InputEvent {
    Compose { text: String, cursor: usize },       // setComposingText / region updates
    Commit { text: String },                        // finishComposing + commitText
    ReplaceRange { range: Range<usize>, text: String }, // deleteSurrounding, replaceText, autocorrect
    SetSelection { selection: Range<usize> },
    Action(ImeAction),                              // performEditorAction
    KeyEvent { key: Key, pressed: bool },           // sendKeyEvent (DEL, Enter from some IMEs)
    Batch(Vec<InputEvent>),                         // begin/endBatchEdit grouping
}

impl TextInputSession {
    pub fn begin(config: EditorConfig, initial: EditorState) -> Result<Self, Error>;
    pub fn end(self);                                        // hide + unbind
    pub fn events(&self) -> impl Iterator<Item = InputEvent>; // drained by consumer per frame
    pub fn set_state(&self, state: EditorState);             // app-side edit → updateSelection/restartInput
    pub fn set_cursor_rect(&self, rect: Rect);               // → CursorAnchorInfo (CJK candidate window)
}
```

Names are provisional; the shapes are the design. All indices at the JNI boundary are
UTF-16 (Java's native unit); the public API is UTF-8 byte offsets with conversion and
validation inside the crate. Off-by-one and surrogate-pair handling here is exactly the
kind of logic that gets host unit tests.

### Threading model

InputConnection callbacks arrive on the Android main thread and some are synchronous
queries the IME blocks on. Therefore: `EditorState` lives behind a mutex the main
thread can always take without waiting on app logic; getters read it directly; events
go into a queue the consumer drains (on the same thread in winit apps — winit's Android
event loop *is* the main thread — but the design doesn't require that).
`begin`/`end`/`set_state` may be called from any thread; the crate posts to the main
looper via the Java helper.

### Batch edits

`beginBatchEdit`/`endBatchEdit` bracket compound IME operations (autocorrect is
typically delete + commit). During a batch: suppress `updateSelection` pushes,
accumulate events, emit one `InputEvent::Batch` at the closing bracket. Consumers that
don't care flatten it; consumers with undo stacks get the grouping for free.

---

## Phases

### Phase 1: DEX pipeline and JNI round-trip

Goal: prove the packaging technique end to end before writing any input logic.

- Crate skeleton; `build.rs` gated on `target_os = "android"`: locate SDK
  (`ANDROID_HOME`/`ANDROID_SDK_ROOT`), compile `java/*.java` with `javac`, dex with
  `d8`, `include_bytes!` the result. Clear, actionable error messages when the SDK is
  missing — this is the first thing every new consumer hits.
- Runtime: `InMemoryDexClassLoader` parented to the activity's class loader; the shim
  classes are jni `bind_java_type!` bindings looked up through it, which registers
  their natives.
- Harness app (`harness/`): minimal NativeActivity binary (cargo-apk or xbuild), logs
  to `adb logcat`. No rendering, ever.

Deliverable: harness calls Java, Java calls back into Rust, values round-trip. CI runs
`cargo check --target aarch64-linux-android`.

Decision to make here: build-time `javac`+`d8` (SDK required to build) vs committing
prebuilt DEX bytes (SDK only required to *modify* the shim). Start with build-time;
revisit if consumer friction shows up.

### Phase 2: View attachment and keyboard visibility

Goal: summon and dismiss the keyboard on command.

- `TextInputView extends View`: invisible, focusable, added to the activity's content
  view on the UI thread by the helper; takes focus on `begin`, abandons it on `end`.
- `InputMethodManager.showSoftInput`/`hideSoftInput` with correct timing (view must be
  attached, focused, and window-focused first — the classic silent-failure trap; see
  android-activity #44).
- Handle window-focus loss/regain (keyboard state across app switching).

Deliverable: harness toggles the keyboard reliably, including after backgrounding.

### Phase 3: InputConnection core — English text

Goal: full quality English typing: autocorrect, swipe, cursor movement, selection.

- `onCreateInputConnection`: populate `EditorInfo` from `EditorConfig` (input type,
  IME action, autocorrect flags, initial selection).
- InputConnection shim overriding the mutating/query set, each method one JNI call:
  `commitText`, `setComposingText`, `setComposingRegion`, `finishComposingText`,
  `deleteSurroundingText`(+`InCodePoints`), `getTextBeforeCursor`, `getTextAfterCursor`,
  `getSelectedText`, `getSurroundingText` (API 31+), `setSelection`, `sendKeyEvent`,
  `performEditorAction`, `getCursorCapsMode`, `beginBatchEdit`/`endBatchEdit`.
- Rust state machine: apply each operation to `EditorState`, emit `InputEvent`s,
  UTF-16↔UTF-8 conversion, host unit tests for every edge (compose over selection,
  delete across surrogate pairs, commit with nonzero `newCursorPosition`…).
- Outbound sync: `set_state` → `updateSelection`; structural change → `restartInput`.
  Getting this wrong is the classic cause of cursor teleports and autocorrect loops —
  instrument it with trace logging from day one.

Deliverable: harness passes the English matrix on Gboard (typing, autocorrect
mid-sentence, swipe, select-and-retype, backspace over emoji).

### Phase 4: Composition and the keyboard matrix

Goal: the reason this crate exists — composition-heavy input works.

- Compose-region rendering contract: consumer receives `Compose` events with cursor
  position; crate documents the expected underline/highlight treatment.
- `requestCursorUpdates` + `CursorAnchorInfo` from `set_cursor_rect`, so CJK candidate
  windows position at the caret instead of the screen edge.
- `getExtractedText` + monitor flag (fullscreen landscape editing breaks without it).
- Content types: password (no autocorrect, no learning), number, email.
- The matrix (definition of done, each on a physical device):

| Keyboard | Must pass |
|----------|-----------|
| Gboard (en) | autocorrect, swipe, voice input, emoji, clipboard paste |
| Samsung Keyboard | typing, autocorrect, cursor drag on spacebar |
| SwiftKey | typing, mid-word correction |
| Gboard Japanese | flick + romaji conversion, candidate selection, compose region |
| Gboard Pinyin | composition, candidate window position (CursorAnchorInfo) |
| Korean (any major) | jamo composition/decomposition on backspace |

Deliverable: matrix checklist committed to the repo with pass/fail per keyboard and
Android version tested.

#### Matrix results (device: Pixel 9 Pro, Android 15 / API 35)

| Keyboard | Status | Notes |
|----------|--------|-------|
| Gboard (en) | ✅ typing, autocorrect, glide/swipe, emoji, backspace-over-emoji | Phase 3; mirror in sync throughout |
| Gboard Pinyin | ✅ composition (via commit), candidate select | Pinyin held in Gboard's floating box (matches native EditText); hanzi arrives as `Commit`, mirror in sync. `CursorAnchorInfo` sent & valid but not visually exercised (candidates docked to keyboard this Gboard version) |
| Fullscreen extract (landscape) | ✅ | `getExtractedText` populates the `ExtractEditText`; `updateExtractedText` keeps it synced |
| Samsung Keyboard | ⬜ not tested | keyboard not installed |
| SwiftKey | ⬜ not tested | keyboard not installed |
| Gboard Japanese | ⬜ not tested | language not installed; would exercise inline `Compose` + moving candidate window |
| Korean | ⬜ not tested | keyboard not installed; jamo compose/decompose on backspace |

Remaining rows need their keyboards/languages installed on the device. The code
paths they exercise (inline `Compose`, `CursorAnchorInfo`-positioned candidate
window, jamo `ReplaceRange`) are implemented and host-tested; on-device
confirmation is pending hardware setup.

### Phase 5: Polish and publish

- API review pass; docs with a consumer's-eye integration guide (the lumina
  `AndroidIme` driver doubles as the reference consumer).
- `sendKeyEvent` completeness, `closeConnection`, `setImeConsumesInput`, API 34
  `replaceText`.
- crates.io publish, CI (host tests + Android cargo check), CHANGELOG discipline.

---

## Risks

1. **Silent-failure APIs.** `showSoftInput` returning false with no diagnostic, IMM
   binding races on focus changes. Mitigation: Phase 2 exists precisely to burn these
   down before any input logic is at stake; trace-log every IMM call and result.
2. **Keyboard behavioral variance.** Samsung and Chinese-market keyboards deviate from
   Gboard in undocumented ways. Mitigation: the matrix is the deliverable, not an
   afterthought; publishing the crate recruits the long tail as bug reporters.
3. **UTF-16 index bugs.** The IMF speaks UTF-16 code units; Rust speaks UTF-8 bytes.
   Mitigation: conversion isolated in one module, property-tested with surrogate-pair
   and emoji-ZWJ inputs.
4. **Editable-consistency assumption.** We answer getters from Rust state while events
   propagate to the consumer. If an IME issues a getter mid-batch expecting its own
   just-applied edit to be visible, our state must already reflect it — hence "apply to
   `EditorState` immediately, emit event second" is load-bearing, not stylistic.

## Open Questions (settle during implementation, in this doc)

- Event delivery: pull-based `events()` iterator vs a callback the consumer registers.
  Pull matches frame-driven engines; callback suits others. Start pull-based; revisit
  against the second real consumer.
- **SETTLED (Phase 3): event vocabulary carries explicit ranges.** The sketch's
  `Compose { text, cursor }` / `Commit { text }` could not express
  `setComposingRegion` or non-default `newCursorPosition` deterministically. Events
  now carry the pre-edit byte `region` they replace and the post-edit `cursor`;
  `ComposeRegion` is its own variant. `EditorState::apply` (public) implements the
  application rules, so consumers mirror mechanically — the harness asserts
  crate-state == mirror on device, and every host test asserts it too.
- **SETTLED (Phase 3): `Batch` never nests** — nested `beginBatchEdit` flattens into
  one group; a batch containing a single event unwraps to just that event.
- Minimum supported API level (GameTextInput requires 24; `InMemoryDexClassLoader`
  requires 26 — probable floor unless a fallback loader is worth it).
