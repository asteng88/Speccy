//! Full TZX Vault scanner, Software House classifier, Alphabetical indexer, and Duplicate/Edition grouper.
//! Scans `E:\TZX Vault\Tzx` (skipping macOS `._*` junk files) and caches the catalog to `vault_cache.json`.

use crate::games::GAMES;
use crate::snapshot::MediaFormat;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const DEFAULT_VAULT_ROOT: &str = r"E:\TZX Vault\Tzx";
pub const DEFAULT_NEXT_ROOT: &str = r"E:\TZX Vault\Next";
const CACHE_VERSION: u32 = 4;

/// Resolves the default Speccy managed Library directory inside the folder where Speccy is installed
/// (e.g. `<install_dir>\library`, alongside `media_cache`, `code_sheets`, and `key_bindings`).
pub fn resolve_default_library_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() {
            return cwd.join("library");
        }
        if cwd.join("app").join("Cargo.toml").is_file() {
            return cwd.join("app").join("library");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("Cargo.toml").is_file() {
                return anc.join("library");
            }
        }
        if let Some(dir) = exe.parent() {
            return dir.join("library");
        }
    }
    PathBuf::from("library")
}

/// Returns the `(classic_root, next_root)` paths that Speccy should index and download into
/// based on whether the user chose pointer mode (`copy_to_library = false`) or copy-to-library mode.
pub fn effective_vault_roots(
    copy_to_library: bool,
    tzx_src: &str,
    next_src: &str,
    library_path: &str,
) -> (String, String) {
    if !copy_to_library {
        return (tzx_src.trim().to_string(), next_src.trim().to_string());
    }
    let lib_root = if library_path.trim().is_empty() {
        resolve_default_library_dir()
    } else {
        PathBuf::from(library_path.trim())
    };
    (
        lib_root.join("Classic").to_string_lossy().to_string(),
        lib_root.join("Next").to_string_lossy().to_string(),
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibrarySyncStats {
    pub copied: usize,
    pub skipped_existing: usize,
    pub failed: usize,
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb || cb.starts_with(&ca) || ca.starts_with(&cb)
}

fn copy_file_if_changed(src: &Path, dst: &Path, src_size: u64) -> Result<bool, String> {
    if let Ok(meta) = fs::metadata(dst) {
        if meta.is_file() && meta.len() == src_size {
            return Ok(false);
        }
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    fs::copy(src, dst).map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    Ok(true)
}

/// Copies playable sibling esxDOS data files (e.g. `.bin`, `.dat`, `.spr`, `.pal`, `.pt3`, `.scr`)
/// sitting in the same subfolder as a `.nex` game so Next games run cleanly from the copied library.
fn copy_next_sibling_assets(
    src_game_dir: &Path,
    dst_game_dir: &Path,
    stats: &mut LibrarySyncStats,
) {
    const SKIP_EXTS: &[&str] = &[
        ".pdf", ".mp3", ".wav", ".flac", ".ogg", ".mp4", ".avi", ".mkv", ".doc", ".docx", ".rtf",
        ".html", ".htm", ".url", ".lnk", ".exe", ".dll",
    ];
    let Ok(entries) = fs::read_dir(src_game_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str.starts_with("._") {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if is_ignored_vault_folder(&name_str) {
                continue;
            }
            copy_next_sibling_assets(&path, &dst_game_dir.join(&name), stats);
        } else if ft.is_file() {
            let lower = name_str.to_ascii_lowercase();
            if SKIP_EXTS.iter().any(|ext| lower.ends_with(ext)) {
                continue;
            }
            // Playable game files themselves are already handled by the main loop
            if MediaFormat::from_file_name(&name_str).is_some() {
                continue;
            }
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if sz == 0 || sz > 64 * 1024 * 1024 {
                continue;
            }
            let dst = dst_game_dir.join(&name);
            match copy_file_if_changed(&path, &dst, sz) {
                Ok(true) => stats.copied += 1,
                Ok(false) => stats.skipped_existing += 1,
                Err(_) => stats.failed += 1,
            }
        }
    }
}

/// Incrementally copies all playable 48K / 128K / TC2048 / Next games from the configured source
/// folders into `<library_root>\Classic` and `<library_root>\Next` without touching source files.
/// Non-game folders (`Manuals`, `Maps`, `Adverts`, `Newsletters`, `MP3`, `PC Disks`, PDFs, etc.)
/// are automatically skipped, and already-copied files with matching sizes are skipped in O(1).
pub fn sync_sources_to_library(
    tzx_src: &Path,
    next_src: Option<&Path>,
    library_root: &Path,
    progress: Option<&AtomicUsize>,
) -> Result<LibrarySyncStats, String> {
    let classic_dst_root = library_root.join("Classic");
    let next_dst_root = library_root.join("Next");
    fs::create_dir_all(&classic_dst_root)
        .map_err(|e| format!("Could not create {}: {e}", classic_dst_root.display()))?;
    fs::create_dir_all(&next_dst_root)
        .map_err(|e| format!("Could not create {}: {e}", next_dst_root.display()))?;

    let mut files: Vec<(PathBuf, u64, bool, bool)> = Vec::new();
    if tzx_src.is_dir() && !paths_overlap(tzx_src, library_root) {
        walk_vault_files(tzx_src, true, true, false, &mut files, None);
    }
    if let Some(nr) = next_src {
        let same_dir = tzx_src
            .to_string_lossy()
            .eq_ignore_ascii_case(&nr.to_string_lossy());
        if !same_dir && nr.is_dir() && !paths_overlap(nr, library_root) {
            walk_vault_files(nr, false, true, true, &mut files, None);
        }
    }

    let mut stats = LibrarySyncStats::default();
    let mut synced_next_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();

    for (src_path, sz, is_next, from_next_root) in files {
        let src_root = if from_next_root {
            next_src.unwrap_or(tzx_src)
        } else {
            tzx_src
        };
        let rel = src_path
            .strip_prefix(src_root)
            .unwrap_or_else(|_| Path::new(src_path.file_name().unwrap_or_default()));
        let dst_path = if is_next {
            next_dst_root.join(rel)
        } else {
            classic_dst_root.join(rel)
        };

        match copy_file_if_changed(&src_path, &dst_path, sz) {
            Ok(true) => {
                stats.copied += 1;
                if let Some(p) = progress {
                    p.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(false) => {
                stats.skipped_existing += 1;
            }
            Err(_) => {
                stats.failed += 1;
            }
        }

        // If a `.nex` game lives inside its own subfolder of the Next source dir, preserve sibling esxDOS assets!
        if is_next {
            if let (Some(src_parent), Some(dst_parent)) = (src_path.parent(), dst_path.parent()) {
                if src_parent != src_root && synced_next_dirs.insert(src_parent.to_path_buf()) {
                    copy_next_sibling_assets(src_parent, dst_parent, &mut stats);
                }
            }
        }
    }

    Ok(stats)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ReleaseStage {
    Alpha = 0,
    Preview = 1,
    Beta = 2,
    ReleaseCandidate = 3,
    Final = 4,
    Revised = 5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditionVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub has_numeric: bool,
    pub stage: ReleaseStage,
    pub stage_num: u32,
    pub display: String,
}

impl EditionVersion {
    pub fn sort_tuple(&self) -> (u32, u32, u32, ReleaseStage, u32) {
        (self.major, self.minor, self.patch, self.stage, self.stage_num)
    }

    pub fn is_prerelease(&self) -> bool {
        matches!(
            self.stage,
            ReleaseStage::Alpha
                | ReleaseStage::Preview
                | ReleaseStage::Beta
                | ReleaseStage::ReleaseCandidate
        )
    }
}

impl Ord for EditionVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_tuple().cmp(&other.sort_tuple())
    }
}

impl PartialOrd for EditionVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Summary of an available version upgrade within a multi-edition game (e.g. `v1.0 → v1.1` or `beta → final`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionUpgrade {
    pub older_label: String,
    pub newer_label: String,
    pub latest_edition_idx: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TapeEdition {
    pub label: String,
    pub file_name: String,
    pub rel_path: String,
    pub full_path: String,
    pub size_bytes: u64,
    pub embedded_idx: Option<usize>,
    #[serde(default)]
    pub is_next: bool,
    #[serde(default)]
    pub version: Option<EditionVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultGame {
    pub title: String,
    pub sort_key: String,
    pub first_letter: char, // 'A'..='Z' or '#'
    pub software_house: String,
    pub year: Option<String>,
    pub editions: Vec<TapeEdition>,
    #[serde(default)]
    pub version_upgrade: Option<VersionUpgrade>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoftwareHouseGroup {
    pub name: String,
    pub game_indices: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultCatalog {
    pub version: u32,
    pub root_path: String,
    #[serde(default)]
    pub next_root_path: String,
    #[serde(default)]
    pub using_bundled_fallback: bool,
    pub total_tapes: usize,
    pub games: Vec<VaultGame>,
    pub houses: Vec<SoftwareHouseGroup>,
}

impl VaultCatalog {
    pub fn empty() -> Self {
        Self {
            version: CACHE_VERSION,
            root_path: DEFAULT_VAULT_ROOT.to_string(),
            next_root_path: DEFAULT_NEXT_ROOT.to_string(),
            using_bundled_fallback: false,
            total_tapes: 0,
            games: Vec::new(),
            houses: Vec::new(),
        }
    }

    /// Fast pure-file load of an already-indexed `vault_cache.json` matching the configured folders.
    pub fn try_load_cached_for(tzx_root: &str, next_root: &str) -> Option<Self> {
        let cache_path = Self::cache_file_path();
        let text = fs::read_to_string(&cache_path).ok()?;
        let cat = serde_json::from_str::<VaultCatalog>(&text).ok()?;
        if cat.version == CACHE_VERSION
            && !cat.using_bundled_fallback
            && !cat.games.is_empty()
            && cat.root_path.eq_ignore_ascii_case(tzx_root.trim())
            && cat.next_root_path.eq_ignore_ascii_case(next_root.trim())
        {
            Some(cat)
        } else {
            None
        }
    }

    /// Scans both the configured 48K/128K `.tzx` vault folder and the ZX Spectrum Next `.nex` folder
    /// (updating `progress` live as files are discovered) and atomically persists `vault_cache.json`.
    pub fn scan_and_save_with_progress_for(
        tzx_root: &str,
        next_root: &str,
        progress: Option<&AtomicUsize>,
    ) -> Self {
        let cache_path = Self::cache_file_path();
        let tzx_trim = tzx_root.trim();
        let next_trim = next_root.trim();
        let tzx_path = Path::new(tzx_trim);
        let next_path = if next_trim.is_empty() {
            None
        } else {
            Some(Path::new(next_trim))
        };

        let catalog = if tzx_path.is_dir() || next_path.map_or(false, |p| p.is_dir()) {
            let scanned = Self::scan_directories(tzx_path, next_path, progress);
            if scanned.games.is_empty() {
                Self::empty_for(tzx_trim, next_trim)
            } else {
                scanned
            }
        } else {
            Self::empty_for(tzx_trim, next_trim)
        };

        if !catalog.using_bundled_fallback {
            if let Some(parent) = cache_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string(&catalog) {
                let tmp = cache_path.with_extension("json.tmp");
                if fs::write(&tmp, json).is_ok() {
                    let _ = fs::rename(&tmp, &cache_path);
                }
            }
        }
        catalog
    }

    pub fn load_or_scan_for(tzx_root: &str, next_root: &str, force_rescan: bool) -> Self {
        if !force_rescan {
            if let Some(cat) = Self::try_load_cached_for(tzx_root, next_root) {
                return cat;
            }
        }
        Self::scan_and_save_with_progress_for(tzx_root, next_root, None)
    }

    fn cache_file_path() -> PathBuf {
        let stable = crate::media::resolve_media_dir().join("vault_cache.json");
        if stable.is_file() {
            return stable;
        }
        // Seamless one-time migration from legacy next-to-exe vault_cache.json
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let legacy = dir.join("vault_cache.json");
                if legacy.is_file() {
                    if let Some(parent) = stable.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::copy(&legacy, &stable);
                    return stable;
                }
            }
        }
        if let Some(parent) = stable.parent() {
            let _ = fs::create_dir_all(parent);
        }
        stable
    }

    fn empty_for(tzx_root: &str, next_root: &str) -> Self {
        Self {
            version: CACHE_VERSION,
            root_path: tzx_root.to_string(),
            next_root_path: next_root.to_string(),
            using_bundled_fallback: true,
            total_tapes: 0,
            games: Vec::new(),
            houses: Vec::new(),
        }
    }

    fn scan_directories(
        tzx_root: &Path,
        next_root: Option<&Path>,
        progress: Option<&AtomicUsize>,
    ) -> Self {
        // `(path, size_bytes, is_next, came_from_next_root)`
        let mut files: Vec<(PathBuf, u64, bool, bool)> = Vec::with_capacity(14000);
        if tzx_root.is_dir() {
            walk_vault_files(tzx_root, true, true, false, &mut files, progress);
        }
        if let Some(nr) = next_root {
            let same_dir = tzx_root
                .to_string_lossy()
                .eq_ignore_ascii_case(&nr.to_string_lossy());
            if !same_dir && nr.is_dir() {
                walk_vault_files(nr, false, true, true, &mut files, progress);
            }
        }

        // Group by normalized base title so every duplicate becomes a selectable edition!
        struct Accum {
            display_title: String,
            house_votes: HashMap<String, usize>,
            year: Option<String>,
            editions: Vec<TapeEdition>,
        }
        let mut by_title: HashMap<String, Accum> = HashMap::with_capacity(8000);

        for (path, size_bytes, is_next, from_next_root) in &files {
            let file_name = match path.file_name().and_then(|s| s.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };

            if *is_next {
                let rel_inner = if *from_next_root {
                    next_root
                        .and_then(|nr| path.strip_prefix(nr).ok())
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|| file_name.clone())
                } else {
                    path.strip_prefix(tzx_root)
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|_| file_name.clone())
                };
                let rel_path = format!("Next\\{}", rel_inner);
                let (base_title, edition_label) = parse_nex_filename(&file_name);
                let norm_key = format!("nex:{}", normalize_title_key(&base_title));
                if norm_key.len() <= 4 {
                    continue;
                }
                let entry = by_title.entry(norm_key).or_insert_with(|| Accum {
                    display_title: base_title.clone(),
                    house_votes: HashMap::new(),
                    year: None,
                    editions: Vec::new(),
                });
                *entry
                    .house_votes
                    .entry("ZX Spectrum Next".to_string())
                    .or_insert(0) += 10;
                let label = if edition_label.is_empty() {
                    "Next Release".to_string()
                } else {
                    format!("Next ({})", edition_label)
                };
                let parsed_ver = parse_edition_version(&file_name, &edition_label);
                entry.editions.push(TapeEdition {
                    label,
                    file_name,
                    rel_path,
                    full_path: path.to_string_lossy().to_string(),
                    size_bytes: *size_bytes,
                    embedded_idx: None,
                    is_next: true,
                    version: parsed_ver,
                });
                continue;
            }

            let rel_path = path
                .strip_prefix(tzx_root)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| file_name.clone());

            let (base_title, edition_label, paren_tags) = parse_filename(&file_name);
            let norm_key = normalize_title_key(&base_title);
            if norm_key.is_empty() {
                continue;
            }

            let house = classify_software_house(&base_title, &rel_path, &paren_tags, None);
            let year = paren_tags
                .iter()
                .find(|t| t.len() == 4 && t.starts_with("19") && t.chars().all(|c| c.is_ascii_digit()))
                .cloned();

            // Check if this matches one of our known verified keyboard-control presets (metadata only)
            let embedded_idx = GAMES
                .iter()
                .position(|g| g.tape_name.eq_ignore_ascii_case(&file_name));

            let entry = by_title.entry(norm_key).or_insert_with(|| Accum {
                display_title: base_title.clone(),
                house_votes: HashMap::new(),
                year: None,
                editions: Vec::new(),
            });

            if entry.year.is_none() {
                entry.year = year.or_else(|| embedded_idx.map(|i| GAMES[i].year.to_string()));
            }
            // Prefer non-generic software houses when multiple duplicates exist
            let weight = if house == "Other / Unlisted" {
                1
            } else if house == "Compilations" || house.ends_with("Covertapes") {
                2
            } else {
                10
            };
            *entry.house_votes.entry(house).or_insert(0) += weight;

            // Make edition label informative & unique
            let label = if edition_label.is_empty() {
                if let Some(sub) = folder_hint(&rel_path) {
                    format!("Original ({})", sub)
                } else {
                    "Original Release".to_string()
                }
            } else {
                edition_label
            };

            let parsed_ver = parse_edition_version(&file_name, &label);
            entry.editions.push(TapeEdition {
                label,
                file_name,
                rel_path,
                full_path: path.to_string_lossy().to_string(),
                size_bytes: *size_bytes,
                embedded_idx,
                is_next: false,
                version: parsed_ver,
            });
        }

        let total_tapes = files.len();
        let mut games: Vec<VaultGame> = Vec::with_capacity(by_title.len());

        for (_k, mut acc) in by_title {
            // Pick highest-voted Software House
            let best_house = acc
                .house_votes
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(h, _)| h)
                .unwrap_or_else(|| "Other / Unlisted".to_string());

            // Sort editions cleanly: Original / Next Release first, then alphabetical
            acc.editions.sort_by(|a, b| {
                let a_orig = a.label.starts_with("Original") || a.label.starts_with("Next");
                let b_orig = b.label.starts_with("Original") || b.label.starts_with("Next");
                b_orig
                    .cmp(&a_orig)
                    .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                    .then_with(|| a.file_name.cmp(&b.file_name))
            });

            // Disambiguate identical edition labels (e.g., same filename in two subfolders)
            let mut label_counts: HashMap<String, usize> = HashMap::new();
            for ed in &acc.editions {
                *label_counts.entry(ed.label.clone()).or_insert(0) += 1;
            }
            for ed in &mut acc.editions {
                if label_counts.get(&ed.label).copied().unwrap_or(0) > 1 {
                    let parent = Path::new(&ed.rel_path)
                        .parent()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !parent.is_empty() {
                        ed.label = format!("{} [{}]", ed.label, parent);
                    }
                }
            }

            let title = acc.display_title;
            let sort_key = sort_key_for_title(&title);
            let first_letter = first_index_char(&title);
            let version_upgrade = compute_version_upgrade(&acc.editions);
            games.push(VaultGame {
                title,
                sort_key,
                first_letter,
                software_house: best_house,
                year: acc.year,
                editions: acc.editions,
                version_upgrade,
            });
        }

        games.sort_by(|a, b| a.sort_key.cmp(&b.sort_key).then_with(|| a.title.cmp(&b.title)));
        let houses = build_house_groups(&games);

        Self {
            version: CACHE_VERSION,
            root_path: tzx_root.to_string_lossy().to_string(),
            next_root_path: next_root
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            using_bundled_fallback: false,
            total_tapes,
            games,
            houses,
        }
    }
}

/// Non-game, documentation, media, and non-48K/128K/Next archive folders to skip during scanning.
pub fn is_ignored_vault_folder(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "adventure flyers"
            | "adverts"
            | "advertisements"
            | "manuals"
            | "maps"
            | "mp3"
            | "mp3s"
            | "audio"
            | "music"
            | "newsletters"
            | "pc disks"
            | "pc"
            | "inlays"
            | "scans"
            | "screenshots"
            | "magazines"
            | "books"
            | "docs"
            | "documentation"
            | "instructions"
            | "artwork"
            | "covers"
            | "posters"
            | "flyers"
            | "pdf"
            | "pdfs"
            | "videos"
            | "poks"
            | "pokes"
            | "code_sheets"
            | "key_bindings"
            | "media_cache"
            | "zx80"
            | "zx81"
            | "ql"
            | "sinclair ql"
            | "sam coupe"
            | "sam_coupe"
            | "amstrad"
            | "cpc"
            | "msx"
            | "c64"
            | "commodore 64"
            | "amiga"
            | "atari"
            | "bbc"
    )
}

fn walk_vault_files(
    dir: &Path,
    allow_tzx: bool,
    allow_nex: bool,
    from_next_root: bool,
    out: &mut Vec<(PathBuf, u64, bool, bool)>,
    progress: Option<&AtomicUsize>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("._") || name_str.starts_with('.') {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            if is_ignored_vault_folder(&name_str) {
                continue;
            }
            walk_vault_files(&path, allow_tzx, allow_nex, from_next_root, out, progress);
        } else {
            let Some(fmt) = MediaFormat::from_file_name(&name_str) else {
                continue;
            };
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if sz == 0 {
                continue;
            }
            let (accept, is_nex) = match fmt {
                MediaFormat::Nex => (allow_nex, true),
                MediaFormat::Rom => (allow_tzx && sz <= 16_384, false),
                MediaFormat::Zip => {
                    match crate::formats::peek_zip_playable_entry(&path) {
                        Some((_, MediaFormat::Nex)) => (allow_nex, true),
                        Some((_, _classic)) => (allow_tzx, false),
                        None => (false, false),
                    }
                }
                _ => (allow_tzx, false),
            };
            if accept {
                out.push((path, sz, is_nex, from_next_root));
                if let Some(p) = progress {
                    p.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Cleans a `.nex` filename into `(display_title, edition_label)`:
/// e.g. `BombJack.nex` -> `("Bomb Jack", "")`, `CycloNEXT.nex` -> `("CycloNEXT", "")`,
/// `AlienNeoplasma_EN.nex` -> `("Alien Neoplasma", "EN")`, `Epic64_v1.1.nex` -> `("Epic 64", "v1.1")`.
fn parse_nex_filename(file_name: &str) -> (String, String) {
    let stem = strip_supported_ext(file_name).trim();

    let mut base = stem.to_string();
    let mut edition_parts: Vec<String> = Vec::new();

    // Detect trailing language suffix like _EN, _RU, _SP, _ES, _DE, _FR, _IT, _PT
    const LANG_SUFFIXES: &[&str] = &["EN", "ES", "SP", "RU", "DE", "FR", "IT", "PT", "PL", "NL"];
    for sep in ['_', '-', ' '] {
        if let Some(pos) = base.rfind(sep) {
            let tail = base[pos + 1..].trim();
            if LANG_SUFFIXES.iter().any(|l| tail.eq_ignore_ascii_case(l)) && pos >= 2 {
                edition_parts.push(tail.to_ascii_uppercase());
                base = base[..pos].trim().to_string();
                break;
            }
        }
    }

    // Strip trailing version / pre-release markers (e.g. -v1.1, _v1_2, -RC1-CANDIDATE, -Beta, -Final)
    let lower_b = base.to_ascii_lowercase();
    let ver_markers = [
        "-v", "_v", " v", "-rc", "_rc", " rc", "-beta", "_beta", " beta", "-alpha", "_alpha",
        " alpha", "-final", "_final", " final", "-demo", "_demo",
    ];
    let mut cut_at: Option<usize> = None;
    for m in &ver_markers {
        if let Some(pos) = lower_b.find(m) {
            if pos >= 2 {
                let after = &lower_b[pos + m.len()..];
                let valid = if m.ends_with('v') {
                    after.chars().next().map_or(false, |c| c.is_ascii_digit())
                } else {
                    true
                };
                if valid && cut_at.map_or(true, |c| pos < c) {
                    cut_at = Some(pos);
                }
            }
        }
    }
    if let Some(pos) = cut_at {
        let tag = base[pos..].trim_start_matches(['-', '_', ' ']).trim().to_string();
        base = base[..pos].trim_end_matches(['-', '_', ' ']).trim().to_string();
        if !tag.is_empty() {
            edition_parts.insert(0, tag);
        }
    }

    let edition_label = edition_parts.join(" · ");

    // Replace underscores with spaces and gently split CamelCase words (preserving all-caps like CycloNEXT)
    let replaced = base.replace('_', " ");
    let chars: Vec<char> = replaced.chars().collect();
    let mut pretty = String::with_capacity(replaced.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if i > 0
            && chars[i - 1].is_ascii_lowercase()
            && ch.is_ascii_uppercase()
            && chars.get(i + 1).map_or(false, |n| n.is_ascii_lowercase())
        {
            pretty.push(' ');
        }
        pretty.push(ch);
    }
    let clean = pretty.split_whitespace().collect::<Vec<_>>().join(" ");
    (if clean.is_empty() { stem.to_string() } else { clean }, edition_label)
}

fn strip_one_ext<'a>(s: &'a str, exts: &[&str]) -> Option<&'a str> {
    let dot = s.rfind('.')?;
    let tail = &s[dot..];
    if exts.iter().any(|e| tail.eq_ignore_ascii_case(e)) {
        Some(&s[..dot])
    } else {
        None
    }
}

fn strip_supported_ext(file_name: &str) -> &str {
    const MEDIA_EXTS: &[&str] = &[
        ".tzx", ".tap", ".pzx", ".csw", ".blk", ".z80", ".sna", ".snx", ".szx", ".slt", ".sp",
        ".rom", ".if2", ".dsk", ".mgt", ".img", ".mdr", ".trd", ".scl", ".opd", ".opu", ".wdr",
        ".nex",
    ];
    // Strip `.zip` container suffix first, then any compound media extension (e.g. `Game.tzx.zip`)
    let mut stem = file_name;
    if let Some(s) = strip_one_ext(stem, &[".zip"]) {
        stem = s;
    }
    if let Some(s) = strip_one_ext(stem, MEDIA_EXTS) {
        stem = s;
    }
    stem
}

fn folder_hint(rel_path: &str) -> Option<String> {
    let parts: Vec<&str> = rel_path.split(['\\', '/']).collect();
    if parts.len() >= 2 {
        let top = parts[0];
        if top.eq_ignore_ascii_case("SPA2")
            || top.eq_ignore_ascii_case("Compilations")
            || top.eq_ignore_ascii_case("Covertapes")
            || top.eq_ignore_ascii_case("v1.20 Files")
            || top.eq_ignore_ascii_case("+3 Disks")
            || top.eq_ignore_ascii_case("+D Disks")
            || top.eq_ignore_ascii_case("Interface 2 Roms")
            || top.eq_ignore_ascii_case("Microdrive Cartridges")
            || top.eq_ignore_ascii_case("Opus Disks")
            || top.eq_ignore_ascii_case("Other Tapes")
            || top.eq_ignore_ascii_case("Wafadrive")
        {
            return Some(parts[..parts.len() - 1].join("/"));
        }
    }
    None
}

/// Extracts `(base_title, edition_label, parenthetical_tags)` from a `.tzx`/`.tap`/`.z80`/`.sna`/`.szx` filename.
fn parse_filename(file_name: &str) -> (String, String, Vec<String>) {
    let stem = strip_supported_ext(file_name).trim();

    // Collect parenthetical tags (...)
    let mut paren_tags = Vec::new();
    let mut without_parens = String::with_capacity(stem.len());
    let mut in_paren = false;
    let mut cur_tag = String::new();
    for ch in stem.chars() {
        if ch == '(' {
            in_paren = true;
            cur_tag.clear();
        } else if ch == ')' && in_paren {
            in_paren = false;
            let t = cur_tag.trim().to_string();
            if !t.is_empty() {
                paren_tags.push(t);
            }
        } else if in_paren {
            cur_tag.push(ch);
        } else {
            without_parens.push(ch);
        }
    }
    let clean = without_parens.trim().to_string();

    // Split off known edition/version/side suffixes (e.g. "- 48k", "- 128k", "- Alternate", "- Version 1", "v1.2", "- Side A")
    let suffix_markers = [
        " - Version",
        " - Alternate",
        " - Review",
        " - Revised",
        " - 48k",
        " - 128k",
        " - 16k",
        " - TC2048",
        " - Text Only",
        " - Side ",
        " - Tape ",
        " - Part ",
        " - Easy",
        " - Hard",
        " - Re-Release",
        " - Release",
        " - Beta",
        " - Final",
        " - RC",
        " - Alpha",
        " v0.",
        " v1.",
        " v2.",
        " v3.",
        " v4.",
        " v5.",
        "_v0.",
        "_v1.",
        "_v2.",
        "_v3.",
        " beta",
        " final",
    ];

    let mut base = clean.clone();
    let mut extra_suffix = String::new();
    let lower = clean.to_lowercase();
    let mut best_pos: Option<usize> = None;
    for marker in &suffix_markers {
        if let Some(p) = lower.find(&marker.to_lowercase()) {
            if p >= 2 && best_pos.map_or(true, |bp| p < bp) {
                best_pos = Some(p);
            }
        }
    }
    if let Some(p) = best_pos {
        base = clean[..p].trim().trim_end_matches('-').trim().to_string();
        extra_suffix = clean[p..].trim().trim_start_matches('-').trim().to_string();
    }

    let mut edition_parts = Vec::new();
    if !extra_suffix.is_empty() {
        edition_parts.push(extra_suffix);
    }
    for t in &paren_tags {
        edition_parts.push(t.clone());
    }
    let edition_label = edition_parts.join(" - ");
    (base, edition_label, paren_tags)
}

pub fn normalize_title_key(title: &str) -> String {
    let mut s = String::with_capacity(title.len());
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
        }
    }
    s
}

/// Parses structured version and release stage metadata from an edition's filename and label
/// (e.g., `v1.0`, `v1.1`, `Version 2`, `beta`, `rc1`, `final`, `revised`).
pub fn parse_edition_version(file_name: &str, label: &str) -> Option<EditionVersion> {
    let combined = format!("{} {}", strip_supported_ext(file_name), label);
    let lower = combined.to_ascii_lowercase();

    // 1. Detect stage token
    let mut stage: Option<(ReleaseStage, u32, String)> = None;
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|t| !t.is_empty())
        .collect();

    for (i, &tok) in tokens.iter().enumerate() {
        if tok == "alpha" || tok == "wip" || tok == "proto" || tok == "prototype" {
            let n = tokens.get(i + 1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            stage = Some((ReleaseStage::Alpha, n, "alpha".to_string()));
        } else if tok == "preview" || tok == "demo" {
            let n = tokens.get(i + 1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            stage = Some((ReleaseStage::Preview, n, tok.to_string()));
        } else if tok == "beta" || (tok.starts_with("beta") && tok[4..].chars().all(|c| c.is_ascii_digit())) {
            let n = if tok.len() > 4 {
                tok[4..].parse::<u32>().unwrap_or(0)
            } else {
                tokens.get(i + 1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0)
            };
            let lbl = if n > 0 { format!("beta {n}") } else { "beta".to_string() };
            stage = Some((ReleaseStage::Beta, n, lbl));
        } else if tok.starts_with("rc") && tok.len() >= 3 && tok[2..].chars().all(|c| c.is_ascii_digit()) {
            let n = tok[2..].parse::<u32>().unwrap_or(1);
            stage = Some((ReleaseStage::ReleaseCandidate, n, format!("rc{n}")));
        } else if tok == "final" || tok == "gold" {
            stage = Some((ReleaseStage::Final, 0, "final".to_string()));
        } else if tok == "revised" || tok == "fixed" || tok == "bugfix" {
            stage = Some((ReleaseStage::Revised, 0, tok.to_string()));
        }
    }

    // 2. Detect numeric version (v1.0, v1.2.3, ver 2.1, version 2, v1_1)
    let mut numeric: Option<(u32, u32, u32, String)> = None;
    for (i, &tok) in tokens.iter().enumerate() {
        if let Some(rest) = tok.strip_prefix('v') {
            if let Some(parsed) = parse_dotted_version(rest) {
                numeric = Some(parsed);
                break;
            }
            // Handle underscore-split `v1_1` -> tokens `["v1", "1"]`
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(maj) = rest.parse::<u32>() {
                    if let Some(min) = tokens.get(i + 1).and_then(|s| s.parse::<u32>().ok()) {
                        if maj <= 20 && min <= 99 {
                            numeric = Some((maj, min, 0, format!("v{maj}.{min}")));
                            break;
                        }
                    } else if maj >= 1 && maj <= 20 {
                        numeric = Some((maj, 0, 0, format!("v{maj}")));
                        break;
                    }
                }
            }
        } else if tok == "version" || tok == "ver" || tok == "rev" || tok == "release" {
            if let Some(&next) = tokens.get(i + 1) {
                if let Some(parsed) = parse_dotted_version(next) {
                    numeric = Some(parsed);
                    break;
                } else if let Ok(maj) = next.parse::<u32>() {
                    if maj >= 1 && maj <= 20 {
                        numeric = Some((maj, 0, 0, format!("v{maj}")));
                        break;
                    }
                }
            }
        }
    }

    match (numeric, stage) {
        (Some((maj, min, pat, vstr)), Some((st, snum, slbl))) => {
            let display = if st == ReleaseStage::Final {
                vstr
            } else {
                format!("{vstr} {slbl}")
            };
            Some(EditionVersion {
                major: maj,
                minor: min,
                patch: pat,
                has_numeric: true,
                stage: st,
                stage_num: snum,
                display,
            })
        }
        (Some((maj, min, pat, vstr)), None) => Some(EditionVersion {
            major: maj,
            minor: min,
            patch: pat,
            has_numeric: true,
            stage: ReleaseStage::Final,
            stage_num: 0,
            display: vstr,
        }),
        (None, Some((st, snum, slbl))) => Some(EditionVersion {
            major: 0,
            minor: 0,
            patch: 0,
            has_numeric: false,
            stage: st,
            stage_num: snum,
            display: slbl,
        }),
        (None, None) => None,
    }
}

fn parse_dotted_version(s: &str) -> Option<(u32, u32, u32, String)> {
    let mut parts = s.split('.');
    let p0 = parts.next()?;
    let p1 = parts.next()?;
    if p0.is_empty() || p1.is_empty() || !p0.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let maj = p0.parse::<u32>().ok()?;
    let p1_digits: String = p1.chars().take_while(|c| c.is_ascii_digit()).collect();
    if p1_digits.is_empty() {
        return None;
    }
    let min = p1_digits.parse::<u32>().ok()?;
    if maj > 99 || min > 999 {
        return None;
    }
    if let Some(p2) = parts.next() {
        let p2_digits: String = p2.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pat) = p2_digits.parse::<u32>() {
            return Some((maj, min, pat, format!("v{maj}.{min}.{pat}")));
        }
    }
    Some((maj, min, 0, format!("v{maj}.{min}")))
}

/// Detects whether a multi-edition game has a strict version upgrade (e.g. `v1.0 → v1.1`, `beta → final`).
pub fn compute_version_upgrade(editions: &[TapeEdition]) -> Option<VersionUpgrade> {
    if editions.len() < 2 {
        return None;
    }
    let versioned: Vec<(usize, &EditionVersion)> = editions
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.version.as_ref().map(|v| (i, v)))
        .collect();

    if versioned.len() >= 2 {
        let (min_idx, min_v) = versioned.iter().min_by(|a, b| a.1.cmp(b.1))?;
        let (max_idx, max_v) = versioned.iter().max_by(|a, b| a.1.cmp(b.1))?;
        if min_idx != max_idx && max_v > min_v {
            return Some(VersionUpgrade {
                older_label: min_v.display.clone(),
                newer_label: max_v.display.clone(),
                latest_edition_idx: *max_idx,
            });
        }
    } else if versioned.len() == 1 {
        // Case: one edition is explicitly a pre-release (`beta`, `rc1`, `preview`, `alpha`)
        // and another edition in the same game is a clean unversioned release (`final`)!
        let (pre_idx, pre_v) = versioned[0];
        if pre_v.is_prerelease() {
            if let Some((fin_idx, _)) = editions
                .iter()
                .enumerate()
                .find(|(i, e)| *i != pre_idx && e.version.is_none())
            {
                return Some(VersionUpgrade {
                    older_label: pre_v.display.clone(),
                    newer_label: "final".to_string(),
                    latest_edition_idx: fin_idx,
                });
            }
        }
    }
    None
}

fn sort_key_for_title(title: &str) -> String {
    let t = title.trim().to_lowercase();
    let stripped = t
        .strip_prefix("the ")
        .or_else(|| t.strip_prefix("a "))
        .unwrap_or(&t);
    stripped.to_string()
}

fn first_index_char(title: &str) -> char {
    let t = title.trim();
    let stripped = if t.len() > 4 && t[..4].eq_ignore_ascii_case("the ") {
        &t[4..]
    } else {
        t
    };
    for ch in stripped.chars() {
        if ch.is_ascii_alphabetic() {
            return ch.to_ascii_uppercase();
        }
        if ch.is_ascii_digit() {
            return '#';
        }
    }
    '#'
}

/// Normalizes publisher strings from Archive Info (0x32), folders, or parenthetical tags
/// into clean canonical ZX Spectrum Software House names.
fn normalize_house_name(raw: &str) -> Option<String> {
    let r = raw.trim();
    if r.is_empty() {
        return None;
    }
    let l = r.to_lowercase();

    // Ignore pure language / disk / issue / release tags that are not software houses
    const NON_HOUSES: &[&str] = &[
        "spanish", "french", "german", "italian", "dutch", "polish", "russian", "portuguese",
        "48k", "128k", "16k", "48k-128k", "alternate", "demo", "preview", "beta", "re-release",
        "side a", "side b", "side 1", "side 2", "tape 1", "tape 2", "part 1", "part 2",
        "text only", "unreleased", "small case", "medium case", "large case", "jewel case",
        "original", "cracked", "hacked", "trainer", "1982", "1983", "1984", "1985", "1986",
        "1987", "1988", "1989", "1990", "1991", "1992", "1993",
    ];
    if NON_HOUSES.iter().any(|&nh| l == nh) || l.starts_with("issue ") || l.starts_with("side ") {
        return None;
    }

    let mapped = if l.contains("ultimate") || l.contains("ashby") || l == "a.c.g." || l == "acg" {
        "Ultimate Play the Game"
    } else if l.contains("melbourne house") || l.contains("beam software") {
        "Melbourne House"
    } else if l.contains("code masters") || l.contains("codemasters") {
        "Codemasters"
    } else if l.contains("ocean") {
        "Ocean Software"
    } else if l.contains("imagine") {
        "Imagine Software"
    } else if l.contains("bug-byte") || l.contains("bug byte") {
        "Bug-Byte"
    } else if l.contains("software projects") {
        "Software Projects"
    } else if l.contains("firebird") || l.contains("telecomsoft") {
        "Firebird"
    } else if l.contains("mastertronic") || l.contains("m.a.d") {
        "Mastertronic"
    } else if l.contains("gremlin") {
        "Gremlin Graphics"
    } else if l.contains("hewson") || l.contains("rack-it") {
        "Hewson Consultants"
    } else if l.contains("u.s. gold") || l.contains("us gold") || l.contains("kixx") {
        "U.S. Gold / Kixx"
    } else if l.contains("activision") {
        "Activision"
    } else if l.contains("capcom") {
        "Capcom"
    } else if l.contains("electric dreams") {
        "Electric Dreams"
    } else if l.contains("odin") {
        "Odin Computer Graphics"
    } else if l.contains("psygnosis") {
        "Psygnosis"
    } else if l.contains("thor") {
        "Thor Computer Software"
    } else if l.contains("quicksilva") {
        "Quicksilva"
    } else if l.contains("gargoyle") {
        "Gargoyle Games"
    } else if l.contains("durell") {
        "Durell Software"
    } else if l.contains("mikro-gen") || l.contains("mikrogen") {
        "Mikro-Gen"
    } else if l.contains("beyond") {
        "Beyond Software"
    } else if l.contains("level 9") {
        "Level 9 Computing"
    } else if l.contains("domark") {
        "Domark"
    } else if l.contains("crl") {
        "CRL Group"
    } else if l.contains("dk'tronics") || l.contains("dktronics") {
        "DK'Tronics"
    } else if l.contains("microprose") {
        "MicroProse"
    } else if l.contains("dinamic") {
        "Dinamic Software"
    } else if l.contains("topo soft") {
        "Topo Soft"
    } else if l.contains("opera soft") {
        "Opera Soft"
    } else if l.contains("erbe") {
        "Erbe Software"
    } else if l.contains("hit squad") {
        "The Hit Squad"
    } else if l.contains("ricochet") {
        "Ricochet"
    } else if l.contains("encore") {
        "Encore"
    } else if l.contains("alternative") {
        "Alternative Software"
    } else if l.contains("zenobi") {
        "Zenobi Software"
    } else if l.contains("sinclair research") || l == "sinclair" {
        "Sinclair Research"
    } else if l.contains("psion") {
        "Psion"
    } else if l.contains("elite systems") || l == "elite" {
        "Elite Systems"
    } else if l.contains("martech") {
        "Martech"
    } else if l.contains("rainbird") {
        "Rainbird"
    } else if l.contains("incentive") {
        "Incentive Software"
    } else if l.contains("microsphere") {
        "Microsphere"
    } else if l.contains("zeppelin") {
        "Zeppelin Games"
    } else if l.contains("players") {
        "Players Software"
    } else if l.contains("dro soft") {
        "Dro Soft"
    } else if l.contains("mcm") {
        "MCM Software"
    } else if l.contains("cronosoft") {
        "Cronosoft"
    } else if l.contains("a&f") || l.contains("a & f") {
        "A&F Software"
    } else if l.contains("vortex") {
        "Vortex Software"
    } else if l.contains("automata") {
        "Automata UK"
    } else if l.contains("palace") {
        "Palace Software"
    } else if l.contains("alligata") {
        "Alligata Software"
    } else if l.contains("abbex") {
        "Abbex Electronics"
    } else if l.contains("argus") {
        "Argus Press Software"
    } else if l.contains("cascade") {
        "Cascade Games"
    } else if l.contains("gilsoft") {
        "Gilsoft"
    } else if l.contains("summit") {
        "Summit Software"
    } else if l.contains("sparklers") {
        "Sparklers"
    } else if l.contains("zafiro") {
        "Zafiro"
    } else if l.contains("proein") {
        "Proein"
    } else if l.contains("system 4") {
        "System 4"
    } else if l.contains("americana") {
        "Americana"
    } else if l.contains("adventure probe") {
        "Adventure Probe"
    } else if l.contains("guild") {
        "The Guild"
    } else if l.contains("g.a. bobker") || l.contains("bobker") {
        "G.A. Bobker"
    } else if l.contains("oxford computer") {
        "Oxford Computer Publishing"
    } else {
        // Clean trailing "Ltd", "Software Ltd", etc. if reasonably short
        let trimmed = r
            .trim_end_matches('.')
            .trim_end_matches(" Ltd")
            .trim_end_matches(" LTD")
            .trim_end_matches(" Plc")
            .trim_end_matches(" PLC")
            .trim();
        if trimmed.len() >= 2 && trimmed.len() <= 30 && !trimmed.chars().all(|c| c.is_ascii_digit())
        {
            return Some(trimmed.to_string());
        }
        return None;
    };
    Some(mapped.to_string())
}

/// Curated lookup for iconic classic ZX Spectrum titles whose `.tzx` filenames omit the original publisher.
fn known_classic_house(norm_title: &str) -> Option<&'static str> {
    match norm_title {
        // Ultimate Play the Game
        "jetpac" | "pssst" | "tranzam" | "transam" | "cookie" | "lunarjetman" | "aticatac"
        | "sabrewulf" | "underwurlde" | "knightlore" | "alien8" | "nightshade" | "gunfright"
        | "pentagram" | "cyberun" | "martianoids" | "bubbler" => Some("Ultimate Play the Game"),
        // Melbourne House
        "thehobbit" | "hobbit" | "thewayoftheexplodingfist" | "wayoftheexplodingfist"
        | "explodingfist" | "fistii" | "fist2" | "lordoftherings" | "lordoftheringsgameone"
        | "shadowsofmordor" | "sherlock" | "hampstead" | "melbournedraw" | "mugsy"
        | "mugsysrevenge" | "valhalla" | "classicracer" | "redhawk" | "kobyashinaru"
        | "terrorpods" | "gyroscope" | "starion" | "rocknroller" | "horacegoeskiing"
        | "horacegoesskiing" | "hungryhorace" | "horaceandthespiders" => Some("Melbourne House"),
        // Bug-Byte / Software Projects
        "manicminer" | "twinworld" | "spectipede" | "dungeonsanddragons" => Some("Bug-Byte"),
        "jetsetwilly" | "jetsetwillyii" | "jetsetwilly2" | "lode" | "bcquestfortires"
        | "dragonstor" | "hyperactive" => Some("Software Projects"),
        // Ocean Software
        "headoverheels" | "batman" | "matchday" | "matchdayii" | "matchday2"
        | "daleythompsonsdecathlon" | "daleythompsonssupertest" | "targetrenegade" | "renegade"
        | "robocop" | "chasehq" | "operationwolf" | "newzealandstory" | "rainbowislands"
        | "gryzor" | "platoon" | "wizball" | "hunchback" | "cobr" | "cobra" | "greenberet"
        | "arcanoid" | "arkanoid" | "shortcircuit" | "greatEscape" | "thegreatescape" => {
            Some("Ocean Software")
        }
        // Gremlin Graphics
        "wantedmontymole" | "montyontherun" | "aufwiedersehenmonty" | "jackthenipper"
        | "thingonaspring" | "thingbouncesback" | "trailblazer" | "avenger" | "wayofthetiger"
        | "deathwish3" | "supercars" | "lotusespritturboshallenge" => Some("Gremlin Graphics"),
        // Hewson Consultants
        "exolon" | "nebulus" | "uridium" | "cybernoid" | "cybernoidii" | "ranarama" | "avalon"
        | "dragontorc" | "quazatron" | "zanthrax" | "zolyx" | "eliminator" | "stormlord" => {
            Some("Hewson Consultants")
        }
        // Firebird
        "elite" | "bubblebobble" | "booty" | "thesentinel" | "sentinel" | "rebelstar"
        | "rebelstar2" | "donquixote" | "rickdangerous" | "cholo" | "stuntcar"
        | "stuntcarracer" => Some("Firebird"),
        // Microsphere
        "skooldaze" | "backtoskool" | "contactsamcruise" | "wheelie" => Some("Microsphere"),
        // A&F Software
        "chuckieegg" | "chuckieegg2" | "chuckieeggii" => Some("A&F Software"),
        // Quicksilva
        "antattack" | "3dantattack" | "zombiezombie" | "fred" | "fantasticvoyage" => {
            Some("Quicksilva")
        }
        // Beyond Software
        "lordsofmidnight" | "thelordsofmidnight" | "doomdarksrevenge" | "quake" | "psi5trading" => {
            Some("Beyond Software")
        }
        // Durell Software
        "saboteur" | "saboteur2" | "saboteurii" | "harrierattack" | "criticalmass"
        | "combatlynx" | "turboesprit" | "scuba" | "scubadive" => Some("Durell Software"),
        // Gargoyle Games
        "tirnanog" | "dundarauch" | "dun darach" | "marsport" | "heavyonmagick"
        | "heavyonthemagick" | "sweevo" | "sweevosworld" => Some("Gargoyle Games"),
        // Mikro-Gen
        "pyjamarama" | "everyonesawally" | "automania" | "herbertsdummyrun"
        | "threeweeksinparadise" | "frostbyte" => Some("Mikro-Gen"),
        // Elite Systems
        "commando" | "ghostsngoblins" | "paperboy" | "bombjack" | "airwolf" | "buggyboy"
        | "spaceharrier" | "ikariwarriors" => Some("Elite Systems"),
        // Mastertronic
        "finderskeepers" | "spellbound" | "knighttyme" | "stormbringer" | "kane" | "feud"
        | "180" | "shao-lin" | "lasersquad" => Some("Mastertronic"),
        // Level 9 Computing
        "colossaladventure" | "adventurequest" | "dungeonadventure" | "snowball"
        | "returnToEden" | "returntoeden" | "worminparadise" | "redmoon" | "lancelot" => {
            Some("Level 9 Computing")
        }
        // Vortex Software
        "highwayencounter" | "alienhighway" | "cyclone" | "tll" | "tornadolowlevel"
        | "androidone" | "androidtwo" => Some("Vortex Software"),
        // Incentive Software
        "driller" | "darkside" | "totaleclipse" | "castleMaster" | "castlemaster"
        | "montypython" | "mooncresta" => Some("Incentive Software"),
        _ => None,
    }
}

fn classify_software_house(
    base_title: &str,
    rel_path: &str,
    paren_tags: &[String],
    arch_pub: Option<&str>,
) -> String {
    // 1. Check known classic lookup first (gives original software house even for re-releases!)
    let norm = normalize_title_key(base_title);
    if let Some(h) = known_classic_house(&norm) {
        return h.to_string();
    }

    // 2. Check explicit Denied/<House> or Covertapes/<Mag> folder
    let parts: Vec<&str> = rel_path.split(['\\', '/']).collect();
    if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("Denied") {
        if let Some(h) = normalize_house_name(parts[1]) {
            return h;
        }
        return parts[1].to_string();
    }
    if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("Covertapes") {
        return format!("{} Covertapes", parts[1]);
    }
    if !parts.is_empty() && parts[0].eq_ignore_ascii_case("Compilations") {
        return "Compilations".to_string();
    }

    // 3. Check TZX Archive Info (0x32) publisher
    if let Some(p) = arch_pub {
        if let Some(h) = normalize_house_name(p) {
            return h;
        }
    }

    // 4. Check filename parenthetical publisher tag
    for tag in paren_tags {
        if let Some(h) = normalize_house_name(tag) {
            return h;
        }
    }

    "Other / Unlisted".to_string()
}

fn build_house_groups(games: &[VaultGame]) -> Vec<SoftwareHouseGroup> {
    let mut map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, g) in games.iter().enumerate() {
        map.entry(g.software_house.clone()).or_default().push(idx);
    }

    // Priority order for legendary ZX Spectrum software houses at the top of the sidebar,
    // followed by remaining houses sorted by game count (descending) then name!
    const FEATURED_HOUSES: &[&str] = &[
        "ZX Spectrum Next",
        "Ultimate Play the Game",
        "Melbourne House",
        "Codemasters",
        "Ocean Software",
        "Bug-Byte",
        "Software Projects",
        "Firebird",
        "Mastertronic",
        "Gremlin Graphics",
        "Hewson Consultants",
        "Activision",
        "Capcom",
        "Electric Dreams",
        "Odin Computer Graphics",
        "Psygnosis",
        "Imagine Software",
        "Elite Systems",
        "U.S. Gold / Kixx",
        "Durell Software",
        "Gargoyle Games",
        "Mikro-Gen",
        "Quicksilva",
        "Beyond Software",
        "Level 9 Computing",
        "Microsphere",
        "A&F Software",
        "Vortex Software",
        "Incentive Software",
        "Thor Computer Software",
        "The Hit Squad",
        "Ricochet",
        "Erbe Software",
        "Dinamic Software",
        "Zenobi Software",
    ];

    let mut groups: Vec<SoftwareHouseGroup> = map
        .into_iter()
        .map(|(name, game_indices)| SoftwareHouseGroup { name, game_indices })
        .collect();

    groups.sort_by(|a, b| {
        let a_other = a.name == "Other / Unlisted";
        let b_other = b.name == "Other / Unlisted";
        if a_other != b_other {
            return a_other.cmp(&b_other);
        }
        let a_feat = FEATURED_HOUSES.iter().position(|&f| f == a.name);
        let b_feat = FEATURED_HOUSES.iter().position(|&f| f == b.name);
        match (a_feat, b_feat) {
            (Some(ai), Some(bi)) => ai.cmp(&bi),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b
                .game_indices
                .len()
                .cmp(&a.game_indices.len())
                .then_with(|| a.name.cmp(&b.name)),
        }
    });

    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_missing_vault_dirs_return_clean_empty_catalog() {
        let missing = Path::new(r"Z:\__nonexistent_zx_vault__");
        let scanned_missing = VaultCatalog::scan_directories(missing, Some(missing), None);
        assert!(scanned_missing.games.is_empty());

        let tmp = std::env::temp_dir().join("zx_vault_empty_startup_test");
        let _ = fs::create_dir_all(&tmp);
        let scanned_empty = VaultCatalog::scan_directories(&tmp, Some(&tmp), None);
        assert!(scanned_empty.games.is_empty());
        let empty = VaultCatalog::empty_for(&tmp.to_string_lossy(), &tmp.to_string_lossy());
        assert!(empty.using_bundled_fallback);
        assert!(empty.games.is_empty());
        assert!(empty.houses.is_empty());
        let _ = fs::remove_dir(&tmp);
    }

    #[test]
    fn tracks_edition_versions_and_detects_upgrades() {
        let v10 = parse_edition_version("Epic 64 v1.0.tap", "v1.0").unwrap();
        let v11 = parse_edition_version("Epic 64 v1.1.tap", "v1.1").unwrap();
        assert!(v11 > v10);
        assert_eq!(v10.display, "v1.0");
        assert_eq!(v11.display, "v1.1");

        let mk_ed = |fname: &str, lbl: &str| TapeEdition {
            label: lbl.to_string(),
            file_name: fname.to_string(),
            rel_path: fname.to_string(),
            full_path: fname.to_string(),
            size_bytes: 1024,
            embedded_idx: None,
            is_next: false,
            version: parse_edition_version(fname, lbl),
        };

        let eds = vec![
            mk_ed("Epic 64 v1.0.tap", "v1.0"),
            mk_ed("Epic 64 v1.1.tap", "v1.1"),
        ];
        let upg = compute_version_upgrade(&eds).expect("v1.0 -> v1.1 upgrade");
        assert_eq!(upg.older_label, "v1.0");
        assert_eq!(upg.newer_label, "v1.1");
        assert_eq!(upg.latest_edition_idx, 1);

        // Beta -> Final (even when Final is unversioned release)
        let eds_bf = vec![
            mk_ed("Zezito (beta).tap", "beta"),
            mk_ed("Zezito.tap", "Original Release"),
        ];
        let upg_bf = compute_version_upgrade(&eds_bf).expect("beta -> final upgrade");
        assert_eq!(upg_bf.older_label, "beta");
        assert_eq!(upg_bf.newer_label, "final");
        assert_eq!(upg_bf.latest_edition_idx, 1);

        // Non-versioned editions should NOT trigger a false upgrade badge
        let eds_plain = vec![
            mk_ed("Jetpac.tzx", "Original Release"),
            mk_ed("Jetpac (Ricochet).tzx", "Ricochet"),
        ];
        assert!(compute_version_upgrade(&eds_plain).is_none());
    }

    #[test]
    fn vault_scanner_indexes_all_48k_128k_next_formats_and_ignores_non_games() {
        let tmp = std::env::temp_dir().join("zx_vault_formats_filter_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // Ignored non-game folders (from user archive layout)
        for folder in [
            "Adventure Flyers",
            "Adverts",
            "Manuals",
            "Maps",
            "MP3",
            "Newsletters",
            "PC Disks",
        ] {
            let d = tmp.join(folder);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("readme.pdf"), b"%PDF-1.4").unwrap();
            fs::write(d.join("should_ignore.tzx"), b"ZXTape!\x1a\x01\x14").unwrap();
            fs::write(d.join("track.mp3"), b"ID3").unwrap();
        }

        // Playable 48K/128K/Next folders & formats
        let playable_files: &[(&str, &str, Vec<u8>)] = &[
            ("+3 Disks", "Dizzy.dsk", vec![0u8; 512]),
            ("+D Disks", "SabreWulf.mgt", vec![0u8; 512]),
            ("Interface 2 Roms", "Jetpac.rom", vec![0xF3u8; 16384]),
            ("Interface 2 Roms", "TooBigSystemRom.rom", vec![0u8; 32768]), // must be ignored (>16K)
            ("Microdrive Cartridges", "Shadowfire.mdr", vec![0u8; 543]),
            ("Opus Disks", "Elite.opd", vec![0u8; 512]),
            ("Other Tapes", "ManicMiner.pzx", b"PZXT\x02\x00\x00\x00\x01\x00".to_vec()),
            ("Other Tapes", "ChuckieEgg.csw", vec![0u8; 64]),
            ("Tzx", "AticAtac.tzx", b"ZXTape!\x1a\x01\x14".to_vec()),
            ("Tzx", "CobraCommand.tap", vec![0u8; 32]),
            ("Tzx", "Manual.pdf", b"%PDF-1.7".to_vec()), // must be ignored
            ("Tzx", "Map.png", b"\x89PNG".to_vec()),     // must be ignored
            ("Wafadrive", "AntAttack.wdr", vec![0u8; 256]),
            ("Next", "ZezitoNext.nex", b"NextV1.2".to_vec()),
        ];

        for (dir, name, bytes) in playable_files {
            let d = tmp.join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(name), bytes).unwrap();
        }

        let cat = VaultCatalog::scan_directories(&tmp, None, None);
        let names: Vec<String> = cat
            .games
            .iter()
            .flat_map(|g| g.editions.iter().map(|e| e.file_name.clone()))
            .collect();

        assert!(names.iter().any(|n| n == "Dizzy.dsk"));
        assert!(names.iter().any(|n| n == "SabreWulf.mgt"));
        assert!(names.iter().any(|n| n == "Jetpac.rom"));
        assert!(names.iter().any(|n| n == "Shadowfire.mdr"));
        assert!(names.iter().any(|n| n == "Elite.opd"));
        assert!(names.iter().any(|n| n == "ManicMiner.pzx"));
        assert!(names.iter().any(|n| n == "ChuckieEgg.csw"));
        assert!(names.iter().any(|n| n == "AticAtac.tzx"));
        assert!(names.iter().any(|n| n == "CobraCommand.tap"));
        assert!(names.iter().any(|n| n == "AntAttack.wdr"));
        assert!(names.iter().any(|n| n == "ZezitoNext.nex"));

        // Non-games and >16K ROMs must NOT be indexed
        assert!(!names.iter().any(|n| n == "should_ignore.tzx"));
        assert!(!names.iter().any(|n| n == "readme.pdf"));
        assert!(!names.iter().any(|n| n == "Manual.pdf"));
        assert!(!names.iter().any(|n| n == "Map.png"));
        assert!(!names.iter().any(|n| n == "TooBigSystemRom.rom"));

        // Next game classified as is_next
        let next_ed = cat
            .games
            .iter()
            .flat_map(|g| g.editions.iter())
            .find(|e| e.file_name == "ZezitoNext.nex")
            .unwrap();
        assert!(next_ed.is_next);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sync_sources_to_library_copies_playable_games_and_is_incremental() {
        let base = std::env::temp_dir().join("zx_vault_copy_library_test");
        let _ = fs::remove_dir_all(&base);
        let src_classic = base.join("source_classic");
        let src_next = base.join("source_next");
        let lib_dir = base.join("speccy_library");
        fs::create_dir_all(src_classic.join("Tzx")).unwrap();
        fs::create_dir_all(src_classic.join("Manuals")).unwrap();
        fs::create_dir_all(src_next.join("CoolNextGame")).unwrap();

        fs::write(src_classic.join("Tzx").join("Jetpac.tzx"), b"ZXTape!\x1a\x01\x14").unwrap();
        fs::write(src_classic.join("Tzx").join("Notes.pdf"), b"%PDF-1.7").unwrap();
        fs::write(src_classic.join("Manuals").join("Ignored.tzx"), b"ZXTape!\x1a\x01\x14").unwrap();
        fs::write(src_next.join("CoolNextGame").join("game.nex"), b"NextV1.2DATA").unwrap();
        fs::write(src_next.join("CoolNextGame").join("level1.bin"), b"\x01\x02\x03\x04").unwrap();

        // First sync: copies Jetpac.tzx, game.nex, and sibling level1.bin; skips Manuals & Notes.pdf
        let s1 = sync_sources_to_library(&src_classic, Some(&src_next), &lib_dir, None).unwrap();
        assert_eq!(s1.copied, 3);
        assert_eq!(s1.skipped_existing, 0);
        assert_eq!(s1.failed, 0);
        assert!(lib_dir.join("Classic").join("Tzx").join("Jetpac.tzx").is_file());
        assert!(!lib_dir.join("Classic").join("Tzx").join("Notes.pdf").exists());
        assert!(!lib_dir.join("Classic").join("Manuals").exists());
        assert!(lib_dir.join("Next").join("CoolNextGame").join("game.nex").is_file());
        assert!(lib_dir.join("Next").join("CoolNextGame").join("level1.bin").is_file());
        // Original source untouched
        assert!(src_classic.join("Tzx").join("Jetpac.tzx").is_file());

        // Second sync: skips all 3 existing files (O(1) incremental)
        let s2 = sync_sources_to_library(&src_classic, Some(&src_next), &lib_dir, None).unwrap();
        assert_eq!(s2.copied, 0);
        assert_eq!(s2.skipped_existing, 3);

        // Verify effective_vault_roots switches between pointer and library modes
        let (p_tzx, p_nex) = effective_vault_roots(
            false,
            &src_classic.to_string_lossy(),
            &src_next.to_string_lossy(),
            &lib_dir.to_string_lossy(),
        );
        assert_eq!(PathBuf::from(&p_tzx), src_classic);
        assert_eq!(PathBuf::from(&p_nex), src_next);

        let (c_tzx, c_nex) = effective_vault_roots(
            true,
            &src_classic.to_string_lossy(),
            &src_next.to_string_lossy(),
            &lib_dir.to_string_lossy(),
        );
        assert_eq!(PathBuf::from(&c_tzx), lib_dir.join("Classic"));
        assert_eq!(PathBuf::from(&c_nex), lib_dir.join("Next"));

        let _ = fs::remove_dir_all(&base);
    }
}
