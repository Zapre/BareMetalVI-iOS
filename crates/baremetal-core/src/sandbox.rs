//! What differs for a sandboxed app (iOS): where it may write, and where switches come from.
//!
//! An iOS app cannot be started with environment variables, has no useful working directory and
//! may write only inside its data container: `Documents` (kept, and visible to the user through
//! file sharing), `Library/Caches` (the system may empty it when storage runs low) and `tmp`.
//! The app bundle, where the executable and the lifted dylibs are, is read-only.
//!
//! The functions that name those folders return `None` off iOS, so callers keep their existing
//! defaults there. The switch file is plain text and works on every host, which is how it is
//! tested.

use std::path::{Path, PathBuf};

/// File name of the switch file in `Documents` on iOS.
pub const ENV_FILE: &str = "baremetal.env";
/// File name of the config file in `Documents` on iOS.
pub const CONFIG_FILE: &str = "baremetal.toml";

/// The app's data container (`$HOME`) on iOS; `None` on other systems.
pub fn container() -> Option<PathBuf> {
    if !cfg!(target_os = "ios") {
        return None;
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `Documents`: files the user put there (game data, the switch and config files) and what the
/// title saves.
pub fn documents() -> Option<PathBuf> {
    container().map(|c| c.join("Documents"))
}

/// `Library/Caches`: derived data that can be made again (shader and pipeline caches).
pub fn caches() -> Option<PathBuf> {
    container().map(|c| c.join("Library").join("Caches"))
}

/// The folders Metal leaves a `gpuarchiver-` folder in for every pipeline archive it writes, and never deletes:
/// `com.apple.gpuarchiver` in the user's cache folder, there under the bundle id if the app has one. In a sandboxed
/// app (`app_caches` given) it is in the app's own cache folder, without the id: 9,087 files, 2 GB, lay in
/// `Library/Caches/com.apple.gpuarchiver` of an iPhone (iOS 27.0) while only the folder with the id was cleaned.
/// Outside a sandbox the folder without the id is not named, since other programs write there too.
pub fn metal_scratch_dirs(user_cache: Option<PathBuf>, bundle: Option<&str>, app_caches: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for dir in [user_cache.map(|d| bundle.map_or(d.clone(), |id| d.join(id))), app_caches].into_iter().flatten() {
        let dir = dir.join("com.apple.gpuarchiver");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The folder the running executable is in. In an iOS app that is the bundle, where the lifted
/// dylibs are shipped (signed with the app, read-only).
pub fn executable_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// The `NAME=value` pairs of a switch file, in order.
///
/// One assignment per line. Blank lines and lines starting with `#` are skipped; a leading
/// `export ` is allowed, so a line can be pasted from a shell; a value in matching single or
/// double quotes has them removed, and nothing else is interpreted. Lines that are not an
/// assignment to a name of letters, digits and underscores are returned in the second list, for
/// the caller to report.
pub fn parse_env_file(text: &str) -> (Vec<(String, String)>, Vec<String>) {
    let (mut pairs, mut bad) = (Vec::new(), Vec::new());
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((name, value)) = line.split_once('=') else {
            bad.push(raw.to_owned());
            continue;
        };
        let name = name.trim_end();
        let valid = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            bad.push(raw.to_owned());
            continue;
        }
        let value = value.trim();
        let unquoted = ['"', '\'']
            .into_iter()
            .find_map(|q| value.strip_prefix(q)?.strip_suffix(q))
            .unwrap_or(value);
        pairs.push((name.to_owned(), unquoted.to_owned()));
    }
    (pairs, bad)
}

/// What [`apply_env_file`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EnvFileReport {
    /// Names set from the file.
    pub set: Vec<String>,
    /// Names left alone because the environment already had them.
    pub kept: Vec<String>,
    /// Lines that are not assignments.
    pub bad_lines: Vec<String>,
}

/// Puts the assignments of the switch file at `path` into the process environment, so that every
/// existing reader of a switch (all of them use the environment) sees them. A variable that is
/// already set keeps its value: what a debugger or a test passes wins over the file. A missing
/// file is not an error (`Ok(None)`).
///
/// # Safety
/// Changes the environment: call it first thing in `main`, before any other thread exists.
pub unsafe fn apply_env_file(path: &Path) -> std::io::Result<Option<EnvFileReport>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let (pairs, bad_lines) = parse_env_file(&text);
    let mut report = EnvFileReport {
        bad_lines,
        ..EnvFileReport::default()
    };
    for (name, value) in pairs {
        if std::env::var_os(&name).is_some() {
            report.kept.push(name);
        } else {
            // SAFETY: the caller guarantees no other thread reads the environment yet.
            unsafe { std::env::set_var(&name, &value) };
            report.set.push(name);
        }
    }
    Ok(Some(report))
}

/// [`apply_env_file`] of `Documents/baremetal.env` on iOS; does nothing elsewhere.
///
/// # Safety
/// As [`apply_env_file`].
pub unsafe fn apply_default_env_file() -> std::io::Result<Option<EnvFileReport>> {
    match documents() {
        // SAFETY: forwarded from the caller.
        Some(dir) => unsafe { apply_env_file(&dir.join(ENV_FILE)) },
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_file_is_assignments_comments_and_blank_lines() {
        let text = "# switches for the phone\n\
                    BAREMETAL_LOG=info\n\
                    \n\
                    export BAREMETAL_GAME_DIR = \"/var/mobile/Documents/game data\"\n\
                    BAREMETAL_MUTE='1'\n\
                    EMPTY=\n\
                    WITH_EQUALS=a=b\n\
                    not an assignment\n\
                    9LIVES=no\n\
                    =nothing\n";
        let (pairs, bad) = parse_env_file(text);
        let expected = [
            ("BAREMETAL_LOG", "info"),
            ("BAREMETAL_GAME_DIR", "/var/mobile/Documents/game data"),
            ("BAREMETAL_MUTE", "1"),
            ("EMPTY", ""),
            ("WITH_EQUALS", "a=b"),
        ];
        assert_eq!(
            pairs,
            expected.map(|(n, v)| (n.to_owned(), v.to_owned())).to_vec()
        );
        assert_eq!(bad, ["not an assignment", "9LIVES=no", "=nothing"]);
    }

    #[test]
    fn a_quote_that_is_not_closed_stays() {
        let (pairs, bad) = parse_env_file("A=\"open\nB='mixed\"\nC=\"\"\n");
        assert_eq!(
            pairs,
            [("A", "\"open"), ("B", "'mixed\""), ("C", "")]
                .map(|(n, v)| (n.to_owned(), v.to_owned()))
                .to_vec()
        );
        assert!(bad.is_empty());
    }

    #[test]
    fn the_environment_wins_over_the_file_and_a_missing_file_is_nothing() {
        let dir = std::env::temp_dir().join(format!("baremetal-env-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(ENV_FILE);
        // Names only this test uses, so no other test reads or writes them.
        const NEW: &str = "SANDBOX_TEST_ENV_FILE_NEW";
        const OLD: &str = "SANDBOX_TEST_ENV_FILE_OLD";
        std::fs::write(&path, format!("{NEW}=from file\n{OLD}=from file\nbroken line\n")).unwrap();
        // SAFETY: test names no other thread touches.
        unsafe { std::env::set_var(OLD, "from environment") };
        // SAFETY: as above.
        let report = unsafe { apply_env_file(&path) }.unwrap().unwrap();
        assert_eq!(report.set, [NEW]);
        assert_eq!(report.kept, [OLD]);
        assert_eq!(report.bad_lines, ["broken line"]);
        assert_eq!(std::env::var(NEW).unwrap(), "from file");
        assert_eq!(std::env::var(OLD).unwrap(), "from environment");
        // SAFETY: as above.
        assert_eq!(unsafe { apply_env_file(&dir.join("absent.env")) }.unwrap(), None);
        // SAFETY: as above.
        unsafe {
            std::env::remove_var(NEW);
            std::env::remove_var(OLD);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metals_folders_are_looked_for_with_the_id_and_in_the_apps_own_caches() {
        let dirs = |user: Option<&str>, id, app: Option<&str>| metal_scratch_dirs(user.map(PathBuf::from), id, app.map(PathBuf::from));
        let at = |p: &str| PathBuf::from(p).join("com.apple.gpuarchiver");
        // a Mac: only the program's own folder, never the one all programs without an id share
        assert_eq!(dirs(Some("/c"), Some("the.app"), None), [at("/c/the.app")]);
        assert_eq!(dirs(Some("/c"), None, None), [at("/c")]);
        // an iPhone: Metal leaves the id out, whatever the system's cache folder is there
        assert_eq!(dirs(Some("/c"), Some("the.app"), Some("/home/Library/Caches")), [at("/c/the.app"), at("/home/Library/Caches")]);
        assert_eq!(dirs(None, Some("the.app"), Some("/home/Library/Caches")), [at("/home/Library/Caches")]);
        // the same folder is not cleaned twice
        assert_eq!(dirs(Some("/home/Library/Caches"), None, Some("/home/Library/Caches")), [at("/home/Library/Caches")]);
    }

    #[test]
    fn the_container_folders_exist_only_on_ios() {
        if cfg!(target_os = "ios") {
            assert!(documents().is_some_and(|d| d.ends_with("Documents")));
            assert!(caches().is_some_and(|d| d.ends_with("Library/Caches")));
        } else {
            assert_eq!(container(), None);
            assert_eq!(documents(), None);
            assert_eq!(caches(), None);
        }
        assert!(executable_dir().is_some());
    }
}
