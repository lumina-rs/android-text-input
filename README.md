# android-text-input

Soft-keyboard text input for self-rendered Android applications: the editor side
of Android's input-method framework (`View` + `InputConnection` +
`InputMethodManager`), exposed to Rust as a deterministic, event-shaped API.

Self-rendered Android apps (games, custom GPU UI toolkits, canvas apps) draw
into a single native `Surface` with no Java `View` hierarchy — leaving soft
keyboards with nothing to attach to for autocorrect, glide typing, composition,
or CJK candidate windows. `android-text-input` bridges that gap without
requiring Gradle, Jetpack AARs, or `GameActivity`.

## Design

- **Event-shaped, end to end.** Every `InputConnection` edit (`setComposingText`,
  `commitText`, `setComposingRegion`, `deleteSurroundingText`, `beginBatchEdit` /
  `endBatchEdit`) is applied immediately to Rust-owned `EditorState` and emitted
  as an `InputEvent` carrying explicit UTF-8 byte ranges. Consumers mirror state
  mechanically via `EditorState::apply`.
- **Gradle-free packaging.** A small marshaling-only Java shim is compiled with
  `javac` + `d8` in `build.rs` (only when `target_os = "android"`) and loaded at
  runtime via `InMemoryDexClassLoader`.
- **Activity-flavor agnostic.** Takes `&android_activity::AndroidApp`, so it
  works under both `NativeActivity` and `GameActivity`.
- **Zero host dependencies.** On non-Android targets, all types and the editor
  state machine compile with zero dependencies so apps can unit-test IME
  translation on desktop CI.

## Requirements

- **Rust:** 1.85+ (Edition 2024)
- **Android API level:** min SDK 26 (`InMemoryDexClassLoader`)
- **Build-time toolchain (Android target only):**
  - Android SDK with `platforms;android-<N>` and `build-tools;<ver>` (`d8.jar`),
    pointed to by `ANDROID_HOME` or `ANDROID_SDK_ROOT`
  - JDK 11+ (`JAVA_HOME` or `javac`/`java` on `PATH`)
- **16 KB page-size devices (Android 15+):** pass
  `RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"` when linking with NDK
  versions prior to r28.

## Quickstart

```toml
[dependencies]
android-text-input = "0.1"
```

*(On non-Android targets this adds zero transitive dependencies, so you can keep it unconditional to run host unit tests against `EditorState` and `InputEvent`, or gate it under `[target.'cfg(target_os = "android")'.dependencies]`.)*

```rust,ignore
use android_activity::AndroidApp;
use android_text_input::{
    ContentType, EditorConfig, EditorState, ImeAction, Rect, TextInputSession,
};

let config = EditorConfig::new()
    .content_type(ContentType::Text)
    .action(ImeAction::Done)
    .autocorrect(true)
    .multiline(false);

let mut state = EditorState::default();
let session = TextInputSession::begin(&app, config, state.clone())?;

// Optional: wake your sleeping event loop as soon as the IME enqueues edits.
session.set_on_event(move || {
    // e.g. window.request_redraw() or waker.wake()
});

// Keep CJK candidate windows anchored to the caret (in surface pixel coords).
session.set_cursor_rect(Rect::new(40.0, 200.0, 42.0, 232.0));

// Each frame, drain events and mirror state:
for event in session.events() {
    state.apply(&event);
    // Route `event` into your text widget or input state.
}

// When app code mutates the field directly (undo, input filter, selection tap):
session.set_state(state.clone());

// End the session (or drop it) to hide the keyboard and detach the hidden view:
session.end();
```

## Threading

`TextInputSession::begin`, `set_state`, `set_cursor_rect`, `set_on_event`,
`clear_on_event`, `events`, `state`, and `end` may be called from any thread.
Calls that touch Android's `View` or `InputMethodManager` hop to the Android
main looper automatically (running inline when already on the main thread).
`set_on_event` callbacks run on the Android main thread after all internal
locks are released.

For smoke-testing DEX loading and JNI round-trips on a real device, call
`android_text_input::self_test(&app)`.

## Contributing

Bug reports and feature requests are welcome — open an [issue](https://github.com/lumina-rs/android-text-input/issues) or see [CONTRIBUTING.md](CONTRIBUTING.md).

## AI built, human stewarded

This crate is written with AI, and stewarded by a person. Direction, scope,
review, and the decision to merge anything are human, and someone who can say
why the code is there answers for it when it turns out to be wrong.

That is said here rather than left to be inferred from the commit history.
Judge it the way you would judge any dependency you are thinking of taking on:
read the source, run the tests, point it at the thing you actually need to
build. Where it falls short, [open an issue](https://github.com/lumina-rs/android-text-input/issues)
and it gets fixed.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
