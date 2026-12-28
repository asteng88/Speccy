//! Settings & Dependency Manager backend for Speccy.
//!
//! Inspects live versions and install paths for Speccy's core dependencies (`ModernUI / ModernRust`,
//! `Rust / Cargo`, `sjasmplus`, `asm198x`, and the embedded `jnext` core), runs non-blocking
//! per-component or Update All jobs with streamed output logs, and handles Windows file locks
//! cleanly with a pointer to `scripts/update_deps.ps1`.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepStatus {
    Ready,
    Missing,
    Queued,
    Updating,
    Updated,
    UpToDate,
    Warning,
    Error,
}

impl DepStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Ready => "READY",
            Self::Missing => "MISSING",
            Self::Queued => "QUEUED",
            Self::Updating => "UPDATING",
            Self::Updated => "UPDATED",
            Self::UpToDate => "UP TO DATE",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DepComponent {
    pub id: String,
    pub name: String,
    pub status: DepStatus,
    pub version: String,
    pub install_path: String,
    pub detail: String,
    pub note: String,
    pub can_update: bool,
}

#[derive(Debug, Clone)]
pub enum DepUpdateEvent {
    Start { target: String },
    Log { line: String },
    TargetDone {
        target: String,
        status: DepStatus,
        note: String,
    },
    AllDone { refreshed: Vec<DepComponent> },
}

pub struct DependencyManager {
    pub components: Vec<DepComponent>,
    pub updating: bool,
    pub log_lines: Vec<String>,
    rx: Option<mpsc::Receiver<DepUpdateEvent>>,
}

impl DependencyManager {
    pub fn new() -> Self {
        Self {
            components: Vec::new(),
            updating: false,
            log_lines: Vec::new(),
            rx: None,
        }
    }

    pub fn refresh_now(&mut self) {
        self.components = inspect_all_dependencies();
    }

    pub fn ensure_inspected(&mut self) {
        if self.components.is_empty() {
            self.refresh_now();
        }
    }

    pub fn start_update(&mut self, targets: Vec<String>) {
        if self.updating || targets.is_empty() {
            return;
        }
        self.updating = true;
        self.log_lines.clear();
        for c in &mut self.components {
            if targets.iter().any(|t| t == "all" || t == &c.id) && c.can_update {
                c.status = DepStatus::Queued;
            }
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            run_update_targets(&targets, &tx);
            let refreshed = inspect_all_dependencies();
            let _ = tx.send(DepUpdateEvent::AllDone { refreshed });
        });
    }

    pub fn poll(&mut self) -> bool {
        let Some(ref rx) = self.rx else {
            return false;
        };
        let mut finished = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                DepUpdateEvent::Start { target } => {
                    if let Some(c) = self.components.iter_mut().find(|c| c.id == target) {
                        c.status = DepStatus::Updating;
                    }
                }
                DepUpdateEvent::Log { line } => {
                    self.log_lines.push(line);
                    if self.log_lines.len() > 400 {
                        self.log_lines.drain(0..50);
                    }
                }
                DepUpdateEvent::TargetDone {
                    target,
                    status,
                    note,
                } => {
                    if let Some(c) = self.components.iter_mut().find(|c| c.id == target) {
                        c.status = status;
                        c.note = note;
                    }
                }
                DepUpdateEvent::AllDone { refreshed } => {
                    // Preserve per-target final status/note from this run while refreshing version strings
                    for mut fresh in refreshed {
                        if let Some(prev) = self.components.iter().find(|c| c.id == fresh.id) {
                            if matches!(
                                prev.status,
                                DepStatus::Updated
                                    | DepStatus::UpToDate
                                    | DepStatus::Warning
                                    | DepStatus::Error
                            ) {
                                fresh.status = prev.status;
                                if !prev.note.is_empty() {
                                    fresh.note = prev.note.clone();
                                }
                            }
                        }
                        if let Some(slot) = self.components.iter_mut().find(|c| c.id == fresh.id) {
                            *slot = fresh;
                        } else {
                            self.components.push(fresh);
                        }
                    }
                    self.updating = false;
                    finished = true;
                }
            }
        }
        if finished {
            self.rx = None;
        }
        finished
    }
}

pub fn resolve_project_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() {
            return cwd;
        }
        if cwd.join("app").join("Cargo.toml").is_file() {
            return cwd.join("app");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").is_file() {
                return anc.to_path_buf();
            }
        }
    }
    PathBuf::from(".")
}

pub fn inspect_all_dependencies() -> Vec<DepComponent> {
    let root = resolve_project_root();
    let lock_path = root.join("Cargo.lock");
    let lock_text = fs::read_to_string(&lock_path).unwrap_or_default();

    let mut out = Vec::new();

    // 1. ModernUI / ModernRust (asteng88/ModernUI)
    let mr_rev = extract_modernrust_lock_info(&lock_text);
    out.push(DepComponent {
        id: "modernrust".to_string(),
        name: "ModernUI (ModernRust)".to_string(),
        status: DepStatus::Ready,
        version: mr_rev.unwrap_or_else(|| "0.1.0 (ModernUI)".to_string()),
        install_path: "github.com/asteng88/ModernUI.git".to_string(),
        detail: format!(
            "{} themes · {} Fluent Duotone SVG icons",
            modernrust::ThemePreset::ALL.len(),
            modernrust::Icon::ALL.len()
        ),
        note: "Unified Fluent theme & icon library".to_string(),
        can_update: lock_path.is_file(),
    });

    // 2. Rust & Cargo crates
    let rustc_ver = run_version_cmd("rustc", &["--version"]);
    let cargo_ver = run_version_cmd("cargo", &["--version"]);
    let (rust_status, rust_ver_str, rust_path) = match (&rustc_ver, find_on_path("cargo")) {
        (Some(rv), Some(cp)) => (DepStatus::Ready, rv.clone(), cp.display().to_string()),
        (Some(rv), None) => (DepStatus::Ready, rv.clone(), "PATH".to_string()),
        (None, _) => (
            DepStatus::Missing,
            "not found".to_string(),
            "Not on PATH".to_string(),
        ),
    };
    out.push(DepComponent {
        id: "cargo".to_string(),
        name: "Cargo Dependencies".to_string(),
        status: rust_status,
        version: rust_ver_str,
        install_path: rust_path,
        detail: cargo_ver.unwrap_or_else(|| "z80emu · reqwest · notify · egui 0.37".to_string()),
        note: "Runs cargo update for workspace crates".to_string(),
        can_update: rust_status == DepStatus::Ready && lock_path.is_file(),
    });

    // 3. sjasmplus (recommended ZX Spectrum Next Z80N assembler)
    let sj_path = find_on_path("sjasmplus").or_else(|| {
        let local = default_user_bin_dir().join(if cfg!(windows) {
            "sjasmplus.exe"
        } else {
            "sjasmplus"
        });
        if local.is_file() { Some(local) } else { None }
    });
    let sj_ver = sj_path.as_ref().and_then(|p| {
        run_version_cmd(&p.to_string_lossy(), &["--version"])
            .or_else(|| run_version_cmd("sjasmplus", &["--version"]))
    });
    out.push(DepComponent {
        id: "sjasmplus".to_string(),
        name: "sjasmplus (Next ASM)".to_string(),
        status: if sj_path.is_some() {
            DepStatus::Ready
        } else {
            DepStatus::Missing
        },
        version: sj_ver.unwrap_or_else(|| {
            if sj_path.is_some() {
                "installed".to_string()
            } else {
                "not installed".to_string()
            }
        }),
        install_path: sj_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| default_user_bin_dir().display().to_string()),
        detail: "Official Z80 / Z80N assembler with native SAVENEX".to_string(),
        note: "github.com/z00m128/sjasmplus (auto-updatable)".to_string(),
        can_update: cfg!(windows),
    });

    // 4. Embedded jnext core
    let jnext_dir = root.join("vendor").join("jnext");
    out.push(DepComponent {
        id: "jnext".to_string(),
        name: "jnext (ZX Next Core)".to_string(),
        status: DepStatus::Ready,
        version: "embedded C++ FFI".to_string(),
        install_path: if jnext_dir.is_dir() {
            jnext_dir.display().to_string()
        } else {
            "Statically linked".to_string()
        },
        detail: "TBBlue / Z80N / Layer 2 / TurboSound AY".to_string(),
        note: "Compiled into Speccy via build.rs".to_string(),
        can_update: false,
    });

    out
}

fn extract_modernrust_lock_info(lock_text: &str) -> Option<String> {
    let idx = lock_text.find("name = \"modernrust\"")?;
    let mut end = (idx + 350).min(lock_text.len());
    while end > idx && !lock_text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &lock_text[idx..end];
    let ver = slice
        .lines()
        .find(|l| l.trim().starts_with("version = "))
        .and_then(|l| l.split('"').nth(1))
        .unwrap_or("0.1.0");
    let rev = slice
        .lines()
        .find(|l| l.contains("ModernUI.git#") || l.contains("ModernRust.git#"))
        .and_then(|l| l.split('#').nth(1))
        .map(|h| h.trim_end_matches('"'))
        .map(|h| &h[..h.len().min(8)]);
    Some(match rev {
        Some(r) => format!("v{ver} ({r})"),
        None => format!("v{ver}"),
    })
}

fn default_user_bin_dir() -> PathBuf {
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        return PathBuf::from(home).join(".local").join("bin");
    }
    PathBuf::from(".")
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let p = dir.join(bin);
        if p.is_file() {
            return Some(p);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let pe = dir.join(format!("{bin}.{ext}"));
                if pe.is_file() {
                    return Some(pe);
                }
            }
        }
    }
    None
}

fn run_version_cmd(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let first = txt
        .lines()
        .find(|l| !l.trim().is_empty())
        .or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                None
            } else {
                None
            }
        });
    if let Some(line) = first {
        return Some(line.trim().chars().take(48).collect());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    err.lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(48).collect())
}

fn is_windows_lock_err(text: &str) -> bool {
    let l = text.to_ascii_lowercase();
    l.contains("os error 5")
        || l.contains("os error 32")
        || l.contains("access is denied")
        || l.contains("being used by another process")
        || l.contains("permissionerror")
}

fn run_update_targets(targets: &[String], tx: &mpsc::Sender<DepUpdateEvent>) {
    let root = resolve_project_root();
    let do_all = targets.iter().any(|t| t == "all");

    let plan: &[(&str, &str, &[&str])] = &[
        ("modernrust", "cargo", &["update", "-p", "modernrust"]),
        ("cargo", "cargo", &["update"]),
    ];

    for &(id, bin, args) in plan {
        if !do_all && !targets.iter().any(|t| t == id) {
            continue;
        }
        let _ = tx.send(DepUpdateEvent::Start {
            target: id.to_string(),
        });
        let _ = tx.send(DepUpdateEvent::Log {
            line: format!("> {bin} {}", args.join(" ")),
        });

        let res = Command::new(bin)
            .args(args)
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();

        match res {
            Ok(mut child) => {
                let mut combined = String::new();
                if let Some(stdout) = child.stdout.take() {
                    for line in BufReader::new(stdout).lines().flatten() {
                        combined.push_str(&line);
                        combined.push('\n');
                        let _ = tx.send(DepUpdateEvent::Log { line });
                    }
                }
                if let Some(stderr) = child.stderr.take() {
                    for line in BufReader::new(stderr).lines().flatten() {
                        combined.push_str(&line);
                        combined.push('\n');
                        let _ = tx.send(DepUpdateEvent::Log { line });
                    }
                }
                match child.wait() {
                    Ok(st) if st.success() => {
                        let changed = combined.contains("Updating") || combined.contains("Adding");
                        let _ = tx.send(DepUpdateEvent::TargetDone {
                            target: id.to_string(),
                            status: if changed {
                                DepStatus::Updated
                            } else {
                                DepStatus::UpToDate
                            },
                            note: if changed {
                                "Updated Cargo.lock (rebuild to apply)".to_string()
                            } else {
                                "Already up to date".to_string()
                            },
                        });
                    }
                    Ok(st) => {
                        let (status, note) = if is_windows_lock_err(&combined) {
                            (
                                DepStatus::Warning,
                                "File locked on Windows; close Speccy and run scripts/update_deps.ps1"
                                    .to_string(),
                            )
                        } else {
                            (
                                DepStatus::Error,
                                format!("Command exited with code {:?}", st.code()),
                            )
                        };
                        let _ = tx.send(DepUpdateEvent::TargetDone {
                            target: id.to_string(),
                            status,
                            note,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(DepUpdateEvent::TargetDone {
                            target: id.to_string(),
                            status: DepStatus::Error,
                            note: e.to_string(),
                        });
                    }
                }
            }
            Err(e) => {
                let msg = format!("Failed to start `{bin}`: {e}");
                let _ = tx.send(DepUpdateEvent::Log { line: msg.clone() });
                let _ = tx.send(DepUpdateEvent::TargetDone {
                    target: id.to_string(),
                    status: DepStatus::Error,
                    note: msg,
                });
            }
        }
    }

    // Install / update sjasmplus directly from official GitHub Releases (Windows x64)
    if cfg!(windows) && (do_all || targets.iter().any(|t| t == "sjasmplus")) {
        let _ = tx.send(DepUpdateEvent::Start {
            target: "sjasmplus".to_string(),
        });
        match update_sjasmplus_windows(tx) {
            Ok((status, note)) => {
                let _ = tx.send(DepUpdateEvent::TargetDone {
                    target: "sjasmplus".to_string(),
                    status,
                    note,
                });
            }
            Err(e) => {
                let _ = tx.send(DepUpdateEvent::Log { line: e.clone() });
                let status = if is_windows_lock_err(&e) {
                    DepStatus::Warning
                } else {
                    DepStatus::Error
                };
                let _ = tx.send(DepUpdateEvent::TargetDone {
                    target: "sjasmplus".to_string(),
                    status,
                    note: e,
                });
            }
        }
    }
}

fn update_sjasmplus_windows(tx: &mpsc::Sender<DepUpdateEvent>) -> Result<(DepStatus, String), String> {
    let _ = tx.send(DepUpdateEvent::Log {
        line: "> Checking latest z00m128/sjasmplus release on GitHub...".to_string(),
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent("Speccy-ZX-Emulator/1.0")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let rel: serde_json::Value = client
        .get("https://api.github.com/repos/z00m128/sjasmplus/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| format!("GitHub API error: {e}"))?
        .json()
        .map_err(|e| format!("Invalid GitHub JSON: {e}"))?;

    let tag = rel
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("latest")
        .to_string();
    let tag_num = tag.trim_start_matches('v');

    let dest_dir = default_user_bin_dir();
    let dest_exe = dest_dir.join("sjasmplus.exe");
    if dest_exe.is_file() {
        if let Some(cur) = run_version_cmd(&dest_exe.to_string_lossy(), &["--version"]) {
            if cur.contains(tag_num) {
                let _ = tx.send(DepUpdateEvent::Log {
                    line: format!("sjasmplus {tag} is already installed at {}", dest_exe.display()),
                });
                return Ok((DepStatus::UpToDate, format!("Already at {tag}")));
            }
        }
    }

    let asset_url = rel
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                let name = item.get("name")?.as_str()?;
                if name.ends_with(".win.zip") {
                    item.get("browser_download_url")?.as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| format!("No Windows .win.zip asset found for sjasmplus {tag}"))?;

    let _ = tx.send(DepUpdateEvent::Log {
        line: format!("> Downloading {asset_url}"),
    });
    let bytes = client
        .get(&asset_url)
        .send()
        .map_err(|e| format!("Download failed: {e}"))?
        .bytes()
        .map_err(|e| format!("Read failed: {e}"))?;

    let entries = crate::zxinfo::extract_zip_entries(&bytes)?;
    let (_, exe_bytes) = entries
        .into_iter()
        .find(|(name, _)| name.to_ascii_lowercase().ends_with("sjasmplus.exe"))
        .ok_or_else(|| "sjasmplus.exe not found inside release archive".to_string())?;

    fs::create_dir_all(&dest_dir).map_err(|e| format!("Create dir failed: {e}"))?;
    fs::write(&dest_exe, &exe_bytes).map_err(|e| format!("Write failed: {e}"))?;
    let ver = run_version_cmd(&dest_exe.to_string_lossy(), &["--version"])
        .unwrap_or_else(|| tag.clone());
    let _ = tx.send(DepUpdateEvent::Log {
        line: format!("Installed {ver} -> {}", dest_exe.display()),
    });
    Ok((DepStatus::Updated, format!("Installed {tag}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_modernrust_and_embedded_jnext() {
        let comps = inspect_all_dependencies();
        assert!(comps.iter().any(|c| c.id == "modernrust" && c.status == DepStatus::Ready));
        assert!(comps.iter().any(|c| c.id == "jnext" && c.status == DepStatus::Ready));
    }

    #[test]
    fn detects_windows_lock_errors() {
        assert!(is_windows_lock_err("Access is denied (os error 5)"));
        assert!(is_windows_lock_err("The process cannot access the file because it is being used by another process (os error 32)"));
        assert!(!is_windows_lock_err("Updating crates.io index"));
    }
}
