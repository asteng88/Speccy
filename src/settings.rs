//! Persistent user preferences stored atomically in `media_cache/user_settings.json`.
//! Restores theme, tape loader speed (Instaload / Original Tape 1x), tape sound, master sound,
//! CRT scanlines, input mapping, browse/preview mode, selected house/letter, panel collapse states,
//! background scanner pause state, and per-`.tzx` 48K/128K machine overrides on every launch.

use crate::next_dev::NextDevConfig;
use crate::media::resolve_media_dir;
use crate::spectrum::{LoadSpeedMode, MachineModel};
use modernrust::{IconStyle, ThemePreset};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// Tracks the last played edition/version of a game so Speccy can flag newer versions in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedVersion {
    pub last_played_file: String,
    pub last_played_version: String,
    pub latest_known_version: String,
}

const SETTINGS_VERSION: u32 = 1;

fn default_version() -> u32 {
    SETTINGS_VERSION
}
fn default_theme() -> String {
    "FluentDark".to_string()
}
fn default_icon_style() -> String {
    "duotone".to_string()
}
fn default_true() -> bool {
    true
}
fn default_load_speed() -> LoadSpeedMode {
    LoadSpeedMode::Instaload
}
fn default_browse_mode() -> String {
    "houses".to_string()
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MachineFilter {
    Both,
    Only48k,
    Only128k,
    OnlyTc2048,
    OnlyNext,
}

fn default_machine_filter() -> MachineFilter {
    MachineFilter::Both
}

fn default_tzx_vault_path() -> String {
    crate::vault::DEFAULT_VAULT_ROOT.to_string()
}

fn default_next_vault_path() -> String {
    crate::vault::DEFAULT_NEXT_ROOT.to_string()
}

fn default_library_path() -> String {
    crate::vault::resolve_default_library_dir()
        .to_string_lossy()
        .to_string()
}

fn default_key_bindings_path() -> String {
    crate::keybindings::resolve_default_key_bindings_dir()
        .to_string_lossy()
        .to_string()
}

fn default_code_sheets_path() -> String {
    crate::codesheets::resolve_default_code_sheets_dir()
        .to_string_lossy()
        .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HouseSortMode {
    Featured,
    NameAsc,
    NameDesc,
}

fn default_house_sort() -> HouseSortMode {
    HouseSortMode::Featured
}

fn default_preview_mode() -> String {
    "both".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_icon_style")]
    pub icon_style: String,
    #[serde(default = "default_load_speed")]
    pub load_speed: LoadSpeedMode,
    #[serde(default = "default_true")]
    pub tape_sound: bool,
    #[serde(default)]
    pub audio_muted: bool,
    #[serde(default = "default_true")]
    pub crt_scanlines: bool,
    #[serde(default = "default_true")]
    pub arrow_qaop: bool,
    #[serde(default = "default_browse_mode")]
    pub browse_mode: String,
    #[serde(default = "default_machine_filter")]
    pub machine_filter: MachineFilter,
    #[serde(default = "default_house_sort")]
    pub house_sort: HouseSortMode,
    #[serde(default = "default_preview_mode")]
    pub preview_mode: String,
    #[serde(default)]
    pub selected_house_name: Option<String>,
    #[serde(default)]
    pub selected_letter: Option<char>,
    #[serde(default)]
    pub left_collapsed: bool,
    #[serde(default)]
    pub inspector_collapsed: bool,
    #[serde(default)]
    pub scanner_paused: bool,
    /// Set to `true` after the user dismisses (or completes) the one-time first-run indexing notice.
    #[serde(default)]
    pub first_run_notice_shown: bool,
    /// Folder scanned for classic 48K/128K `.tzx` tapes (default `E:\TZX Vault\Tzx`).
    #[serde(default = "default_tzx_vault_path")]
    pub tzx_vault_path: String,
    /// Folder scanned for ZX Spectrum Next `.nex` games (default `E:\TZX Vault\Next`).
    #[serde(default = "default_next_vault_path")]
    pub next_vault_path: String,
    /// When `false` (default), Speccy keeps games in their original storage folders (pointer only).
    /// When `true`, Speccy copies playable games into `library_path` and indexes/runs from there.
    #[serde(default)]
    pub copy_to_library: bool,
    /// Managed Library folder used when `copy_to_library` is enabled (defaults to `<Speccy install dir>\library`).
    #[serde(default = "default_library_path")]
    pub library_path: String,
    /// Folder containing per-game `.md` key-bindings documentation (auto-installed on initial setup).
    #[serde(default = "default_key_bindings_path")]
    pub key_bindings_path: String,
    /// Folder containing per-game code sheets & verified bypass POKEs (auto-installed on initial setup).
    #[serde(default = "default_code_sheets_path")]
    pub code_sheets_path: String,
    /// When enabled, automatically applies verified entry-code bypass POKEs once tape loading finishes.
    #[serde(default)]
    pub auto_bypass_protection: bool,
    /// Per-TZX manual machine override chosen by the user (`F6` or Edition Picker `Play 48K`/`Play 128K`/`Play TC2048`).
    #[serde(default)]
    pub preferred_models: HashMap<String, MachineModel>,
    /// Next Developer Loop configuration (watched folder, assembler, entry .asm, output .nex).
    #[serde(default)]
    pub next_dev: NextDevConfig,
    /// Per-game edition/version history keyed by normalized game title for "Newer version available" badges.
    #[serde(default)]
    pub tracked_versions: HashMap<String, TrackedVersion>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            theme: default_theme(),
            icon_style: default_icon_style(),
            load_speed: default_load_speed(),
            tape_sound: true,
            audio_muted: false,
            crt_scanlines: true,
            arrow_qaop: true,
            browse_mode: default_browse_mode(),
            machine_filter: default_machine_filter(),
            house_sort: default_house_sort(),
            preview_mode: default_preview_mode(),
            selected_house_name: None,
            selected_letter: None,
            left_collapsed: false,
            inspector_collapsed: false,
            scanner_paused: false,
            first_run_notice_shown: false,
            tzx_vault_path: default_tzx_vault_path(),
            next_vault_path: default_next_vault_path(),
            copy_to_library: false,
            library_path: default_library_path(),
            key_bindings_path: default_key_bindings_path(),
            code_sheets_path: default_code_sheets_path(),
            auto_bypass_protection: false,
            preferred_models: HashMap::new(),
            next_dev: NextDevConfig::default(),
            tracked_versions: HashMap::new(),
        }
    }
}

impl UserSettings {
    pub fn file_path() -> PathBuf {
        resolve_media_dir().join("user_settings.json")
    }

    pub fn load() -> Self {
        let path = Self::file_path();
        if let Ok(text) = fs::read_to_string(&path) {
            let clean = text.trim_start_matches('\u{feff}');
            if let Ok(mut s) = serde_json::from_str::<UserSettings>(clean) {
                s.version = SETTINGS_VERSION;
                return s;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::file_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }

    pub fn theme_preset(&self) -> ThemePreset {
        ThemePreset::from_name(&self.theme).unwrap_or(ThemePreset::FluentDark)
    }

    pub fn theme_key(preset: ThemePreset) -> &'static str {
        preset.id()
    }

    pub fn icon_style_enum(&self) -> IconStyle {
        IconStyle::from_name(&self.icon_style).unwrap_or(IconStyle::Duotone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_user_settings_json() {
        let mut s = UserSettings::default();
        s.theme = "Dracula".to_string();
        s.load_speed = LoadSpeedMode::OriginalTapeSpeed;
        s.tape_sound = false;
        s.audio_muted = true;
        s.crt_scanlines = false;
        s.arrow_qaop = false;
        s.browse_mode = "az".to_string();
        s.machine_filter = MachineFilter::OnlyNext;
        s.house_sort = HouseSortMode::NameDesc;
        s.tzx_vault_path = r"D:\Games\Tzx".to_string();
        s.next_vault_path = r"D:\Games\Next".to_string();
        s.copy_to_library = true;
        s.library_path = r"C:\Speccy\library".to_string();
        s.key_bindings_path = r"D:\Games\key_bindings".to_string();
        s.code_sheets_path = r"D:\Games\code_sheets".to_string();
        s.auto_bypass_protection = true;
        s.preview_mode = "gameplay".to_string();
        s.selected_house_name = Some("Ocean Software".to_string());
        s.selected_letter = Some('M');
        s.left_collapsed = true;
        s.inspector_collapsed = true;
        s.scanner_paused = true;
        s.preferred_models
            .insert("A/ACE 2 - 128k.tzx".to_string(), MachineModel::Spectrum128k);

        let json = serde_json::to_string_pretty(&s).unwrap();
        let parsed: UserSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
        assert_eq!(parsed.theme_preset(), ThemePreset::Dracula);
    }
}
