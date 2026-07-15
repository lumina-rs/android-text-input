//! Device-verification harness for android-text-input.
//!
//! A minimal NativeActivity binary that exercises the crate and logs everything —
//! no rendering, ever. Verification is done by reading
//! `adb logcat -s TextInputHarness`, per the crate's testing policy.
//!
//! Phase 1: runs the DEX/JNI self-test on startup and reports PASS/FAIL.
//! Phase 2: any tap toggles the soft keyboard (begin/end a TextInputSession);
//! backgrounding and returning must restore the keyboard while a session is live.

use android_activity::input::{InputEvent, MotionAction};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use android_text_input::{EditorConfig, EditorState, Rect, TextInputSession};

const TAG: &str = "TextInputHarness";

/// Post one flat-color buffer to the window. Without a first frame the window
/// never gets a size or a touchable region, so taps can't reach the app. This
/// is the minimum surface plumbing, not rendering: verification stays in logcat.
fn fill_window(app: &AndroidApp) {
    let Some(window) = app.native_window() else {
        return;
    };
    let lock = window.lock(None);
    match lock {
        Ok(mut buffer) => {
            let bytes_per_pixel = match buffer.format() {
                ndk::hardware_buffer_format::HardwareBufferFormat::R5G6B5_UNORM => 2,
                _ => 4,
            };
            let len = buffer.stride() * buffer.height() * bytes_per_pixel;
            let bits = buffer.bits().cast::<u8>();
            unsafe { std::ptr::write_bytes(bits, 0x28, len) };
            log::trace!(
                "posted {}x{} frame (stride {})",
                buffer.width(),
                buffer.height(),
                buffer.stride()
            );
        }
        Err(e) => log::error!("ANativeWindow_lock failed: {e}"),
    }
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Trace)
            .with_tag(TAG)
            // The jni crate trace-logs every JNI call; keep the crate's own
            // decision-point logs readable.
            .with_filter(
                android_logger::FilterBuilder::new()
                    .parse("trace,jni=warn")
                    .build(),
            ),
    );

    log::info!("harness starting (phase 3: tap to toggle keyboard, type and watch events)");
    match android_text_input::self_test() {
        Ok(proof) => log::info!("self-test PASS: {proof}"),
        Err(e) => log::error!("self-test FAIL: {e}"),
    }

    let mut session: Option<TextInputSession> = None;
    // The consumer-side mirror: state reproduced purely by applying events.
    // Divergence from session.state() means the event protocol is broken.
    let mut mirror = EditorState::default();
    let mut running = true;
    while running {
        app.poll_events(Some(std::time::Duration::from_secs(1)), |event| {
            if let PollEvent::Main(main) = event {
                log::trace!("main event: {main:?}");
                match main {
                    MainEvent::InitWindow { .. } | MainEvent::RedrawNeeded { .. } => {
                        fill_window(&app)
                    }
                    MainEvent::Destroy => running = false,
                    _ => {}
                }
            }
        });

        match app.input_events_iter() {
            Ok(mut iter) => loop {
                let more = iter.next(|event| match event {
                    InputEvent::MotionEvent(motion)
                        if motion.action() == MotionAction::Down =>
                    {
                        toggle(&app, &mut session, &mut mirror);
                        InputStatus::Handled
                    }
                    _ => InputStatus::Unhandled,
                });
                if !more {
                    break;
                }
            },
            Err(e) => log::trace!("input events unavailable: {e}"),
        }

        if let Some(live) = &session {
            let mut saw_events = false;
            for event in live.events() {
                log::info!("InputEvent: {event:?}");
                mirror.apply(&event);
                saw_events = true;
            }
            if saw_events {
                let state = live.state();
                if state == mirror {
                    log::info!(
                        "state: {:?} sel={:?} compose={:?} (mirror in sync)",
                        state.text,
                        state.selection,
                        state.compose_region
                    );
                } else {
                    log::error!("MIRROR DIVERGED:\n  crate:  {state:?}\n  mirror: {mirror:?}");
                }
                push_caret(live, &state);
            }
        }
    }
    log::info!("harness exiting");
}

/// A pretend caret rect that advances with the cursor as if drawing 24px glyphs
/// from (40, 300). CJK keyboards compose inline only once they have a valid
/// CursorAnchorInfo, so this must be pushed on session start and after every
/// edit — not just when the app itself renders.
fn push_caret(session: &TextInputSession, state: &EditorState) {
    let glyphs = state.text[..state.selection.start].chars().count() as f32;
    let caret_x = 40.0 + glyphs * 24.0;
    session.set_cursor_rect(Rect {
        left: caret_x,
        top: 300.0,
        right: caret_x + 3.0,
        bottom: 340.0,
    });
}

fn toggle(app: &AndroidApp, session: &mut Option<TextInputSession>, mirror: &mut EditorState) {
    match session.take() {
        Some(live) => {
            log::info!("tap: ending session (keyboard down); final text: {:?}", live.state().text);
            live.end();
        }
        None => {
            let initial = EditorState::default();
            *mirror = initial.clone();
            // android-activity registers the Application with ndk-context, so
            // the activity must be passed explicitly (plain `begin()` returns
            // Error::NotAnActivity here).
            // SAFETY: activity_as_ptr() is a valid global ref to the activity
            // for the life of the app glue.
            let begun = unsafe {
                TextInputSession::begin_with_activity(
                    app.activity_as_ptr(),
                    EditorConfig::default(),
                    initial,
                )
            };
            match begun {
                Ok(new) => {
                    log::info!("tap: session begun (keyboard requested)");
                    // Prime CursorAnchorInfo so CJK keyboards compose inline
                    // from the first keystroke instead of a floating box.
                    push_caret(&new, mirror);
                    *session = Some(new);
                }
                Err(e) => log::error!("tap: begin failed: {e}"),
            }
        }
    }
}
