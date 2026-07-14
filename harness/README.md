# android-text-input harness

A minimal NativeActivity app that exercises the crate on a real device and logs
everything to logcat. It renders nothing — verification is reading logs, per the
crate's testing policy.

## Prerequisites

- Android SDK with build-tools and a platform (`ANDROID_HOME` set), plus an NDK
  (`ANDROID_NDK_ROOT`, or an `ndk/` directory inside the SDK)
- A JDK, version 11+ (`JAVA_HOME` set, or `javac` on PATH)
- `rustup target add aarch64-linux-android`
- `cargo install cargo-apk` (or use [xbuild](https://github.com/rust-mobile/xbuild))
- A device or emulator running API 26+ (`adb devices` shows it)

## Run

```bash
cd harness
# 16 KB-page devices (Pixel 9+, Android 15 targets) reject 4 KB-aligned ELF
# segments. NDK r28+ links this way by default; with r27 and older the flag is
# required. It must be RUSTFLAGS, not .cargo/config.toml: cargo-apk 0.10
# mis-resolves the target dir when a package-local cargo config exists, and
# config rustflags are ignored anyway because cargo-apk sets
# CARGO_ENCODED_RUSTFLAGS (which it seeds from RUSTFLAGS).
export RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
cargo apk run --target aarch64-linux-android
adb logcat -s TextInputHarness
```

## What to expect

On startup, the Phase 1 pipeline self-test:

```
TextInputHarness: self-test PASS: rust:java:42
TextInputHarness: self-test (cached path) PASS
```

Then **tap anywhere to toggle the soft keyboard** (Phase 2). Show:

```
TextInputHarness: TextInputView attached to content view
TextInputHarness: requestFocus → true
TextInputHarness: showSoftInput → true (attempt 1/5)
TextInputHarness: tap: session begun (keyboard requested)
```

Tap again to hide (`hideSoftInputFromWindow → true`, `TextInputView detached`).
With the keyboard up, press Home and return: the keyboard must come back on its
own (`window focus changed: has_focus=true` followed by a successful
`showSoftInput`).

Keyboard visibility can be asserted from the host with:

```bash
adb shell dumpsys input_method | grep mInputShown
```

Driving it without touching the device: `adb shell input tap 480 1000`,
`adb shell input keyevent KEYCODE_HOME`.

With the keyboard up, **type**: every IME operation is logged twice — the raw
InputConnection call at trace level and the resulting `InputEvent` at info —
followed by the crate's state. The harness also mirrors state purely by
applying events (`EditorState::apply`); `MIRROR DIVERGED` in the log means the
event protocol is broken and is always a bug:

```
TextInputHarness: commitText("h", 1) → true
TextInputHarness: InputEvent: Commit { region: 0..0, text: "h", cursor: 1 }
TextInputHarness: state: "h" sel=1..1 compose=None (mirror in sync)
```

Autocorrect arrives as a `Batch`, backspace over committed text as
`KeyEvent { key: Backspace, .. }`, emoji deletion as UTF-16-unit
`deleteSurroundingText` translated to byte ranges. The keyboard matrix in
`../docs/IMPLEMENTATION_PLAN.md` is driven from here.
