//! Autorelease pools for the threads that have none.
//!
//! Many Objective-C methods hand back objects that live until the thread's autorelease pool is
//! drained, and Apple's own code leaves such objects behind inside calls made here. The main
//! thread's run loop and libdispatch drain a pool of theirs. A thread started here, or by the
//! title, has none: the runtime keeps those objects until the thread ends, and says nothing.
//! [`drained`] gives one job a pool.
//!
//! One pool for a job, a round or a pipeline, never for a draw or a descriptor: a push and a pop
//! cost some tens of nanoseconds. A function and not a guard, because pools must end in the
//! reverse of the order they began in, on the thread they began on.
//!
//! The tests below hold a list of the threads of the crates that own Metal objects, and of what
//! drains each.

use runtime::{pop, push};

/// Runs `job` in an autorelease pool of its own, which is drained when `job` returns or panics.
/// What is to outlive the job has to be retained.
pub fn drained<R>(job: impl FnOnce() -> R) -> R {
    struct Pool(runtime::Token);
    impl Drop for Pool {
        fn drop(&mut self) {
            pop(self.0);
        }
    }
    let _pool = Pool(push());
    job()
}

#[cfg(target_vendor = "apple")]
mod runtime {
    pub type Token = *mut std::ffi::c_void;

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn objc_autoreleasePoolPush() -> Token;
        fn objc_autoreleasePoolPop(pool: Token);
    }

    pub fn push() -> Token {
        // SAFETY: always allowed; `drained` pops it.
        unsafe { objc_autoreleasePoolPush() }
    }

    pub fn pop(pool: Token) {
        // SAFETY: called once, by the scope that pushed `pool`, on the same thread; what was pushed
        // later has been popped, being scoped the same way.
        unsafe { objc_autoreleasePoolPop(pool) }
    }
}

/// A stand-in for Apple's runtime, for the tests on other hosts: a stack of what waits, a `None`
/// where a pool begins. Without a pool, objects wait until the thread ends, as there.
#[cfg(not(target_vendor = "apple"))]
mod runtime {
    use std::any::Any;
    use std::cell::RefCell;

    pub type Token = usize;

    thread_local! {
        static WAITING: RefCell<Vec<Option<Box<dyn Any>>>> = const { RefCell::new(Vec::new()) };
    }

    pub fn push() -> Token {
        WAITING.with_borrow_mut(|waiting| {
            waiting.push(None);
            waiting.len() - 1
        })
    }

    pub fn pop(pool: Token) {
        let gone = WAITING.with_borrow_mut(|waiting| waiting.split_off(pool));
        debug_assert!(matches!(gone.first(), Some(None)), "a pool was drained out of order");
    }

    /// Leaves `object` to the innermost pool of this thread, as `-autorelease` does.
    pub fn autorelease(object: impl Any) {
        WAITING.with_borrow_mut(|waiting| waiting.push(Some(Box::new(object))));
    }
}

#[cfg(not(target_vendor = "apple"))]
pub use runtime::autorelease;

#[cfg(all(test, not(target_vendor = "apple")))]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[test]
    fn what_a_job_leaves_goes_when_it_returns_or_panics() {
        let object = Arc::new(());
        let left = || Arc::strong_count(&object) - 1;
        assert_eq!(
            drained(|| {
                autorelease(object.clone());
                drained(|| autorelease(object.clone()));
                left()
            }),
            1,
            "the inner pool drains only its own"
        );
        assert_eq!(left(), 0);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            drained(|| {
                autorelease(object.clone());
                // A pool the panic passes through as well.
                drained(|| {
                    autorelease(object.clone());
                    panic!("made by the test");
                })
            })
        }));
        assert!(panicked.is_err());
        assert_eq!(left(), 0, "a panic drains the pools it passes through");
        drained(|| autorelease(object.clone()));
        assert_eq!(left(), 0, "and the next one works");
    }

    /// What drains the objects left on a thread.
    enum Drains {
        /// Each of its jobs has a pool: the code that runs one, in a file.
        Job(&'static str, &'static str),
        /// It has one job and ends with it.
        End,
        /// It calls nothing that leaves objects behind: our own code, files, memory, a release.
        Nothing,
    }

    /// Every thread that the crates which own Metal objects start, by the file that starts it.
    const THREADS: &[(&str, &str, Drains)] = &[
        ("baremetal-gpu/src/descriptor/check.rs", "view table check", Drains::End),
        ("baremetal-gpu/src/descriptor/reclaim.rs", "baremetal views reclaim", Drains::Nothing),
        ("baremetal-gpu/src/linked_cache.rs", "linked-cache-prune", Drains::End),
        (
            "baremetal-gpu/src/native/compute_warm.rs",
            "compute-warm",
            Drains::Job("baremetal-metal/src/metal.rs", "autoreleasepool(|_| { let checked = crate::disk::CrashStamp::capture();"),
        ),
        ("baremetal-gpu/src/native/cpu_watch.rs", "cpu-load-watch", Drains::Nothing),
        ("baremetal-gpu/src/native/give_back.rs", "pool cleaner", Drains::Nothing),
        (
            "baremetal-gpu/src/native/glue.rs",
            "baremetal native host",
            Drains::Job("baremetal-gpu/src/native/glue.rs", "drained(|| refresh_now(t));"),
        ),
        ("baremetal-gpu/src/native/glue.rs", "baremetal probes", Drains::Nothing),
        (
            "baremetal-gpu/src/native/glue.rs",
            "baremetal submit",
            Drains::Job("baremetal-gpu/src/native/submit_queue.rs", "drained(|| { run(job,"),
        ),
        ("baremetal-gpu/src/native/glue.rs", "shader-put-off", Drains::End),
        ("baremetal-gpu/src/native/live.rs", "title-memory-scan", Drains::Nothing),
        ("baremetal-gpu/src/native/own_light.rs", "own light files", Drains::Nothing),
        ("baremetal-gpu/src/native/submit_ahead.rs", "baremetal submit ahead", Drains::Nothing),
        ("baremetal-gpu/src/native/textures.rs", "baremetal texture read", Drains::End),
        ("baremetal-gpu/src/native/textures.rs", "baremetal texture scan", Drains::Nothing),
        (
            "baremetal-gpu/src/native/textures/helpers.rs",
            "baremetal texture helper {i}",
            Drains::Job("baremetal-gpu/src/native/textures/helpers.rs", "drained(|| unsafe { (*work)() })"),
        ),
        ("baremetal-gpu/src/pipeline.rs", "shader-prewarm-{i}", Drains::Nothing),
        ("baremetal-gpu/src/shader_cache.rs", "shader-cache-prune", Drains::End),
        (
            "baremetal-metal/src/archive.rs",
            "pipeline-archive",
            Drains::Job("baremetal-metal/src/archive.rs", "autoreleasepool(|_| a.round("),
        ),
        ("baremetal-metal/src/archive.rs", "pipeline-compile-call", Drains::End),
        ("baremetal-metal/src/gfx/own_pass.rs", "own light compile", Drains::End),
        ("baremetal-metal/src/live_source.rs", "library-fetch-{n}", Drains::Nothing),
        (
            "baremetal-metal/src/metal.rs",
            "pipeline-compile",
            Drains::Job("baremetal-metal/src/metal.rs", "autoreleasepool(|_| job())"),
        ),
        (
            "baremetal-metal/src/present.rs",
            "baremetal drawables",
            Drains::Job("baremetal-metal/src/present.rs", "let drawable = objc2::rc::autoreleasepool(|_| {"),
        ),
        ("baremetal-metal/src/render_record.rs", "render-record", Drains::Nothing),
        ("baremetal-metal/src/render_used.rs", "render-used", Drains::Nothing),
        (
            "baremetal-metal/src/render_warm.rs",
            "render-warm-{i}",
            Drains::Job("baremetal-metal/src/render_warm.rs", "autoreleasepool(|_| warm_one("),
        ),
        ("baremetal-metal/src/ro_alias_probe.rs", "metal ro probe", Drains::End),
        (
            "baremetal-metal/src/smooth/screen.rs",
            "baremetal smooth",
            Drains::Job("baremetal-metal/src/smooth/screen.rs", "autoreleasepool(|_| self.show(&next))"),
        ),
        ("baremetal-metal/src/split_pool.rs", "metal split check", Drains::End),
    ];

    /// The Rust sources under `folder` but the files of tests.
    fn sources(folder: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                sources(&path, out);
            } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                out.push(path);
            }
        }
    }

    /// The names of the threads `text` starts, as they are written there; those of its tests begin
    /// with "test".
    fn threads(text: &str) -> Vec<&str> {
        let literal = |at: usize| {
            let rest = text[at..].trim_start();
            let rest = rest.strip_prefix(".name(").map_or(rest, str::trim_start);
            rest.strip_prefix("format!(").unwrap_or(rest).strip_prefix('"')?.split('"').next()
        };
        ["thread::Builder::new()", "Fifo::spawn("]
            .iter()
            .flat_map(|by| text.match_indices(by).map(move |(at, _)| at + by.len()))
            .filter_map(literal)
            .filter(|name| !name.starts_with("test"))
            .collect()
    }

    /// A new thread of these crates belongs into [`THREADS`], and its jobs into [`drained`] if they
    /// call Metal or another of Apple's libraries.
    #[test]
    fn every_thread_beside_metal_has_what_drains_it() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        let mut files = Vec::new();
        for name in ["baremetal-gpu", "baremetal-metal"] {
            sources(&crates.join(name).join("src"), &mut files);
        }
        let mut found = Vec::new();
        for file in &files {
            let text = read(file);
            let at = file.strip_prefix(&crates).unwrap().to_string_lossy().replace('\\', "/");
            found.extend(threads(&text).into_iter().map(|name| (at.clone(), name.to_owned())));
        }
        for (file, name) in &found {
            assert!(
                THREADS.iter().any(|(f, n, _)| f == file && n == name),
                "{file} starts the thread \"{name}\", which is not in THREADS: it has no autorelease pool. If it \
                 calls Metal or another of Apple's libraries, run each of its jobs in `autorelease::drained`"
            );
        }
        for (file, name, drains) in THREADS {
            assert!(found.iter().any(|(f, n)| f == file && n == name), "{file} no longer starts \"{name}\": take it out of THREADS");
            if let Drains::Job(file, code) = drains {
                let text = read(&crates.join(file)).split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(text.contains(code), "\"{name}\": {file} no longer runs its job in an autorelease pool (`{code}`)");
            }
        }
    }

    #[test]
    fn without_a_pool_it_waits_for_the_thread_to_end() {
        let object = Arc::new(());
        let given = object.clone();
        std::thread::spawn(move || {
            for n in 1..=3 {
                autorelease(given.clone());
                assert_eq!(Arc::strong_count(&given), 2 + n);
            }
        })
        .join()
        .unwrap();
        assert_eq!(Arc::strong_count(&object), 1);
    }
}
