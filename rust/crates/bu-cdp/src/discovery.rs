//! Headless flag, Chromium executable discovery, and unique user-data-dir helpers.

use std::{
    env, fs,
    fs::File,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};

pub(crate) fn headless_from_env() -> bool {
    match env::var("BROWSER_USE_HEADLESS") {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        ),
        Err(_) => true,
    }
}

/// Profile directory to reuse across runs, from `BROWSER_USE_USER_DATA_DIR`.
///
/// Unset means a throwaway profile (deleted on close), so logins never survive.
/// Point this at a stable directory to keep cookies: log in once with
/// `BROWSER_USE_HEADLESS=false`, and later headless runs start authenticated.
pub(crate) fn user_data_dir_from_env() -> Option<PathBuf> {
    parse_user_data_dir(env::var("BROWSER_USE_USER_DATA_DIR").ok())
}

/// DevTools endpoint of an already-running Chromium, from `BROWSER_USE_CDP_URL`.
///
/// When set, attach to that browser instead of launching one — it keeps whatever
/// profile and logins it already has. Takes precedence over the profile dir.
pub(crate) fn cdp_url_from_env() -> Option<String> {
    parse_cdp_url(env::var("BROWSER_USE_CDP_URL").ok())
}

/// Split from the env read so it is testable without mutating process globals.
fn parse_user_data_dir(raw: Option<String>) -> Option<PathBuf> {
    let raw = raw?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(expand_tilde(trimmed))
}

fn parse_cdp_url(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Expands a leading `~/`. MCP servers are configured with JSON env blocks, which
/// no shell ever expands, so a literal `~/...` would otherwise create a directory
/// named `~` in the cwd.
pub(crate) fn expand_tilde(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => match env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(path),
        },
        None => PathBuf::from(path),
    }
}

pub(crate) fn chromium_path_from_env() -> Option<PathBuf> {
    [
        "PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH",
        "PLAYWRIGHT_CHROME_EXECUTABLE_PATH",
        "CHROMIUM_PATH",
        "CHROME",
    ]
    .into_iter()
    .filter_map(|key| env::var_os(key).map(PathBuf::from))
    .find(|path| path.is_file())
}

pub(crate) fn find_playwright_chromium() -> Option<PathBuf> {
    for root in playwright_roots() {
        if let Some(path) = chromium_candidates(&root)
            .into_iter()
            .find(|path| path.is_file())
        {
            return Some(path);
        }
    }
    None
}

fn playwright_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Some(path) = env::var_os("PLAYWRIGHT_BROWSERS_PATH").map(PathBuf::from) {
        roots.push(path);
    }

    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join(".cache").join("ms-playwright"));
        // Playwright's own default on macOS.
        roots.push(home.join("Library/Caches/ms-playwright"));
    }

    roots
}

fn chromium_candidates(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };

    // Full Chrome before any headless shell, then the highest revision, as a number.
    let mut installs: Vec<(bool, u32, PathBuf)> = entries
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let (kind, revision) = name.to_str()?.rsplit_once('-')?;
            let full = match kind {
                "chromium" => true,
                "chromium_headless_shell" => false,
                _ => return None,
            };
            Some((full, revision.parse().ok()?, entry.path()))
        })
        .collect();
    installs.sort_by(|a, b| b.cmp(a));

    installs
        .iter()
        .flat_map(|(_, _, install)| chromium_binaries_for_install(install))
        .collect()
}

/// Platform-specific Playwright Chromium binaries under one install folder. The names without an
/// architecture are those of older releases.
fn chromium_binaries_for_install(install: &Path) -> Vec<PathBuf> {
    let mac_app = "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
    let platforms = [
        ("linux64", "chrome", ""),
        ("linux-arm64", "chrome", ""),
        ("mac-arm64", mac_app, ""),
        ("mac-x64", mac_app, ""),
        ("mac", mac_app, ""),
        ("win64", "chrome.exe", ".exe"),
        ("win", "chrome.exe", ".exe"),
    ];
    platforms
        .iter()
        .flat_map(|(platform, chrome, exe)| {
            let shell = install.join(format!("chrome-headless-shell-{platform}"));
            [
                install.join(format!("chrome-{platform}")).join(chrome),
                shell.join(format!("chrome-headless-shell{exe}")),
            ]
        })
        .collect()
}

const SCRATCH_PREFIX: &str = "browser-use-rs-chromium-";
const LOCK_FILE: &str = ".bu-owner.lock";

/// Creates a throwaway profile dir, returning it plus the lock file that marks it
/// as in use. Also sweeps profiles left behind by dead sessions.
///
/// Deleting on `Drop` alone cannot work: chromiumoxide only sets `kill_on_drop`
/// and lets the runtime reap Chromium in the background, so the profile is still
/// held when `Drop` runs — and a SIGKILLed process never runs `Drop` at all.
/// Measured result was 24 stale profiles / 390 MB. The lock is the fix: the OS
/// drops it when the owning process dies however it dies, so any profile whose
/// lock we can take is provably abandoned.
pub(crate) fn unique_user_data_dir() -> Result<(PathBuf, File)> {
    let root = env::temp_dir();
    sweep_abandoned_user_data_dirs(&root);
    new_user_data_dir(&root)
}

fn new_user_data_dir(root: &Path) -> Result<(PathBuf, File)> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    let name = format!("{nanos}-{}", std::process::id());
    // Under a name that no sweep looks for until the lock is held: another server that starts at the
    // same moment would take the profile for an abandoned one.
    let new = root.join(format!("browser-use-rs-new-{name}"));
    fs::create_dir_all(&new)
        .with_context(|| format!("failed to create Chromium user data dir {}", new.display()))?;

    let lock = File::create(new.join(LOCK_FILE))
        .with_context(|| format!("failed to create profile lock in {}", new.display()))?;
    lock.try_lock()
        .with_context(|| format!("failed to lock profile dir {}", new.display()))?;
    let path = root.join(format!("{SCRATCH_PREFIX}{name}"));
    fs::rename(&new, &path)
        .with_context(|| format!("failed to name profile dir {}", path.display()))?;
    Ok((path, lock))
}

/// Removes scratch profiles whose owning process is gone. Skips any directory
/// whose lock is still held — that is a live session, possibly another agent's.
///
/// Also kills orphan Chromium processes still bound to those profiles. Profile
/// GC alone is not enough: after SIGKILL of `browser-use-rs`, Chromium can stay
/// up (reparented) holding the profile and dozens of FDs until manually reaped.
fn sweep_abandoned_user_data_dirs(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let is_scratch = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(SCRATCH_PREFIX));
        if !is_scratch || !path.is_dir() {
            continue;
        }
        let lock_path = path.join(LOCK_FILE);
        if lock_path.exists() {
            // Openable AND lockable means nobody owns it any more.
            match File::open(&lock_path).map(|file| file.try_lock().is_ok()) {
                Ok(true) => {}
                _ => continue,
            }
        }
        // Reap any Chromium still using this abandoned profile before rmdir. Without a lock
        // file (a build predating it) nothing proves that the owner is gone.
        if lock_path.exists() {
            kill_orphaned_chromium_for_profile(&path);
        }
        let _ = fs::remove_dir_all(&path);
    }
}

/// Best-effort kill of the Chromium processes a SIGKILLed MCP host left behind.
///
/// Matches this profile's whole `--user-data-dir=...` argument. The caller must have
/// verified that the profile is a scratch one of ours and that its owner lock is free.
fn kill_orphaned_chromium_for_profile(dir: &Path) {
    #[cfg(unix)]
    {
        let mut pattern = String::from("--user-data-dir=");
        for ch in dir.display().to_string().chars() {
            if r"\.[]()*+?{}|^$".contains(ch) {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        pattern.push_str("( |$)");
        // `--`, or pkill reads the pattern as an option of its own.
        let signal = |signal: &str| {
            std::process::Command::new("pkill")
                .args([signal, "-f", "--", &pattern])
                .output()
                .is_ok_and(|output| output.status.success())
        };
        // SIGTERM first so Chromium can flush; SIGKILL if it ignores us.
        if signal("-TERM") {
            std::thread::sleep(std::time::Duration::from_millis(200));
            signal("-KILL");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_options_honor_empty_and_false_headless_values() {
        let original = env::var_os("BROWSER_USE_HEADLESS");
        for (value, expected) in [
            ("", false),
            ("false", false),
            ("off", false),
            ("true", true),
        ] {
            env::set_var("BROWSER_USE_HEADLESS", value);
            let actual = crate::BrowserLaunchOptions::from_env().headless;
            match &original {
                Some(value) => env::set_var("BROWSER_USE_HEADLESS", value),
                None => env::remove_var("BROWSER_USE_HEADLESS"),
            }
            assert_eq!(actual, expected, "BROWSER_USE_HEADLESS={value:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_sweep_ends_the_processes_of_abandoned_profiles_only() {
        use std::process::{Command, Stdio};

        let root = env::temp_dir().join(format!("bu-sweep+{}", std::process::id()));
        let profile = |name: &str| {
            let dir = root.join(format!("{SCRATCH_PREFIX}{name}"));
            fs::create_dir_all(&dir).expect("create profile");
            dir
        };
        let (dead, live, unknown) = (profile("1-2"), profile("1-23"), profile("9-9"));
        File::create(dead.join(LOCK_FILE)).expect("create lock");
        let held = File::create(live.join(LOCK_FILE)).expect("create lock");
        held.try_lock().expect("lock");
        // Stands in for Chromium: waits on its stdin.
        let mut browsers = [&dead, &live, &unknown].map(|dir| {
            Command::new("sh")
                .args(["-c", "read line", "sh"])
                .arg(format!("--user-data-dir={}", dir.display()))
                .arg("--headless")
                .stdin(Stdio::piped())
                .spawn()
                .expect("start sh")
        });

        sweep_abandoned_user_data_dirs(&root);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let ended = browsers
            .each_mut()
            .map(|child| child.try_wait().expect("wait").is_some());
        for child in &mut browsers {
            let _ = child.kill();
            let _ = child.wait();
        }
        let left = [&dead, &live].map(|dir| dir.exists());
        fs::remove_dir_all(&root).expect("clean up");
        assert_eq!(ended, [true, false, false]);
        assert_eq!(left, [false, true]);
    }

    #[test]
    fn a_profile_being_made_survives_the_sweep_of_another_server() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = env::temp_dir().join(format!("bu-new-{}", std::process::id()));
        fs::create_dir_all(&root).expect("create root");
        let done = AtomicBool::new(false);
        let made: Vec<_> = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    sweep_abandoned_user_data_dirs(&root);
                }
            });
            let made = (0..500).map(|_| {
                let (path, _lock) =
                    new_user_data_dir(&root).map_err(|error| format!("{error:#}"))?;
                let kept = path.join(LOCK_FILE).exists();
                let _ = fs::remove_dir_all(path);
                Ok::<_, String>(kept)
            });
            let made = made.collect();
            done.store(true, Ordering::Relaxed);
            made
        });
        fs::remove_dir_all(&root).expect("clean up");
        let lost: Vec<_> = made.iter().filter(|made| **made != Ok(true)).collect();
        assert!(
            lost.is_empty(),
            "{} of {}: {:?}",
            lost.len(),
            made.len(),
            lost[0]
        );
    }

    #[test]
    fn blank_and_unset_env_values_mean_no_override() {
        // A user who clears the value in their MCP config expects the default
        // (throwaway profile / launch our own browser), not a path named "".
        assert_eq!(parse_user_data_dir(None), None);
        assert_eq!(parse_user_data_dir(Some("   ".to_owned())), None);
        assert_eq!(parse_cdp_url(None), None);
        assert_eq!(parse_cdp_url(Some(String::new())), None);
    }

    #[test]
    fn values_are_trimmed_and_tilde_is_expanded() {
        // MCP env blocks are JSON: no shell expands `~`, so we must.
        let home = env::var("HOME").expect("HOME set in tests");
        assert_eq!(
            parse_user_data_dir(Some("~/profiles/work ".to_owned())),
            Some(PathBuf::from(&home).join("profiles/work"))
        );
        // A bare `~` (no slash) is a legitimate relative name; leave it alone.
        assert_eq!(
            parse_user_data_dir(Some("~".to_owned())),
            Some(PathBuf::from("~"))
        );
        assert_eq!(
            parse_user_data_dir(Some("/tmp/p".to_owned())),
            Some(PathBuf::from("/tmp/p"))
        );
        assert_eq!(
            parse_cdp_url(Some("  http://127.0.0.1:9222 ".to_owned())),
            Some("http://127.0.0.1:9222".to_owned())
        );
    }

    /// The folders are those of Playwright's own registry, build 1260.
    #[test]
    fn playwright_candidates_include_every_platforms_layout() {
        let bins = chromium_binaries_for_install(Path::new("/install"));
        let app = "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
        for (platform, chrome) in [
            ("linux64", "chrome"),
            ("linux-arm64", "chrome"),
            ("mac-arm64", app),
            ("mac-x64", app),
            ("win64", "chrome.exe"),
        ] {
            let exe = if platform == "win64" { ".exe" } else { "" };
            let shell = format!("chrome-headless-shell-{platform}/chrome-headless-shell{exe}");
            for binary in [format!("chrome-{platform}/{chrome}"), shell] {
                let binary = Path::new("/install").join(binary);
                assert!(bins.contains(&binary), "{binary:?}");
            }
        }
    }

    #[test]
    fn playwright_installs_are_found_where_it_puts_them_on_linux_and_macos() {
        let home = PathBuf::from(env::var("HOME").expect("HOME set in tests"));
        let roots = playwright_roots();
        for folder in [".cache/ms-playwright", "Library/Caches/ms-playwright"] {
            assert!(roots.contains(&home.join(folder)), "{folder}: {roots:?}");
        }
    }

    #[test]
    fn the_newest_full_chrome_wins_and_a_headless_shell_is_the_last_resort() {
        let root = env::temp_dir().join(format!("bu-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let install = |folder: &str, binary: &str| {
            let path = root.join(folder).join(binary);
            fs::create_dir_all(path.parent().expect("has a parent")).expect("create install");
            fs::write(&path, "").expect("create binary");
            path
        };
        let shell = "chrome-headless-shell-linux64/chrome-headless-shell";
        install("chromium_headless_shell-999", shell);
        let newest_shell = install("chromium_headless_shell-1255", shell);
        let older = install("chromium-999", "chrome-linux64/chrome");
        let newest = install("chromium-1254", "chrome-linux64/chrome");
        fs::create_dir_all(root.join("chromium-1300")).expect("a deleted build leaves its folder");

        let mut found = Vec::new();
        for installed in [&newest, &older, &newest_shell] {
            let first = chromium_candidates(&root)
                .into_iter()
                .find(|path| path.is_file());
            found.push(first);
            fs::remove_file(installed).expect("uninstall");
        }
        fs::remove_dir_all(&root).expect("clean up");
        assert_eq!(found, [Some(newest), Some(older), Some(newest_shell)]);
    }
}
