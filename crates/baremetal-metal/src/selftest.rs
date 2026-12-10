//! The GPU tests as one call, for a host where cargo's test executables cannot run: an iOS app
//! calls [`run`] behind a button. The tests are those of `tests/*.rs`, compiled into the library
//! by `build.rs` (feature `selftest`); nothing here is a test harness, and nothing exits the
//! process.
//!
//! A phone has no shader converter, so the tests take their libraries from a cache made on a PC
//! (`examples/prebake.rs --dxil tests/fixtures`, see [`crate::prebuilt`]). A test whose library
//! is not there fails with the refusal's text, and the conversion it wanted is noted under
//! `<cache>/missing` like any other miss.

use std::path::Path;
use std::sync::Mutex;

mod made {
    include!(concat!(env!("OUT_DIR"), "/selftest_table.rs"));
}

/// The last panic's message and place, taken by [`run`] after a test unwinds.
static LAST_PANIC: Mutex<Option<String>> = Mutex::new(None);

/// Runs every GPU test, one at a time, in the test files' order. `cache`: the library cache
/// folder the tests' shaders were converted into (with its `PREBUILT` manifest), writable.
/// `report` is given a line before each test (`run <name>`, so that a test that hangs the GPU
/// is the last line), a line after it (`ok <name> <ms>` or `FAILED <name>: <why>`), and a summary.
/// Returns the tests passed and failed.
///
/// The tests read two environment variables, which this sets for the process if they are not
/// set: `BAREMETAL_MSC_PREBUILT` (to `cache`) and `BAREMETAL_TEST_FIXTURES` (to a folder under
/// `cache` the embedded fixtures are written to). Call it before the title starts, from one thread.
pub fn run(cache: &Path, report: &mut dyn FnMut(&str)) -> (u32, u32) {
    let Some(manifest) = crate::prebuilt::Manifest::read(cache) else {
        report(&format!("FAILED: no {} in {}: the tests have no libraries to run with", crate::prebuilt::MANIFEST, cache.display()));
        return (0, 1);
    };
    report(&format!(
        "GPU tests: {} tests, libraries from {} (converter {:?}, GPU family {}, iOS {})",
        made::TESTS.len(),
        cache.display(),
        manifest.id,
        manifest.family,
        manifest.ios
    ));
    let fixtures = cache.join("test-fixtures");
    if let Err(e) = std::fs::create_dir_all(&fixtures) {
        report(&format!("FAILED: {}: {e}", fixtures.display()));
        return (0, 1);
    }
    for (name, bytes) in made::FIXTURES {
        if let Err(e) = std::fs::write(fixtures.join(name), bytes) {
            report(&format!("FAILED: fixture {name}: {e}"));
            return (0, 1);
        }
    }
    // SAFETY: the caller runs this from one thread before the title starts (the function's
    // contract), so nothing else reads or writes the environment now.
    unsafe {
        if std::env::var_os("BAREMETAL_MSC_PREBUILT").is_none() {
            std::env::set_var("BAREMETAL_MSC_PREBUILT", cache);
        }
        if std::env::var_os("BAREMETAL_TEST_FIXTURES").is_none() {
            std::env::set_var("BAREMETAL_TEST_FIXTURES", &fixtures);
        }
    }
    if crate::disk::dir().is_none() {
        crate::disk::use_dir(cache.to_path_buf());
    }

    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info| {
        let what = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_owned());
        let at = info.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default();
        *LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{what}{at}"));
    }));
    let (mut passed, mut failed) = (0u32, 0u32);
    for (name, test) in made::TESTS {
        report(&format!("run {name}"));
        let started = std::time::Instant::now();
        // Each test makes its own device and objects and leaves nothing behind for the next.
        match std::panic::catch_unwind(test) {
            Ok(()) => {
                passed += 1;
                report(&format!("ok {name} {} ms", started.elapsed().as_millis()));
            }
            Err(_) => {
                failed += 1;
                let why = LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
                // One line: a message of several is cut at its first.
                report(&format!("FAILED {name}: {}", why.lines().next().unwrap_or("")));
            }
        }
    }
    std::panic::set_hook(before);
    let missing = crate::prebuilt::misses(cache).len();
    report(&format!(
        "GPU tests: {passed} passed, {failed} failed; {missing} conversions noted under {}",
        cache.join(crate::prebuilt::MISSING).display()
    ));
    (passed, failed)
}

/// How many tests [`run`] runs.
pub fn count() -> usize {
    made::TESTS.len()
}
