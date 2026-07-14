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

## What to expect (Phase 1)

```
TextInputHarness: harness starting (phase 1: DEX pipeline + JNI round-trip)
TextInputHarness: loading embedded DEX (… bytes)
TextInputHarness: loaded dev.androidtextinput.TextInputHelper
TextInputHarness: registered 1 native method(s) …
TextInputHarness: nativeEcho(value=41, note="rust") → 42
TextInputHarness: self-test PASS: rust:java:42
TextInputHarness: self-test (cached path) PASS
```

`self-test FAIL: …` lines mean the DEX pipeline or JNI bridge is broken; the
error text says which JNI step failed or which Java exception was thrown.

Later phases add keyboard show/hide toggling and an `InputEvent` log stream,
driven against the keyboard matrix in `../docs/IMPLEMENTATION_PLAN.md`.
