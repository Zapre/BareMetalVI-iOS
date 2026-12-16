//! Process safety: every dispatch runs in a child process of its own, in a job object that kills
//! it when the parent's handle closes (so a parent that dies takes its child along), at idle
//! (WARP) or below-normal (hardware) priority, on 4 logical processors, with a memory cap. The
//! parent kills the child at its deadline. Nothing system-wide is changed.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::*;
use windows::core::PCWSTR;

/// The memory a child may commit (WARP keeps its resources in system memory).
const CHILD_MEMORY: usize = 8 << 30;
/// Logical processors a child may use.
const CORES: u32 = 4;

/// The 4 highest logical processors this process may run on (on this machine the efficiency
/// cores), as an affinity mask.
pub fn four_cores() -> usize {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: plain query with valid out pointers.
    let _ = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    if process == 0 {
        return 0xF;
    }
    let mut mask = 0usize;
    let mut n = 0;
    for bit in (0..usize::BITS).rev() {
        if process >> bit & 1 != 0 {
            mask |= 1 << bit;
            n += 1;
            if n == CORES {
                break;
            }
        }
    }
    mask
}

/// Puts this process at the priority and on the processors a child runs with (the job already
/// does; this holds also if the job could not be made).
pub fn restrict_self(hardware: bool) {
    // SAFETY: calls on this process's own pseudo-handle.
    unsafe {
        let _ = SetPriorityClass(
            GetCurrentProcess(),
            if hardware {
                BELOW_NORMAL_PRIORITY_CLASS
            } else {
                IDLE_PRIORITY_CLASS
            },
        );
        let _ = SetProcessAffinityMask(GetCurrentProcess(), four_cores());
    }
}

/// How a child ended.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// `completed`, `timeout`, `device_removed`, `setup_timeout`, `error` or `crashed`.
    pub status: String,
    /// The child's `result.txt` (key=value), when it wrote one.
    pub result: Vec<(String, String)>,
    /// Seconds from submission to the end (or to the kill).
    pub after_submit_s: Option<f64>,
}

impl Outcome {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.result
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    pub fn gpu_ms(&self) -> Option<f64> {
        self.get("gpu_ms").and_then(|v| v.parse().ok())
    }
}

struct Job(HANDLE);

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: our own job handle; closing it kills what is left in it (KILL_ON_JOB_CLOSE).
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn make_job(hardware: bool) -> Result<Job, String> {
    // SAFETY: an unnamed job object, configured with a structure of the stated size.
    unsafe {
        let job = Job(CreateJobObjectW(None, PCWSTR::null()).map_err(|e| e.message().to_string())?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_PRIORITY_CLASS
            | JOB_OBJECT_LIMIT_AFFINITY
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        info.BasicLimitInformation.PriorityClass = if hardware {
            BELOW_NORMAL_PRIORITY_CLASS.0
        } else {
            IDLE_PRIORITY_CLASS.0
        };
        info.BasicLimitInformation.Affinity = four_cores();
        info.ProcessMemoryLimit = CHILD_MEMORY;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
        .map_err(|e| e.message().to_string())?;
        Ok(job)
    }
}

/// Runs `exe args` as a child, waits for its `SUBMITTED` line (at most `setup` seconds), then at
/// most `timeout` seconds for it to end; kills it at either deadline.
pub fn run_child(
    exe: &Path,
    args: &[String],
    hardware: bool,
    setup: f64,
    timeout: f64,
    out: &Path,
) -> Outcome {
    let started = Instant::now();
    let job = make_job(hardware);
    let mut cmd = Command::new(exe);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    {
        use std::os::windows::process::CommandExt;
        // Lowered from birth; the job then holds it there.
        cmd.creation_flags(if hardware {
            BELOW_NORMAL_PRIORITY_CLASS.0
        } else {
            IDLE_PRIORITY_CLASS.0
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Outcome {
                status: "error".into(),
                result: vec![("error".into(), format!("spawn: {e}"))],
                after_submit_s: None,
            };
        }
    };
    let mut log = String::new();
    match &job {
        Ok(j) => {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the child's process handle, alive while `child` is.
            if let Err(e) = unsafe { AssignProcessToJobObject(j.0, HANDLE(child.as_raw_handle())) }
            {
                log.push_str(&format!(
                    "[parent] job assignment failed ({}); the deadline kill still holds\n",
                    e.message()
                ));
            }
        }
        Err(e) => log.push_str(&format!(
            "[parent] no job object ({e}); the deadline kill still holds\n"
        )),
    }
    let (tx, rx) = mpsc::channel::<String>();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = tx.send(line);
        }
    });
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            let _ = tx2.send(format!("[stderr] {line}"));
        }
    });
    let mut submitted: Option<Instant> = None;
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            if line.starts_with("SUBMITTED") && submitted.is_none() {
                submitted = Some(Instant::now());
            }
            log.push_str(&line);
            log.push('\n');
        }
        match child.try_wait() {
            Ok(Some(_)) => break None,
            Ok(None) => {}
            Err(e) => {
                log.push_str(&format!("[parent] wait: {e}\n"));
                break None;
            }
        }
        let over = match submitted {
            Some(t) => (t.elapsed().as_secs_f64() > timeout).then_some("timeout"),
            None => (started.elapsed().as_secs_f64() > setup).then_some("setup_timeout"),
        };
        if let Some(why) = over {
            let _ = child.kill();
            let _ = child.wait();
            break Some(why);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let after_submit_s = submitted.map(|t| t.elapsed().as_secs_f64());
    std::thread::sleep(Duration::from_millis(50));
    while let Ok(line) = rx.try_recv() {
        log.push_str(&line);
        log.push('\n');
    }
    drop(job);
    let result = read_result(&out.join("result.txt"));
    let status = match status {
        Some(why) => why.to_string(),
        None => result
            .iter()
            .find(|(k, _)| k == "status")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "crashed".into()),
    };
    let _ = std::fs::write(out.join("child.log"), &log);
    Outcome {
        status,
        result,
        after_submit_s,
    }
}

pub fn read_result(p: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            l.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

/// The child side: `child --spec <file> --out <dir> --adapter warp|hardware --groups x,y,z
/// --dxil <hash16> [--env f]... [--set N=V]...`. The settings come composed by the parent.
pub fn main(args: Vec<String>) {
    let mut it = args.into_iter();
    let (mut spec, mut out, mut adapter, mut groups, mut want) =
        (None, None, String::from("warp"), [1u32; 3], None);
    let mut settings = crate::settings::Settings::default();
    while let Some(a) = it.next() {
        let mut v = || it.next().expect("a value");
        match a.as_str() {
            "--spec" => spec = Some(PathBuf::from(v())),
            "--out" => out = Some(PathBuf::from(v())),
            "--adapter" => adapter = v(),
            "--groups" => {
                let g: Vec<u32> = v()
                    .split(',')
                    .map(|x| x.parse().expect("a group count"))
                    .collect();
                groups = [g[0], g[1], g[2]];
            }
            "--dxil" => want = Some(v()),
            "--env" => settings.files.push(PathBuf::from(v())),
            "--set" => settings.sets.extend(crate::settings::parse_line(&v())),
            other => panic!("child: {other}?"),
        }
    }
    let hardware = adapter == "hardware";
    restrict_self(hardware);
    let out = out.expect("--out");
    let _ = std::fs::create_dir_all(&out);
    let write = |status: &str, extra: &[(&str, String)]| {
        let mut t = format!(
            "status={status}\nadapter={adapter}\ngroups={},{},{}\n",
            groups[0], groups[1], groups[2]
        );
        for (k, v) in extra {
            t.push_str(&format!("{k}={v}\n"));
        }
        let _ = std::fs::write(out.join("result.txt"), t);
    };
    if let Err(e) = settings.apply() {
        write("error", &[("error", e)]);
        return;
    }
    // The hardware ladder's rule: never on the GPU without an explicit loop limit, and that limit
    // must be the one the translator uses (the `diagnostics` feature reads it on Windows).
    let limit = baremetal_shader::emit::loop_limit();
    if hardware {
        let asked = std::env::var("BAREMETAL_SHADER_LOOP_LIMIT")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok());
        if asked != Some(limit) {
            return write(
                "error",
                &[(
                    "error",
                    format!(
                        "refused: a hardware run needs BAREMETAL_SHADER_LOOP_LIMIT set (asked {asked:?}, translator {limit})"
                    ),
                )],
            );
        }
    }
    let spec_path = spec.expect("--spec");
    let spec = match crate::spec::load(&spec_path) {
        Ok(s) => s,
        Err(e) => return write("error", &[("error", e)]),
    };
    let corpus = spec
        .corpus
        .clone()
        .unwrap_or_else(|| crate::corpus::DEFAULT_CORPUS.into());
    let (_, container) = match crate::corpus::load(Path::new(&corpus), &spec.shader) {
        Ok(c) => c,
        Err(e) => return write("error", &[("error", e)]),
    };
    let shader = match crate::translate::translate(&container) {
        Ok(s) => s,
        Err(e) => return write("error", &[("error", format!("translation refused: {e}"))]),
    };
    let got = blake3::hash(&shader.dxil).to_hex()[..16].to_string();
    if want.as_deref().is_some_and(|w| w != got) {
        return write(
            "error",
            &[(
                "error",
                format!("DXIL {got} differs from the parent's {}", want.unwrap()),
            )],
        );
    }
    let native = crate::translate::native(&container).ok();
    match crate::d3d::replay(&shader, native.as_ref(), &spec, groups, hardware, &out) {
        Ok(r) => {
            let mut extra = vec![("dxil", got), ("loop_limit", limit.to_string())];
            extra.extend(r.fields);
            write(&r.status, &extra);
        }
        Err(e) => write("error", &[("error", e)]),
    }
}
