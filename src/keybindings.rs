//! ZXP Key Bindings archive loader, automatic initial-setup installer, and `.md` parser.
//!
//! Uses pure `.md` files stored in the app's `key_bindings/` folder (ported from
//! `E:\TZX Vault\ZXP key bindings`). On initial startup:
//! - If the configured/default `key_bindings/` folder already exists with `.md` data,
//!   it is used directly in-place with zero startup copy cost.
//! - If it does not exist yet, any bundled or legacy source folder is automatically
//!   installed (copying `.md` files in the background while serving live lookups right away).
//! - If no `.md` archive exists at all, lookups degrade cleanly to `None` with zero errors.

use crate::media::normalize_tzx_key;
use crate::vault::TapeEdition;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

pub const LEGACY_KEY_BINDINGS_SOURCE: &str = r"E:\TZX Vault\ZXP key bindings";

/// Optional automatic arrow/fire keyboard matrix mapping parsed from a game's `.md` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedArrowMap {
    pub left: Option<(usize, u8)>,
    pub right: Option<(usize, u8)>,
    pub up: Option<(usize, u8)>,
    pub down: Option<(usize, u8)>,
    pub fire: Option<(usize, u8)>,
}

impl DerivedArrowMap {
    pub fn has_any(&self) -> bool {
        self.left.is_some()
            || self.right.is_some()
            || self.up.is_some()
            || self.down.is_some()
            || self.fire.is_some()
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(k) = self.left {
            parts.push(format!("Left={}", zx_key_name(k)));
        }
        if let Some(k) = self.right {
            parts.push(format!("Right={}", zx_key_name(k)));
        }
        if let Some(k) = self.up {
            parts.push(format!("Up={}", zx_key_name(k)));
        }
        if let Some(k) = self.down {
            parts.push(format!("Down={}", zx_key_name(k)));
        }
        if let Some(k) = self.fire {
            parts.push(format!("Fire/Jump={}", zx_key_name(k)));
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone)]
pub struct GameKeyBindings {
    #[allow(dead_code)]
    pub title: String,
    pub zxdb_id: Option<u32>,
    pub genre: Option<String>,
    pub machine: Option<String>,
    pub max_players: Option<String>,
    pub source: Option<String>,
    pub start_keys: Vec<String>,
    pub play_controls: Vec<String>,
    pub joysticks: Vec<String>,
    pub derived_arrows: Option<DerivedArrowMap>,
    #[allow(dead_code)]
    pub md_path: PathBuf,
}

/// Locates the default persistent `key_bindings` folder alongside `media_cache` / `Cargo.toml` / `.exe`.
pub fn resolve_default_key_bindings_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() {
            return cwd.join("key_bindings");
        }
        if cwd.join("app").join("Cargo.toml").is_file() {
            return cwd.join("app").join("key_bindings");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").is_file() {
                return anc.join("key_bindings");
            }
        }
        if let Some(dir) = exe.parent() {
            return dir.join("key_bindings");
        }
    }
    PathBuf::from("key_bindings")
}

/// Fast O(1) check whether a directory already contains a ZXP `.md` key-bindings archive.
pub fn dir_has_key_bindings(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if dir.join("README.md").is_file()
        || dir.join("A").is_dir()
        || dir.join("J").is_dir()
        || dir.join("0..9").is_dir()
    {
        return true;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten().take(32) {
            if e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    false
}

/// Finds an available seed folder of `.md` key bindings to install on first setup.
fn find_seed_source(target: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("key_bindings"));
        }
    }
    candidates.push(resolve_default_key_bindings_dir());
    candidates.push(PathBuf::from(LEGACY_KEY_BINDINGS_SOURCE));

    for cand in candidates {
        if !cand
            .to_string_lossy()
            .eq_ignore_ascii_case(&target.to_string_lossy())
            && dir_has_key_bindings(&cand)
        {
            return Some(cand);
        }
    }
    None
}

fn copy_md_tree_recursive(src: &Path, dst: &Path, copied: &AtomicUsize) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    let _ = fs::create_dir_all(dst);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if ft.is_dir() {
            copy_md_tree_recursive(&src_path, &dst_path, copied);
        } else if src_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("md"))
            .unwrap_or(false)
        {
            if !dst_path.is_file() && fs::copy(&src_path, &dst_path).is_ok() {
                copied.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub struct KeyBindingsStore {
    pub target_dir: PathBuf,
    seed_fallback_dir: Option<PathBuf>,
    pub installing: Arc<AtomicBool>,
    pub installed_files: Arc<AtomicUsize>,
    cache: HashMap<String, Option<GameKeyBindings>>,
}

impl KeyBindingsStore {
    /// Opens an existing `.md` key-bindings folder directly, or automatically installs `.md` files
    /// into `configured_path` (in the background, while serving lookups immediately from the seed).
    pub fn open_or_install(configured_path: &str) -> Self {
        let target_dir = if configured_path.trim().is_empty() {
            resolve_default_key_bindings_dir()
        } else {
            PathBuf::from(configured_path.trim())
        };
        let installing = Arc::new(AtomicBool::new(false));
        let installed_files = Arc::new(AtomicUsize::new(0));
        let mut seed_fallback_dir = None;

        if !dir_has_key_bindings(&target_dir) {
            if let Some(seed) = find_seed_source(&target_dir) {
                seed_fallback_dir = Some(seed.clone());
                installing.store(true, Ordering::Relaxed);
                let dst = target_dir.clone();
                let flag = installing.clone();
                let counter = installed_files.clone();
                std::thread::spawn(move || {
                    copy_md_tree_recursive(&seed, &dst, &counter);
                    flag.store(false, Ordering::Relaxed);
                });
            }
        }

        Self {
            target_dir,
            seed_fallback_dir,
            installing,
            installed_files,
            cache: HashMap::with_capacity(128),
        }
    }

    pub fn is_available(&self) -> bool {
        dir_has_key_bindings(&self.target_dir)
            || self
                .seed_fallback_dir
                .as_deref()
                .map_or(false, dir_has_key_bindings)
    }

    /// Re-points the store to a new configured path (clearing cached parses).
    pub fn reconfigure(&mut self, configured_path: &str) {
        *self = Self::open_or_install(configured_path);
    }

    /// Looks up and caches parsed `.md` key bindings for a `.tzx` or `.nex` edition.
    pub fn lookup(&mut self, ed: &TapeEdition, game_title: &str) -> Option<&GameKeyBindings> {
        let cache_key = format!("{}|{}", normalize_tzx_key(&ed.rel_path), game_title);
        if !self.cache.contains_key(&cache_key) {
            let parsed = self
                .find_md_file(ed, game_title)
                .and_then(|p| fs::read_to_string(&p).ok().map(|text| parse_key_bindings_markdown(&text, &p)));
            self.cache.insert(cache_key.clone(), parsed);
        }
        self.cache.get(&cache_key).and_then(|o| o.as_ref())
    }

    fn find_md_file(&self, ed: &TapeEdition, game_title: &str) -> Option<PathBuf> {
        let mut roots: Vec<&Path> = Vec::with_capacity(2);
        if self.target_dir.is_dir() {
            roots.push(&self.target_dir);
        }
        if let Some(ref seed) = self.seed_fallback_dir {
            if seed.is_dir() {
                roots.push(seed);
            }
        }
        if roots.is_empty() {
            return None;
        }

        let rel_norm = normalize_tzx_key(&ed.rel_path);
        let rel_no_ext = strip_game_ext(&rel_norm);
        let file_stem = strip_game_ext(&ed.file_name);
        let title_clean = game_title.trim();

        let mut rel_candidates: Vec<String> = Vec::with_capacity(6);
        if !rel_no_ext.is_empty() && !ed.is_next {
            rel_candidates.push(format!("{rel_no_ext}.md"));
        }
        if !file_stem.is_empty() {
            let bucket = letter_bucket(file_stem);
            rel_candidates.push(format!("{bucket}/{file_stem}.md"));
        }
        if !title_clean.is_empty() {
            let bucket = letter_bucket(title_clean);
            rel_candidates.push(format!("{bucket}/{title_clean}.md"));
            rel_candidates.push(format!("Denied/Ultimate/{title_clean}.md"));
        }
        // Strip trailing parenthetical tag like "Jetpac (Ricochet)" -> "Jetpac"
        if let Some(paren_idx) = file_stem.find('(') {
            let trimmed = file_stem[..paren_idx].trim();
            if !trimmed.is_empty() {
                let bucket = letter_bucket(trimmed);
                rel_candidates.push(format!("{bucket}/{trimmed}.md"));
                rel_candidates.push(format!("Denied/Ultimate/{trimmed}.md"));
            }
        }

        for root in roots {
            for rel in &rel_candidates {
                let cand = root.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }
}

fn strip_game_ext(s: &str) -> &str {
    for ext in [".tzx", ".TZX", ".nex", ".NEX", ".tap", ".TAP"] {
        if let Some(stripped) = s.strip_suffix(ext) {
            return stripped;
        }
    }
    s
}

fn letter_bucket(name: &str) -> String {
    let trimmed = name.trim();
    if let Some(ch) = trimmed.chars().next() {
        if ch.is_ascii_alphabetic() {
            return ch.to_ascii_uppercase().to_string();
        }
    }
    "0..9".to_string()
}

/// Cleans verbose internal script annotations like `(Porter start script: 1:5,9:)` for UI readability.
fn clean_md_bullet(raw: &str) -> String {
    let s = raw.trim().trim_start_matches('-').trim();
    if let Some(idx) = s.find("(Porter start script:") {
        let before = s[..idx].trim();
        if !before.is_empty() {
            return before.to_string();
        }
    }
    s.to_string()
}

pub fn parse_key_bindings_markdown(md: &str, md_path: &Path) -> GameKeyBindings {
    let mut title = md_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .to_string();
    let mut zxdb_id = None;
    let mut genre = None;
    let mut machine = None;
    let mut max_players = None;
    let mut source = None;
    let mut start_keys = Vec::new();
    let mut play_controls = Vec::new();
    let mut joysticks = Vec::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Header,
        Start,
        Play,
        Joysticks,
        Other,
    }
    let mut sec = Section::Header;

    for raw_line in md.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(h1) = line.strip_prefix("# ") {
            let t = h1.trim();
            if !t.is_empty() {
                title = t.to_string();
            }
            sec = Section::Header;
            continue;
        }
        if let Some(h2) = line.strip_prefix("## ") {
            let low = h2.trim().to_ascii_lowercase();
            sec = if low.contains("start") {
                Section::Start
            } else if low.contains("play") {
                Section::Play
            } else if low.contains("joystick") || low.contains("control option") {
                Section::Joysticks
            } else {
                Section::Other
            };
            continue;
        }

        match sec {
            Section::Header => {
                if let Some(rest) = line.strip_prefix("- **ZXDB ID**:") {
                    let digits = rest.trim().trim_matches('`').trim();
                    zxdb_id = digits.parse::<u32>().ok();
                } else if let Some(rest) = line.strip_prefix("- **Genre**:") {
                    genre = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("- **Machine**:") {
                    machine = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("- **Max Players**:") {
                    max_players = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("- **Source**:") {
                    source = Some(rest.trim().to_string());
                }
            }
            Section::Start => {
                let item = clean_md_bullet(line);
                if !item.is_empty()
                    && !item.starts_with("Porter start script:")
                    && !start_keys.iter().any(|x| x == &item)
                {
                    start_keys.push(item);
                }
            }
            Section::Play => {
                let item = clean_md_bullet(line);
                if !item.is_empty() && !play_controls.iter().any(|x| x == &item) {
                    play_controls.push(item);
                }
            }
            Section::Joysticks => {
                let item = clean_md_bullet(line);
                if !item.is_empty() && !joysticks.iter().any(|x| x == &item) {
                    joysticks.push(item);
                }
            }
            Section::Other => {}
        }
    }

    let derived_arrows = derive_directional_keys(&play_controls);

    GameKeyBindings {
        title,
        zxdb_id,
        genre,
        machine,
        max_players,
        source,
        start_keys,
        play_controls,
        joysticks,
        derived_arrows,
        md_path: md_path.to_path_buf(),
    }
}

/// Maps a canonical ZX Spectrum key token to its `(row, bit)` in the 8×5 keyboard matrix.
pub fn parse_zx_key_token(token: &str) -> Option<(usize, u8)> {
    let cleaned = token
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != ' ')
        .to_ascii_uppercase();
    match cleaned.as_str() {
        "CAPS" | "CAPS SHIFT" | "CAPSSHIFT" | "CS" | "SHIFT" => Some((0, 0)),
        "Z" => Some((0, 1)),
        "X" => Some((0, 2)),
        "C" => Some((0, 3)),
        "V" => Some((0, 4)),
        "A" => Some((1, 0)),
        "S" => Some((1, 1)),
        "D" => Some((1, 2)),
        "F" => Some((1, 3)),
        "G" => Some((1, 4)),
        "Q" => Some((2, 0)),
        "W" => Some((2, 1)),
        "E" => Some((2, 2)),
        "R" => Some((2, 3)),
        "T" => Some((2, 4)),
        "1" => Some((3, 0)),
        "2" => Some((3, 1)),
        "3" => Some((3, 2)),
        "4" => Some((3, 3)),
        "5" => Some((3, 4)),
        "0" => Some((4, 0)),
        "9" => Some((4, 1)),
        "8" => Some((4, 2)),
        "7" => Some((4, 3)),
        "6" => Some((4, 4)),
        "P" => Some((5, 0)),
        "O" => Some((5, 1)),
        "I" => Some((5, 2)),
        "U" => Some((5, 3)),
        "Y" => Some((5, 4)),
        "ENTER" | "RETURN" => Some((6, 0)),
        "L" => Some((6, 1)),
        "K" => Some((6, 2)),
        "J" => Some((6, 3)),
        "H" => Some((6, 4)),
        "SPACE" | "SPC" | "SPACEBAR" => Some((7, 0)),
        "SYM" | "SYMBOL" | "SYMBOL SHIFT" | "SS" => Some((7, 1)),
        "M" => Some((7, 2)),
        "N" => Some((7, 3)),
        "B" => Some((7, 4)),
        _ => None,
    }
}

pub fn zx_key_name(key: (usize, u8)) -> &'static str {
    match key {
        (0, 0) => "CAPS",
        (0, 1) => "Z",
        (0, 2) => "X",
        (0, 3) => "C",
        (0, 4) => "V",
        (1, 0) => "A",
        (1, 1) => "S",
        (1, 2) => "D",
        (1, 3) => "F",
        (1, 4) => "G",
        (2, 0) => "Q",
        (2, 1) => "W",
        (2, 2) => "E",
        (2, 3) => "R",
        (2, 4) => "T",
        (3, 0) => "1",
        (3, 1) => "2",
        (3, 2) => "3",
        (3, 3) => "4",
        (3, 4) => "5",
        (4, 0) => "0",
        (4, 1) => "9",
        (4, 2) => "8",
        (4, 3) => "7",
        (4, 4) => "6",
        (5, 0) => "P",
        (5, 1) => "O",
        (5, 2) => "I",
        (5, 3) => "U",
        (5, 4) => "Y",
        (6, 0) => "ENTER",
        (6, 1) => "L",
        (6, 2) => "K",
        (6, 3) => "J",
        (6, 4) => "H",
        (7, 0) => "SPACE",
        (7, 1) => "SYM",
        (7, 2) => "M",
        (7, 3) => "N",
        (7, 4) => "B",
        _ => "?",
    }
}

fn first_zx_key_in_phrase(phrase: &str) -> Option<(usize, u8)> {
    let p = phrase.trim();
    // Check two-word keys first ("CAPS SHIFT", "SYMBOL SHIFT")
    let upper = p.to_ascii_uppercase();
    if upper.starts_with("CAPS SHIFT") {
        return Some((0, 0));
    }
    if upper.starts_with("SYMBOL SHIFT") {
        return Some((7, 1));
    }
    // Check first token (before comma, slash, space, or paren)
    let first = p
        .split(|c: char| c == ',' || c == '/' || c == '(' || c.is_whitespace())
        .find(|t| !t.is_empty())?;
    parse_zx_key_token(first)
}

fn assign_action_key(map: &mut DerivedArrowMap, action_lower: &str, key: (usize, u8)) {
    let a = action_lower.trim();
    if map.left.is_none() && (a.contains("left") || a.contains("decelerate") || a.contains("brake")) {
        map.left = Some(key);
    } else if map.right.is_none() && (a.contains("right") || a.contains("accelerate")) {
        map.right = Some(key);
    } else if map.up.is_none()
        && (a == "up"
            || a.starts_with("up ")
            || a.contains("move up")
            || a.contains("thrust")
            || a.contains("climb")
            || a.contains("extra jump"))
    {
        map.up = Some(key);
    } else if map.down.is_none()
        && (a == "down"
            || a.starts_with("down ")
            || a.contains("move down")
            || a.contains("duck")
            || a.contains("crouch")
            || a.contains("descent"))
    {
        map.down = Some(key);
    } else if map.fire.is_none()
        && (a.contains("fire")
            || a.contains("jump")
            || a.contains("shoot")
            || a.contains("action")
            || a.contains("flap"))
    {
        map.fire = Some(key);
    }
}

/// Attempts to parse clear single-key directional controls from `## Keys to Play the Game` bullets.
fn derive_directional_keys(lines: &[String]) -> Option<DerivedArrowMap> {
    let mut map = DerivedArrowMap {
        left: None,
        right: None,
        up: None,
        down: None,
        fire: None,
    };

    for line in lines {
        let low = line.to_ascii_lowercase();
        // Skip joystick descriptions, generic menu instructions, or raw Porter summary lines
        if low.starts_with("porter verified")
            || low.contains("joystick")
            || low.contains("interface 2")
            || low.contains("user definable")
            || low.contains("redefinable")
        {
            continue;
        }

        // Pattern A: "Keyboard Controls: Q up, A down, O left, P right, CAPS fire"
        if let Some(rest) = line
            .strip_prefix("Keyboard Controls:")
            .or_else(|| line.strip_prefix("Controls:"))
        {
            for clause in rest.split([',', ';']) {
                let c = clause.trim();
                if c.is_empty() {
                    continue;
                }
                if let Some((k_part, a_part)) = c.split_once('=') {
                    if let Some(k) = first_zx_key_in_phrase(k_part) {
                        assign_action_key(&mut map, &a_part.to_ascii_lowercase(), k);
                    } else if let Some(k) = first_zx_key_in_phrase(a_part) {
                        assign_action_key(&mut map, &k_part.to_ascii_lowercase(), k);
                    }
                } else {
                    // "<KEY> <action>" (e.g. "Q up", "CAPS fire", "M right")
                    let mut parts = c.splitn(2, char::is_whitespace);
                    if let (Some(k_tok), Some(act)) = (parts.next(), parts.next()) {
                        if let Some(k) = parse_zx_key_token(k_tok) {
                            assign_action_key(&mut map, &act.to_ascii_lowercase(), k);
                        }
                    }
                }
            }
            continue;
        }

        // Pattern B: "Move Left: Q, E, T, U, or O" / "Up: Q" / "Jump: CAPS SHIFT to SPACE"
        if let Some((lhs, rhs)) = line.split_once(':') {
            let lhs_low = lhs.trim().to_ascii_lowercase();
            let rhs_trim = rhs.trim();
            if rhs_trim.to_ascii_lowercase().contains("bottom row") {
                // e.g. "Jump: Bottom row (CAPS SHIFT to SPACE)" -> map to SPACE
                if lhs_low.contains("jump") || lhs_low.contains("fire") {
                    if map.fire.is_none() {
                        map.fire = Some((7, 0));
                    }
                }
            } else if let Some(k) = first_zx_key_in_phrase(rhs_trim) {
                assign_action_key(&mut map, &lhs_low, k);
            }
        }
    }

    // Require at least 2 mapped axes (e.g. Left + Right) so we never apply an incomplete guess.
    let count = [map.left, map.right, map.up, map.down, map.fire]
        .iter()
        .filter(|x| x.is_some())
        .count();
    if count >= 2 && (map.left.is_some() || map.up.is_some()) {
        Some(map)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_horace_goes_skiing_md() {
        let md = r#"# Horace Goes Skiing

- **Tape File**: `H/Horace Goes Skiing.tzx`
- **Genre**: Arcade Game: Action
- **Machine**: ZX-Spectrum 16K
- **Max Players**: 1
- **Source**: Verified Porter & ZXDB Reference

## Keys to Start the Game
- Porter verified start: SPACE (Porter start script: 1:SPACE,9:)
- Press SPACE (or any key) to start (Porter start script: 100:SPACE,110:)

## Keys to Play the Game
- Up: Q
- Down: Z
- Left: I
- Right: P
- Pause: S
"#;
        let kb = parse_key_bindings_markdown(md, Path::new("H/Horace Goes Skiing.md"));
        assert_eq!(kb.genre.as_deref(), Some("Arcade Game: Action"));
        assert_eq!(kb.start_keys[0], "Porter verified start: SPACE");
        let arr = kb.derived_arrows.expect("Horace directional keys");
        assert_eq!(arr.up, Some((2, 0)));    // Q
        assert_eq!(arr.down, Some((0, 1)));  // Z
        assert_eq!(arr.left, Some((5, 2)));  // I
        assert_eq!(arr.right, Some((5, 0))); // P
    }

    #[test]
    fn parse_bomb_jack_and_10th_frame_md() {
        let md = r#"# Bomb Jack

## Keys to Play the Game
- Keyboard Controls: M right, N left, Q extra jumping ability, A increase rate of descent, X jump
"#;
        let kb = parse_key_bindings_markdown(md, Path::new("B/Bomb Jack.md"));
        let arr = kb.derived_arrows.expect("Bomb Jack directional keys");
        assert_eq!(arr.left, Some((7, 3)));  // N
        assert_eq!(arr.right, Some((7, 2))); // M
        assert_eq!(arr.up, Some((2, 0)));    // Q
        assert_eq!(arr.down, Some((1, 0)));  // A
        assert_eq!(arr.fire, Some((0, 2)));  // X
    }

    #[test]
    fn lookup_in_ported_key_bindings_and_missing_dir_fallback() {
        // Missing directory degrades gracefully with zero errors
        let mut empty = KeyBindingsStore {
            target_dir: PathBuf::from(r"Z:\__nonexistent_kb_dir__"),
            seed_fallback_dir: None,
            installing: Arc::new(AtomicBool::new(false)),
            installed_files: Arc::new(AtomicUsize::new(0)),
            cache: HashMap::new(),
        };
        let ed = TapeEdition {
            label: "Original Release".to_string(),
            file_name: "Manic Miner.tzx".to_string(),
            rel_path: r"M\Manic Miner.tzx".to_string(),
            full_path: String::new(),
            size_bytes: 0,
            embedded_idx: None,
            is_next: false,
            version: None,
        };
        assert!(empty.lookup(&ed, "Manic Miner").is_none());

        // Real ported folder in P:\Speccy\app\key_bindings resolves Manic Miner.md directly
        let ported = resolve_default_key_bindings_dir();
        if dir_has_key_bindings(&ported) {
            let mut store = KeyBindingsStore::open_or_install(&ported.to_string_lossy());
            let kb = store
                .lookup(&ed, "Manic Miner")
                .expect("Manic Miner.md found in ported key_bindings");
            assert_eq!(kb.genre.as_deref(), Some("Arcade Game: Platform"));
            assert!(!kb.start_keys.is_empty());
            let arr = kb.derived_arrows.expect("Manic Miner directional keys");
            assert_eq!(arr.left, Some((2, 0)));  // Q
            assert_eq!(arr.right, Some((2, 1))); // W
            assert_eq!(arr.fire, Some((7, 0)));  // Space (bottom row: CAPS SHIFT to SPACE)
        }
    }

    #[test]
    fn initial_setup_copies_only_md_files_without_overwriting() {
        let base = std::env::temp_dir().join("zx_vault_kb_install_test");
        let _ = fs::remove_dir_all(&base);
        let src = base.join("seed");
        let dst = base.join("installed");
        fs::create_dir_all(src.join("A")).unwrap();
        fs::write(src.join("README.md"), "# Seed Readme\n").unwrap();
        fs::write(src.join("A").join("Ant Attack.md"), "# Ant Attack\n").unwrap();
        fs::write(src.join("ignore.json"), "{}").unwrap();

        // Pre-create a customized .md file in dst to verify existing files are preserved
        fs::create_dir_all(dst.join("A")).unwrap();
        fs::write(dst.join("A").join("Ant Attack.md"), "# Custom User Edit\n").unwrap();

        let copied = AtomicUsize::new(0);
        copy_md_tree_recursive(&src, &dst, &copied);
        assert_eq!(copied.load(Ordering::Relaxed), 1);
        assert!(dst.join("README.md").is_file());
        assert!(!dst.join("ignore.json").exists());
        assert_eq!(
            fs::read_to_string(dst.join("A").join("Ant Attack.md")).unwrap(),
            "# Custom User Edit\n"
        );
        assert!(dir_has_key_bindings(&dst));

        let _ = fs::remove_dir_all(&base);
    }
}
