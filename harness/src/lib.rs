//! Device-verification harness for android-text-input.
//!
//! A minimal NativeActivity binary that exercises the crate and logs everything —
//! no rendering, ever. Verification is done by reading
//! `adb logcat -s TextInputHarness`, per the crate's testing policy.
//!
//! Phase 1 scope: run the DEX/JNI self-test on startup and report PASS/FAIL.

use android_activity::{AndroidApp, MainEvent, PollEvent};

const TAG: &str = "TextInputHarness";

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

    log::info!("harness starting (phase 1: DEX pipeline + JNI round-trip)");
    match android_text_input::self_test() {
        Ok(proof) => log::info!("self-test PASS: {proof}"),
        Err(e) => log::error!("self-test FAIL: {e}"),
    }
    // Run it twice: the second call must hit the cached class, not reload the DEX.
    match android_text_input::self_test() {
        Ok(_) => log::info!("self-test (cached path) PASS"),
        Err(e) => log::error!("self-test (cached path) FAIL: {e}"),
    }

    let mut running = true;
    while running {
        app.poll_events(Some(std::time::Duration::from_secs(1)), |event| {
            if let PollEvent::Main(main) = event {
                log::trace!("main event: {main:?}");
                if matches!(main, MainEvent::Destroy) {
                    running = false;
                }
            }
        });
    }
    log::info!("harness exiting");
}
