//! Compiles the Java shim in `java/` to a DEX file and tells the crate where to
//! `include_bytes!` it from. Runs only when targeting Android; every other target
//! builds with no SDK present.
//!
//! Pipeline: `javac` (against `android.jar`) → `d8` (invoked as `java -cp d8.jar`)
//! → `$OUT_DIR/dex/classes.dex` → `cargo:rustc-env=ANDROID_TEXT_INPUT_DEX`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=java");
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT", "JAVA_HOME"] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    let sdk = sdk_root();
    let android_jar = latest_platform_jar(&sdk);
    let d8_jar = latest_d8_jar(&sdk);
    let java_home = env::var_os("JAVA_HOME").map(PathBuf::from);
    let javac = jdk_tool(java_home.as_deref(), "javac");
    let java = jdk_tool(java_home.as_deref(), "java");

    let out_dir = PathBuf::from(
        env::var("OUT_DIR").unwrap_or_else(|e| fail(&format!("OUT_DIR is not set: {e}"))),
    );
    let classes_dir = out_dir.join("classes");
    let dex_dir = out_dir.join("dex");
    for dir in [&classes_dir, &dex_dir] {
        if let Err(e) = fs::create_dir_all(dir) {
            fail(&format!("could not create {}: {e}", dir.display()));
        }
    }

    let sources = collect_files("java", "java");
    if sources.is_empty() {
        fail("no .java sources found under java/ — the shim is missing from the source tree");
    }

    let mut javac_cmd = Command::new(&javac);
    javac_cmd
        .arg("--release")
        .arg("11")
        .arg("-encoding")
        .arg("UTF-8")
        .arg("-classpath")
        .arg(&android_jar)
        .arg("-d")
        .arg(&classes_dir)
        .args(&sources);
    run(javac_cmd, "javac");

    let classes = collect_files(&classes_dir, "class");
    if classes.is_empty() {
        fail("javac reported success but produced no .class files");
    }

    let mut d8_cmd = Command::new(&java);
    d8_cmd
        .arg("-cp")
        .arg(&d8_jar)
        .arg("com.android.tools.r8.D8")
        .arg("--release")
        .arg("--min-api")
        .arg("26") // InMemoryDexClassLoader floor; see docs/IMPLEMENTATION_PLAN.md
        .arg("--lib")
        .arg(&android_jar)
        .arg("--output")
        .arg(&dex_dir)
        .args(&classes);
    run(d8_cmd, "d8");

    let dex = dex_dir.join("classes.dex");
    if !dex.is_file() {
        fail("d8 reported success but produced no classes.dex");
    }
    println!("cargo:rustc-env=ANDROID_TEXT_INPUT_DEX={}", dex.display());
}

/// Locates the Android SDK from ANDROID_HOME / ANDROID_SDK_ROOT, with an
/// actionable message when absent — this is the first thing every new consumer hits.
fn sdk_root() -> PathBuf {
    for var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(path) = env::var_os(var).map(PathBuf::from) {
            if path.is_dir() {
                return path;
            }
            fail(&format!(
                "{var} is set to {} but that directory does not exist",
                path.display()
            ));
        }
    }
    fail(
        "neither ANDROID_HOME nor ANDROID_SDK_ROOT is set.\n\
         Building android-text-input for Android compiles a small Java shim, which \n\
         requires an Android SDK with build-tools (d8) and a platform (android.jar):\n\
           - install an SDK (Android Studio, or `brew install --cask android-commandlinetools`)\n\
           - sdkmanager \"build-tools;35.0.0\" \"platforms;android-35\"\n\
           - export ANDROID_HOME=/path/to/sdk\n\
         A JDK (11+) is also required: set JAVA_HOME or put javac on PATH.",
    )
}

/// `$SDK/platforms/android-<N>/android.jar`, highest N installed.
fn latest_platform_jar(sdk: &Path) -> PathBuf {
    let platforms = sdk.join("platforms");
    let best = highest_versioned_dir(&platforms, |name| {
        name.strip_prefix("android-")
            .and_then(|v| v.split(['-', '_']).next())
            .and_then(|v| v.parse::<u64>().ok())
            .map(|n| vec![n])
    });
    let Some(dir) = best else {
        fail(&format!(
            "no Android platform found under {}.\n\
             Install one, e.g.: sdkmanager \"platforms;android-35\"",
            platforms.display()
        ));
    };
    let jar = dir.join("android.jar");
    if !jar.is_file() {
        fail(&format!(
            "{} exists but contains no android.jar",
            dir.display()
        ));
    }
    jar
}

/// `$SDK/build-tools/<ver>/lib/d8.jar`, highest version installed. Invoking the jar
/// directly (rather than the `d8` launcher script) avoids launcher/PATH variance.
fn latest_d8_jar(sdk: &Path) -> PathBuf {
    let build_tools = sdk.join("build-tools");
    let best = highest_versioned_dir(&build_tools, |name| {
        let nums: Vec<u64> = name
            .split(['.', '-'])
            .map_while(|part| part.parse::<u64>().ok())
            .collect();
        (!nums.is_empty()).then_some(nums)
    });
    let Some(dir) = best else {
        fail(&format!(
            "no build-tools found under {}.\n\
             Install one, e.g.: sdkmanager \"build-tools;35.0.0\"",
            build_tools.display()
        ));
    };
    let jar = dir.join("lib").join("d8.jar");
    if !jar.is_file() {
        fail(&format!(
            "{} exists but contains no lib/d8.jar",
            dir.display()
        ));
    }
    jar
}

/// Highest-versioned subdirectory of `dir`, where `parse` extracts a sortable
/// version key from the directory name.
fn highest_versioned_dir(dir: &Path, parse: impl Fn(&str) -> Option<Vec<u64>>) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            Some((parse(&name)?, e.path()))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, path)| path)
}

/// Prefers `$JAVA_HOME/bin/<tool>`; falls back to PATH.
fn jdk_tool(java_home: Option<&Path>, tool: &str) -> PathBuf {
    if let Some(home) = java_home {
        // A Windows JDK ships `javac.exe`; the build host, not the target,
        // decides the suffix.
        let candidate = home
            .join("bin")
            .join(tool)
            .with_extension(env::consts::EXE_EXTENSION);
        if candidate.is_file() {
            return candidate;
        }
        fail(&format!(
            "JAVA_HOME is set to {} but {} does not exist there",
            home.display(),
            Path::new("bin").join(tool).display()
        ));
    }
    // Rely on PATH; `run` produces the actionable error if it's absent.
    PathBuf::from(tool)
}

fn collect_files(root: impl AsRef<Path>, extension: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.as_ref().to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == extension) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn run(mut cmd: Command, what: &str) {
    match cmd.output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => fail(&format!(
            "{what} failed ({}):\n--- command ---\n{cmd:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )),
        Err(e) => fail(&format!(
            "could not run {what} ({cmd:?}): {e}\n\
             Is a JDK (11+) installed? Set JAVA_HOME or put the JDK on PATH."
        )),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("\nerror: android-text-input build script: {msg}\n");
    std::process::exit(1);
}
