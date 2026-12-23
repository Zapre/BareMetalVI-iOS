//! The verdict on the previous run, from what it left behind: text in, log lines out, so it is
//! tested on the PC. `lastrun` reads the files (the end of the log, the last heartbeat, the note of
//! a GPU stop) and hands them here.
//!
//! The order matters, since each later source is weaker than the one before:
//!
//! 1. the title's own crash: the loader's "unhandled exception" line (a fault in the title's code
//!    that no handler of its took), which ends the process by `abort`, so `FATAL:` lines follow;
//! 2. a stop of the title's own: a check in its code failed and it ran into an `int3` it has for
//!    that. The runtime says so in an `rt_trap:` line and ends the process by `abort` too;
//! 3. any other fatal signal (`FATAL:` lines alone);
//! 4. `exit()` or a close iOS announced;
//! 5. nothing said: the heartbeat's memory figures decide between a kill for memory and a close.
//!
//! A game that had stood at one frame for a minute or more was frozen (`standing.rs`): a close after
//! that is not how the run ended, and the verdict says so.
//!
//! A GPU the host had stopped (`baremetal_metal::revoked::stopped_line`) is named whatever ended
//! the run after it: a run that stands after a stop is the stop's aftermath, and whoever closed it,
//! by hand or a watchdog, did not cause it.

/// Below this much memory left, a silent end is put down to memory.
const LOW_MB: u64 = 400;
/// A memory warning this recently before the last heartbeat counts as "just before".
const RECENT_S: u64 = 20;
/// A last-words line is cut to this many characters (a fault line carries registers and memory).
const WORDS: usize = 200;
/// Where the title's own crash writer falls over (its executable, version 1.0.2.1). It is called when
/// something went wrong and then reads through null itself, so a line that names this place hides the
/// one that matters: the fault before it, which the loader lists after it.
const CRASH_WRITER: &str = "image+0x55e56d0";

/// What the previous run left behind.
#[derive(Debug, Default)]
pub struct Previous {
    fatal: Vec<String>,
    unhandled: Option<String>,
    /// The first fault before the title's crash writer fell over.
    before_writer: Option<String>,
    trap: Option<String>,
    /// The title's functions the thread was in when it stopped.
    calls: Option<String>,
    exit: Option<String>,
    closed: Option<String>,
    alive: Option<String>,
    gpu_stopped: Option<String>,
    offline_refused: u64,
}

fn field(record: &str, name: &str) -> Option<u64> {
    record
        .split_whitespace()
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

/// The tail may lose early errors, while the display counter can miss the
/// end of a run. Both describe the same reads. DirectStorage can report
/// each failure again, so only count the original offline pack errors.
fn offline_refused(run: &str) -> u64 {
    let mut errors = 0u64;
    let mut peak = 0u64;
    // The first line is the launch banner or an unknown fragment where
    // the bounded read began. A kill can leave the last line incomplete.
    for line in run.split_inclusive('\n').skip(1) {
        let Some(line) = line.strip_suffix('\n') else { break };
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(gap) = line.strip_prefix("ERROR gpk: required range is missing offline archive=") {
            if let Some((name, range)) = gap.rsplit_once(" offset=")
                && !name.is_empty()
                && let Some((offset, bytes)) = range.split_once(" bytes=")
                && let (Ok(at), Ok(n)) = (offset.parse::<u64>(), bytes.parse::<u64>())
                && n != 0 && at.checked_add(n).is_some()
            {
                errors += 1;
            }
        } else if line.starts_with("display_window unix=") && field(line, "unix").is_some() {
            // The offline decision cannot change within a launch.
            if line.ends_with(" offline=false") {
                return 0;
            }
            if line.ends_with(" offline=true") {
                peak = peak.max(field(line, "refused").unwrap_or(0));
            }
        }
    }
    errors.max(peak)
}

/// A trap of the lifted code, as the runtime writes it: what it met, and in which function of which
/// library. The folder the library lies in says nothing, and is long. Other lines of the runtime
/// begin with the same word but name no function.
fn trap(line: &str) -> Option<String> {
    let words = &line[line.find("rt_trap: ")?..];
    let (what, place) = words.split_once(" (in ")?;
    let (function, library) = place.trim_end().strip_suffix(')')?.split_once(", ")?;
    let library = library.rsplit('/').next().unwrap_or(library);
    Some(cut(&format!("{what} (in {function}, {library})")))
}

fn cut(line: &str) -> String {
    let line = line.trim();
    if line.chars().count() <= WORDS {
        line.to_owned()
    } else {
        format!("{}...", line.chars().take(WORDS).collect::<String>())
    }
}

impl Previous {
    /// From the end of the log as the previous run left it (`tail`: it may hold earlier runs
    /// too), its last heartbeat record and the line of the GPU stop it noted, if any.
    pub fn read(tail: &str, alive: Option<String>, gpu_stopped: Option<String>) -> Previous {
        // Only what follows the last start line belongs to the previous run.
        let run = tail
            .rfind("=== baremetal-ios")
            .map_or(tail, |at| &tail[at..]);
        let starting = |prefix: &str| -> Vec<String> {
            run.lines()
                .filter(|l| l.starts_with(prefix))
                .map(str::to_owned)
                .collect()
        };
        // Anywhere in a line: other threads' lines run into it. Not this module's own lines,
        // which quote the words (a run's log begins with the verdict on the run before it).
        let own = || run.lines().filter(|l| !l.starts_with("LAST RUN"));
        let from = |l: &str, words: &str| l.find(words).map(|at| cut(&l[at..]));
        let unhandled = own().filter_map(|l| from(l, "unhandled exception")).last();
        let in_writer = |l: &str| l.split_whitespace().any(|w| w.trim_start_matches("at=") == CRASH_WRITER);
        Previous {
            offline_refused: offline_refused(run),
            fatal: starting("FATAL:").into_iter().take(8).collect(),
            before_writer: unhandled
                .as_deref()
                .filter(|l| in_writer(l))
                .and_then(|_| own().filter(|l| !in_writer(l)).find_map(|l| from(l, "earlier fault on "))),
            unhandled,
            trap: own().filter_map(trap).last(),
            calls: own().filter_map(|l| from(l, "guest calls, innermost first: ")).last(),
            exit: starting("EXIT:").pop(),
            closed: starting("CLOSED:").pop(),
            alive: alive.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            gpu_stopped: gpu_stopped
                .map(|s| cut(s.lines().next().unwrap_or("")))
                .filter(|s| !s.is_empty()),
        }
    }

    /// Historical evidence only. Independent of the crash verdict and boot checks.
    pub fn offline_advisory(&self) -> Option<(u64, String)> {
        let n = self.offline_refused;
        (n > 0).then(|| {
            let noun = if n == 1 { "read" } else { "reads" };
            (n, format!("The previous offline run had at least {n} missing {noun}. Local files may have changed since then."))
        })
    }

    /// For how many seconds the game had stood at one frame, when that is long enough to be frozen.
    fn stood(&self) -> Option<u64> {
        field(self.alive.as_deref()?, "stood").filter(|&s| s >= u64::from(crate::standing::FROZEN_S))
    }

    /// The verdict, as log lines. `unfinished` is the stage the run was in when it ended.
    pub fn lines(&self, unfinished: Option<&str>) -> Vec<String> {
        let mut out = Vec::new();
        let stage = unfinished.unwrap_or("no stage");
        let stood = self.stood();
        if let Some(unhandled) = &self.unhandled {
            out.push(format!(
                "LAST RUN: the title crashed (unhandled exception) during '{stage}': a fault in the title's own code that nothing handled. Not a memory kill. Its last words:"
            ));
            out.push(format!("LAST RUN:   {unhandled}"));
            if let Some(before) = &self.before_writer {
                out.push("LAST RUN:   (that place is the title's own crash writer, which fell over second; what went wrong before it:)".to_owned());
                out.push(format!("LAST RUN:   {before}"));
            }
            out.extend(self.fatal.iter().map(|l| format!("LAST RUN:   {}", cut(l))));
        } else if self.trap.is_some() || !self.fatal.is_empty() {
            out.push(match &self.trap {
                Some(trap) if trap.contains("int3") => format!(
                    "LAST RUN: the title crashed (it stopped itself) during '{stage}': a check in its own code failed, over data that is not as it must be. Not a memory kill. Its last words:"
                ),
                _ => format!("LAST RUN: CRASHED during '{stage}' (a fatal signal). Its last words:"),
            });
            out.extend(self.trap.iter().chain(self.trap.as_ref().and(self.calls.as_ref())).map(|l| format!("LAST RUN:   {l}")));
            out.extend(self.fatal.iter().map(|l| format!("LAST RUN:   {}", cut(l))));
        } else if let Some(exit) = &self.exit {
            if unfinished.is_some() {
                out.push(format!("LAST RUN: ENDED ITSELF during '{stage}' through exit(): not a crash and not a kill."));
                out.push(format!("LAST RUN:   {exit}"));
            }
        } else if let Some(closed) = &self.closed {
            if unfinished.is_some() {
                out.push(if self.gpu_stopped.is_some() {
                    format!("LAST RUN: CLOSED AFTER THE GPU STOPPED during '{stage}': the run was over at the stop; iOS told the app it was being closed.")
                } else if stood.is_some() {
                    format!("LAST RUN: THE GAME FROZE during '{stage}'; then iOS told the app it was being closed (swiped away, or ended by the system).")
                } else {
                    format!("LAST RUN: CLOSED during '{stage}': iOS told the app it was being closed (swiped away, or ended by the system).")
                });
                out.push(format!("LAST RUN:   {closed}"));
            }
        } else if unfinished.is_some() {
            match &self.alive {
                Some(record) => {
                    let get = |name| field(record, name).unwrap_or(0);
                    let (at, footprint, available) = (get("unix"), get("footprint_mb"), get("available_mb"));
                    let (warnings, last) = (get("warnings"), get("last_warning"));
                    let recent = warnings > 0 && at.saturating_sub(last) <= RECENT_S;
                    let what = if self.gpu_stopped.is_some() {
                        "ENDED AFTER THE GPU STOPPED (the run was over at the stop; then closed by hand or ended by iOS)"
                    } else if available < LOW_MB || recent {
                        "most likely KILLED BY iOS FOR MEMORY"
                    } else if stood.is_some() {
                        "THE GAME FROZE (then it was closed by hand or ended by iOS)"
                    } else if get("foreground") == 0 {
                        "ended while in the background (iOS ends background apps freely)"
                    } else {
                        "KILLED OR CLOSED WITH MEMORY TO SPARE (closed by hand, a watchdog, or _exit/abort inside a library)"
                    };
                    out.push(format!("LAST RUN: {what} during '{stage}': no signal and no exit() were seen."));
                    out.push(format!(
                        "LAST RUN:   last heartbeat: footprint {footprint} MB, {available} MB left before the limit (limit about {} MB), {warnings} memory warnings{}",
                        footprint + available,
                        if warnings > 0 {
                            format!(", the last {} s before the heartbeat", at.saturating_sub(last))
                        } else {
                            String::new()
                        }
                    ));
                }
                None => out.push(if self.gpu_stopped.is_some() {
                    format!("LAST RUN: ENDED AFTER THE GPU STOPPED during '{stage}', with no last words and no heartbeat.")
                } else {
                    format!("LAST RUN: went away during '{stage}' with no last words and no heartbeat (killed by iOS, or closed).")
                }),
            }
        }
        if out.is_empty() {
            out.push("last run: ended in order (or this is the first)".to_owned());
        } else {
            // The stop, whatever ended the run after it.
            if let Some(stopped) = &self.gpu_stopped {
                out.push(format!("LAST RUN:   {stopped}"));
            }
            if let Some(stood) = stood {
                out.push(format!("LAST RUN:   the game had stood at one frame for {stood} s"));
            }
            out.push("LAST RUN: nothing starts by itself now. MetricKit lines below, if any, are the system's own account.".to_owned());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str =
        "=== baremetal-ios 0.1.0 (202612170033-B, lift B) started, unix time 1797432000 ===";
    const ALIVE_SPARE: &str = "unix=1797432300 footprint_mb=4174 available_mb=2481 warnings=0 last_warning=0 foreground=1";
    const STOP: &str = "GPU stopped at t=103.3 s (a command buffer hung): the run is over";

    const GAP: &str = "ERROR gpk: required range is missing offline archive=sample offset=12 bytes=4";
    const FAILED: &str = "ERROR dstorage: request failed offset=12 source_size=4";
    const WINDOW: &str = "display_window unix=42 count=1 refused=4 fetched=0 shader_fetches=0 offline=true";

    fn evidence(tail: &str) -> Option<(u64, String)> {
        Previous::read(tail, None, None).offline_advisory()
    }

    #[test]
    fn historical_gaps_are_a_lower_bound_independent_of_the_crash_verdict() {
        let mut tail = format!("{START}\n");
        for i in 0..33 {
            tail.push_str(&format!("{GAP}\n{FAILED}\n"));
            if i == 3 {
                tail.push_str(&format!("{WINDOW}\n"));
            }
        }
        let previous = Previous::read(&tail, None, None);
        assert_eq!(previous.lines(None), Previous::default().lines(None));
        let (count, note) = previous.offline_advisory().unwrap();
        assert_eq!(count, 33);
        assert!(note.contains("previous offline run had at least 33 missing reads"));
        assert!(!note.contains("crash"));
        assert_eq!(evidence(&format!("{START}\n{FAILED}\n")), None);
    }

    #[test]
    fn the_counter_can_outlive_early_errors_but_is_not_additive() {
        let tail = format!("{START}\n{GAP}\n{WINDOW}\n{WINDOW}\n{GAP}\n");
        assert_eq!(evidence(&tail).unwrap().0, 4);
        assert!(evidence(&format!("{START}\n{GAP}\n")).unwrap().1.contains("1 missing read."));
        let connected = WINDOW.replace("offline=true", "offline=false");
        assert_eq!(evidence(&format!("{tail}{START}\n{connected}\n")), None);
        assert_eq!(evidence(&format!("{tail}{connected}\n")), None);
    }

    #[test]
    fn offline_evidence_does_not_replay_across_launches() {
        let first = format!("{START}\n{GAP}\n{WINDOW}\n");
        let note = evidence(&first).unwrap().1;
        assert_eq!(evidence(&format!("{first}{START}\n{note}\nLAST RUN: {GAP}\nLAST RUN: {WINDOW}\n")), None);
        assert_eq!(evidence(&format!("{first}{START}\n{GAP}\n")).unwrap().0, 1);
        assert_eq!(evidence(&format!("{first}{START}")), None);
    }

    #[test]
    fn discard_incomplete_tail_edges_and_malformed_records() {
        // The tail can start with the intact-looking suffix of a quoted line.
        assert_eq!(evidence(&format!("{GAP}\n{WINDOW}")), None);
        assert_eq!(evidence(&format!("cut here\n{GAP}\r\n{WINDOW}")).unwrap().0, 1);
        assert_eq!(evidence(&format!("cut here\n{WINDOW}\n{GAP}")).unwrap().0, 4);
        let bad = [
            GAP.replace("bytes=4", "bytes=0"),
            GAP.replace("offset=12", "offset=18446744073709551615"),
            GAP.replace("bytes=4", "bytes="),
            WINDOW.replace("refused=4", "refused=invalid"),
            WINDOW.replace("offline=true", "offline=trueish"),
            WINDOW.replace("unix=42", "unix=oops"),
        ];
        assert_eq!(evidence(&format!("{START}\n{}\n", bad.join("\n"))), None);
    }

    /// The end of a log as an unhandled exception in the title leaves it (the shape of the phone's
    /// logs; the values are made up): the loader's line, fault lines, then the abort's last words.
    fn unhandled_tail() -> String {
        [
            START,
            "--- stage boot started, unix time 1797432001 ---",
            " INFO first bind pipeline=0x1 frame=1707 stage=\"compute\" size=2144 hash=0000000000000000",
            "baremetal: unhandled exception 0xc0000005 at image+0x1234560 [0, 0, 0]",
            "baremetal: fault on ThreadId(78): code=0xc0000005 at=image+0x1234560 info=[0, 0]",
            "baremetal: earlier fault on ThreadId(82): code=0xc0000005 at=image+0x2345670 info=[0, 4a]",
            "guest stack: SIGABRT on thread 'title-thread', innermost first: 28 frames",
            "FATAL: SIGABRT (abort: a panic, an assertion, or a deliberate stop), code 0, address 0x1, pc 0x1",
            "FATAL: on thread 'title-thread', memory available 2299 MB",
            "FATAL: instruction 0x1 in libsystem_kernel.dylib+0xb1fc, at __pthread_kill+0x8",
            " ",
        ]
        .join("\n")
    }

    #[test]
    fn an_unhandled_exception_is_the_titles_crash_not_a_memory_kill() {
        // The heartbeat says memory to spare, as it did when the verdict called these closes.
        let p = Previous::read(&unhandled_tail(), Some(ALIVE_SPARE.into()), None);
        let lines = p.lines(Some("boot"));
        assert!(
            lines[0].starts_with("LAST RUN: the title crashed (unhandled exception) during 'boot'"),
            "{lines:#?}"
        );
        assert_eq!(
            lines[1],
            "LAST RUN:   unhandled exception 0xc0000005 at image+0x1234560 [0, 0, 0]"
        );
        assert!(
            lines[2].starts_with("LAST RUN:   FATAL: SIGABRT"),
            "{lines:#?}"
        );
        assert!(!lines.iter().any(|l| l.contains("MEMORY")), "{lines:#?}");
        // Also with little memory left and a warning just before: the crash is what was seen.
        let low = "unix=1797432300 footprint_mb=6400 available_mb=120 warnings=3 last_warning=1797432295 foreground=1";
        let lines = Previous::read(&unhandled_tail(), Some(low.into()), None).lines(Some("boot"));
        assert!(
            lines[0].contains("the title crashed (unhandled exception)"),
            "{lines:#?}"
        );
    }

    /// The title's crash writer falls over after the real fault, and the loader's line names it alone. All
    /// thirty such ends in the phone's logs had the place that matters in the first earlier fault that is
    /// not the writer's.
    #[test]
    fn a_crash_in_the_titles_crash_writer_names_the_fault_before_it() {
        let end = |place: &str| {
            let tail = [
                START,
                &format!("baremetal: unhandled exception 0xc0000005 at {place} [0, 0, 0]"),
                &format!("baremetal: fault on ThreadId(67): code=0xc0000005 at={place} info=[0, 0]"),
                &format!("baremetal: earlier fault on ThreadId(67): code=0xc0000005 at={place} info=[0, 0]"),
                "baremetal: earlier fault on ThreadId(68): code=0xc0000005 at=image+0x2345670 info=[0, 58]",
                "baremetal: earlier fault on ThreadId(69): code=0xc0000005 at=image+0x2345680 info=[0, 58]",
                "FATAL: SIGABRT (abort: a panic, an assertion, or a deliberate stop), code 0",
                " ",
            ]
            .join("\n");
            Previous::read(&tail, Some(ALIVE_SPARE.into()), None).lines(Some("boot"))
        };
        let lines = end("image+0x55e56d0");
        assert!(lines[0].contains("the title crashed (unhandled exception)"), "{lines:#?}");
        assert_eq!(
            lines[3],
            "LAST RUN:   earlier fault on ThreadId(68): code=0xc0000005 at=image+0x2345670 info=[0, 58]",
            "{lines:#?}"
        );
        assert!(lines[4].starts_with("LAST RUN:   FATAL:"), "{lines:#?}");
        // Any other place is the one that matters, whatever came before it.
        for place in ["image+0x1234560", "image+0x55e56d01"] {
            let lines = end(place);
            assert!(!lines.iter().any(|l| l.contains("earlier fault")), "{lines:#?}");
        }
    }

    /// The end of a run on the phone (23 Dec, `levers-4`): four pieces of an archive were missing, and the
    /// title stopped itself over what it made of them.
    fn stopped_itself() -> String {
        [
            START,
            "ERROR gpk: required range is missing offline archive=levels.rpf offset=16557887504 bytes=25517",
            " WARN dstorage: request failed: reading the source: gpk: the pack does not hold the data options=0x1",
            "rt_trap: int3/ud2 (in f_4da62d0, /private/var/containers/Bundle/Application/A0E17E30/BareMetal.app/Frameworks/libgame_scarlett_master.dylib)",
            "guest stack: SIGABRT on thread 'title-thread', innermost first (guest = a lifted function, by image and rva): 21 frames",
            "guest stack: #4 guest game_scarlett_master 0x4da62d0 (f_4da62d0+0xe4)",
            "guest stack: guest calls, innermost first: game_scarlett_master 4da62d0 < 4da62a0 < 4da6330 < 7a940",
            "FATAL: SIGABRT (abort: a panic, an assertion, or a deliberate stop), code 0, address 0x1",
            "FATAL: on thread 'title-thread', memory available 2299 MB",
            " ",
        ]
        .join("\n")
    }

    #[test]
    fn a_stop_of_the_titles_own_is_named() {
        let lines = Previous::read(&stopped_itself(), Some(ALIVE_SPARE.into()), None).lines(Some("boot"));
        assert!(lines[0].starts_with("LAST RUN: the title crashed (it stopped itself) during 'boot'"), "{lines:#?}");
        assert_eq!(lines[1], "LAST RUN:   rt_trap: int3/ud2 (in f_4da62d0, libgame_scarlett_master.dylib)");
        assert_eq!(lines[2], "LAST RUN:   guest calls, innermost first: game_scarlett_master 4da62d0 < 4da62a0 < 4da6330 < 7a940");
        assert!(lines[3].starts_with("LAST RUN:   FATAL: SIGABRT"), "{lines:#?}");
        // The run after it, closed by hand, quotes these lines; they are not its own.
        let next = format!("{}{START}\n{}\n", stopped_itself(), lines.join("\n"));
        let lines = Previous::read(&next, Some(ALIVE_SPARE.into()), None).lines(Some("boot"));
        assert!(lines[0].starts_with("LAST RUN: KILLED OR CLOSED WITH MEMORY TO SPARE"), "{lines:#?}");
    }

    #[test]
    fn other_traps_and_other_lines_of_the_runtime_are_no_stop_of_the_titles_own() {
        let fatal = "FATAL: SIGABRT (abort: a panic, an assertion, or a deliberate stop), code 0";
        // Lifted code that ran off its end is a fault of ours.
        let off = format!("{START}\nrt_trap: fell off end of function (in fb_12340, libgame.dylib)\n{fatal}\n");
        let lines = Previous::read(&off, None, None).lines(Some("boot"));
        assert_eq!(lines[0], "LAST RUN: CRASHED during 'boot' (a fatal signal). Its last words:");
        assert_eq!(lines[1], "LAST RUN:   rt_trap: fell off end of function (in fb_12340, libgame.dylib)");
        // Lines without a function name nothing.
        for line in ["rt_trap: last resume address 0x141234", "rt_trap: int3/ud2", "rt_trap: gs=0x1 tls_array=0x2"] {
            assert_eq!(trap(line), None, "{line}");
        }
        assert_eq!(trap("rt_trap: int3/ud2 (in f_10, ?)").as_deref(), Some("rt_trap: int3/ud2 (in f_10, ?)"));
    }

    #[test]
    fn an_unhandled_line_other_output_ran_into_is_still_found() {
        let tail = format!(
            "{START}\nmetal: library conversion 93 ms (dxil baremetal: unhandled exception 0xc0000005 at image+0x10 [0]\n"
        );
        let lines = Previous::read(&tail, None, None).lines(Some("boot"));
        assert!(
            lines[0].contains("the title crashed (unhandled exception)"),
            "{lines:#?}"
        );
        assert_eq!(
            lines[1],
            "LAST RUN:   unhandled exception 0xc0000005 at image+0x10 [0]"
        );
    }

    #[test]
    fn the_verdict_a_run_printed_about_the_run_before_is_not_its_own_crash() {
        // A run that began by reporting the crash before it, then was closed by hand.
        let tail = format!(
            "{}\n{START}\nLAST RUN: the title crashed (unhandled exception) during 'boot': a fault\nLAST RUN:   unhandled exception 0xc0000005 at image+0x1234560 [0, 0, 0]\nLAST RUN:   FATAL: SIGABRT\n--- stage boot started, unix time 1797432400 ---\n",
            unhandled_tail()
        );
        let lines = Previous::read(&tail, Some(ALIVE_SPARE.into()), None).lines(Some("boot"));
        assert!(
            lines[0].starts_with("LAST RUN: KILLED OR CLOSED WITH MEMORY TO SPARE"),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_fatal_signal_alone_is_a_crash() {
        let tail = format!(
            "{START}\nFATAL: SIGSEGV, code 2, address 0x10\nFATAL: on thread 'x', memory available 3000 MB\n"
        );
        let lines = Previous::read(&tail, Some(ALIVE_SPARE.into()), None).lines(Some("boot"));
        assert_eq!(
            lines[0],
            "LAST RUN: CRASHED during 'boot' (a fatal signal). Its last words:"
        );
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn a_run_that_ended_after_a_gpu_stop_says_so() {
        let tail = format!("{START}\n WARN pending queue work or incomplete fence\n");
        // Closed by hand with memory to spare: the stop, not "closed".
        let lines = Previous::read(&tail, Some(ALIVE_SPARE.into()), Some(format!("{STOP}\n")))
            .lines(Some("boot"));
        assert!(
            lines[0].starts_with("LAST RUN: ENDED AFTER THE GPU STOPPED"),
            "{lines:#?}"
        );
        assert!(lines.contains(&format!("LAST RUN:   {STOP}")), "{lines:#?}");
        // iOS announced the close.
        let closed = format!(
            "{tail}CLOSED: iOS told the app it is being closed (applicationWillTerminate)\n"
        );
        let lines = Previous::read(&closed, Some(ALIVE_SPARE.into()), Some(STOP.into()))
            .lines(Some("boot"));
        assert!(
            lines[0].starts_with("LAST RUN: CLOSED AFTER THE GPU STOPPED during 'boot'"),
            "{lines:#?}"
        );
        assert!(lines.contains(&format!("LAST RUN:   {STOP}")), "{lines:#?}");
        // A crash after the stop: the crash, and the stop named with it.
        let lines = Previous::read(&unhandled_tail(), None, Some(STOP.into())).lines(Some("boot"));
        assert!(
            lines[0].contains("the title crashed (unhandled exception)"),
            "{lines:#?}"
        );
        assert!(lines.contains(&format!("LAST RUN:   {STOP}")), "{lines:#?}");
    }

    #[test]
    fn the_silent_ends_are_told_apart_by_the_heartbeat_as_before() {
        let tail = format!("{START}\n INFO something\n");
        let verdict = |alive: &str| {
            Previous::read(&tail, Some(alive.into()), None)
                .lines(Some("boot"))
                .remove(0)
        };
        assert!(
            verdict(ALIVE_SPARE).starts_with("LAST RUN: KILLED OR CLOSED WITH MEMORY TO SPARE")
        );
        assert!(
            verdict(
                "unix=100 footprint_mb=6400 available_mb=120 warnings=0 last_warning=0 foreground=1"
            )
            .starts_with("LAST RUN: most likely KILLED BY iOS FOR MEMORY")
        );
        assert!(
            verdict("unix=100 footprint_mb=3000 available_mb=3000 warnings=2 last_warning=90 foreground=1")
                .starts_with("LAST RUN: most likely KILLED BY iOS FOR MEMORY")
        );
        assert!(
            verdict("unix=100 footprint_mb=3000 available_mb=3000 warnings=0 last_warning=0 foreground=0")
                .starts_with("LAST RUN: ended while in the background")
        );
        // No stage was under way: nothing to report, with or without a stop noted.
        assert_eq!(
            Previous::read(&tail, Some(ALIVE_SPARE.into()), Some(STOP.into())).lines(None),
            ["last run: ended in order (or this is the first)"]
        );
        assert_eq!(Previous::read("", None, None).lines(None).len(), 1);
    }

    #[test]
    fn a_frozen_game_is_not_put_down_as_closed_by_hand() {
        let tail = format!("{START}\n INFO something\n");
        let closed = format!("{tail}CLOSED: iOS told the app it is being closed (applicationWillTerminate)\n");
        let verdict = |tail: &str, alive: &str, stop: Option<&str>| {
            Previous::read(tail, Some(alive.into()), stop.map(str::to_owned)).lines(Some("boot"))
        };
        let stands = |s: u32| format!("{ALIVE_SPARE} stood={s}");
        for (tail, first) in [
            (&tail, "LAST RUN: THE GAME FROZE (then it was closed by hand or ended by iOS) during 'boot'"),
            (&closed, "LAST RUN: THE GAME FROZE during 'boot'; then iOS told the app it was being closed"),
        ] {
            let lines = verdict(tail, &stands(90), None);
            assert!(lines[0].starts_with(first), "{lines:#?}");
            assert!(lines.iter().any(|l| l == "LAST RUN:   the game had stood at one frame for 90 s"), "{lines:#?}");
        }
        // Left first, closed then: it was frozen all the same.
        let away = stands(90).replace("foreground=1", "foreground=0");
        assert!(verdict(&tail, &away, None)[0].starts_with("LAST RUN: THE GAME FROZE"));
        // A slow moment is no frozen game.
        assert!(verdict(&tail, &stands(59), None)[0].starts_with("LAST RUN: KILLED OR CLOSED WITH MEMORY TO SPARE"));
        assert!(verdict(&closed, &stands(59), None)[0].starts_with("LAST RUN: CLOSED during 'boot'"));
        // What really ended the run comes first, and the stand is named with it.
        let full = "unix=100 footprint_mb=6400 available_mb=120 warnings=0 last_warning=0 foreground=1 stood=90";
        for (lines, first) in [
            (verdict(&tail, full, None), "LAST RUN: most likely KILLED BY iOS FOR MEMORY"),
            (verdict(&tail, &stands(90), Some(STOP)), "LAST RUN: ENDED AFTER THE GPU STOPPED"),
            (verdict(&unhandled_tail(), &stands(90), None), "LAST RUN: the title crashed (unhandled exception)"),
        ] {
            assert!(lines[0].starts_with(first), "{lines:#?}");
            assert!(lines.iter().any(|l| l.contains("stood at one frame for 90 s")), "{lines:#?}");
        }
        // The game ended in order: its last frame stands for as long as the app stays open.
        assert_eq!(
            Previous::read(&tail, Some(stands(900)), None).lines(None),
            ["last run: ended in order (or this is the first)"]
        );
    }

    #[test]
    fn only_the_last_run_in_the_tail_counts() {
        // An earlier run's crash, then a run that exited in order.
        let tail = format!("{}\n{START}\nEXIT: exit() was called\n", unhandled_tail());
        let lines = Previous::read(&tail, None, None).lines(Some("boot"));
        assert!(
            lines[0].starts_with("LAST RUN: ENDED ITSELF during 'boot'"),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_long_fault_line_is_cut() {
        let tail = format!(
            "{START}\nbaremetal: unhandled exception 0xc0000005 at image+0x10 {}\n",
            "0, ".repeat(400)
        );
        let lines = Previous::read(&tail, None, None).lines(Some("boot"));
        assert!(
            lines[1].chars().count() < 230 && lines[1].ends_with("..."),
            "{}",
            lines[1]
        );
    }
}
