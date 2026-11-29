//! Full TZX Vault scanner, Software House classifier, Alphabetical indexer, and Duplicate/Edition grouper.
//! Scans `E:\TZX Vault\Tzx` (skipping macOS `._*` junk files) and caches the catalog to `vault_cache.json`.

use crate::games::GAMES;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const DEFAULT_VAULT_ROOT: &str = r"E:\TZX Vault\Tzx";
pub const DEFAULT_NEXT_ROOT: &str = r"E:\TZX Vault\Next";
const CACHE_VERSION: u32 = 2;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultGame {
    pub title: String,
    pub sort_key: String,
    pub first_letter: char, // 'A'..='Z' or '#'
    pub software_house: String,
    pub year: Option<String>,
    pub editions: Vec<TapeEdition>,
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
                entry.editions.push(TapeEdition {
                    label,
                    file_name,
                    rel_path,
                    full_path: path.to_string_lossy().to_string(),
                    size_bytes: *size_bytes,
                    embedded_idx: None,
                    is_next: true,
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

            entry.editions.push(TapeEdition {
                label,
                file_name,
                rel_path,
                full_path: path.to_string_lossy().to_string(),
                size_bytes: *size_bytes,
                embedded_idx,
                is_next: false,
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
            games.push(VaultGame {
                title,
                sort_key,
                first_letter,
                software_house: best_house,
                year: acc.year,
                editions: acc.editions,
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
            walk_vault_files(&path, allow_tzx, allow_nex, from_next_root, out, progress);
        } else if name_str.len() > 4 {
            let ext = &name_str[name_str.len() - 4..];
            let is_tzx = allow_tzx && ext.eq_ignore_ascii_case(".tzx");
            let is_nex = allow_nex && ext.eq_ignore_ascii_case(".nex");
            if is_tzx || is_nex {
                let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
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
/// `AlienNeoplasma_EN.nex` -> `("Alien Neoplasma", "EN")`.
fn parse_nex_filename(file_name: &str) -> (String, String) {
    let stem = file_name
        .strip_suffix(".nex")
        .or_else(|| file_name.strip_suffix(".NEX"))
        .unwrap_or(file_name)
        .trim();

    let mut base = stem.to_string();
    let mut edition_label = String::new();

    // Detect trailing language suffix like _EN, _RU, _SP, _ES, _DE, _FR, _IT, _PT
    const LANG_SUFFIXES: &[&str] = &["EN", "ES", "SP", "RU", "DE", "FR", "IT", "PT", "PL", "NL"];
    for sep in ['_', '-', ' '] {
        if let Some(pos) = base.rfind(sep) {
            let tail = base[pos + 1..].trim();
            if LANG_SUFFIXES.iter().any(|l| tail.eq_ignore_ascii_case(l)) && pos >= 2 {
                edition_label = tail.to_ascii_uppercase();
                base = base[..pos].trim().to_string();
                break;
            }
        }
    }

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

fn folder_hint(rel_path: &str) -> Option<String> {
    let parts: Vec<&str> = rel_path.split(['\\', '/']).collect();
    if parts.len() >= 2 {
        let top = parts[0];
        if top.eq_ignore_ascii_case("SPA2")
            || top.eq_ignore_ascii_case("Compilations")
            || top.eq_ignore_ascii_case("Covertapes")
            || top.eq_ignore_ascii_case("v1.20 Files")
        {
            return Some(parts[..parts.len() - 1].join("/"));
        }
    }
    None
}

/// Extracts `(base_title, edition_label, parenthetical_tags)` from a `.tzx` filename.
fn parse_filename(file_name: &str) -> (String, String, Vec<String>) {
    let stem = file_name
        .strip_suffix(".tzx")
        .or_else(|| file_name.strip_suffix(".TZX"))
        .unwrap_or(file_name)
        .trim();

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
        " - Text Only",
        " - Side ",
        " - Tape ",
        " - Part ",
        " - Easy",
        " - Hard",
        " - Re-Release",
        " - Release",
        " v1.",
        " v2.",
        " v3.",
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

fn normalize_title_key(title: &str) -> String {
    let mut s = String::with_capacity(title.len());
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch.to_ascii_lowercase());
        }
    }
    s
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
}
