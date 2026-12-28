//! ZX Spectrum Next developer loop: watches a project folder using `notify`, rebuilds with
//! `sjasmplus` or `asm198x` on file change (with debounce), and emits hot-load `.nex` events
//! directly to Speccy's embedded `jnext` core.

use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NextAssembler {
    Auto,
    SjAsmPlus,
    Asm198x,
}

impl NextAssembler {
    pub fn label(self) -> &'static str {
        match self {
            NextAssembler::Auto => "Auto (sjasmplus / asm198x)",
            NextAssembler::SjAsmPlus => "sjasmplus",
            NextAssembler::Asm198x => "asm198x",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NextDevConfig {
    pub project_dir: String,
    pub entry_file: String,
    pub output_nex: String,
    pub assembler: NextAssembler,
    pub assembler_path: String,
    pub extra_args: String,
}

impl Default for NextDevConfig {
    fn default() -> Self {
        Self {
            project_dir: String::new(),
            entry_file: String::new(),
            output_nex: String::new(),
            assembler: NextAssembler::Auto,
            assembler_path: String::new(),
            extra_args: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum NextDevEvent {
    Watching(String),
    BuildStarted {
        build_num: u64,
        trigger: String,
    },
    BuildSucceeded {
        build_num: u64,
        nex_path: PathBuf,
        duration_ms: u64,
        log: String,
    },
    BuildFailed {
        build_num: u64,
        duration_ms: u64,
        log: String,
    },
    WatcherError(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextDevStatus {
    Idle,
    Watching,
    Building,
    Ok,
    Error,
}

pub struct NextDevLoop {
    pub status: NextDevStatus,
    pub build_count: u64,
    pub last_duration_ms: u64,
    pub last_nex_path: Option<PathBuf>,
    pub log_lines: String,
    stop_flag: Option<Arc<AtomicBool>>,
    rx: Option<mpsc::Receiver<NextDevEvent>>,
    manual_tx: Option<mpsc::Sender<String>>,
    /// Keep watcher alive on the coordinator handle
    _watcher: Option<RecommendedWatcher>,
}

impl NextDevLoop {
    pub fn new() -> Self {
        Self {
            status: NextDevStatus::Idle,
            build_count: 0,
            last_duration_ms: 0,
            last_nex_path: None,
            log_lines: String::new(),
            stop_flag: None,
            rx: None,
            manual_tx: None,
            _watcher: None,
        }
    }

    pub fn is_watching(&self) -> bool {
        self.stop_flag
            .as_ref()
            .map_or(false, |f| !f.load(Ordering::Relaxed))
            && self._watcher.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(ref flag) = self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
        self._watcher = None;
        self.manual_tx = None;
        self.stop_flag = None;
        self.status = NextDevStatus::Idle;
    }

    /// Starts watching `cfg.project_dir` recursively using `notify` and runs an initial build.
    pub fn start_watching(&mut self, cfg: NextDevConfig) -> Result<(), String> {
        self.stop();

        let dir = PathBuf::from(cfg.project_dir.trim());
        if !dir.is_dir() {
            return Err(format!(
                "Project directory does not exist: {}",
                dir.display()
            ));
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let (ev_tx, ev_rx) = mpsc::channel::<NextDevEvent>();
        let (trig_tx, trig_rx) = mpsc::channel::<String>();

        let watch_tx = trig_tx.clone();
        let watch_ev_tx = ev_tx.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| match res {
                Ok(event) => {
                    if is_relevant_source_event(&event) {
                        let label = event
                            .paths
                            .first()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "source file".to_string());
                        let _ = watch_tx.send(label);
                    }
                }
                Err(e) => {
                    let _ = watch_ev_tx.send(NextDevEvent::WatcherError(e.to_string()));
                }
            },
            Config::default(),
        )
        .map_err(|e| format!("Failed to initialize file watcher: {e}"))?;

        watcher
            .watch(&dir, RecursiveMode::Recursive)
            .map_err(|e| format!("Failed to watch {}: {e}", dir.display()))?;

        let t_stop = stop_flag.clone();
        let t_cfg = cfg.clone();
        let t_ev = ev_tx.clone();
        std::thread::spawn(move || {
            let mut build_num = 0u64;
            let _ = t_ev.send(NextDevEvent::Watching(t_cfg.project_dir.clone()));

            while !t_stop.load(Ordering::Relaxed) {
                let first_trigger = match trig_rx.recv_timeout(Duration::from_millis(150)) {
                    Ok(t) => t,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };

                // Debounce rapid bursts of editor save events (240 ms)
                let debounce_until = Instant::now() + Duration::from_millis(240);
                let mut latest_trigger = first_trigger;
                while Instant::now() < debounce_until {
                    let rem = debounce_until.saturating_duration_since(Instant::now());
                    match trig_rx.recv_timeout(rem) {
                        Ok(t) => latest_trigger = t,
                        Err(_) => break,
                    }
                }
                if t_stop.load(Ordering::Relaxed) {
                    break;
                }

                build_num += 1;
                let _ = t_ev.send(NextDevEvent::BuildStarted {
                    build_num,
                    trigger: latest_trigger,
                });

                let t0 = Instant::now();
                match run_next_build(&t_cfg) {
                    Ok((nex_path, log)) => {
                        let _ = t_ev.send(NextDevEvent::BuildSucceeded {
                            build_num,
                            nex_path,
                            duration_ms: t0.elapsed().as_millis() as u64,
                            log,
                        });
                    }
                    Err(log) => {
                        let _ = t_ev.send(NextDevEvent::BuildFailed {
                            build_num,
                            duration_ms: t0.elapsed().as_millis() as u64,
                            log,
                        });
                    }
                }
            }
        });

        self.stop_flag = Some(stop_flag);
        self.rx = Some(ev_rx);
        self.manual_tx = Some(trig_tx);
        self._watcher = Some(watcher);
        self.status = NextDevStatus::Watching;
        Ok(())
    }

    /// Triggers an immediate one-shot build (works both while watching and standalone).
    pub fn trigger_build_now(&mut self, cfg: NextDevConfig) {
        if let Some(ref tx) = self.manual_tx {
            let _ = tx.send("manual rebuild".to_string());
            return;
        }
        let (ev_tx, ev_rx) = mpsc::channel();
        self.rx = Some(ev_rx);
        self.status = NextDevStatus::Building;
        let next_num = self.build_count + 1;
        std::thread::spawn(move || {
            let _ = ev_tx.send(NextDevEvent::BuildStarted {
                build_num: next_num,
                trigger: "manual rebuild".to_string(),
            });
            let t0 = Instant::now();
            match run_next_build(&cfg) {
                Ok((nex_path, log)) => {
                    let _ = ev_tx.send(NextDevEvent::BuildSucceeded {
                        build_num: next_num,
                        nex_path,
                        duration_ms: t0.elapsed().as_millis() as u64,
                        log,
                    });
                }
                Err(log) => {
                    let _ = ev_tx.send(NextDevEvent::BuildFailed {
                        build_num: next_num,
                        duration_ms: t0.elapsed().as_millis() as u64,
                        log,
                    });
                }
            }
        });
    }

    /// Polls pending background build events; returns `Some(nex_path)` whenever a new `.nex` is ready to hot-load!
    pub fn poll(&mut self) -> Vec<NextDevEvent> {
        let mut out = Vec::new();
        let Some(ref rx) = self.rx else {
            return out;
        };
        while let Ok(ev) = rx.try_recv() {
            match &ev {
                NextDevEvent::Watching(dir) => {
                    self.status = NextDevStatus::Watching;
                    self.log_lines = format!("Watching {dir} for source changes…\n");
                }
                NextDevEvent::BuildStarted { build_num, trigger } => {
                    self.status = NextDevStatus::Building;
                    self.build_count = *build_num;
                    self.log_lines =
                        format!("=== Build #{build_num} triggered by {trigger} ===\n");
                }
                NextDevEvent::BuildSucceeded {
                    build_num,
                    nex_path,
                    duration_ms,
                    log,
                } => {
                    self.status = NextDevStatus::Ok;
                    self.build_count = *build_num;
                    self.last_duration_ms = *duration_ms;
                    self.last_nex_path = Some(nex_path.clone());
                    self.log_lines = format!(
                        "{log}\n[OK] Build #{build_num} ready in {duration_ms} ms -> {}",
                        nex_path.display()
                    );
                }
                NextDevEvent::BuildFailed {
                    build_num,
                    duration_ms,
                    log,
                } => {
                    self.status = NextDevStatus::Error;
                    self.build_count = *build_num;
                    self.last_duration_ms = *duration_ms;
                    self.log_lines =
                        format!("{log}\n[FAIL] Build #{build_num} failed ({duration_ms} ms)");
                }
                NextDevEvent::WatcherError(e) => {
                    self.status = NextDevStatus::Error;
                    self.log_lines.push_str(&format!("\n[Watcher Error] {e}\n"));
                }
            }
            out.push(ev);
        }
        out
    }
}

impl Drop for NextDevLoop {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Filters `notify` events to source/asset edits while ignoring build outputs (`.nex`, `.lst`, `.sym`, `.git`).
pub fn is_relevant_source_event(event: &Event) -> bool {
    let kind_ok = matches!(
        event.kind,
        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
    );
    if !kind_ok {
        return false;
    }
    event.paths.iter().any(|p| is_watched_source_path(p))
}

pub fn is_watched_source_path(path: &Path) -> bool {
    for comp in path.components() {
        let s = comp.as_os_str().to_string_lossy();
        if s.eq_ignore_ascii_case(".git")
            || s.eq_ignore_ascii_case("target")
            || s.eq_ignore_ascii_case("build")
            || s.starts_with('.')
        {
            return false;
        }
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let e = ext.to_ascii_lowercase();
    matches!(
        e.as_str(),
        "asm" | "s" | "z80" | "inc" | "mac" | "i" | "c" | "h" | "bas" | "bin" | "spr" | "pal"
            | "tile" | "map" | "txt"
    )
}

/// Resolves the assembler executable (`sjasmplus` or `asm198x`) and detected kind.
pub fn resolve_assembler(cfg: &NextDevConfig) -> Result<(NextAssembler, String), String> {
    let custom = cfg.assembler_path.trim();
    if !custom.is_empty() {
        let kind = if cfg.assembler == NextAssembler::Auto {
            if custom.to_ascii_lowercase().contains("asm198x") {
                NextAssembler::Asm198x
            } else {
                NextAssembler::SjAsmPlus
            }
        } else {
            cfg.assembler
        };
        return Ok((kind, custom.to_string()));
    }

    let candidates: &[NextAssembler] = match cfg.assembler {
        NextAssembler::Auto => &[NextAssembler::SjAsmPlus, NextAssembler::Asm198x],
        NextAssembler::SjAsmPlus => &[NextAssembler::SjAsmPlus],
        NextAssembler::Asm198x => &[NextAssembler::Asm198x],
    };

    for &cand in candidates {
        let bin = match cand {
            NextAssembler::SjAsmPlus | NextAssembler::Auto => "sjasmplus",
            NextAssembler::Asm198x => "asm198x",
        };
        if executable_on_path(bin) {
            return Ok((cand, bin.to_string()));
        }
    }

    Err(
        "No Next assembler found on PATH. Install `sjasmplus` (https://github.com/z00m128/sjasmplus) \
         or `asm198x`, or specify its full path in the Next Dev Loop panel."
            .to_string(),
    )
}

fn executable_on_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let direct = dir.join(name);
        if direct.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if dir.join(format!("{name}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

/// Locates the entry `.asm` file in `project_dir` (prefers configured `entry_file`, then `main.asm`, `src/main.asm`, or first `.asm`).
pub fn resolve_entry_file(project_dir: &Path, configured: &str) -> Result<PathBuf, String> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        let full = if p.is_absolute() {
            p
        } else {
            project_dir.join(p)
        };
        if full.is_file() {
            return Ok(full);
        }
        return Err(format!("Entry assembly file not found: {}", full.display()));
    }

    for guess in ["main.asm", "src/main.asm", "game.asm", "src/game.asm"] {
        let p = project_dir.join(guess);
        if p.is_file() {
            return Ok(p);
        }
    }

    if let Ok(entries) = fs::read_dir(project_dir) {
        let mut asms: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map_or(false, |e| e.eq_ignore_ascii_case("asm"))
            })
            .collect();
        asms.sort();
        if let Some(first) = asms.into_iter().next() {
            return Ok(first);
        }
    }

    Err(format!(
        "No entry .asm file found in {} (set Entry File explicitly).",
        project_dir.display()
    ))
}

/// Finds the output `.nex` file produced by the assembler (configured path or newest `.nex` in project).
pub fn find_output_nex(project_dir: &Path, configured: &str) -> Result<PathBuf, String> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        let full = if p.is_absolute() {
            p
        } else {
            project_dir.join(p)
        };
        if full.is_file() {
            return Ok(full);
        }
        return Err(format!(
            "Assembler succeeded, but expected output .nex was not found: {}",
            full.display()
        ));
    }

    let mut best: Option<(SystemTime, PathBuf)> = None;
    find_newest_nex_recursive(project_dir, 0, &mut best);
    best.map(|(_, p)| p).ok_or_else(|| {
        format!(
            "Assembler succeeded, but no .nex file was found inside {}. \
             Ensure your source uses SAVENEX or set Output .nex.",
            project_dir.display()
        )
    })
}

fn find_newest_nex_recursive(dir: &Path, depth: usize, best: &mut Option<(SystemTime, PathBuf)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') && !name.eq_ignore_ascii_case("target") {
                find_newest_nex_recursive(&p, depth + 1, best);
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map_or(false, |e| e.eq_ignore_ascii_case("nex"))
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if best.as_ref().map_or(true, |(t, _)| mtime > *t) {
                *best = Some((mtime, p));
            }
        }
    }
}

/// Runs `sjasmplus` or `asm198x` in `cfg.project_dir` and returns `(nex_path, combined_log)`.
pub fn run_next_build(cfg: &NextDevConfig) -> Result<(PathBuf, String), String> {
    let project_dir = PathBuf::from(cfg.project_dir.trim());
    if !project_dir.is_dir() {
        return Err(format!(
            "Project folder not found: {}",
            project_dir.display()
        ));
    }

    let (kind, bin) = resolve_assembler(cfg)?;
    let entry = resolve_entry_file(&project_dir, &cfg.entry_file)?;

    let mut cmd = Command::new(&bin);
    cmd.current_dir(&project_dir);

    for arg in cfg.extra_args.split_whitespace() {
        cmd.arg(arg);
    }

    match kind {
        NextAssembler::SjAsmPlus | NextAssembler::Auto => {
            if !cfg.extra_args.contains("--zxnext") {
                cmd.arg("--zxnext=cspect");
            }
            cmd.arg(&entry);
        }
        NextAssembler::Asm198x => {
            cmd.arg(&entry);
            let out_trim = cfg.output_nex.trim();
            if !out_trim.is_empty() && !cfg.extra_args.contains("-o") {
                cmd.arg("-o").arg(out_trim);
            }
        }
    }

    let cmd_preview = format!("$ {} {:?}", bin, cmd.get_args().collect::<Vec<_>>());
    let output = cmd
        .output()
        .map_err(|e| format!("{cmd_preview}\nFailed to launch assembler `{bin}`: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut combined = format!("{cmd_preview}\n");
    if !stdout.trim().is_empty() {
        combined.push_str(&stdout);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !stderr.trim().is_empty() {
        combined.push_str(&stderr);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }

    if !output.status.success() {
        return Err(format!(
            "{combined}Exit code: {:?}",
            output.status.code()
        ));
    }

    let nex_path = find_output_nex(&project_dir, &cfg.output_nex)?;
    Ok((nex_path, combined))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_path_filter_watches_asm_and_ignores_nex_and_git() {
        assert!(is_watched_source_path(Path::new("src/main.asm")));
        assert!(is_watched_source_path(Path::new("player.inc")));
        assert!(is_watched_source_path(Path::new("sprites.spr")));
        assert!(!is_watched_source_path(Path::new("game.nex")));
        assert!(!is_watched_source_path(Path::new("main.lst")));
        assert!(!is_watched_source_path(Path::new(".git/index")));
        assert!(!is_watched_source_path(Path::new("build/out.asm")));
    }

    #[test]
    fn resolves_entry_file_and_newest_nex_in_temp_project() {
        let tmp = std::env::temp_dir().join("speccy_next_dev_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("main.asm"), b"; test\n").unwrap();
        fs::write(tmp.join("demo.nex"), b"Next").unwrap();

        let entry = resolve_entry_file(&tmp, "").unwrap();
        assert_eq!(entry.file_name().unwrap(), "main.asm");
        let nex = find_output_nex(&tmp, "").unwrap();
        assert_eq!(nex.file_name().unwrap(), "demo.nex");

        let _ = fs::remove_dir_all(&tmp);
    }
}
