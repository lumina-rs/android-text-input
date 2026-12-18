# Contributing to android-text-input

We welcome contributions from humans, AI agents, and organizations alike.
`android-text-input` provides the editor side of Android's input-method framework
(`View`, `InputConnection`, and `InputMethodManager`) for self-rendered Android apps,
exposed to Rust as a deterministic, event-shaped API. It is toolkit-agnostic Android
input glue only — it does not render anything, observe window insets, or handle
hardware-keyboard key events.

## Reporting Bugs and Requesting Features

You don't need a patch to contribute. Misbehaving composition, dropped edits, cursor
offsets, or keyboard-specific quirks all belong in the
[issue tracker](https://github.com/lumina-rs/android-text-input/issues). (Security
vulnerabilities are the one exception — see
[Reporting Vulnerabilities](#reporting-vulnerabilities).)

IME bugs are keyboard- and OS-shaped, so include:

- **The keyboard (IME) and version** — e.g. Gboard, Samsung Keyboard, SwiftKey, or
  the specific CJK input method (Japanese, Pinyin, Korean), plus Android version and
  device model.
- **Activity backend** — `NativeActivity` or `GameActivity`, and the `android-activity`
  version.
- **The exact keystrokes and expected vs actual `EditorState`.** Mention whether
  autocorrect, glide typing, or a composing region was active.
- **Trace logs.** Every `InputConnection` call and state push is `trace`-logged; an
  `adb logcat` excerpt around the failure usually pins down what the keyboard sent
  and what we answered.
- **Whether a host unit test reproduces it.** If the bug is in `EditorState` semantics
  (UTF-16 offsets, batch edits, composing-region edge cases), a failing host test is
  the best report this crate can receive.

## Design Constraints & Invariants

These hold for every change. If a feature can't be built within them, raise it in an
issue before writing code.

- **Toolkit-agnostic.** The crate must never depend on or name any UI toolkit. Its
  vocabulary is Android's (`EditorState`, `InputEvent`, compose regions,
  surrounding-text deletes, editor actions); consumers translate at their own layer.
- **Rust owns `EditorState`.** The Java shim is a marshaling layer only and holds no
  text buffer. Every `InputConnection` getter reads Rust state synchronously; every
  mutator forwards to Rust and emits an `InputEvent` with explicit UTF-8 byte ranges.
- **Event-shaped, not shadow-buffer diffing.** Do not subclass `BaseInputConnection`
  with an `Editable` and diff it — avoiding the shadow-buffer model is why this crate
  exists.
- **Gradle-free, zero host dependencies.** `build.rs` compiles `java/` with `javac`
  and `d8` and embeds the DEX only when `target_os = "android"` (loaded via
  `InMemoryDexClassLoader`, min SDK 26). Non-Android targets must continue to build
  with zero dependencies and no Android SDK installed.
- **Activity-flavor agnostic via `&android_activity::AndroidApp`.** Both
  `NativeActivity` and `GameActivity` are supported without selecting a backend feature
  in this crate. Do not add raw-pointer constructors or export `unsafe fn`s.
- **UI-thread discipline.** View attachment, focus, and `InputMethodManager` calls hop
  to the Android main looper; `InputConnection` getters arrive on the main thread and
  must return without blocking on app logic.

## Code Standards

- **One `unsafe` call, no `unsafe` API.** `unsafe_code = "deny"` in `Cargo.toml`
  covers the crate. The sole `#[allow]` is `dex::activity_of`, which turns
  `AndroidApp::activity_as_ptr()` into a JNI object under `android-activity`'s
  validity contract. Natives are registered via `jni`'s `bind_java_type!`, never
  hand-written `RegisterNatives` pointers.
- **No panics in library paths.** `unwrap_used`, `expect_used`, `panic`, and
  `indexing_slicing` are denied in `Cargo.toml` (tests opt out via `clippy.toml`).
  Return `Option`/`Result` on caller-triggerable paths; JNI failures on callback paths
  log and degrade rather than aborting.
- **Pure, host-testable state machine.** Every `InputConnection` semantics decision
  (UTF-16 vs UTF-8 offsets, compose regions, batch edits, surrounding deletes) gets a
  host unit test — on-device testing is for keyboard behavior, not our logic.
- **Trace-log decision points.** Keep `trace` logs on `InputConnection` callbacks and
  state pushes; keyboard-matrix debugging relies on them.
- **Document public items.** `missing_docs = "warn"` is enforced.
- **Comments explain why, not what.** Keep Android IME quirks, UTF-16 boundary rules,
  and threading invariants; skip narration.

## Before You Open a PR

Run the host checks (no Android SDK required):

```bash
cargo fmt --check
cargo test
cargo lint                               # alias for: cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

If you have an Android SDK (`ANDROID_HOME` with `d8`) and JDK (`javac`) installed,
also run the Android clippy gate that CI checks (no NDK needed since clippy does not
link):

```bash
cargo clippy --target aarch64-linux-android --features android-activity/native-activity -- -D warnings
```

Changes to the Java shim, JNI bridge, or IME behavior should also be verified on a
device or emulator using the `harness/` app (see `harness/README.md`) across the
affected keyboards (Gboard, Samsung Keyboard, SwiftKey, CJK, emoji, voice input); say
in the PR which devices and keyboards you tested on.

You don't need to edit `CHANGELOG.md` in your PR (concurrent PRs conflict on it);
summarize any user-visible change in your PR description and a maintainer will update
`## [Unreleased]` on merge.

## Reporting Vulnerabilities

If you find a security issue, please report it privately via GitHub Security
Advisories on the repository. Do not open a public issue for security
vulnerabilities. This crate crosses the Rust/JNI boundary and loads embedded DEX
bytecode, so anything affecting memory safety or input isolation counts.

## AI-assisted contributions

Using AI to write a patch is welcome here, and needs no apology or disclaimer in
the pull request — it is how most of this codebase was written. What does not
change: you own what you submit, you can explain why it works, and it meets the
same bar as everything else in this repo. A patch nobody can explain is the
problem, whatever wrote it.

## License

By contributing, you agree that your contributions will be dual-licensed under MIT and Apache 2.0, at the user's option.
