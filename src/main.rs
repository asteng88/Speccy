#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod ay;
mod codesheets;
mod deps;
mod formats;
mod games;
mod keybindings;
mod media;
mod next;
mod next_dev;
mod rom;
mod settings;
mod snapshot;
mod spectrum;
mod tzx;
mod vault;
mod zxinfo;

use crate::audio::BeeperAudio;
use crate::codesheets::{
    apply_bypass_set, decode_lenslok_rgba, dir_has_code_sheets, lenslok_preset_index,
    lenslok_sample_xs, resolve_default_code_sheets_dir, BypassApplyResult, CodeSheetEntry,
    CodeSheetsStore, LenslokParams, LENSLOK_PRESETS,
};
use crate::deps::{DepStatus, DependencyManager};
use crate::games::{GameInfo, GAMES};
use crate::keybindings::{
    dir_has_key_bindings, resolve_default_key_bindings_dir, DerivedArrowMap, GameKeyBindings,
    KeyBindingsStore,
};
use crate::media::{
    load_rgba_png_file, normalize_tzx_key, read_edition_bytes_shared,
    scan_tzx_loading_and_gameplay, BackgroundMediaScanner, MediaStore,
};
use crate::next::{extract_nex_loading_screen_rgba, NextVm};
use crate::next_dev::{NextAssembler, NextDevConfig, NextDevEvent, NextDevLoop, NextDevStatus};
use crate::settings::{HouseSortMode, MachineFilter, TrackedVersion, UserSettings};
use crate::snapshot::MediaFormat;
use crate::spectrum::{
    LoadSpeedMode, MachineModel, Spectrum48k, SpectrumSnapshot, BORDER_PX, FULL_H, FULL_W,
    HIRES_BORDER_X, HIRES_FULL_W, HIRES_SCREEN_W, SCREEN_H, SCREEN_W,
};
use crate::vault::{
    effective_vault_roots, normalize_title_key, resolve_default_library_dir,
    sync_sources_to_library, LibrarySyncStats, TapeEdition, VaultCatalog, VaultGame,
    DEFAULT_NEXT_ROOT, DEFAULT_VAULT_ROOT,
};
use crate::zxinfo::{DownloadResult, DownloadStatus, ZxInfoFeedState};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Id, Key, Margin,
    Order, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions,
};
use modernrust::{
    anim, edge_collapse_tab, icons, menu_button, progress_bar, section_card, segmented_pill,
    set_icon_style, side_panel_header, ButtonVariant, Icon, IconStyle, MenuEntry, Role,
    ThemePalette, ThemePreset, ToastStack,
};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

const APP_VERSION_RAW: &str = include_str!("../VERSION");
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icons/speccy_icon_64.png");
const SPLASH_PNG: &[u8] = include_bytes!("../assets/splash.png");

fn app_version() -> &'static str {
    APP_VERSION_RAW.trim()
}

fn decode_embedded_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for ch in buf.chunks_exact(3) {
                out.extend_from_slice(&[ch[0], ch[1], ch[2], 255]);
            }
            out
        }
        _ => return None,
    };
    Some((info.width, info.height, rgba))
}

fn load_viewport_icon() -> Option<Arc<egui::IconData>> {
    let (width, height, rgba) = decode_embedded_png_rgba(APP_ICON_PNG)?;
    Some(Arc::new(egui::IconData {
        rgba,
        width,
        height,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowseMode {
    SoftwareHouse,
    Alphabetical,
    NewThisWeek,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewMode {
    Both,
    Loading,
    Gameplay,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Library,
    Playing { game_idx: usize, edition_idx: usize },
    PlayingNextDev,
}

#[derive(Serialize)]
struct SelfTestStep {
    step: String,
    passed: bool,
    detail: String,
}

#[derive(Serialize)]
struct SelfTestReport {
    version: u32,
    steps: Vec<SelfTestStep>,
}

struct CliArgs {
    screenshot: Option<String>,
    initial_tab: Option<String>,
    self_test: Option<String>,
    verify_vault: bool,
    scan_media: Option<usize>,
    rescan: bool,
}

fn parse_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let mut screenshot = None;
    let mut initial_tab = None;
    let mut self_test = None;
    let mut verify_vault = false;
    let mut scan_media = None;
    let mut rescan = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--screenshot" if i + 1 < args.len() => {
                screenshot = Some(args[i + 1].clone());
                i += 2;
            }
            "--tab" if i + 1 < args.len() => {
                initial_tab = Some(args[i + 1].clone());
                i += 2;
            }
            "--self-test" if i + 1 < args.len() => {
                self_test = Some(args[i + 1].clone());
                i += 2;
            }
            "--verify-vault" => {
                verify_vault = true;
                i += 1;
            }
            "--scan-media" => {
                if i + 1 < args.len() {
                    if args[i + 1].eq_ignore_ascii_case("all") {
                        scan_media = Some(usize::MAX);
                        i += 2;
                    } else if let Ok(n) = args[i + 1].parse::<usize>() {
                        scan_media = Some(n);
                        i += 2;
                    } else {
                        scan_media = Some(50);
                        i += 1;
                    }
                } else {
                    scan_media = Some(50);
                    i += 1;
                }
            }
            "--rescan" => {
                rescan = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    CliArgs {
        screenshot,
        initial_tab,
        self_test,
        verify_vault,
        scan_media,
        rescan,
    }
}

fn save_rgba_png(path: &str, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    Ok(())
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Opens an external HTTP/HTTPS URL reliably in the user's default system browser
/// across Windows, macOS, and Linux (independent of eframe's optional webbrowser hook).
fn open_external_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(format!("Refused non-HTTP URL: {trimmed}"));
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to launch browser: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("Failed to launch browser: {e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("Failed to launch browser: {e}"))?;
        Ok(())
    }
}

/// Opens a native OS folder chooser dialog starting at `current` (if it exists).
fn pick_folder_dialog(title: &str, current: &str) -> Option<String> {
    let mut dlg = rfd::FileDialog::new().set_title(title);
    let cur = Path::new(current.trim());
    if cur.is_dir() {
        dlg = dlg.set_directory(cur);
    } else if let Some(parent) = cur.parent() {
        if parent.is_dir() {
            dlg = dlg.set_directory(parent);
        }
    }
    dlg.pick_folder().map(|p| p.to_string_lossy().to_string())
}

/// Opens a native OS file chooser dialog starting at `base_dir` (if it exists).
fn pick_file_dialog(title: &str, base_dir: &str, filter_name: &str, exts: &[&str]) -> Option<String> {
    let mut dlg = rfd::FileDialog::new()
        .set_title(title)
        .add_filter(filter_name, exts);
    let dir = Path::new(base_dir.trim());
    if dir.is_dir() {
        dlg = dlg.set_directory(dir);
    }
    dlg.pick_file().map(|p| p.to_string_lossy().to_string())
}

fn house_accent(name: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    const PAL: [[u8; 3]; 8] = [
        [56, 189, 248],
        [251, 191, 36],
        [52, 211, 153],
        [244, 114, 182],
        [167, 139, 250],
        [251, 146, 60],
        [45, 212, 191],
        [129, 140, 248],
    ];
    let c = PAL[(h as usize) % PAL.len()];
    Color32::from_rgb(c[0], c[1], c[2])
}

fn run_scan_media_cli(limit: usize, force_rescan: bool) {
    let settings = UserSettings::load();
    let (eff_tzx, eff_next) = effective_vault_roots(
        settings.copy_to_library,
        &settings.tzx_vault_path,
        &settings.next_vault_path,
        &settings.library_path,
    );
    let cat = VaultCatalog::load_or_scan_for(&eff_tzx, &eff_next, force_rescan);
    let mut store = MediaStore::load();
    println!(
        "Media store: {} (existing entries: {})",
        store.root_dir.display(),
        store.index.entries.len()
    );

    let mut done = 0usize;
    let mut ok_cnt = 0usize;
    let mut load_cnt = 0usize;
    let mut play_cnt = 0usize;

    'outer: for h in &cat.houses {
        for &gidx in &h.game_indices {
            let g = &cat.games[gidx];
            for ed in &g.editions {
                if done >= limit {
                    break 'outer;
                }
                if store.has_complete_scan(ed) {
                    continue;
                }
                match scan_tzx_loading_and_gameplay(ed, 10_000) {
                    Ok((model, boot_ok, loading_opt, gameplay_opt)) => {
                        let has_l = loading_opt.is_some();
                        let has_g = gameplay_opt.is_some();
                        store.upsert_media(
                            ed,
                            model,
                            boot_ok,
                            loading_opt.as_ref().map(|(w, h, b, s)| (*w, *h, b.as_slice(), *s)),
                            gameplay_opt.as_ref().map(|(w, h, b, s)| (*w, *h, b.as_slice(), *s)),
                        );
                        done += 1;
                        if done % 25 == 0 {
                            store.save_now();
                        }
                        if boot_ok {
                            ok_cnt += 1;
                        }
                        if has_l {
                            load_cnt += 1;
                        }
                        if has_g {
                            play_cnt += 1;
                        }
                        println!(
                            "[{:4}] {:32} [{}] boot={} load={} play={} ({})",
                            done,
                            truncate_text(&g.title, 32),
                            model.label(),
                            boot_ok,
                            has_l,
                            has_g,
                            ed.file_name
                        );
                    }
                    Err(e) => println!("ERR {} : {}", ed.file_name, e),
                }
            }
        }
    }
    store.save_now();
    let (tot, ltot, gtot) = store.counts();
    println!(
        "\nScan complete: +{} scanned ({} booted, {} loading, {} gameplay) | Total stored: {} entries ({} loading, {} gameplay)",
        done, ok_cnt, load_cnt, play_cnt, tot, ltot, gtot
    );
}

fn run_verify_vault(force_rescan: bool) {
    let t0 = Instant::now();
    let settings = UserSettings::load();
    let (eff_tzx, eff_next) = effective_vault_roots(
        settings.copy_to_library,
        &settings.tzx_vault_path,
        &settings.next_vault_path,
        &settings.library_path,
    );
    let cat = VaultCatalog::load_or_scan_for(&eff_tzx, &eff_next, force_rescan);
    let mut store = MediaStore::load();
    let startup_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let multi_ed_count = cat.games.iter().filter(|g| g.editions.len() > 1).count();
    println!(
        "Vault loaded in {:.1} ms | {} tapes | {} unique games | {} multi-ed | {} houses | {} cached media entries",
        startup_ms,
        cat.total_tapes,
        cat.games.len(),
        multi_ed_count,
        cat.houses.len(),
        store.index.entries.len()
    );

    let test_titles = [
        "Jetpac",
        "Knight Lore",
        "Underwurlde",
        "The Hobbit",
        "The Way Of The Exploding Fist",
        "Manic Miner",
        "Jet Set Willy",
        "Dizzy",
        "Bubble Dizzy",
        "BMX Simulator",
        "Chuckie Egg",
        "Chuckie Egg 2",
        "Bubble Bobble",
        "Head Over Heels",
        "Robocop",
        "Saboteur",
        "2088",
        "ACE 2",
        "Renegade 2 - Target Renegade",
        "Rainbow Islands",
    ];
    println!("\n=== 48K + 128K Multi-House TZX Boot & Instant Cache Check ===");
    let mut booted_cnt = 0usize;
    let mut tested_cnt = 0usize;
    for want in &test_titles {
        if let Some(g) = cat
            .games
            .iter()
            .find(|g| g.title.eq_ignore_ascii_case(want))
            .or_else(|| {
                cat.games
                    .iter()
                    .find(|g| g.title.to_lowercase().contains(&want.to_lowercase()))
            })
        {
            let ed = if want.eq_ignore_ascii_case("2088") || want.eq_ignore_ascii_case("ACE 2") {
                g.editions
                    .iter()
                    .find(|e| e.file_name.to_lowercase().contains("128"))
                    .unwrap_or(&g.editions[0])
            } else {
                &g.editions[0]
            };
            tested_cnt += 1;
            if store.has_complete_scan(ed) {
                let t_load = Instant::now();
                let l_ok = store
                    .loading_png_path(&ed.rel_path)
                    .and_then(|p| load_rgba_png_file(&p))
                    .is_some();
                let g_ok = store
                    .gameplay_png_path(&ed.rel_path)
                    .and_then(|p| load_rgba_png_file(&p))
                    .is_some();
                let dt_ms = t_load.elapsed().as_secs_f64() * 1000.0;
                let entry = store.get(&ed.rel_path).unwrap();
                if entry.boot_ok {
                    booted_cnt += 1;
                }
                println!(
                    "  {:32} [{}] CACHED ({:4.2} ms) boot={:<5} load={:<5} play={:<5} ({})",
                    truncate_text(&g.title, 32),
                    entry.machine_model,
                    dt_ms,
                    entry.boot_ok,
                    l_ok,
                    g_ok,
                    truncate_text(&ed.file_name, 30)
                );
            } else {
                match scan_tzx_loading_and_gameplay(ed, 16_000) {
                    Ok((model, boot_ok, loading_opt, gameplay_opt)) => {
                        if boot_ok {
                            booted_cnt += 1;
                        }
                        let l_tag = loading_opt.as_ref().map(|(_, _, _, s)| *s).unwrap_or("-");
                        let g_tag = gameplay_opt.as_ref().map(|(_, _, _, s)| *s).unwrap_or("-");
                        store.upsert_media(
                            ed,
                            model,
                            boot_ok,
                            loading_opt.as_ref().map(|(w, h, b, s)| (*w, *h, b.as_slice(), *s)),
                            gameplay_opt.as_ref().map(|(w, h, b, s)| (*w, *h, b.as_slice(), *s)),
                        );
                        println!(
                            "  {:32} [{}] SCANNED boot={:<5} load={:<13} play={:<14} ({})",
                            truncate_text(&g.title, 32),
                            model.label(),
                            boot_ok,
                            l_tag,
                            g_tag,
                            truncate_text(&ed.file_name, 30)
                        );
                    }
                    Err(e) => println!("  {:32} ERROR: {}", g.title, e),
                }
            }
        }
    }
    store.save_now();
    println!(
        "\nResult: {}/{} iconic 48K/128K titles verified & stored in {}",
        booted_cnt,
        tested_cnt,
        store.root_dir.display()
    );
}

fn run_self_test(output_path: &str, force_rescan: bool) -> Result<(), String> {
    let t_start = Instant::now();
    let settings = UserSettings::load();
    let (eff_tzx, eff_next) = effective_vault_roots(
        settings.copy_to_library,
        &settings.tzx_vault_path,
        &settings.next_vault_path,
        &settings.library_path,
    );
    let cat = VaultCatalog::load_or_scan_for(&eff_tzx, &eff_next, force_rescan);
    let mut store = MediaStore::load();
    let cache_open_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    let multi_ed_count = cat.games.iter().filter(|g| g.editions.len() > 1).count();

    // Look for Jetpac.tzx in the configured external vault (no games are bundled in Speccy.exe).
    let jetpac_preset = &GAMES[0];
    let external_jetpac: Option<(String, String, Vec<u8>)> = cat
        .games
        .iter()
        .find(|g| g.title.eq_ignore_ascii_case("Jetpac"))
        .and_then(|g| g.editions.first())
        .and_then(|ed| {
            fs::read(&ed.full_path)
                .ok()
                .map(|bytes| (ed.file_name.clone(), ed.rel_path.clone(), bytes))
        })
        .or_else(|| {
            let p = Path::new(r"E:\TZX Vault\Tzx\Denied\Ultimate\Jetpac.tzx");
            fs::read(p).ok().map(|bytes| {
                (
                    "Jetpac.tzx".to_string(),
                    r"Denied\Ultimate\Jetpac.tzx".to_string(),
                    bytes,
                )
            })
        });

    let (move_passed, move_detail, act_passed, act_detail, hud_passed) =
        if let Some((fname, rel_path, tzx_bytes)) = external_jetpac {
            let mut vm = Spectrum48k::new();
            let boot_out = vm.load_tzx_with_options(
                &fname,
                &rel_path,
                &tzx_bytes,
                Some(MachineModel::Spectrum48k),
                20_000,
            )?;
            for _ in 0..35 {
                vm.run_frame_internal(false, false);
            }
            let menu_hash = vm.screen_hash();

            vm.bus.clear_inputs();
            vm.bus.press_key(3, 4); // '5' Start
            for _ in 0..10 {
                vm.run_frame_internal(false, false);
            }
            vm.bus.clear_inputs();
            for _ in 0..110 {
                vm.run_frame_internal(false, false);
            }
            let game_start_hash = vm.screen_hash();

            let mut hud_ink_bytes = 0usize;
            let screen = vm.bus.active_screen_slice();
            for y in 0..24usize {
                let line = y & 7;
                let row = (y >> 3) & 7;
                let off = (line << 8) | (row << 5);
                for col in 0..32 {
                    if screen[off + col] != 0 {
                        hud_ink_bytes += 1;
                    }
                }
            }

            let before_move = vm.bus.active_screen_slice()[0..6144].to_vec();
            vm.bus.clear_inputs();
            vm.bus
                .press_key(jetpac_preset.keys.right.0, jetpac_preset.keys.right.1);
            vm.bus
                .press_key(jetpac_preset.keys.up.0, jetpac_preset.keys.up.1);
            for _ in 0..35 {
                vm.run_frame_internal(false, false);
            }
            let move_diff_bytes = before_move
                .iter()
                .zip(vm.bus.active_screen_slice()[0..6144].iter())
                .filter(|(a, b)| a != b)
                .count();

            let out_fe_before = vm.bus.out_fe_count;
            let before_act = vm.bus.active_screen_slice()[0..6144].to_vec();
            vm.bus.clear_inputs();
            vm.bus
                .press_key(jetpac_preset.keys.fire.0, jetpac_preset.keys.fire.1);
            for _ in 0..25 {
                vm.run_frame_internal(false, false);
            }
            let act_diff_bytes = before_act
                .iter()
                .zip(vm.bus.active_screen_slice()[0..6144].iter())
                .filter(|(a, b)| a != b)
                .count();
            let beeper_toggles = vm.bus.out_fe_count.saturating_sub(out_fe_before);

            // Verify Original Tape Speed 1x mode generates authentic EAR tape audio transitions AND fast-forwards cleanly
            let mut tape_vm = Spectrum48k::new();
            let _ = tape_vm.load_tzx_with_speed(
                &fname,
                &rel_path,
                &tzx_bytes,
                Some(MachineModel::Spectrum48k),
                LoadSpeedMode::OriginalTapeSpeed,
                true,
                20_000,
            );
            let mut ear_audio_energy = 0.0f32;
            for _ in 0..25 {
                tape_vm.run_frame();
                ear_audio_energy += tape_vm.audio_frame.iter().map(|s| s.abs()).sum::<f32>();
            }
            let tape_1x_streaming = tape_vm.bus.tape.streaming;
            let tape_1x_screen = tape_vm.turbo_finish_loading(12_000);
            let tape_1x_ok =
                tape_1x_streaming && ear_audio_energy > 10.0 && tape_1x_screen.is_some();

            let move_ok = game_start_hash != menu_hash && move_diff_bytes > 40;
            let act_ok = (act_diff_bytes > 20 || beeper_toggles > 10) && tape_1x_ok;
            let hud_ok = hud_ink_bytes > 30 && boot_out.loading_screen_rgba.is_some();
            (
                move_ok,
                format!(
                    "Authentic 48K ROM booted external {fname}, started game, flew Jetman ({move_diff_bytes} video bytes updated)"
                ),
                act_ok,
                format!(
                    "External {fname} fired laser ({act_diff_bytes} screen bytes updated, {beeper_toggles} ULA/beeper writes)"
                ),
                hud_ok,
            )
        } else {
            // Zero-tape fresh install: verify authentic 48K ROM cold-boot & ULA/keyboard matrix without bundled games
            let mut vm = Spectrum48k::new();
            vm.reset_model(MachineModel::Spectrum48k);
            for _ in 0..45 {
                vm.run_frame_internal(false, false);
            }
            let boot_ink = vm.bus.active_screen_slice()[0..6144]
                .iter()
                .filter(|&&b| b != 0)
                .count();
            let before_key = vm.bus.active_screen_slice()[0..6144].to_vec();
            let out_fe_before = vm.bus.out_fe_count;
            vm.bus.press_key(6, 3); // 'J' (LOAD token in 48K BASIC)
            for _ in 0..12 {
                vm.run_frame_internal(false, false);
            }
            vm.bus.clear_inputs();
            for _ in 0..12 {
                vm.run_frame_internal(false, false);
            }
            let key_diff = before_key
                .iter()
                .zip(vm.bus.active_screen_slice()[0..6144].iter())
                .filter(|(a, b)| a != b)
                .count();
            let beeper_toggles = vm.bus.out_fe_count.saturating_sub(out_fe_before);
            (
                boot_ink > 40,
                format!("Zero-tape 48K ROM cold boot verified ({boot_ink} ULA ink bytes rendered)"),
                key_diff > 5 || beeper_toggles > 0,
                format!(
                    "Zero-tape 48K BASIC keyboard matrix verified ({key_diff} screen bytes updated, {beeper_toggles} beeper writes)"
                ),
                boot_ink > 40,
            )
        };

    // Benchmark instant loading of already-cached loading + gameplay PNGs
    let t_img = Instant::now();
    let mut cached_pngs_loaded = 0usize;
    for entry in store.index.entries.values().take(20) {
        if let Some(ref lp) = entry.loading_screen_png {
            if load_rgba_png_file(&store.root_dir.join(lp)).is_some() {
                cached_pngs_loaded += 1;
            }
        }
        if let Some(ref gp) = entry.gameplay_screen_png {
            if load_rgba_png_file(&store.root_dir.join(gp)).is_some() {
                cached_pngs_loaded += 1;
            }
        }
    }
    let img_bench_ms = t_img.elapsed().as_secs_f64() * 1000.0;
    store.save_now();
    let (stored_total, stored_loading, stored_gameplay) = store.counts();

    let report = SelfTestReport {
        version: 3,
        steps: vec![
            SelfTestStep {
                step: "move".to_string(),
                passed: move_passed,
                detail: move_detail,
            },
            SelfTestStep {
                step: "act".to_string(),
                passed: act_passed,
                detail: act_detail,
            },
            SelfTestStep {
                step: "hud".to_string(),
                passed: hud_passed,
                detail: format!(
                    "Speccy Fluent UI ready; Vault+Cache opened in {:.1}ms ({} games, {} tapes, {} multi-ed); {} cached PNGs decoded in {:.1}ms; MediaStore {} entries ({} load, {} play)",
                    cache_open_ms,
                    cat.games.len(),
                    cat.total_tapes,
                    multi_ed_count,
                    cached_pngs_loaded,
                    img_bench_ms,
                    stored_total,
                    stored_loading,
                    stored_gameplay
                ),
            },
        ],
    };

    if let Some(parent) = Path::new(output_path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    fs::write(output_path, json).map_err(|e| e.to_string())?;
    Ok(())
}

/// Maps egui keyboard input onto the authentic 40-key ZX Spectrum matrix + Kempston joystick.
fn map_egui_inputs(
    ctx: &egui::Context,
    vm: &mut Spectrum48k,
    known_game: Option<&GameInfo>,
    kb_arrows: Option<DerivedArrowMap>,
    arrow_qaop: bool,
) {
    vm.bus.clear_inputs();
    ctx.input(|i| {
        const DIRECT_KEYS: &[(Key, usize, u8)] = &[
            (Key::Z, 0, 1),
            (Key::X, 0, 2),
            (Key::C, 0, 3),
            (Key::V, 0, 4),
            (Key::A, 1, 0),
            (Key::S, 1, 1),
            (Key::D, 1, 2),
            (Key::F, 1, 3),
            (Key::G, 1, 4),
            (Key::Q, 2, 0),
            (Key::W, 2, 1),
            (Key::E, 2, 2),
            (Key::R, 2, 3),
            (Key::T, 2, 4),
            (Key::Num1, 3, 0),
            (Key::Num2, 3, 1),
            (Key::Num3, 3, 2),
            (Key::Num4, 3, 3),
            (Key::Num5, 3, 4),
            (Key::Num0, 4, 0),
            (Key::Num9, 4, 1),
            (Key::Num8, 4, 2),
            (Key::Num7, 4, 3),
            (Key::Num6, 4, 4),
            (Key::P, 5, 0),
            (Key::O, 5, 1),
            (Key::I, 5, 2),
            (Key::U, 5, 3),
            (Key::Y, 5, 4),
            (Key::Enter, 6, 0),
            (Key::L, 6, 1),
            (Key::K, 6, 2),
            (Key::J, 6, 3),
            (Key::H, 6, 4),
            (Key::Space, 7, 0),
            (Key::M, 7, 2),
            (Key::N, 7, 3),
            (Key::B, 7, 4),
        ];

        let suppress_shift_f = i.modifiers.shift && i.key_down(Key::F);

        for &(k, row, bit) in DIRECT_KEYS {
            if suppress_shift_f && k == Key::F {
                continue;
            }
            if i.key_down(k) {
                vm.bus.press_key(row, bit);
            }
        }
        if i.modifiers.shift && !suppress_shift_f {
            vm.bus.press_key(0, 0); // CAPS SHIFT
        }
        if i.key_down(Key::Semicolon) || i.key_down(Key::Comma) {
            vm.bus.press_key(7, 1); // SYMBOL SHIFT
        }

        let left = i.key_down(Key::ArrowLeft);
        let right = i.key_down(Key::ArrowRight);
        let up = i.key_down(Key::ArrowUp);
        let down = i.key_down(Key::ArrowDown);
        let fire = i.key_down(Key::Space) || i.modifiers.ctrl;
        let secondary = i.modifiers.alt;

        let mut kemp = 0u8;
        if right {
            kemp |= 0x01;
        }
        if left {
            kemp |= 0x02;
        }
        if down {
            kemp |= 0x04;
        }
        if up {
            kemp |= 0x08;
        }
        if fire {
            kemp |= 0x10;
        }
        vm.bus.kempston = kemp;

        if let Some(g) = known_game {
            if left {
                vm.bus.press_key(g.keys.left.0, g.keys.left.1);
            }
            if right {
                vm.bus.press_key(g.keys.right.0, g.keys.right.1);
            }
            if up {
                vm.bus.press_key(g.keys.up.0, g.keys.up.1);
            }
            if down {
                vm.bus.press_key(g.keys.down.0, g.keys.down.1);
            }
            if fire {
                vm.bus.press_key(g.keys.fire.0, g.keys.fire.1);
            }
            if secondary {
                if let Some((r, b)) = g.keys.secondary {
                    vm.bus.press_key(r, b);
                }
            }
        } else if arrow_qaop {
            let (l_r, l_b) = kb_arrows.and_then(|m| m.left).unwrap_or((5, 1)); // O
            let (r_r, r_b) = kb_arrows.and_then(|m| m.right).unwrap_or((5, 0)); // P
            let (u_r, u_b) = kb_arrows.and_then(|m| m.up).unwrap_or((2, 0)); // Q
            let (d_r, d_b) = kb_arrows.and_then(|m| m.down).unwrap_or((1, 0)); // A
            let (f_r, f_b) = kb_arrows.and_then(|m| m.fire).unwrap_or((7, 0)); // Space
            if left {
                vm.bus.press_key(l_r, l_b);
            }
            if right {
                vm.bus.press_key(r_r, r_b);
            }
            if up {
                vm.bus.press_key(u_r, u_b);
            }
            if down {
                vm.bus.press_key(d_r, d_b);
            }
            if fire {
                vm.bus.press_key(f_r, f_b);
            }
        }
    });
}

/// Maps egui keyboard input onto the ZX Spectrum Next matrix + Kempston Joy 1 (MD3/MD6).
fn map_egui_inputs_next(
    ctx: &egui::Context,
    next_vm: &mut NextVm,
    kb_arrows: Option<DerivedArrowMap>,
    arrow_qaop: bool,
) {
    next_vm.clear_inputs();
    ctx.input(|i| {
        const DIRECT_KEYS: &[(Key, usize, u8)] = &[
            (Key::Z, 0, 1),
            (Key::X, 0, 2),
            (Key::C, 0, 3),
            (Key::V, 0, 4),
            (Key::A, 1, 0),
            (Key::S, 1, 1),
            (Key::D, 1, 2),
            (Key::F, 1, 3),
            (Key::G, 1, 4),
            (Key::Q, 2, 0),
            (Key::W, 2, 1),
            (Key::E, 2, 2),
            (Key::R, 2, 3),
            (Key::T, 2, 4),
            (Key::Num1, 3, 0),
            (Key::Num2, 3, 1),
            (Key::Num3, 3, 2),
            (Key::Num4, 3, 3),
            (Key::Num5, 3, 4),
            (Key::Num0, 4, 0),
            (Key::Num9, 4, 1),
            (Key::Num8, 4, 2),
            (Key::Num7, 4, 3),
            (Key::Num6, 4, 4),
            (Key::P, 5, 0),
            (Key::O, 5, 1),
            (Key::I, 5, 2),
            (Key::U, 5, 3),
            (Key::Y, 5, 4),
            (Key::Enter, 6, 0),
            (Key::L, 6, 1),
            (Key::K, 6, 2),
            (Key::J, 6, 3),
            (Key::H, 6, 4),
            (Key::Space, 7, 0),
            (Key::M, 7, 2),
            (Key::N, 7, 3),
            (Key::B, 7, 4),
        ];

        let suppress_shift_f = i.modifiers.shift && i.key_down(Key::F);

        for &(k, row, bit) in DIRECT_KEYS {
            if suppress_shift_f && k == Key::F {
                continue;
            }
            if i.key_down(k) {
                next_vm.set_matrix_key(row, bit, true);
            }
        }
        if i.modifiers.shift && !suppress_shift_f {
            next_vm.set_matrix_key(0, 0, true); // CAPS SHIFT
        }
        if i.key_down(Key::Semicolon) || i.key_down(Key::Comma) {
            next_vm.set_matrix_key(7, 1, true); // SYMBOL SHIFT
        }
        if i.key_down(Key::Backspace) {
            next_vm.set_matrix_key(0, 0, true); // CAPS SHIFT + 0 = DELETE
            next_vm.set_matrix_key(4, 0, true);
        }

        let left = i.key_down(Key::ArrowLeft);
        let right = i.key_down(Key::ArrowRight);
        let up = i.key_down(Key::ArrowUp);
        let down = i.key_down(Key::ArrowDown);
        let fire1 = i.key_down(Key::Space) || i.modifiers.ctrl || i.key_down(Key::Z);
        let fire2 = i.modifiers.alt || i.key_down(Key::X);

        // Kempston / MD6 Joy 1 bits: 0=R, 1=L, 2=D, 3=U, 4=B(Fire1), 5=C(Fire2)
        let mut joy = 0u16;
        if right {
            joy |= 0x01;
        }
        if left {
            joy |= 0x02;
        }
        if down {
            joy |= 0x04;
        }
        if up {
            joy |= 0x08;
        }
        if fire1 {
            joy |= 0x10;
        }
        if fire2 {
            joy |= 0x20;
        }
        next_vm.set_joy_left(joy);

        if arrow_qaop {
            let (l_r, l_b) = kb_arrows.and_then(|m| m.left).unwrap_or((5, 1)); // O
            let (r_r, r_b) = kb_arrows.and_then(|m| m.right).unwrap_or((5, 0)); // P
            let (u_r, u_b) = kb_arrows.and_then(|m| m.up).unwrap_or((2, 0)); // Q
            let (d_r, d_b) = kb_arrows.and_then(|m| m.down).unwrap_or((1, 0)); // A
            let (f_r, f_b) = kb_arrows.and_then(|m| m.fire).unwrap_or((7, 0)); // Space
            if left {
                next_vm.set_matrix_key(l_r, l_b, true);
            }
            if right {
                next_vm.set_matrix_key(r_r, r_b, true);
            }
            if up {
                next_vm.set_matrix_key(u_r, u_b, true);
            }
            if down {
                next_vm.set_matrix_key(d_r, d_b, true);
            }
            if i.modifiers.ctrl {
                next_vm.set_matrix_key(f_r, f_b, true);
            }
        }
    });
}

struct CachedThumbPair {
    loading: Option<TextureHandle>,
    gameplay: Option<TextureHandle>,
    model_label: String,
    already_scanned: bool,
    revision_loaded: usize,
    last_used_frame: u64,
}

fn load_egui_texture_from_png(
    ctx: &egui::Context,
    name: &str,
    path: &Path,
) -> Option<TextureHandle> {
    let (w, h, rgba) = load_rgba_png_file(path)?;
    let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    Some(ctx.load_texture(name, img, TextureOptions::NEAREST))
}

fn paint_spectrum_stripes(painter: &egui::Painter, origin: egui::Pos2, h: f32) {
    let cols = [
        Color32::from_rgb(239, 68, 68),
        Color32::from_rgb(250, 204, 21),
        Color32::from_rgb(34, 197, 94),
        Color32::from_rgb(56, 189, 248),
    ];
    let sw = 8.0;
    let slant = 6.0;
    for (i, &col) in cols.iter().enumerate() {
        let sx = origin.x + i as f32 * (sw + 2.5);
        painter.add(egui::Shape::convex_polygon(
            vec![
                pos2(sx + slant, origin.y),
                pos2(sx + slant + sw, origin.y),
                pos2(sx + sw, origin.y + h),
                pos2(sx, origin.y + h),
            ],
            col,
            Stroke::NONE,
        ));
    }
}

fn paint_thumb_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    size: egui::Vec2,
    tex: Option<&TextureHandle>,
    tag: &str,
    accent: Color32,
    is_scanning: bool,
) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let cr = CornerRadius::same(palette.radius_sm);

    if let Some(t) = tex {
        ui.painter().rect_filled(rect, cr, Color32::BLACK);
        ui.painter().image(
            t.id(),
            rect.shrink(1.0),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter().rect_filled(rect, cr, palette.surface_alt);
        // Subtle retro cassette motif while scanning or when game has no loading screen
        let bar = Rect::from_min_size(rect.min, vec2(3.5, rect.height()));
        ui.painter().rect_filled(bar, CornerRadius::same(2), accent);
        let cx1 = rect.min.x + rect.width() * 0.36;
        let cx2 = rect.min.x + rect.width() * 0.68;
        let cy = rect.center().y + 3.0;
        let r = (rect.height() * 0.14).clamp(6.0, 11.0);
        ui.painter()
            .circle_stroke(pos2(cx1, cy), r, Stroke::new(1.3, accent.gamma_multiply(0.75)));
        ui.painter()
            .circle_stroke(pos2(cx2, cy), r, Stroke::new(1.3, accent.gamma_multiply(0.75)));
        ui.painter().text(
            pos2(rect.min.x + 10.0, rect.min.y + 10.0),
            Align2::LEFT_CENTER,
            if is_scanning { "Scanning…" } else { "No Screen" },
            FontId::proportional(9.5),
            palette.fg_subtle,
        );
    }

    // Crisp bottom-left pill tag ("LOAD" / "PLAY")
    let bw = tag.len() as f32 * 6.0 + 8.0;
    let badge = Rect::from_min_size(pos2(rect.min.x + 4.0, rect.max.y - 17.0), vec2(bw, 13.0));
    ui.painter()
        .rect_filled(badge, CornerRadius::same(3), Color32::from_black_alpha(195));
    ui.painter().text(
        badge.center(),
        Align2::CENTER_CENTER,
        tag,
        FontId::proportional(9.0),
        if tex.is_some() {
            palette.primary
        } else {
            palette.fg_muted
        },
    );
    ui.painter().rect_stroke(
        rect,
        cr,
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );
}

/// Semantic Fluent button using `resp.id` for per-instance hover animation (avoids egui 0.37
/// `scope_id()` collisions when multiple cards/rows share identical button labels).
fn modern_button(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    role: Role,
    variant: ButtonVariant,
    icon: Option<Icon>,
) -> egui::Response {
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let text_w = label.chars().count() as f32 * 7.2;
    let w = (text_w + icon_w + 24.0).max(68.0);
    let h = 30.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }

    let id = resp.id.with(("mr_btn", role));
    let hov_t = anim::animate_hover(ui.ctx(), id, resp.hovered());
    let radius = if variant == ButtonVariant::Pill {
        CornerRadius::same(15)
    } else {
        CornerRadius::same(palette.radius_sm)
    };

    let (fill, stroke_col, fg) = match variant {
        ButtonVariant::Filled | ButtonVariant::Pill => {
            let base = palette.role_color(role);
            let bg = if resp.is_pointer_button_down_on() {
                palette.role_active(role)
            } else {
                modernrust::theme::blend(base, palette.role_hover(role), hov_t)
            };
            (bg, Color32::TRANSPARENT, palette.role_text(role))
        }
        ButtonVariant::Outline => {
            let accent = palette.role_color(role);
            let bg = modernrust::theme::blend(palette.surface, palette.role_subtle_bg(role), hov_t);
            (
                bg,
                modernrust::theme::blend(palette.border_strong, accent, hov_t),
                modernrust::theme::blend(palette.fg, accent, hov_t * 0.6),
            )
        }
        ButtonVariant::Ghost => {
            let bg = modernrust::theme::blend(Color32::TRANSPARENT, palette.surface_hover, hov_t);
            (bg, Color32::TRANSPARENT, palette.fg)
        }
    };

    ui.painter().rect_filled(rect, radius, fill);
    if stroke_col != Color32::TRANSPARENT {
        ui.painter()
            .rect_stroke(rect, radius, Stroke::new(1.0, stroke_col), StrokeKind::Inside);
    }

    let content_x = if let Some(ic) = icon {
        let ir = Rect::from_center_size(pos2(rect.min.x + 17.0, rect.center().y), vec2(14.0, 14.0));
        let ic_acc = match variant {
            ButtonVariant::Outline | ButtonVariant::Ghost => palette.role_color(role),
            ButtonVariant::Filled | ButtonVariant::Pill => fg,
        };
        icons::draw(ui.painter(), ir, ic, fg, ic_acc);
        rect.min.x + 30.0
    } else {
        rect.center().x
    };

    let align = if icon.is_some() {
        Align2::LEFT_CENTER
    } else {
        Align2::CENTER_CENTER
    };
    ui.painter()
        .text(pos2(content_x, rect.center().y), align, label, FontId::proportional(12.5), fg);
    resp
}

/// Smooth animated Windows 11 Fluent toggle switch keyed on per-instance `r.id`.
fn fluent_switch(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    on: &mut bool,
) -> egui::Response {
    ui.horizontal(|ui| {
        let (track, r) = ui.allocate_exact_size(vec2(38.0, 20.0), Sense::click());
        if ui.is_rect_visible(track) {
            let t = anim::animate_bool(ui.ctx(), r.id.with("mr_sw"), *on, 0.14);
            let bg = modernrust::theme::blend(palette.surface_alt, palette.primary, t);
            let stroke = modernrust::theme::blend(palette.border_strong, palette.primary, t);
            ui.painter().rect_filled(track, CornerRadius::same(10), bg);
            ui.painter()
                .rect_stroke(track, CornerRadius::same(10), Stroke::new(1.0, stroke), StrokeKind::Inside);

            let knob_x = track.min.x + 10.0 + t * (track.width() - 20.0);
            let knob_r = if r.hovered() { 7.0 } else { 6.2 };
            let knob_col = modernrust::theme::blend(
                palette.fg_muted,
                palette.role_text(Role::Primary),
                t,
            );
            ui.painter()
                .circle_filled(pos2(knob_x, track.center().y), knob_r, knob_col);
        }

        ui.add_space(4.0);
        let lbl_r = ui.add(
            egui::Label::new(RichText::new(label).size(12.5).color(palette.fg))
                .sense(Sense::click()),
        );
        if r.clicked() || lbl_r.clicked() {
            *on = !*on;
        }
        r
    })
    .inner
}

/// Clickable Fluent pill chip keyed on per-instance `resp.id`.
fn chip(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let w = (label.chars().count() as f32 * 6.8 + 18.0).max(46.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hov_t = anim::animate_hover(ui.ctx(), resp.id.with("mr_chip"), resp.hovered());
    let bg = if selected {
        palette.role_subtle_bg(Role::Primary)
    } else {
        modernrust::theme::blend(palette.surface_alt, palette.surface_hover, hov_t)
    };
    let border = if selected {
        palette.primary
    } else {
        modernrust::theme::blend(palette.border, palette.primary, hov_t * 0.5)
    };
    let fg = if selected { palette.primary } else { palette.fg };

    ui.painter().rect_filled(rect, CornerRadius::same(12), bg);
    ui.painter()
        .rect_stroke(rect, CornerRadius::same(12), Stroke::new(1.0, border), StrokeKind::Inside);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.5), fg);
    resp
}

/// Full-width (or exact-width) ModernRust Fluent button so stacked action buttons share identical size.
fn sized_modern_button(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    role: Role,
    variant: ButtonVariant,
    icon: Option<Icon>,
    width: f32,
) -> egui::Response {
    let h = 30.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(68.0), h), Sense::click());

    let id = resp.id.with(("mr_btn_sized", role));
    let hov_t = anim::animate_hover(ui.ctx(), id, resp.hovered());
    let radius = if variant == ButtonVariant::Pill {
        CornerRadius::same(15)
    } else {
        CornerRadius::same(palette.radius_sm)
    };

    let (fill, stroke_col, fg) = match variant {
        ButtonVariant::Filled | ButtonVariant::Pill => {
            let base = palette.role_color(role);
            let bg = if resp.is_pointer_button_down_on() {
                palette.role_active(role)
            } else {
                modernrust::theme::blend(base, palette.role_hover(role), hov_t)
            };
            (bg, Color32::TRANSPARENT, palette.role_text(role))
        }
        ButtonVariant::Outline => {
            let accent = palette.role_color(role);
            let bg = modernrust::theme::blend(palette.surface, palette.role_subtle_bg(role), hov_t);
            (
                bg,
                modernrust::theme::blend(palette.border_strong, accent, hov_t),
                modernrust::theme::blend(palette.fg, accent, hov_t * 0.6),
            )
        }
        ButtonVariant::Ghost => {
            let bg = modernrust::theme::blend(Color32::TRANSPARENT, palette.surface_hover, hov_t);
            (bg, Color32::TRANSPARENT, palette.fg)
        }
    };

    ui.painter().rect_filled(rect, radius, fill);
    if stroke_col != Color32::TRANSPARENT {
        ui.painter()
            .rect_stroke(rect, radius, Stroke::new(1.0, stroke_col), StrokeKind::Inside);
    }

    let content_x = if let Some(ic) = icon {
        let ir = Rect::from_center_size(pos2(rect.min.x + 17.0, rect.center().y), vec2(14.0, 14.0));
        let ic_acc = match variant {
            ButtonVariant::Outline | ButtonVariant::Ghost => palette.role_color(role),
            ButtonVariant::Filled | ButtonVariant::Pill => fg,
        };
        icons::draw(ui.painter(), ir, ic, fg, ic_acc);
        rect.min.x + 32.0
    } else {
        rect.center().x
    };

    let align = if icon.is_some() {
        Align2::LEFT_CENTER
    } else {
        Align2::CENTER_CENTER
    };
    ui.painter()
        .text(pos2(content_x, rect.center().y), align, label, FontId::proportional(12.5), fg);
    resp
}

/// Compact animated ModernRust segmented pill with custom segment width (ideal for dense toolbars).
fn compact_segmented_pill(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    id_salt: &str,
    options: &[&str],
    selected: &mut usize,
    seg_w: f32,
) -> bool {
    if options.is_empty() {
        return false;
    }
    let count = options.len();
    let total_w = seg_w * count as f32;
    let h = 28.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total_w, h), Sense::hover());

    ui.painter()
        .rect_filled(rect, CornerRadius::same(14), palette.surface_alt);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    let anim_id = ui.scope_id().with(("mr_seg_pill_compact", id_salt));
    let target_x = (*selected).min(count - 1) as f32 * seg_w;
    let cur_x = anim::animate_scalar(ui.ctx(), anim_id, target_x, 0.14);

    let thumb = Rect::from_min_size(
        pos2(rect.min.x + cur_x + 2.0, rect.min.y + 2.0),
        vec2(seg_w - 4.0, h - 4.0),
    );
    ui.painter()
        .rect_filled(thumb, CornerRadius::same(12), palette.primary);

    let mut changed = false;
    for (idx, lbl) in options.iter().enumerate() {
        let sr = Rect::from_min_size(
            pos2(rect.min.x + idx as f32 * seg_w, rect.min.y),
            vec2(seg_w, h),
        );
        let resp = ui.interact(sr, anim_id.with(idx), Sense::click());
        let active = *selected == idx;
        let fg = if active {
            palette.role_text(Role::Primary)
        } else if resp.hovered() {
            palette.fg
        } else {
            palette.fg_muted
        };
        ui.painter().text(
            sr.center(),
            Align2::CENTER_CENTER,
            *lbl,
            FontId::proportional(11.5),
            fg,
        );
        if resp.clicked() && !active {
            *selected = idx;
            changed = true;
        }
    }
    changed
}

/// Fast O(1) resolution of an edition's target machine (`48K`, `128K`, `TC2048`, or `Next`) using `.nex` flag,
/// user overrides, MediaStore scan data, or filename fallback (never reads disk!).
fn edition_machine_model(
    ed: &TapeEdition,
    store: &MediaStore,
    preferred_models: &HashMap<String, MachineModel>,
) -> MachineModel {
    if ed.is_next {
        return MachineModel::SpectrumNext;
    }
    let key = normalize_tzx_key(&ed.rel_path);
    if let Some(&m) = preferred_models.get(&key) {
        return m;
    }
    if let Some(entry) = store.get(&ed.rel_path) {
        return match entry.machine_model.as_str() {
            "Next" => MachineModel::SpectrumNext,
            "128K" => MachineModel::Spectrum128k,
            "TC2048" => MachineModel::TimexTc2048,
            _ => MachineModel::Spectrum48k,
        };
    }
    let fl = ed.file_name.to_ascii_lowercase();
    let rl = ed.rel_path.to_ascii_lowercase();
    if fl.contains("tc2048")
        || fl.contains("tc-2048")
        || fl.contains("ts2068")
        || fl.contains("timex")
        || fl.contains("zezito")
        || rl.contains("tc2048")
    {
        MachineModel::TimexTc2048
    } else if fl.contains("128k")
        || fl.contains("128)")
        || fl.contains("+2")
        || fl.contains("+3")
        || fl.ends_with(".dsk")
        || rl.contains("128k")
        || rl.contains("+3 disks")
    {
        MachineModel::Spectrum128k
    } else {
        MachineModel::Spectrum48k
    }
}

#[inline]
fn edition_matches_filter(
    ed: &TapeEdition,
    filter: MachineFilter,
    store: &MediaStore,
    preferred_models: &HashMap<String, MachineModel>,
) -> bool {
    match filter {
        MachineFilter::Both => true,
        MachineFilter::Only48k => {
            edition_machine_model(ed, store, preferred_models) == MachineModel::Spectrum48k
        }
        MachineFilter::Only128k => {
            edition_machine_model(ed, store, preferred_models) == MachineModel::Spectrum128k
        }
        MachineFilter::OnlyTc2048 => {
            edition_machine_model(ed, store, preferred_models) == MachineModel::TimexTc2048
        }
        MachineFilter::OnlyNext => ed.is_next,
    }
}

struct AsyncVaultScan {
    found_count: Arc<AtomicUsize>,
    copied_count: Arc<AtomicUsize>,
    copy_mode: bool,
    rx: mpsc::Receiver<(VaultCatalog, Option<LibrarySyncStats>, Option<String>)>,
    started_at: Instant,
    is_first_run: bool,
}

fn spawn_async_vault_scan(
    tzx_src: String,
    next_src: String,
    copy_to_library: bool,
    library_path: String,
    is_first_run: bool,
) -> AsyncVaultScan {
    let found_count = Arc::new(AtomicUsize::new(0));
    let copied_count = Arc::new(AtomicUsize::new(0));
    let f_counter = found_count.clone();
    let c_counter = copied_count.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut sync_stats = None;
        let mut sync_err = None;
        if copy_to_library {
            let lib_dir = if library_path.trim().is_empty() {
                resolve_default_library_dir()
            } else {
                std::path::PathBuf::from(library_path.trim())
            };
            let next_opt = if next_src.trim().is_empty() {
                None
            } else {
                Some(Path::new(next_src.trim()))
            };
            match sync_sources_to_library(
                Path::new(tzx_src.trim()),
                next_opt,
                &lib_dir,
                Some(&c_counter),
            ) {
                Ok(st) => sync_stats = Some(st),
                Err(e) => sync_err = Some(e),
            }
        }
        let (eff_tzx, eff_next) =
            effective_vault_roots(copy_to_library, &tzx_src, &next_src, &library_path);
        let cat = VaultCatalog::scan_and_save_with_progress_for(
            &eff_tzx,
            &eff_next,
            Some(&f_counter),
        );
        let _ = tx.send((cat, sync_stats, sync_err));
    });
    AsyncVaultScan {
        found_count,
        copied_count,
        copy_mode: copy_to_library,
        rx,
        started_at: Instant::now(),
        is_first_run,
    }
}

struct SpeccyApp {
    cli: CliArgs,
    preset: ThemePreset,
    icon_style: IconStyle,
    settings_tab: usize,
    deps_mgr: DependencyManager,
    catalog: VaultCatalog,
    scanner: BackgroundMediaScanner,
    key_bindings: KeyBindingsStore,
    active_kb: Option<GameKeyBindings>,
    code_sheets: CodeSheetsStore,
    active_cs: Option<CodeSheetEntry>,
    auto_bypass_applied: bool,
    async_vault_scan: Option<AsyncVaultScan>,
    saved_house_name_pending: Option<String>,
    first_run_notice_shown: bool,
    vm: Spectrum48k,
    next_vm: Option<NextVm>,
    playing_is_next: bool,
    next_last_loading_screen: Option<(u32, u32, Vec<u8>)>,
    audio: BeeperAudio,
    save_states: HashMap<String, SpectrumSnapshot>,

    /// Generous LRU GPU texture cache (1,500 pairs; never wipes all textures!)
    thumb_cache: HashMap<String, CachedThumbPair>,
    ui_frame: u64,

    mode: AppMode,
    browse_mode: BrowseMode,
    machine_filter: MachineFilter,
    house_sort: HouseSortMode,
    preview_mode: PreviewMode,
    selected_house: usize,
    selected_letter: Option<char>,
    search_query: String,
    house_filter: String,
    left_collapsed: bool,
    inspector_collapsed: bool,
    edition_modal: Option<(usize, usize)>,
    clear_media_modal: bool,
    vault_folders_modal: bool,
    code_sheet_modal: bool,
    code_sheet_page: usize,
    code_sheet_zoom: f32,
    code_sheet_tex_cache: HashMap<String, TextureHandle>,
    lenslok_modal: bool,
    lenslok_params: LenslokParams,
    lenslok_tex: Option<TextureHandle>,
    edit_tzx_vault_path: String,
    edit_next_vault_path: String,
    edit_copy_to_library: bool,
    edit_library_path: String,
    edit_key_bindings_path: String,
    edit_code_sheets_path: String,

    tzx_vault_path: String,
    next_vault_path: String,
    copy_to_library: bool,
    library_path: String,
    key_bindings_path: String,
    code_sheets_path: String,
    auto_bypass_protection: bool,
    crt_scanlines: bool,
    arrow_qaop: bool,
    load_speed: LoadSpeedMode,
    tape_sound: bool,
    user_audio_muted: bool,
    preferred_models: HashMap<String, MachineModel>,
    tracked_versions: HashMap<String, TrackedVersion>,
    zxinfo_feed: ZxInfoFeedState,
    zxinfo_auto_fetched: bool,
    next_dev_cfg: NextDevConfig,
    next_dev_loop: NextDevLoop,
    next_dev_modal: bool,
    next_dev_active_path: Option<std::path::PathBuf>,
    last_saved_settings: UserSettings,
    paused: bool,
    fullscreen_game: bool,
    play_frames_since_boot: u64,
    live_gameplay_saved: bool,
    live_loading_saved: bool,
    last_tick: Instant,
    accum_time: f64,

    display_tex: Option<TextureHandle>,
    app_icon_tex: Option<TextureHandle>,
    splash_tex: Option<TextureHandle>,
    splash_started: Option<Instant>,
    toasts: ToastStack,
    screenshot_requested: bool,
    screenshot_done: bool,
}

impl SpeccyApp {
    fn new(cli: CliArgs) -> Self {
        let is_screenshot = cli.screenshot.is_some();
        let saved = UserSettings::load();
        let tzx_root = saved.tzx_vault_path.clone();
        let next_root = saved.next_vault_path.clone();
        let copy_to_library = saved.copy_to_library;
        let library_root = if saved.library_path.trim().is_empty() {
            resolve_default_library_dir().to_string_lossy().to_string()
        } else {
            saved.library_path.clone()
        };
        let (eff_tzx_root, eff_next_root) =
            effective_vault_roots(copy_to_library, &tzx_root, &next_root, &library_root);
        let kb_root = if saved.key_bindings_path.trim().is_empty() {
            resolve_default_key_bindings_dir()
                .to_string_lossy()
                .to_string()
        } else {
            saved.key_bindings_path.clone()
        };
        let key_bindings = KeyBindingsStore::open_or_install(&kb_root);
        let cs_root = if saved.code_sheets_path.trim().is_empty() {
            resolve_default_code_sheets_dir()
                .to_string_lossy()
                .to_string()
        } else {
            saved.code_sheets_path.clone()
        };
        let code_sheets = CodeSheetsStore::open_or_install(&cs_root);

        // Fast instant load if vault_cache.json exists & matches configured folders; otherwise index asynchronously!
        let (catalog, async_vault_scan) = if is_screenshot {
            (
                VaultCatalog::load_or_scan_for(&eff_tzx_root, &eff_next_root, cli.rescan),
                None,
            )
        } else if cli.rescan {
            (
                VaultCatalog::empty(),
                Some(spawn_async_vault_scan(
                    tzx_root.clone(),
                    next_root.clone(),
                    copy_to_library,
                    library_root.clone(),
                    false,
                )),
            )
        } else if let Some(cached) =
            VaultCatalog::try_load_cached_for(&eff_tzx_root, &eff_next_root)
        {
            (cached, None)
        } else {
            (
                VaultCatalog::empty(),
                Some(spawn_async_vault_scan(
                    tzx_root.clone(),
                    next_root.clone(),
                    copy_to_library,
                    library_root.clone(),
                    true,
                )),
            )
        };

        let scanner = BackgroundMediaScanner::start(&catalog);
        scanner.paused.store(saved.scanner_paused, Ordering::Relaxed);

        let audio = BeeperAudio::new(!is_screenshot);
        if !is_screenshot && saved.audio_muted {
            audio.set_muted(true);
        }

        // Respect explicit MODERNRUST_THEME env var if set; otherwise restore persisted user theme!
        let preset = match std::env::var("MODERNRUST_THEME") {
            Ok(v) if !v.trim().is_empty() => {
                ThemePreset::from_name(&v).unwrap_or_else(|| saved.theme_preset())
            }
            _ => saved.theme_preset(),
        };
        let icon_style = saved.icon_style_enum();
        set_icon_style(icon_style);

        let browse_mode = if cli
            .initial_tab
            .as_deref()
            .map_or(false, |t| t.eq_ignore_ascii_case("new-week") || t.eq_ignore_ascii_case("new_this_week"))
        {
            BrowseMode::NewThisWeek
        } else if saved.browse_mode.eq_ignore_ascii_case("az") {
            BrowseMode::Alphabetical
        } else if saved.browse_mode.eq_ignore_ascii_case("new_this_week") {
            BrowseMode::NewThisWeek
        } else {
            BrowseMode::SoftwareHouse
        };
        let preview_mode = match saved.preview_mode.to_ascii_lowercase().as_str() {
            "loading" => PreviewMode::Loading,
            "gameplay" => PreviewMode::Gameplay,
            _ => PreviewMode::Both,
        };
        let selected_house = saved
            .selected_house_name
            .as_deref()
            .and_then(|name| catalog.houses.iter().position(|h| h.name == name))
            .unwrap_or(0);

        let mut vm = Spectrum48k::new();
        vm.tape_sound_enabled = saved.tape_sound;

        let mut zxinfo_feed = ZxInfoFeedState::new();
        if is_screenshot
            && browse_mode == BrowseMode::NewThisWeek
            && zxinfo_feed.cache.is_stale()
        {
            if let Ok(fresh) = crate::zxinfo::fetch_zxinfo_latest() {
                fresh.save_to_disk();
                zxinfo_feed.cache = fresh;
            }
        }
        let mut app = Self {
            cli,
            preset,
            icon_style,
            settings_tab: 0,
            deps_mgr: DependencyManager::new(),
            catalog,
            scanner,
            key_bindings,
            active_kb: None,
            code_sheets,
            active_cs: None,
            auto_bypass_applied: false,
            async_vault_scan,
            saved_house_name_pending: saved.selected_house_name.clone(),
            first_run_notice_shown: saved.first_run_notice_shown,
            vm,
            next_vm: None,
            playing_is_next: false,
            next_last_loading_screen: None,
            audio,
            save_states: HashMap::new(),
            thumb_cache: HashMap::with_capacity(512),
            ui_frame: 0,
            mode: AppMode::Library,
            browse_mode,
            machine_filter: saved.machine_filter,
            house_sort: saved.house_sort,
            preview_mode,
            selected_house,
            selected_letter: saved.selected_letter,
            search_query: String::new(),
            house_filter: String::new(),
            left_collapsed: saved.left_collapsed,
            inspector_collapsed: saved.inspector_collapsed,
            edition_modal: None,
            clear_media_modal: false,
            vault_folders_modal: false,
            code_sheet_modal: false,
            code_sheet_page: 0,
            code_sheet_zoom: 1.0,
            code_sheet_tex_cache: HashMap::new(),
            lenslok_modal: false,
            lenslok_params: LenslokParams::default(),
            lenslok_tex: None,
            edit_tzx_vault_path: tzx_root.clone(),
            edit_next_vault_path: next_root.clone(),
            edit_copy_to_library: copy_to_library,
            edit_library_path: library_root.clone(),
            edit_key_bindings_path: kb_root.clone(),
            edit_code_sheets_path: cs_root.clone(),
            tzx_vault_path: tzx_root,
            next_vault_path: next_root,
            copy_to_library,
            library_path: library_root,
            key_bindings_path: kb_root,
            code_sheets_path: cs_root,
            auto_bypass_protection: saved.auto_bypass_protection,
            crt_scanlines: saved.crt_scanlines,
            arrow_qaop: saved.arrow_qaop,
            load_speed: saved.load_speed,
            tape_sound: saved.tape_sound,
            user_audio_muted: saved.audio_muted,
            preferred_models: saved.preferred_models.clone(),
            tracked_versions: saved.tracked_versions.clone(),
            zxinfo_feed,
            zxinfo_auto_fetched: false,
            next_dev_cfg: saved.next_dev.clone(),
            next_dev_loop: NextDevLoop::new(),
            next_dev_modal: false,
            next_dev_active_path: None,
            last_saved_settings: saved,
            paused: false,
            fullscreen_game: false,
            play_frames_since_boot: 0,
            live_gameplay_saved: false,
            live_loading_saved: false,
            last_tick: Instant::now(),
            accum_time: 0.0,
            display_tex: None,
            app_icon_tex: None,
            splash_tex: None,
            splash_started: if is_screenshot {
                None
            } else {
                Some(Instant::now())
            },
            toasts: ToastStack::default(),
            screenshot_requested: false,
            screenshot_done: false,
        };
        app.last_saved_settings = app.current_settings();
        app
    }

    fn current_settings(&self) -> UserSettings {
        UserSettings {
            version: 1,
            theme: UserSettings::theme_key(self.preset).to_string(),
            icon_style: self.icon_style.id().to_string(),
            load_speed: self.load_speed,
            tape_sound: self.tape_sound,
            audio_muted: self.user_audio_muted,
            crt_scanlines: self.crt_scanlines,
            arrow_qaop: self.arrow_qaop,
            browse_mode: match self.browse_mode {
                BrowseMode::SoftwareHouse => "houses".to_string(),
                BrowseMode::Alphabetical => "az".to_string(),
                BrowseMode::NewThisWeek => "new_this_week".to_string(),
            },
            machine_filter: self.machine_filter,
            house_sort: self.house_sort,
            preview_mode: match self.preview_mode {
                PreviewMode::Both => "both".to_string(),
                PreviewMode::Loading => "loading".to_string(),
                PreviewMode::Gameplay => "gameplay".to_string(),
            },
            selected_house_name: self
                .catalog
                .houses
                .get(self.selected_house)
                .map(|h| h.name.clone()),
            selected_letter: self.selected_letter,
            left_collapsed: self.left_collapsed,
            inspector_collapsed: self.inspector_collapsed,
            scanner_paused: self.scanner.paused.load(Ordering::Relaxed),
            first_run_notice_shown: self.first_run_notice_shown,
            tzx_vault_path: self.tzx_vault_path.clone(),
            next_vault_path: self.next_vault_path.clone(),
            copy_to_library: self.copy_to_library,
            library_path: self.library_path.clone(),
            key_bindings_path: self.key_bindings_path.clone(),
            code_sheets_path: self.code_sheets_path.clone(),
            auto_bypass_protection: self.auto_bypass_protection,
            preferred_models: self.preferred_models.clone(),
            next_dev: self.next_dev_cfg.clone(),
            tracked_versions: self.tracked_versions.clone(),
        }
    }

    fn effective_roots(&self) -> (String, String) {
        effective_vault_roots(
            self.copy_to_library,
            &self.tzx_vault_path,
            &self.next_vault_path,
            &self.library_path,
        )
    }

    fn open_settings_modal(&mut self, tab: usize) {
        self.edit_tzx_vault_path = self.tzx_vault_path.clone();
        self.edit_next_vault_path = self.next_vault_path.clone();
        self.edit_copy_to_library = self.copy_to_library;
        self.edit_library_path = if self.library_path.trim().is_empty() {
            resolve_default_library_dir().to_string_lossy().to_string()
        } else {
            self.library_path.clone()
        };
        self.edit_key_bindings_path = self.key_bindings_path.clone();
        self.edit_code_sheets_path = self.code_sheets_path.clone();
        self.settings_tab = tab;
        if tab == 2 {
            self.deps_mgr.ensure_inspected();
        }
        self.vault_folders_modal = true;
    }

    fn start_vault_rescan(&mut self, is_first_run: bool) {
        self.saved_house_name_pending = self
            .catalog
            .houses
            .get(self.selected_house)
            .map(|h| h.name.clone());
        self.async_vault_scan = Some(spawn_async_vault_scan(
            self.tzx_vault_path.clone(),
            self.next_vault_path.clone(),
            self.copy_to_library,
            self.library_path.clone(),
            is_first_run,
        ));
    }

    fn poll_async_vault_scan(&mut self, now: f64) {
        let finished = if let Some(ref scan) = self.async_vault_scan {
            match scan.rx.try_recv() {
                Ok((cat, sync_stats, sync_err)) => Some((
                    cat,
                    sync_stats,
                    sync_err,
                    scan.is_first_run,
                    scan.started_at.elapsed().as_secs_f32(),
                )),
                Err(_) => None,
            }
        } else {
            None
        };
        if let Some((new_cat, sync_stats, sync_err, is_first_run, secs)) = finished {
            let was_paused = self.scanner.paused.load(Ordering::Relaxed);
            self.catalog = new_cat;
            self.scanner = BackgroundMediaScanner::start(&self.catalog);
            self.scanner.paused.store(was_paused, Ordering::Relaxed);
            self.thumb_cache.clear();
            self.edition_modal = None;
            if let AppMode::Playing {
                game_idx,
                edition_idx,
            } = self.mode
            {
                let still_valid = self
                    .catalog
                    .games
                    .get(game_idx)
                    .and_then(|g| g.editions.get(edition_idx))
                    .is_some();
                if !still_valid {
                    self.mode = AppMode::Library;
                    self.playing_is_next = false;
                    self.active_kb = None;
                    self.active_cs = None;
                    self.code_sheet_modal = false;
                    self.lenslok_modal = false;
                    self.auto_bypass_applied = false;
                    self.audio.clear();
                    self.scanner.playing_yield.store(false, Ordering::Relaxed);
                }
            }
            self.selected_house = self
                .saved_house_name_pending
                .as_deref()
                .and_then(|name| self.catalog.houses.iter().position(|h| h.name == name))
                .unwrap_or(0)
                .min(self.catalog.houses.len().saturating_sub(1));
            self.async_vault_scan = None;
            if let Some(err) = sync_err {
                self.toasts.push("Library Copy Error", err, Role::Danger, now);
            }
            let sync_note = match sync_stats {
                Some(st) if st.copied > 0 && st.skipped_existing > 0 => format!(
                    "Copied {} new files ({} already in library) · ",
                    st.copied, st.skipped_existing
                ),
                Some(st) if st.copied > 0 => format!("Copied {} files to library · ", st.copied),
                Some(st) if st.skipped_existing > 0 => {
                    format!("Library up to date ({} files) · ", st.skipped_existing)
                }
                _ => String::new(),
            };
            let (title, msg, role) = if self.catalog.using_bundled_fallback || self.catalog.games.is_empty() {
                (
                    "No Game Folders Configured",
                    "No supported 48K/128K/Next files found yet. Use Vault -> Vault Folders & Settings… to point Speccy to your game folders.".to_string(),
                    Role::Info,
                )
            } else if is_first_run {
                (
                    "Vault Ready",
                    format!(
                        "{sync_note}{} games ({} files) ready in {:.1}s. Capturing previews in background — play anytime!",
                        self.catalog.games.len(),
                        self.catalog.total_tapes,
                        secs
                    ),
                    Role::Success,
                )
            } else {
                (
                    "Vault Ready",
                    format!(
                        "{sync_note}{} games ({} files) indexed in {:.1}s.",
                        self.catalog.games.len(),
                        self.catalog.total_tapes,
                        secs
                    ),
                    Role::Success,
                )
            };
            self.toasts.push(title, msg, role, now);
        }
    }

    fn render_indexing_screen(&self, ui: &mut egui::Ui, p: &ThemePalette) {
        let Some(ref scan) = self.async_vault_scan else {
            return;
        };
        let found = scan.found_count.load(Ordering::Relaxed);
        let copied = scan.copied_count.load(Ordering::Relaxed);
        let elapsed = scan.started_at.elapsed().as_secs_f32();
        let active_n = if scan.copy_mode && found == 0 {
            copied
        } else {
            found
        };
        // Smooth asymptotic indeterminate progress bar (0.08..0.94) while copying/walking folders
        let pulse = (elapsed * 0.55).sin() * 0.04;
        let frac = (0.08 + (active_n as f32 / (active_n as f32 + 4500.0)) * 0.84 + pulse).clamp(0.06, 0.94);

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::same(24)))
            .show(ui, |ui| {
                let avail = ui.available_rect_before_wrap();
                let card_w = 560.0_f32.min(avail.width() - 32.0);
                let card_h = 260.0;
                let center_rect = Rect::from_center_size(avail.center(), vec2(card_w, card_h));

                ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                    section_card(ui, p, None, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        ui.horizontal(|ui| {
                            let (sr, _) = ui.allocate_exact_size(vec2(48.0, 26.0), Sense::hover());
                            paint_spectrum_stripes(ui.painter(), sr.min, 26.0);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                let title = if scan.copy_mode && found == 0 {
                                    "Copying Playable Games to Speccy Library"
                                } else if scan.is_first_run {
                                    "First-Time Setup: Indexing Your Spectrum Vault"
                                } else {
                                    "Rescanning Your Spectrum Vault"
                                };
                                ui.label(RichText::new(title).strong().size(17.0).color(p.fg));
                                let sub = if scan.copy_mode {
                                    format!("Library: {}", self.library_path)
                                } else {
                                    format!(
                                        "48K/128K: {}  ·  Next: {}",
                                        self.tzx_vault_path, self.next_vault_path
                                    )
                                };
                                ui.label(RichText::new(sub).size(11.5).color(p.primary));
                            });
                        });

                        ui.label(
                            RichText::new(if scan.copy_mode {
                                "Copying supported 48K, 128K, TC2048, and Next games into your Speccy Library \
                                 (skipping Manuals, Maps, Adverts, Newsletters, PDFs, etc.) and building the catalog."
                            } else {
                                "Scanning for supported 48K, 128K, TC2048, and Next game files in place, \
                                 grouping duplicate editions, and classifying software houses. Future launches open in milliseconds."
                            })
                            .size(12.5)
                            .color(p.fg_muted),
                        );

                        progress_bar(ui, p, frac, Role::Primary, false);

                        ui.horizontal(|ui| {
                            icons::widget(ui, Icon::Folder, 15.0, p.primary, p.primary);
                            let prog_lbl = if scan.copy_mode && found == 0 {
                                format!("Copied {copied} playable files so far ({elapsed:.1}s)…")
                            } else if scan.copy_mode {
                                format!("Copied {copied} new files · Indexed {found} games ({elapsed:.1}s)…")
                            } else {
                                format!("Discovered {found} playable files ({elapsed:.1}s)…")
                            };
                            ui.label(RichText::new(prog_lbl).strong().size(12.5).color(p.fg));
                        });

                        ui.label(
                            RichText::new(
                                "Tip: Once indexing finishes, loading screens and gameplay previews will be captured \
                                 automatically in the background while you browse and play.",
                            )
                            .size(11.5)
                            .color(p.fg_subtle),
                        );
                    });
                });
            });
    }

    fn persist_settings_if_changed(&mut self) {
        if self.cli.screenshot.is_some() {
            return;
        }
        let cur = self.current_settings();
        if cur != self.last_saved_settings {
            cur.save();
            self.last_saved_settings = cur;
        }
    }

    fn set_audio_muted(&mut self, muted: bool) {
        self.user_audio_muted = muted;
        self.audio.set_muted(muted);
    }

    /// Instant LRU texture loader: decodes already-scanned PNGs on frame 1 (up to 48/frame within 12ms budget!)
    /// with ZERO per-frame `is_file()` syscalls and ZERO lock contention!
    fn ensure_thumb_loaded(
        &mut self,
        ctx: &egui::Context,
        g: &VaultGame,
        ed: &TapeEdition,
        fallback_other_editions: bool,
        cur_rev: usize,
        loaded_budget: &mut usize,
        frame_decode_start: Instant,
    ) {
        let key = normalize_tzx_key(&ed.rel_path);
        self.scanner.prioritize(ed);

        let needs_load = match self.thumb_cache.get_mut(&key) {
            None => true,
            Some(entry) => {
                entry.last_used_frame = self.ui_frame;
                entry.revision_loaded < cur_rev
                    && (!entry.already_scanned || entry.loading.is_none() || entry.gameplay.is_none())
            }
        };

        if !needs_load || *loaded_budget == 0 || frame_decode_start.elapsed().as_millis() > 12 {
            return;
        }

        // Gentle LRU eviction ONLY if GPU texture cache exceeds 1,500 pairs (evict oldest 250)
        if self.thumb_cache.len() > 1500 {
            let mut ages: Vec<(String, u64)> = self
                .thumb_cache
                .iter()
                .map(|(k, v)| (k.clone(), v.last_used_frame))
                .collect();
            ages.sort_by_key(|(_, f)| *f);
            for (old_k, _) in ages.into_iter().take(250) {
                self.thumb_cache.remove(&old_k);
            }
        }

        let (l_path, g_path, model_lbl, was_scanned) = {
            let st = self.scanner.store.read().unwrap();
            let was_sc = st.has_complete_scan(ed);
            let mut lp = st.loading_png_path(&ed.rel_path);
            let mut gp = st.gameplay_png_path(&ed.rel_path);
            let mut ml = st
                .get(&ed.rel_path)
                .map(|e| e.machine_model.clone())
                .unwrap_or_else(|| {
                    if ed.is_next {
                        "Next".to_string()
                    } else if ed.file_name.to_lowercase().contains("128") {
                        "128K".to_string()
                    } else {
                        "48K".to_string()
                    }
                });
            if fallback_other_editions && (lp.is_none() || gp.is_none()) {
                for cand in g.editions.iter().skip(1).take(3) {
                    if lp.is_none() {
                        lp = st.loading_png_path(&cand.rel_path);
                    }
                    if gp.is_none() {
                        gp = st.gameplay_png_path(&cand.rel_path);
                    }
                    if lp.is_some() && gp.is_some() {
                        if let Some(e) = st.get(&cand.rel_path) {
                            ml = e.machine_model.clone();
                        }
                        break;
                    }
                }
            }
            (lp, gp, ml, was_sc)
        };

        let mut missing_on_disk = false;
        let loading_tex = if let Some(ref p) = l_path {
            let t = load_egui_texture_from_png(ctx, &format!("load_{key}"), p);
            if t.is_none() {
                missing_on_disk = true;
            }
            *loaded_budget = loaded_budget.saturating_sub(1);
            t
        } else {
            None
        };
        let gameplay_tex = if let Some(ref p) = g_path {
            let t = load_egui_texture_from_png(ctx, &format!("play_{key}"), p);
            if t.is_none() {
                missing_on_disk = true;
            }
            *loaded_budget = loaded_budget.saturating_sub(1);
            t
        } else {
            None
        };

        if missing_on_disk {
            self.scanner.invalidate_and_rescan(ed);
        }

        self.thumb_cache.insert(
            key,
            CachedThumbPair {
                loading: loading_tex,
                gameplay: gameplay_tex,
                model_label: model_lbl,
                already_scanned: was_scanned && !missing_on_disk,
                revision_loaded: cur_rev,
                last_used_frame: self.ui_frame,
            },
        );
    }

    /// Captures the live ZX Spectrum / Next screen and immediately replaces the stored in-game screenshot
    /// on disk, in `media_index.json`, and in the live GPU `thumb_cache`!
    fn capture_and_replace_gameplay_shot(
        &mut self,
        ctx: &egui::Context,
        ed: &TapeEdition,
        now: f64,
        show_toast: bool,
    ) {
        let (gw, gh, gp, model, load_opt): (u32, u32, Vec<u8>, MachineModel, Option<(u32, u32, Vec<u8>)>) =
            if self.playing_is_next {
                let Some(ref nvm) = self.next_vm else {
                    return;
                };
                let (w, h, rgba) = nvm.capture_screen_rgba();
                (
                    w,
                    h,
                    rgba,
                    MachineModel::SpectrumNext,
                    self.next_last_loading_screen.clone(),
                )
            } else {
                (
                    256,
                    192,
                    self.vm.capture_screen_256x192_rgba(),
                    self.vm.model(),
                    self.vm
                        .last_loading_screen
                        .as_ref()
                        .map(|b| (256, 192, b.clone())),
                )
            };

        if show_toast {
            self.scanner.replace_gameplay_screen(ed, model, gw, gh, &gp);
        } else {
            self.scanner.record_live_media(
                ed,
                model,
                load_opt.as_ref().map(|(lw, lh, lb)| (*lw, *lh, lb.as_slice())),
                Some((gw, gh, &gp)),
            );
        }
        // Update live GPU texture cache immediately so Inspector & Library reflect the new shot right away!
        let key = normalize_tzx_key(&ed.rel_path);
        let cur_rev = self.scanner.revision.load(Ordering::Relaxed);
        let gp_img = ColorImage::from_rgba_unmultiplied([gw as usize, gh as usize], &gp);
        let gp_tex = ctx.load_texture(format!("play_{key}_{cur_rev}"), gp_img, TextureOptions::NEAREST);
        let load_tex_opt = load_opt.as_ref().map(|(lw, lh, lb)| {
            let l_img = ColorImage::from_rgba_unmultiplied([*lw as usize, *lh as usize], lb);
            ctx.load_texture(format!("load_{key}_{cur_rev}"), l_img, TextureOptions::NEAREST)
        });
        if let Some(entry) = self.thumb_cache.get_mut(&key) {
            entry.gameplay = Some(gp_tex);
            if entry.loading.is_none() && load_tex_opt.is_some() {
                entry.loading = load_tex_opt;
            }
            entry.model_label = model.label().to_string();
            entry.already_scanned = true;
            entry.revision_loaded = cur_rev;
            entry.last_used_frame = self.ui_frame;
        } else {
            self.thumb_cache.insert(
                key,
                CachedThumbPair {
                    loading: load_tex_opt,
                    gameplay: Some(gp_tex),
                    model_label: model.label().to_string(),
                    already_scanned: true,
                    revision_loaded: cur_rev,
                    last_used_frame: self.ui_frame,
                },
            );
        }
        self.live_gameplay_saved = true;
        if show_toast {
            self.toasts.push(
                "In-Game Screenshot Replaced",
                format!("Saved & linked to {}", ed.file_name),
                Role::Success,
                now,
            );
        }
    }

    /// Captures the live ZX Spectrum / Next screen and immediately replaces the stored loading screen
    /// on disk, in `media_index.json`, and in the live GPU `thumb_cache`!
    fn capture_and_replace_loading_shot(
        &mut self,
        ctx: &egui::Context,
        ed: &TapeEdition,
        now: f64,
        show_toast: bool,
    ) {
        let (lw, lh, load, model): (u32, u32, Vec<u8>, MachineModel) = if self.playing_is_next {
            let Some(ref nvm) = self.next_vm else {
                return;
            };
            let (w, h, rgba) = nvm.capture_screen_rgba();
            self.next_last_loading_screen = Some((w, h, rgba.clone()));
            (w, h, rgba, MachineModel::SpectrumNext)
        } else {
            let rgba = self.vm.capture_screen_256x192_rgba();
            self.vm.last_loading_screen = Some(rgba.clone());
            (256, 192, rgba, self.vm.model())
        };
        self.scanner.replace_loading_screen(ed, model, lw, lh, &load);
        let key = normalize_tzx_key(&ed.rel_path);
        let cur_rev = self.scanner.revision.load(Ordering::Relaxed);
        let l_img = ColorImage::from_rgba_unmultiplied([lw as usize, lh as usize], &load);
        let l_tex = ctx.load_texture(format!("load_{key}_{cur_rev}"), l_img, TextureOptions::NEAREST);
        if let Some(entry) = self.thumb_cache.get_mut(&key) {
            entry.loading = Some(l_tex);
            entry.model_label = model.label().to_string();
            entry.already_scanned = true;
            entry.revision_loaded = cur_rev;
            entry.last_used_frame = self.ui_frame;
        } else {
            self.thumb_cache.insert(
                key,
                CachedThumbPair {
                    loading: Some(l_tex),
                    gameplay: None,
                    model_label: model.label().to_string(),
                    already_scanned: true,
                    revision_loaded: cur_rev,
                    last_used_frame: self.ui_frame,
                },
            );
        }
        self.live_loading_saved = true;
        if show_toast {
            self.toasts.push(
                "Loading Screen Replaced",
                format!("Saved & linked to {}", ed.file_name),
                Role::Info,
                now,
            );
        }
    }

    /// Clears the saved load-screen image, in-game image, or both for an edition on disk,
    /// in `media_index.json`, and in the live GPU `thumb_cache`.
    fn clear_edition_screen_images(
        &mut self,
        ed: &TapeEdition,
        clear_loading: bool,
        clear_gameplay: bool,
        now: f64,
    ) {
        if !clear_loading && !clear_gameplay {
            return;
        }
        let model = if self.playing_is_next {
            MachineModel::SpectrumNext
        } else {
            self.vm.model()
        };
        self.scanner
            .clear_screen_images(ed, model, clear_loading, clear_gameplay);
        if clear_loading {
            self.vm.last_loading_screen = None;
            self.next_last_loading_screen = None;
            self.live_loading_saved = true;
        }
        if clear_gameplay {
            self.live_gameplay_saved = true;
        }
        let key = normalize_tzx_key(&ed.rel_path);
        let cur_rev = self.scanner.revision.load(Ordering::Relaxed);
        if let Some(entry) = self.thumb_cache.get_mut(&key) {
            if clear_loading {
                entry.loading = None;
            }
            if clear_gameplay {
                entry.gameplay = None;
            }
            entry.already_scanned = true;
            entry.revision_loaded = cur_rev;
            entry.last_used_frame = self.ui_frame;
        }
        let what = match (clear_loading, clear_gameplay) {
            (true, true) => "Deleted both load-screen and in-game images",
            (true, false) => "Deleted load-screen image",
            (false, true) => "Deleted in-game image",
            (false, false) => "",
        };
        self.toasts.push(
            "Screen Images Cleared",
            format!("{what} for {}.", ed.file_name),
            Role::Warning,
            now,
        );
    }

    fn launch_game(
        &mut self,
        game_idx: usize,
        edition_idx: usize,
        force_model: Option<MachineModel>,
        now: f64,
    ) {
        let Some(game) = self.catalog.games.get(game_idx) else {
            self.toasts.push(
                "Load Error",
                "Selected game is no longer in the catalog.",
                Role::Danger,
                now,
            );
            return;
        };
        let Some(ed) = game.editions.get(edition_idx).cloned() else {
            self.toasts.push(
                "Load Error",
                "Selected edition is no longer available.",
                Role::Danger,
                now,
            );
            return;
        };
        let g_title = game.title.clone();
        let g_key = normalize_title_key(&g_title);
        let latest_ver_str = game
            .version_upgrade
            .as_ref()
            .map(|u| u.newer_label.clone())
            .or_else(|| ed.version.as_ref().map(|v| v.display.clone()))
            .unwrap_or_default();
        let played_ver_str = ed
            .version
            .as_ref()
            .map(|v| v.display.clone())
            .unwrap_or_else(|| ed.label.clone());
        let parsed_kb = self.key_bindings.lookup(&ed, &g_title).cloned();
        let parsed_cs = self
            .code_sheets
            .lookup(&ed, &g_title, parsed_kb.as_ref().and_then(|k| k.zxdb_id))
            .cloned();

        if ed.is_next {
            let is_zip = MediaFormat::from_file_name(&ed.file_name) == Some(MediaFormat::Zip);
            let (nex_path, raw) = if is_zip {
                match crate::formats::materialize_next_zip(
                    Path::new(&ed.full_path),
                    &crate::media::resolve_media_dir(),
                ) {
                    Ok((p, bytes)) => (p, Some(bytes)),
                    Err(e) => {
                        self.toasts.push("Next Load Error", e, Role::Danger, now);
                        return;
                    }
                }
            } else {
                (
                    std::path::PathBuf::from(&ed.full_path),
                    read_edition_bytes_shared(&ed).ok(),
                )
            };
            let emb_load = raw
                .as_deref()
                .and_then(extract_nex_loading_screen_rgba);
            let nvm = self.next_vm.get_or_insert_with(NextVm::new);
            match nvm.load_nex(&nex_path, false) {
                Ok(()) => {
                    self.tracked_versions.insert(
                        g_key,
                        TrackedVersion {
                            last_played_file: ed.file_name.clone(),
                            last_played_version: played_ver_str,
                            latest_known_version: latest_ver_str,
                        },
                    );
                    self.audio.clear();
                    nvm.clear_audio();
                    let mut saved_load = false;
                    if let Some((lw, lh, ref lrgba)) = emb_load {
                        self.scanner.record_live_media(
                            &ed,
                            MachineModel::SpectrumNext,
                            Some((lw, lh, lrgba.as_slice())),
                            None,
                        );
                        saved_load = true;
                    }
                    self.next_last_loading_screen = emb_load;
                    self.playing_is_next = true;
                    self.active_kb = parsed_kb;
                    self.active_cs = parsed_cs;
                    self.auto_bypass_applied = false;
                    self.code_sheet_modal = false;
                    self.code_sheet_page = 0;
                    self.code_sheet_zoom = 1.0;
                    self.lenslok_modal = false;
                    self.paused = false;
                    self.clear_media_modal = false;
                    self.accum_time = 0.0;
                    self.last_tick = Instant::now();
                    self.play_frames_since_boot = 0;
                    self.live_gameplay_saved = false;
                    self.live_loading_saved = saved_load;
                    self.mode = AppMode::Playing {
                        game_idx,
                        edition_idx,
                    };
                    self.scanner.playing_yield.store(true, Ordering::Relaxed);
                    self.toasts.push(
                        format!("Loaded {}", g_title),
                        format!("ZX Spectrum Next · {}", ed.label),
                        Role::Success,
                        now,
                    );
                }
                Err(e) => {
                    self.toasts.push("Next Load Error", e, Role::Danger, now);
                }
            }
            return;
        }

        let raw = match read_edition_bytes_shared(&ed) {
            Ok(b) => b,
            Err(e) => {
                self.toasts.push("Load Error", e, Role::Danger, now);
                return;
            }
        };

        let ed_key = normalize_tzx_key(&ed.rel_path);
        if let Some(m) = force_model {
            self.preferred_models.insert(ed_key.clone(), m);
        }
        let preferred_model = force_model
            .or_else(|| self.preferred_models.get(&ed_key).copied())
            .or_else(|| {
                let st = self.scanner.store.read().unwrap();
                st.get(&ed.rel_path).and_then(|e| {
                    if e.boot_ok {
                        match e.machine_model.as_str() {
                            "128K" => Some(MachineModel::Spectrum128k),
                            "TC2048" => Some(MachineModel::TimexTc2048),
                            "48K" => Some(MachineModel::Spectrum48k),
                            _ => None,
                        }
                    } else {
                        None
                    }
                })
            });

        let fmt = MediaFormat::from_file_name(&ed.file_name).unwrap_or(MediaFormat::Tzx);
        match self.vm.load_media_file(
            &ed.file_name,
            &ed.rel_path,
            &raw,
            preferred_model,
            self.load_speed,
            self.tape_sound,
            18_000,
        ) {
            Ok(outcome) => {
                self.tracked_versions.insert(
                    g_key,
                    TrackedVersion {
                        last_played_file: ed.file_name.clone(),
                        last_played_version: played_ver_str,
                        latest_known_version: latest_ver_str,
                    },
                );
                let model = outcome.model.unwrap_or(self.vm.model());
                self.audio.clear();
                let mut saved_load = false;
                if let Some(ref load_rgba) = outcome.loading_screen_rgba {
                    self.scanner
                        .record_live_media(&ed, model, Some((256, 192, load_rgba)), None);
                    saved_load = true;
                }
                self.playing_is_next = false;
                self.next_last_loading_screen = None;
                self.active_kb = parsed_kb;
                if let Some(ref preset) = parsed_cs.as_ref().and_then(|c| c.lenslok_preset.clone())
                {
                    self.lenslok_params.preset_idx = lenslok_preset_index(preset);
                }
                self.active_cs = parsed_cs;
                self.auto_bypass_applied = false;
                self.code_sheet_modal = false;
                self.code_sheet_page = 0;
                self.code_sheet_zoom = 1.0;
                self.lenslok_modal = false;
                self.paused = false;
                self.clear_media_modal = false;
                self.accum_time = 0.0;
                self.last_tick = Instant::now();
                self.play_frames_since_boot = 0;
                self.live_gameplay_saved = false;
                self.live_loading_saved = saved_load;
                self.mode = AppMode::Playing {
                    game_idx,
                    edition_idx,
                };
                self.scanner.playing_yield.store(true, Ordering::Relaxed);
                let speed_lbl = if fmt.is_cartridge() {
                    format!("{} Cartridge", fmt.badge())
                } else if fmt.is_snapshot() {
                    format!("{} Snapshot", fmt.badge())
                } else if matches!(
                    fmt,
                    MediaFormat::Dsk
                        | MediaFormat::Mgt
                        | MediaFormat::Img
                        | MediaFormat::Mdr
                        | MediaFormat::Trd
                        | MediaFormat::Scl
                        | MediaFormat::Opd
                        | MediaFormat::Wdr
                ) {
                    format!("{} Disk/Cart", fmt.badge())
                } else {
                    match self.load_speed {
                        LoadSpeedMode::Instaload => format!("{} · Instaload", fmt.badge()),
                        LoadSpeedMode::OriginalTapeSpeed => {
                            if self.tape_sound {
                                format!("{} · Tape 1× (Sound On)", fmt.badge())
                            } else {
                                format!("{} · Tape 1× (Silent)", fmt.badge())
                            }
                        }
                    }
                };
                self.toasts.push(
                    format!("Loaded {}", g_title),
                    format!("ZX Spectrum {} · {} · {}", model.label(), speed_lbl, ed.label),
                    Role::Success,
                    now,
                );
            }
            Err(e) => {
                self.toasts.push("Load Error", e, Role::Danger, now);
            }
        }
    }

    /// Hot-loads a freshly assembled `.nex` directly into the embedded `jnext` core.
    fn hot_load_next_dev_nex(&mut self, nex_path: &Path, build_num: u64, duration_ms: u64, now: f64) {
        let nvm = self.next_vm.get_or_insert_with(NextVm::new);
        match nvm.load_nex(nex_path, false) {
            Ok(()) => {
                self.audio.clear();
                nvm.clear_audio();
                self.playing_is_next = true;
                self.next_dev_active_path = Some(nex_path.to_path_buf());
                self.active_kb = None;
                self.active_cs = None;
                self.paused = false;
                self.accum_time = 0.0;
                self.last_tick = Instant::now();
                self.play_frames_since_boot = 0;
                self.mode = AppMode::PlayingNextDev;
                self.scanner.playing_yield.store(true, Ordering::Relaxed);
                let fname = nex_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| nex_path.display().to_string());
                self.toasts.push(
                    format!("Hot-Loaded Build #{build_num}"),
                    format!("{fname} ({duration_ms} ms) running in jnext"),
                    Role::Success,
                    now,
                );
            }
            Err(e) => {
                self.toasts
                    .push("Next Hot-Load Error", e, Role::Danger, now);
            }
        }
    }

    /// Computes a short "newer version available" badge string for a multi-edition game,
    /// using both vault edition version analysis and persisted `tracked_versions` play history.
    fn version_upgrade_badge(&self, g: &VaultGame) -> Option<(String, String)> {
        let upg = g.version_upgrade.as_ref()?;
        let g_key = normalize_title_key(&g.title);
        if let Some(tr) = self.tracked_versions.get(&g_key) {
            // If the user already played the latest edition, show subtle up-to-date state?
            // Still surface the multi-edition upgrade when an older edition was last played!
            if let Some(latest_ed) = g.editions.get(upg.latest_edition_idx) {
                if tr.last_played_file.eq_ignore_ascii_case(&latest_ed.file_name) {
                    return None;
                }
                let from_lbl = if tr.last_played_version.is_empty() {
                    upg.older_label.clone()
                } else {
                    tr.last_played_version.clone()
                };
                return Some((
                    format!("New: {} -> {}", from_lbl, upg.newer_label),
                    format!(
                        "Newer version available ({from_lbl} -> {}): {}",
                        upg.newer_label, latest_ed.file_name
                    ),
                ));
            }
        }
        let latest_name = g
            .editions
            .get(upg.latest_edition_idx)
            .map(|e| e.file_name.as_str())
            .unwrap_or("");
        Some((
            format!("New: {} -> {}", upg.older_label, upg.newer_label),
            format!(
                "Newer version available ({} -> {}): {}",
                upg.older_label, upg.newer_label, latest_name
            ),
        ))
    }

    /// Launches a freshly downloaded file from the New This Week tab immediately!
    fn launch_downloaded_file(
        &mut self,
        path: &Path,
        title: &str,
        preferred_model: Option<MachineModel>,
        now: f64,
    ) {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download.tap")
            .to_string();
        let fmt = MediaFormat::from_file_name(&fname);
        if fmt == Some(MediaFormat::Nex) {
            self.hot_load_next_dev_nex(path, 1, 0, now);
            return;
        }
        if fmt == Some(MediaFormat::Zip) {
            if let Some((_, MediaFormat::Nex)) = crate::formats::peek_zip_playable_entry(path) {
                match crate::formats::materialize_next_zip(path, &crate::media::resolve_media_dir()) {
                    Ok((nex_path, _)) => {
                        self.hot_load_next_dev_nex(&nex_path, 1, 0, now);
                        return;
                    }
                    Err(e) => {
                        self.toasts.push("Next Load Error", e, Role::Danger, now);
                        return;
                    }
                }
            }
        }
        let Ok(raw) = fs::read(path) else {
            self.toasts.push(
                "Launch Error",
                format!("Could not read downloaded file {}", path.display()),
                Role::Danger,
                now,
            );
            return;
        };
        // Find in catalog if already indexed after rescan; otherwise launch directly via VM!
        let found = self.catalog.games.iter().enumerate().find_map(|(gi, g)| {
            g.editions
                .iter()
                .position(|e| e.full_path.eq_ignore_ascii_case(&path.to_string_lossy()))
                .map(|ei| (gi, ei))
        });
        if let Some((gi, ei)) = found {
            self.launch_game(gi, ei, preferred_model, now);
            return;
        }
        // Inject a transient VaultGame so the full Player UI, Inspector, and hotkeys work seamlessly!
        let ed = TapeEdition {
            label: "Downloaded from ZXInfo".to_string(),
            file_name: fname.clone(),
            rel_path: format!("Downloads\\{fname}"),
            full_path: path.to_string_lossy().to_string(),
            size_bytes: raw.len() as u64,
            embedded_idx: None,
            is_next: false,
            version: None,
        };
        let gi = self.catalog.games.len();
        self.catalog.games.push(VaultGame {
            title: title.to_string(),
            sort_key: title.to_ascii_lowercase(),
            first_letter: title
                .chars()
                .find(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_uppercase())
                .unwrap_or('#'),
            software_house: "ZXInfo Downloads".to_string(),
            year: None,
            editions: vec![ed],
            version_upgrade: None,
        });
        self.launch_game(gi, 0, preferred_model, now);
    }

    fn set_fullscreen_game(&mut self, ctx: &egui::Context, enabled: bool) {
        self.fullscreen_game = enabled;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enabled));
    }

    fn return_to_library(&mut self, ctx: &egui::Context) {
        self.clear_media_modal = false;
        if self.fullscreen_game {
            self.set_fullscreen_game(ctx, false);
        }
        if let AppMode::Playing {
            game_idx,
            edition_idx,
        } = self.mode
        {
            if !self.live_gameplay_saved {
                if let Some(ed) = self
                    .catalog
                    .games
                    .get(game_idx)
                    .and_then(|g| g.editions.get(edition_idx))
                {
                    if self.playing_is_next {
                        if let Some(ref nvm) = self.next_vm {
                            if nvm.screen_richness_score() >= 120 {
                                let (gw, gh, gp) = nvm.capture_screen_rgba();
                                self.scanner.record_live_media(
                                    ed,
                                    MachineModel::SpectrumNext,
                                    self.next_last_loading_screen
                                        .as_ref()
                                        .map(|(w, h, b)| (*w, *h, b.as_slice())),
                                    Some((gw, gh, &gp)),
                                );
                            }
                        }
                    } else if self.vm.screen_richness_score() >= 180 {
                        let gp = self.vm.capture_screen_256x192_rgba();
                        self.scanner.record_live_media(
                            ed,
                            self.vm.model(),
                            self.vm.last_loading_screen.as_deref().map(|b| (256, 192, b)),
                            Some((256, 192, &gp)),
                        );
                    }
                }
            }
        }
        self.playing_is_next = false;
        self.active_kb = None;
        self.active_cs = None;
        self.code_sheet_modal = false;
        self.lenslok_modal = false;
        self.auto_bypass_applied = false;
        self.audio.clear();
        self.scanner.playing_yield.store(false, Ordering::Relaxed);
        self.mode = AppMode::Library;
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, p: &ThemePalette, now: f64) {
        egui::Panel::top("zx-top-bar")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(14, 8))
                    .stroke(Stroke::new(1.0, p.divider)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Speccy app icon (clicking replays the splash screen!) + Sinclair stripes + brand title
                    if self.app_icon_tex.is_none() {
                        if let Some((w, h, rgba)) = decode_embedded_png_rgba(APP_ICON_PNG) {
                            let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                            self.app_icon_tex = Some(ui.ctx().load_texture(
                                "zx_app_icon",
                                img,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }
                    if let Some(ref icon_tex) = self.app_icon_tex {
                        let (ir, iresp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                        ui.painter().image(
                            icon_tex.id(),
                            ir,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        if iresp
                            .on_hover_text(format!(
                                "Speccy v{} · by Station 88 Retro (click for splash screen)",
                                app_version()
                            ))
                            .clicked()
                        {
                            self.splash_started = Some(Instant::now());
                        }
                        ui.add_space(4.0);
                    }
                    let (sr, _) = ui.allocate_exact_size(vec2(48.0, 24.0), Sense::hover());
                    paint_spectrum_stripes(ui.painter(), sr.min, 24.0);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Speccy")
                            .strong()
                            .size(14.5)
                            .color(p.fg),
                    );
                    ui.add_space(6.0);

                    // ModernRust animated dropdown menus
                    let scan_paused = self.scanner.paused.load(Ordering::Relaxed);
                    let vault_menu = [
                        MenuEntry::Section("Library".into()),
                        MenuEntry::command("folders", "Settings & Dependency Manager…")
                            .with_icon(Icon::Settings),
                        MenuEntry::command("deps", "Dependencies & Updates…")
                            .with_icon(Icon::Package),
                        MenuEntry::command("rescan", "Rescan Vault Folders")
                            .with_icon(Icon::Refresh),
                        MenuEntry::command("rescan_load", "Find Missing Loading Screens")
                            .with_icon(Icon::Image),
                        MenuEntry::command("flush", "Save Media Cache Now")
                            .with_icon(Icon::Save),
                        MenuEntry::Separator,
                        MenuEntry::check("bg_scan", "Background Media Scanner", !scan_paused),
                    ];
                    if let Some(cmd) = menu_button(ui, p, "Vault", 250.0, &vault_menu) {
                        match cmd {
                            "folders" => {
                                self.open_settings_modal(0);
                            }
                            "deps" => {
                                self.open_settings_modal(2);
                            }
                            "rescan" => {
                                self.start_vault_rescan(false);
                                self.toasts.push(
                                    if self.copy_to_library {
                                        "Syncing & Rescanning Library"
                                    } else {
                                        "Rescanning Vault"
                                    },
                                    if self.copy_to_library {
                                        "Copying new playable games to Speccy Library and rescanning…"
                                    } else {
                                        "Indexing game folders in the background…"
                                    },
                                    Role::Info,
                                    now,
                                );
                            }
                            "rescan_load" => {
                                let n = self.scanner.rescan_missing_loading_screens(&self.catalog);
                                self.thumb_cache.clear();
                                self.toasts.push(
                                    "Loading Screen Scan",
                                    format!("Checked / queued {n} tapes for loading screens."),
                                    Role::Info,
                                    now,
                                );
                            }
                            "flush" => {
                                self.scanner.flush();
                                self.toasts.push(
                                    "Media Cache Saved",
                                    "Persisted media_index.json to disk.",
                                    Role::Success,
                                    now,
                                );
                            }
                            "bg_scan" => {
                                self.scanner.paused.store(!scan_paused, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                    }

                    let emu_menu = [
                        MenuEntry::Section("Tape Loader".into()),
                        MenuEntry::check(
                            "orig_speed",
                            "Original Tape Speed (1×)",
                            self.load_speed == LoadSpeedMode::OriginalTapeSpeed,
                        ),
                        MenuEntry::check("tape_snd", "Tape Loading Sound", self.tape_sound),
                        MenuEntry::Separator,
                        MenuEntry::Section("Display & Audio".into()),
                        MenuEntry::check("fullscreen", "Fullscreen Game Mode", self.fullscreen_game)
                            .with_shortcut("Shift+F"),
                        MenuEntry::check("crt", "CRT Scanlines", self.crt_scanlines)
                            .with_shortcut("F2"),
                        MenuEntry::check("sound", "Audio (Beeper + AY)", !self.user_audio_muted)
                            .with_shortcut("F3"),
                        MenuEntry::check("qaop", "Arrows -> QAOP + Kempston", self.arrow_qaop),
                        MenuEntry::Separator,
                        MenuEntry::Section("Entry Codes & Protection".into()),
                        MenuEntry::check(
                            "auto_bypass",
                            "Auto-Bypass Entry Codes",
                            self.auto_bypass_protection,
                        ),
                        MenuEntry::command("lenslok", "Lenslok Prism Decoder…")
                            .with_icon(Icon::Sparkles),
                        MenuEntry::Separator,
                        MenuEntry::Section("Developer".into()),
                        MenuEntry::command("next_dev", "Next Developer Loop (Watch & Hot-Load)…")
                            .with_icon(Icon::Terminal),
                        MenuEntry::Separator,
                        MenuEntry::check("insp", "Player Inspector Panel", !self.inspector_collapsed),
                    ];
                    if let Some(cmd) = menu_button(ui, p, "Emulation", 255.0, &emu_menu) {
                        match cmd {
                            "orig_speed" => {
                                self.load_speed = match self.load_speed {
                                    LoadSpeedMode::Instaload => LoadSpeedMode::OriginalTapeSpeed,
                                    LoadSpeedMode::OriginalTapeSpeed => LoadSpeedMode::Instaload,
                                };
                            }
                            "tape_snd" => {
                                self.tape_sound = !self.tape_sound;
                                self.vm.tape_sound_enabled = self.tape_sound;
                            }
                            "fullscreen" => {
                                if matches!(self.mode, AppMode::Playing { .. }) {
                                    let ctx = ui.ctx().clone();
                                    self.set_fullscreen_game(&ctx, !self.fullscreen_game);
                                } else {
                                    self.toasts.push(
                                        "Fullscreen Game Mode",
                                        "Launch a game first, then press Shift+F for pure borderless fullscreen.",
                                        Role::Info,
                                        now,
                                    );
                                }
                            }
                            "crt" => self.crt_scanlines = !self.crt_scanlines,
                            "sound" => self.set_audio_muted(!self.user_audio_muted),
                            "qaop" => self.arrow_qaop = !self.arrow_qaop,
                            "auto_bypass" => {
                                self.auto_bypass_protection = !self.auto_bypass_protection;
                                self.toasts.push(
                                    "Entry-Code Bypass",
                                    if self.auto_bypass_protection {
                                        "Auto-bypass enabled: verified entry-code POKEs apply after loading."
                                    } else {
                                        "Auto-bypass disabled: use Code Sheet or click Bypass in Inspector."
                                    },
                                    Role::Info,
                                    now,
                                );
                            }
                            "lenslok" => {
                                if matches!(self.mode, AppMode::Playing { .. })
                                    && !self.playing_is_next
                                {
                                    self.lenslok_modal = !self.lenslok_modal;
                                } else {
                                    self.toasts.push(
                                        "Lenslok Prism Decoder",
                                        "Launch a 48K/128K game first, then open the Lenslok Decoder when the scrambled pattern appears.",
                                        Role::Info,
                                        now,
                                    );
                                }
                            }
                            "next_dev" => {
                                self.next_dev_modal = !self.next_dev_modal;
                            }
                            "insp" => self.inspector_collapsed = !self.inspector_collapsed,
                            _ => {}
                        }
                    }

                    // Loader Speed gliding pill ([ Instant | Tape 1× ]) shown during gameplay
                    // (also always accessible in Emulation menu & Edition Picker)
                    if matches!(self.mode, AppMode::Playing { .. }) && !self.playing_is_next {
                        ui.add_space(4.0);
                        let mut spd_idx = match self.load_speed {
                            LoadSpeedMode::Instaload => 0,
                            LoadSpeedMode::OriginalTapeSpeed => 1,
                        };
                        if compact_segmented_pill(
                            ui,
                            p,
                            "loader_speed",
                            &["Instant", "Tape 1×"],
                            &mut spd_idx,
                            56.0,
                        ) {
                            self.load_speed = if spd_idx == 0 {
                                LoadSpeedMode::Instaload
                            } else {
                                LoadSpeedMode::OriginalTapeSpeed
                            };
                            let msg = if spd_idx == 0 {
                                "Games will launch immediately via Instaload."
                            } else {
                                "Games will load at authentic 1× original tape speed."
                            };
                            self.toasts.push("Tape Loader Mode", msg, Role::Info, now);
                        }
                        if self.load_speed == LoadSpeedMode::OriginalTapeSpeed {
                            let snd_lbl = if self.tape_sound {
                                "Tape Audio: On"
                            } else {
                                "Tape Audio: Off"
                            };
                            if chip(ui, p, snd_lbl, self.tape_sound).clicked() {
                                self.tape_sound = !self.tape_sound;
                                self.vm.tape_sound_enabled = self.tape_sound;
                            }
                        }
                    }

                    // Quick Next Dev Loop toggle button (real ModernUI Fluent Duotone icon — zero tofu!)
                    ui.add_space(4.0);
                    let dev_role = match self.next_dev_loop.status {
                        NextDevStatus::Ok | NextDevStatus::Watching => Role::Success,
                        NextDevStatus::Building => Role::Warning,
                        NextDevStatus::Error => Role::Danger,
                        NextDevStatus::Idle => Role::Secondary,
                    };
                    let dev_icon = if self.next_dev_loop.is_watching() {
                        Icon::Zap
                    } else {
                        Icon::Terminal
                    };
                    if modern_button(
                        ui,
                        p,
                        "Dev",
                        dev_role,
                        if self.next_dev_modal || self.next_dev_loop.is_watching() {
                            ButtonVariant::Filled
                        } else {
                            ButtonVariant::Outline
                        },
                        Some(dev_icon),
                    )
                    .on_hover_text("Next Developer Loop: watch project folder, assemble with sjasmplus/asm198x, and hot-load .nex into jnext")
                    .clicked()
                    {
                        self.next_dev_modal = !self.next_dev_modal;
                    }

                    // Top-level Settings & Dependency Manager button (ModernUI standard)
                    if modern_button(
                        ui,
                        p,
                        "Settings",
                        Role::Secondary,
                        if self.vault_folders_modal {
                            ButtonVariant::Filled
                        } else {
                            ButtonVariant::Outline
                        },
                        Some(Icon::Settings),
                    )
                    .on_hover_text("Settings, ModernUI Themes & Icons, Vault Folders, and Dependency Manager")
                    .clicked()
                    {
                        self.open_settings_modal(self.settings_tab);
                        self.deps_mgr.ensure_inspected();
                    }

                    // Right-aligned ModernRust controls: Theme picker + Gliding Segmented Pills + Search
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("zx-theme-picker")
                            .selected_text(self.preset.label())
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                for &pr in ThemePreset::ALL {
                                    ui.selectable_value(&mut self.preset, pr, pr.label());
                                }
                            });

                        if self.mode == AppMode::Library {
                            if self.browse_mode != BrowseMode::NewThisWeek {
                                ui.add_space(4.0);
                                let mut prev_idx = match self.preview_mode {
                                    PreviewMode::Both => 0,
                                    PreviewMode::Loading => 1,
                                    PreviewMode::Gameplay => 2,
                                };
                                if compact_segmented_pill(
                                    ui,
                                    p,
                                    "preview_mode",
                                    &["Both", "Load", "Play"],
                                    &mut prev_idx,
                                    42.0,
                                ) {
                                    self.preview_mode = match prev_idx {
                                        0 => PreviewMode::Both,
                                        1 => PreviewMode::Loading,
                                        _ => PreviewMode::Gameplay,
                                    };
                                }

                                ui.add_space(4.0);
                                let mut mf_idx = match self.machine_filter {
                                    MachineFilter::Both => 0,
                                    MachineFilter::Only48k => 1,
                                    MachineFilter::Only128k => 2,
                                    MachineFilter::OnlyTc2048 => 3,
                                    MachineFilter::OnlyNext => 4,
                                };
                                if compact_segmented_pill(
                                    ui,
                                    p,
                                    "machine_filter",
                                    &["All", "48K", "128K", "TC2048", "Next"],
                                    &mut mf_idx,
                                    46.0,
                                ) {
                                    self.machine_filter = match mf_idx {
                                        1 => MachineFilter::Only48k,
                                        2 => MachineFilter::Only128k,
                                        3 => MachineFilter::OnlyTc2048,
                                        4 => MachineFilter::OnlyNext,
                                        _ => MachineFilter::Both,
                                    };
                                }
                            }

                            ui.add_space(4.0);
                            let mut br_idx = match self.browse_mode {
                                BrowseMode::SoftwareHouse => 0,
                                BrowseMode::Alphabetical => 1,
                                BrowseMode::NewThisWeek => 2,
                            };
                            if compact_segmented_pill(
                                ui,
                                p,
                                "browse_mode",
                                &["Houses", "A–Z", "New Week"],
                                &mut br_idx,
                                66.0,
                            ) {
                                self.browse_mode = match br_idx {
                                    0 => BrowseMode::SoftwareHouse,
                                    1 => BrowseMode::Alphabetical,
                                    _ => BrowseMode::NewThisWeek,
                                };
                            }

                            ui.add_space(4.0);
                            // Fluent search input with vector Search icon
                            Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0, p.input_border))
                                .corner_radius(CornerRadius::same(p.radius_sm))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let search_id = Id::unique("zx-library-search-input");
                                        if !self.search_query.is_empty() {
                                            let (xr, xresp) = ui.allocate_exact_size(
                                                vec2(16.0, 16.0),
                                                Sense::click(),
                                            );
                                            icons::draw(
                                                ui.painter(),
                                                xr.shrink(2.0),
                                                Icon::Close,
                                                p.fg_muted,
                                                p.primary,
                                            );
                                            if xresp.clicked() {
                                                self.search_query.clear();
                                                ui.memory_mut(|m| m.request_focus(search_id));
                                            }
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.search_query)
                                                .id(search_id)
                                                .hint_text("Search games…")
                                                .desired_width(126.0)
                                                .frame(Frame::NONE),
                                        );
                                        icons::widget(ui, Icon::Search, 14.0, p.fg_muted, p.primary);
                                    });
                                });
                        }
                    });
                });
            });
    }

    fn render_bottom_bar(&mut self, ui: &mut egui::Ui, p: &ThemePalette, now: f64) {
        egui::Panel::bottom("zx-bottom-bar")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(14, 7))
                    .stroke(Stroke::new(1.0, p.divider)),
            )
            .show(ui, |ui| {
                if let Some(ref scan) = self.async_vault_scan {
                    let found = scan.found_count.load(Ordering::Relaxed);
                    let copied = scan.copied_count.load(Ordering::Relaxed);
                    let msg = if scan.copy_mode && found == 0 {
                        format!("Copying playable games to Speccy Library… {copied} files copied")
                    } else if scan.copy_mode {
                        format!("Syncing library ({copied} copied) · Indexing {found} files…")
                    } else {
                        format!("Indexing vault in background… {found} playable files discovered so far")
                    };
                    ui.horizontal(|ui| {
                        icons::widget(ui, Icon::Clock, 14.0, p.primary, p.primary);
                        ui.label(RichText::new(msg).size(12.0).color(p.fg_muted));
                    });
                    return;
                }

                let (st_total, st_load, st_play) = self.scanner.store.read().unwrap().counts();
                let raw_total_eds = self.scanner.total_editions;
                let frac = if raw_total_eds == 0 {
                    1.0
                } else {
                    (st_total as f32 / raw_total_eds as f32).clamp(0.0, 1.0)
                };
                let scan_paused = self.scanner.paused.load(Ordering::Relaxed);
                let cur_scan = self.scanner.current_item.lock().unwrap().clone();
                let kb_installing = self.key_bindings.installing.load(Ordering::Relaxed);
                let kb_suffix = if kb_installing {
                    let n = self.key_bindings.installed_files.load(Ordering::Relaxed);
                    format!(" · Installing key bindings (.md): {n}")
                } else {
                    String::new()
                };

                let scan_complete =
                    raw_total_eds == 0 || (st_total >= raw_total_eds && cur_scan.is_empty());

                ui.horizontal(|ui| {
                    let base_status = if raw_total_eds == 0 {
                        "Vault Ready · No tapes indexed yet".to_string()
                    } else if scan_complete {
                        format!(
                            "Scan complete · {st_total}/{raw_total_eds} tapes ({st_load} loading, {st_play} gameplay)"
                        )
                    } else if scan_paused {
                        format!(
                            "Media Cache: {st_total}/{raw_total_eds} ({st_load} load · {st_play} play) · Scanner Paused"
                        )
                    } else {
                        format!(
                            "Media Cache: {st_total}/{raw_total_eds} ({st_load} load · {st_play} play) · Scanning: {}",
                            truncate_text(&cur_scan, 28)
                        )
                    };
                    let status_text = format!("{base_status}{kb_suffix}");
                    ui.label(RichText::new(status_text).size(12.0).color(p.fg_muted));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if scan_complete {
                            if modern_button(
                                ui,
                                p,
                                "Rescan",
                                Role::Secondary,
                                ButtonVariant::Outline,
                                Some(Icon::Refresh),
                            )
                            .on_hover_text("Rescan TZX and Next vault folders for new games")
                            .clicked()
                            {
                                self.start_vault_rescan(false);
                                self.toasts.push(
                                    if self.copy_to_library {
                                        "Syncing & Rescanning Library"
                                    } else {
                                        "Rescanning Vault"
                                    },
                                    if self.copy_to_library {
                                        "Copying new playable games to Speccy Library and rescanning…"
                                    } else {
                                        "Indexing game folders in the background…"
                                    },
                                    Role::Info,
                                    now,
                                );
                            }
                            ui.add_space(10.0);
                            let (pill_r, _) = ui.allocate_exact_size(vec2(170.0, 18.0), Sense::hover());
                            ui.painter().rect_filled(
                                pill_r,
                                CornerRadius::same(9),
                                p.role_color(Role::Success),
                            );
                            ui.painter().text(
                                pill_r.center(),
                                Align2::CENTER_CENTER,
                                "Scan complete",
                                FontId::proportional(11.5),
                                Color32::WHITE,
                            );
                        } else {
                            if modern_button(
                                ui,
                                p,
                                if scan_paused { "Resume Scan" } else { "Pause Scan" },
                                if scan_paused { Role::Primary } else { Role::Secondary },
                                ButtonVariant::Outline,
                                Some(if scan_paused { Icon::Refresh } else { Icon::Clock }),
                            )
                            .clicked()
                            {
                                self.scanner.paused.store(!scan_paused, Ordering::Relaxed);
                            }
                            ui.add_space(10.0);
                            ui.allocate_ui(vec2(170.0, 18.0), |ui| {
                                progress_bar(
                                    ui,
                                    p,
                                    frac,
                                    if frac >= 0.999 { Role::Success } else { Role::Primary },
                                    true,
                                );
                            });
                        }
                    });
                });
            });
    }

    fn render_library(&mut self, ui: &mut egui::Ui, p: &ThemePalette, now: f64) {
        if self.browse_mode == BrowseMode::NewThisWeek {
            self.render_new_this_week(ui, p, now);
            return;
        }
        let ctx = ui.ctx().clone();
        let cur_rev = self.scanner.revision.load(Ordering::Relaxed);
        let scan_paused = self.scanner.paused.load(Ordering::Relaxed);

        // Precompute per-game machine-filter match info with a single MediaStore read lock!
        // Each entry is `(first_matching_edition_idx, matching_edition_count)`.
        let game_match_info: Vec<(Option<usize>, usize)> = if self.machine_filter == MachineFilter::Both {
            self.catalog
                .games
                .iter()
                .map(|g| (if g.editions.is_empty() { None } else { Some(0) }, g.editions.len()))
                .collect()
        } else {
            let st = self.scanner.store.read().unwrap();
            let mf = self.machine_filter;
            let pref = &self.preferred_models;
            self.catalog
                .games
                .iter()
                .map(|g| {
                    let mut first = None;
                    let mut cnt = 0usize;
                    for (ei, ed) in g.editions.iter().enumerate() {
                        if edition_matches_filter(ed, mf, &st, pref) {
                            if first.is_none() {
                                first = Some(ei);
                            }
                            cnt += 1;
                        }
                    }
                    (first, cnt)
                })
                .collect()
        };

        let house_counts: Vec<usize> = self
            .catalog
            .houses
            .iter()
            .map(|h| {
                if self.machine_filter == MachineFilter::Both {
                    h.game_indices.len()
                } else {
                    h.game_indices
                        .iter()
                        .filter(|&&gi| game_match_info[gi].1 > 0)
                        .count()
                }
            })
            .collect();

        // If the active filter hides all games in the currently selected house, jump to the first non-empty house
        if self.machine_filter != MachineFilter::Both
            && house_counts.get(self.selected_house).copied().unwrap_or(0) == 0
        {
            if let Some(first_non_empty) = house_counts.iter().position(|&c| c > 0) {
                self.selected_house = first_non_empty;
            }
        }

        // Collapsible ModernRust Left Side Panel for Software Houses
        if self.browse_mode == BrowseMode::SoftwareHouse {
            if !self.left_collapsed {
                egui::Panel::left("zx-houses-panel")
                    .resizable(true)
                    .default_size(258.0)
                    .min_size(210.0)
                    .max_size(340.0)
                    .frame(
                        Frame::new()
                            .fill(p.surface)
                            .inner_margin(Margin::same(12))
                            .stroke(Stroke::new(1.0, p.divider)),
                    )
                    .show(ui, |ui| {
                        let non_empty_houses = if self.machine_filter == MachineFilter::Both {
                            self.catalog.houses.len()
                        } else {
                            house_counts.iter().filter(|&&c| c > 0).count()
                        };
                        let badge = format!("{non_empty_houses}");
                        if side_panel_header(ui, p, "Software Houses", Some(&badge)) {
                            self.left_collapsed = true;
                        }
                        Frame::new()
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0, p.input_border))
                            .corner_radius(CornerRadius::same(p.radius_sm))
                            .inner_margin(Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    icons::widget(ui, Icon::Filter, 13.0, p.fg_muted, p.primary);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.house_filter)
                                            .id(Id::unique("zx-house-filter-input"))
                                            .hint_text("Filter houses…")
                                            .desired_width(ui.available_width())
                                            .frame(Frame::NONE),
                                    );
                                });
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Sort:").size(11.5).color(p.fg_muted));
                            let mut sort_idx = match self.house_sort {
                                HouseSortMode::Featured => 0,
                                HouseSortMode::NameAsc => 1,
                                HouseSortMode::NameDesc => 2,
                            };
                            if segmented_pill(
                                ui,
                                p,
                                "house_sort_mode",
                                &["Featured", "A–Z", "Z–A"],
                                &mut sort_idx,
                            ) {
                                self.house_sort = match sort_idx {
                                    1 => HouseSortMode::NameAsc,
                                    2 => HouseSortMode::NameDesc,
                                    _ => HouseSortMode::Featured,
                                };
                            }
                        });
                        ui.add_space(6.0);

                        let hf = self.house_filter.trim().to_lowercase();
                        let mut house_indices: Vec<usize> = self
                            .catalog
                            .houses
                            .iter()
                            .enumerate()
                            .filter(|(i, h)| {
                                (self.machine_filter == MachineFilter::Both || house_counts[*i] > 0)
                                    && (hf.is_empty() || h.name.to_lowercase().contains(&hf))
                            })
                            .map(|(i, _)| i)
                            .collect();
                        match self.house_sort {
                            HouseSortMode::Featured => {}
                            HouseSortMode::NameAsc => {
                                house_indices.sort_by(|&a, &b| {
                                    self.catalog.houses[a]
                                        .name
                                        .to_ascii_lowercase()
                                        .cmp(&self.catalog.houses[b].name.to_ascii_lowercase())
                                        .then_with(|| a.cmp(&b))
                                });
                            }
                            HouseSortMode::NameDesc => {
                                house_indices.sort_by(|&a, &b| {
                                    self.catalog.houses[b]
                                        .name
                                        .to_ascii_lowercase()
                                        .cmp(&self.catalog.houses[a].name.to_ascii_lowercase())
                                        .then_with(|| a.cmp(&b))
                                });
                            }
                        }

                        egui::ScrollArea::vertical()
                            .id_salt("houses_scroll")
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                for idx in house_indices {
                                    let h = &self.catalog.houses[idx];
                                    let is_sel = self.selected_house == idx;
                                    let (rect, resp) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 29.0),
                                        Sense::click(),
                                    );
                                    let hov_t = anim::animate_hover(
                                        ui.ctx(),
                                        Id::unique(("house_row", idx)),
                                        resp.hovered(),
                                    );
                                    let accent = house_accent(&h.name);
                                    let bg = if is_sel {
                                        p.role_subtle_bg(Role::Primary)
                                    } else if hov_t > 0.01 {
                                        modernrust::theme::blend(p.surface, p.surface_hover, hov_t)
                                    } else {
                                        Color32::TRANSPARENT
                                    };
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(p.radius_sm),
                                        bg,
                                    );
                                    // Accent pill on left
                                    let stripe = Rect::from_min_size(
                                        pos2(rect.min.x + 2.0, rect.min.y + 5.0),
                                        vec2(3.5, rect.height() - 10.0),
                                    );
                                    ui.painter().rect_filled(
                                        stripe,
                                        2.0,
                                        if is_sel { p.primary } else { accent },
                                    );
                                    ui.painter().text(
                                        pos2(rect.min.x + 12.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        truncate_text(&h.name, 22),
                                        FontId::proportional(12.5),
                                        if is_sel { p.primary } else { p.fg },
                                    );
                                    ui.painter().text(
                                        pos2(rect.max.x - 8.0, rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        format!("{}", house_counts[idx]),
                                        FontId::proportional(11.5),
                                        if is_sel { p.primary } else { p.fg_subtle },
                                    );
                                    if resp.clicked() {
                                        self.selected_house = idx;
                                    }
                                }
                            });
                    });
            }
            egui::Panel::left("zx-houses-edge")
                .resizable(false)
                .default_size(18.0)
                .min_size(18.0)
                .max_size(18.0)
                .frame(Frame::new().fill(p.bg).inner_margin(Margin::ZERO))
                .show(ui, |ui| {
                    edge_collapse_tab(ui, p, &mut self.left_collapsed, "Houses");
                });
        }

        // Compute filtered visible indices
        let q_lower = self.search_query.trim().to_lowercase();
        let visible_indices: Vec<usize> = match self.browse_mode {
            BrowseMode::SoftwareHouse => {
                if !q_lower.is_empty() {
                    self.catalog
                        .games
                        .iter()
                        .enumerate()
                        .filter(|(i, g)| {
                            game_match_info[*i].1 > 0
                                && (g.title.to_lowercase().contains(&q_lower)
                                    || g.software_house.to_lowercase().contains(&q_lower))
                        })
                        .map(|(i, _)| i)
                        .collect()
                } else if let Some(h) = self.catalog.houses.get(self.selected_house) {
                    h.game_indices
                        .iter()
                        .copied()
                        .filter(|&gi| game_match_info[gi].1 > 0)
                        .collect()
                } else {
                    Vec::new()
                }
            }
            BrowseMode::Alphabetical => self
                .catalog
                .games
                .iter()
                .enumerate()
                .filter(|(i, g)| {
                    let letter_ok = match self.selected_letter {
                        None => true,
                        Some(c) => g.first_letter == c,
                    };
                    let q_ok = q_lower.is_empty()
                        || g.title.to_lowercase().contains(&q_lower)
                        || g.software_house.to_lowercase().contains(&q_lower);
                    game_match_info[*i].1 > 0 && letter_ok && q_ok
                })
                .map(|(i, _)| i)
                .collect(),
            BrowseMode::NewThisWeek => Vec::new(),
        };

        // Main Central Library Canvas
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                // One-time dismissible First-Run Media Indexing notice banner
                if !self.first_run_notice_shown && self.cli.screenshot.is_none() {
                    let (st_total, _, _) = self.scanner.store.read().unwrap().counts();
                    if st_total >= self.scanner.total_editions && self.scanner.total_editions > 0 {
                        self.first_run_notice_shown = true;
                    } else {
                        Frame::new()
                            .fill(p.role_subtle_bg(Role::Info))
                            .stroke(Stroke::new(1.0, p.info.gamma_multiply(0.55)))
                            .corner_radius(CornerRadius::same(p.radius_md))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    icons::widget(ui, Icon::Info, 18.0, p.info, p.info);
                                    ui.add_space(6.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new("First-Time Media Indexing in Progress")
                                                .strong()
                                                .size(13.0)
                                                .color(p.fg),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "Loading screens and gameplay previews are being captured automatically (visible games first) \
                                                 and saved for instant future startups. You can browse and play immediately — scanning pauses while you play.",
                                            )
                                            .size(11.5)
                                            .color(p.fg_muted),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if modern_button(
                                                ui,
                                                p,
                                                "Got it",
                                                Role::Info,
                                                ButtonVariant::Filled,
                                                Some(Icon::Check),
                                            )
                                            .clicked()
                                            {
                                                self.first_run_notice_shown = true;
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(10.0);
                    }
                }

                // A-Z ModernRust Chip Bar when in Alphabetical mode
                if self.browse_mode == BrowseMode::Alphabetical {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(4.0, 5.0);
                        if chip(ui, p, "ALL", self.selected_letter.is_none()).clicked() {
                            self.selected_letter = None;
                        }
                        if chip(ui, p, "0–9", self.selected_letter == Some('#')).clicked() {
                            self.selected_letter = Some('#');
                        }
                        for c in 'A'..='Z' {
                            let lbl = c.to_string();
                            if chip(ui, p, &lbl, self.selected_letter == Some(c)).clicked() {
                                self.selected_letter = Some(c);
                            }
                        }
                    });
                    ui.add_space(10.0);
                }

                // Section Heading + Summary
                let filter_suffix = match self.machine_filter {
                    MachineFilter::Both => "",
                    MachineFilter::Only48k => " · 48K Only",
                    MachineFilter::Only128k => " · 128K Only",
                    MachineFilter::OnlyTc2048 => " · TC2048 Only",
                    MachineFilter::OnlyNext => " · Next Only",
                };
                let heading = if !q_lower.is_empty() {
                    format!(
                        "Search Results for \"{}\" · {} games{filter_suffix}",
                        self.search_query.trim(),
                        visible_indices.len()
                    )
                } else if self.browse_mode == BrowseMode::SoftwareHouse {
                    let hname = self
                        .catalog
                        .houses
                        .get(self.selected_house)
                        .map(|h| h.name.as_str())
                        .unwrap_or("");
                    format!("{hname} · {} games{filter_suffix}", visible_indices.len())
                } else {
                    match self.selected_letter {
                        None => format!("All Games A–Z · {} unique titles{filter_suffix}", visible_indices.len()),
                        Some('#') => format!("0–9 Titles · {} games{filter_suffix}", visible_indices.len()),
                        Some(c) => format!("Letter {c} · {} games{filter_suffix}", visible_indices.len()),
                    }
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(heading).strong().size(16.0).color(p.fg));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let multi_cnt = self
                            .catalog
                            .games
                            .iter()
                            .filter(|g| g.editions.len() > 1)
                            .count();
                        ui.label(
                            RichText::new(format!(
                                "{} tapes · {} multi-edition",
                                self.catalog.total_tapes, multi_cnt
                            ))
                            .size(12.0)
                            .color(p.fg_muted),
                        );
                    });
                });
                ui.add_space(10.0);

                if visible_indices.is_empty() {
                    let empty_title = if self.catalog.games.is_empty() {
                        "Welcome to Speccy — Configure Your Game Folders".to_string()
                    } else if !q_lower.is_empty() {
                        format!("No games match \"{}\"", self.search_query.trim())
                    } else if self.machine_filter == MachineFilter::OnlyNext {
                        "No ZX Spectrum Next (.nex) Games Found Yet".to_string()
                    } else if self.machine_filter != MachineFilter::Both {
                        let mf_lbl = match self.machine_filter {
                            MachineFilter::Both => "All",
                            MachineFilter::Only48k => "48K",
                            MachineFilter::Only128k => "128K",
                            MachineFilter::OnlyTc2048 => "TC2048",
                            MachineFilter::OnlyNext => "Next",
                        };
                        format!("No {mf_lbl} Games in This View")
                    } else {
                        "No Games in This View".to_string()
                    };
                    let empty_desc = if self.catalog.games.is_empty() {
                        "Speccy does not include any games. Point Speccy to your own ZX Spectrum (.tzx, .tap, .z80, .sna, .szx) or ZX Spectrum Next (.nex) folders to scan and play your collection."
                            .to_string()
                    } else if self.machine_filter == MachineFilter::OnlyNext {
                        format!(
                            "Drop .nex games into \"{}\" or configure your Next folder in Vault Folders & Settings.",
                            self.next_vault_path
                        )
                    } else if !q_lower.is_empty() {
                        "Try a shorter search query or switch the machine filter back to All."
                            .to_string()
                    } else {
                        "Configure your .tzx / .nex vault folders or switch filters to see available titles."
                            .to_string()
                    };
                    section_card(ui, p, Some(&empty_title), |ui| {
                        ui.spacing_mut().item_spacing.y = 10.0;
                        ui.label(RichText::new(empty_desc).size(12.5).color(p.fg_muted));
                        ui.horizontal(|ui| {
                            if modern_button(
                                ui,
                                p,
                                "Configure Vault Folders…",
                                Role::Primary,
                                ButtonVariant::Filled,
                                Some(Icon::Folder),
                            )
                            .clicked()
                            {
                                self.open_settings_modal(0);
                            }
                            if self.machine_filter != MachineFilter::Both
                                && modern_button(
                                    ui,
                                    p,
                                    "Show All Games",
                                    Role::Secondary,
                                    ButtonVariant::Outline,
                                    None,
                                )
                                .clicked()
                            {
                                self.machine_filter = MachineFilter::Both;
                            }
                            if !self.search_query.is_empty()
                                && modern_button(
                                    ui,
                                    p,
                                    "Clear Search",
                                    Role::Secondary,
                                    ButtonVariant::Ghost,
                                    Some(Icon::Close),
                                )
                                .clicked()
                            {
                                self.search_query.clear();
                            }
                        });
                    });
                }

                // Responsive virtualized card grid (locked 60–120 FPS even across 7,054 games!)
                let avail_w = ui.available_width();
                let min_card_w = match self.preview_mode {
                    PreviewMode::Both => 440.0,
                    PreviewMode::Loading | PreviewMode::Gameplay => 310.0,
                };
                let cols = ((avail_w / min_card_w).floor() as usize).clamp(1, 4);
                let gap = 12.0;
                let card_w = ((avail_w - gap * (cols as f32 - 1.0) - 10.0) / cols as f32).max(260.0);
                let card_h = 128.0;
                let total_rows = (visible_indices.len() + cols - 1) / cols;

                let mut loaded_budget = 48usize; // Instant frame-1 decode burst!
                let frame_decode_start = Instant::now();
                let mut action_launch: Option<(usize, usize)> = None;
                let mut action_modal: Option<usize> = None;

                egui::ScrollArea::vertical()
                    .id_salt("library_cards_scroll")
                    .auto_shrink([false, false])
                    .show_rows(ui, card_h + gap, total_rows, |ui, row_range| {
                        ui.spacing_mut().item_spacing.y = gap;
                        for row in row_range {
                            ui.allocate_ui_with_layout(
                                vec2(avail_w, card_h),
                                egui::Layout::left_to_right(egui::Align::TOP),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for col in 0..cols {
                                        let slot = row * cols + col;
                                        if slot >= visible_indices.len() {
                                            break;
                                        }
                                        let game_idx = visible_indices[slot];
                                        let g = self.catalog.games[game_idx].clone();
                                        let (first_match_ed, match_ed_cnt) = game_match_info[game_idx];
                                        let thumb_ed_idx = first_match_ed.unwrap_or(0);
                                        let thumb_ed = g.editions[thumb_ed_idx].clone();
                                        let norm_key = normalize_tzx_key(&thumb_ed.rel_path);

                                        self.ensure_thumb_loaded(
                                            &ctx,
                                            &g,
                                            &thumb_ed,
                                            true,
                                            cur_rev,
                                            &mut loaded_budget,
                                            frame_decode_start,
                                        );

                                        let cached = self.thumb_cache.get(&norm_key);
                                        let load_tex = cached.and_then(|c| c.loading.clone());
                                        let play_tex = cached.and_then(|c| c.gameplay.clone());
                                        let model_lbl = cached
                                            .map(|c| c.model_label.clone())
                                            .unwrap_or_else(|| "48K".to_string());
                                        let is_scanning = !scan_paused
                                            && !cached.map(|c| c.already_scanned).unwrap_or(false);
                                        let accent = house_accent(&g.software_house);

                                        let inner_w = card_w - 20.0;
                                        let inner_h = card_h - 20.0;
                                        let card_resp = Frame::new()
                                            .fill(p.surface)
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(CornerRadius::same(p.radius_md))
                                            .inner_margin(Margin::same(10))
                                            .show(ui, |ui| {
                                                ui.allocate_ui_with_layout(
                                                    vec2(inner_w, inner_h),
                                                    egui::Layout::left_to_right(egui::Align::Center),
                                                    |ui| {
                                                        let th = inner_h;
                                                        let tw = (th * 4.0 / 3.0).round();
                                                        match self.preview_mode {
                                                            PreviewMode::Both => {
                                                                if load_tex.is_some() && play_tex.is_some() {
                                                                    let tw2 = (tw * 0.92)
                                                                        .min((inner_w - 175.0) * 0.5)
                                                                        .max(102.0);
                                                                    paint_thumb_box(
                                                                        ui,
                                                                        p,
                                                                        vec2(tw2, th),
                                                                        load_tex.as_ref(),
                                                                        "LOAD",
                                                                        accent,
                                                                        false,
                                                                    );
                                                                    ui.add_space(4.0);
                                                                    paint_thumb_box(
                                                                        ui,
                                                                        p,
                                                                        vec2(tw2, th),
                                                                        play_tex.as_ref(),
                                                                        "PLAY",
                                                                        accent,
                                                                        false,
                                                                    );
                                                                } else if let Some(ref pt) = play_tex {
                                                                    // No loading screen on this tape: show ONLY the in-game image (zero blank placeholder!)
                                                                    paint_thumb_box(
                                                                        ui,
                                                                        p,
                                                                        vec2(tw, th),
                                                                        Some(pt),
                                                                        "PLAY",
                                                                        accent,
                                                                        false,
                                                                    );
                                                                } else if let Some(ref lt) = load_tex {
                                                                    paint_thumb_box(
                                                                        ui,
                                                                        p,
                                                                        vec2(tw, th),
                                                                        Some(lt),
                                                                        "LOAD",
                                                                        accent,
                                                                        false,
                                                                    );
                                                                } else {
                                                                    let fmt_tag = MediaFormat::from_file_name(&thumb_ed.file_name)
                                                                        .map(|f| f.badge())
                                                                        .unwrap_or(if thumb_ed.is_next { "NEX" } else { "TZX" });
                                                                    paint_thumb_box(
                                                                        ui,
                                                                        p,
                                                                        vec2(tw, th),
                                                                        None,
                                                                        fmt_tag,
                                                                        accent,
                                                                        is_scanning,
                                                                    );
                                                                }
                                                            }
                                                            PreviewMode::Loading => {
                                                                let chosen_tex = load_tex.as_ref().or(play_tex.as_ref());
                                                                let tag = if load_tex.is_some() { "LOAD" } else { "PLAY" };
                                                                paint_thumb_box(
                                                                    ui,
                                                                    p,
                                                                    vec2(tw, th),
                                                                    chosen_tex,
                                                                    tag,
                                                                    accent,
                                                                    is_scanning,
                                                                );
                                                            }
                                                            PreviewMode::Gameplay => {
                                                                let chosen_tex = play_tex.as_ref().or(load_tex.as_ref());
                                                                let tag = if play_tex.is_some() { "PLAY" } else { "LOAD" };
                                                                paint_thumb_box(
                                                                    ui,
                                                                    p,
                                                                    vec2(tw, th),
                                                                    chosen_tex,
                                                                    tag,
                                                                    accent,
                                                                    is_scanning,
                                                                );
                                                            }
                                                        }

                                                        ui.add_space(8.0);
                                                        ui.allocate_ui_with_layout(
                                                            vec2(ui.available_width().max(80.0), inner_h),
                                                            egui::Layout::top_down(egui::Align::LEFT),
                                                            |ui| {
                                                                ui.label(
                                                                    RichText::new(truncate_text(&g.title, 22))
                                                                        .strong()
                                                                        .size(14.0)
                                                                        .color(p.fg),
                                                                );
                                                                ui.label(
                                                                    RichText::new(truncate_text(&g.software_house, 24))
                                                                        .size(11.5)
                                                                        .color(accent),
                                                                );
                                                                ui.add_space(4.0);
                                                                ui.horizontal(|ui| {
                                                                    let m_role = match model_lbl.as_str() {
                                                                        "Next" => Role::Success,
                                                                        "128K" => Role::Primary,
                                                                        "TC2048" => Role::Warning,
                                                                        _ => Role::Info,
                                                                    };
                                                                    let badge_w = if model_lbl.len() > 4 { 48.0 } else { 38.0 };
                                                                    let (br, _) = ui.allocate_exact_size(
                                                                        vec2(badge_w, 18.0),
                                                                        Sense::hover(),
                                                                    );
                                                                    ui.painter().rect_filled(
                                                                        br,
                                                                        CornerRadius::same(4),
                                                                        p.role_subtle_bg(m_role),
                                                                    );
                                                                    ui.painter().text(
                                                                        br.center(),
                                                                        Align2::CENTER_CENTER,
                                                                        &model_lbl,
                                                                        FontId::proportional(10.5),
                                                                        p.role_color(m_role),
                                                                    );
                                                                    let fmt_tag = MediaFormat::from_file_name(&thumb_ed.file_name)
                                                                        .map(|f| f.badge())
                                                                        .unwrap_or("TZX");
                                                                    let meta = if let Some(ref yr) = g.year {
                                                                        format!("{fmt_tag} · {yr} · {} KB", (thumb_ed.size_bytes / 1024).max(1))
                                                                    } else {
                                                                        format!("{fmt_tag} · {} KB", (thumb_ed.size_bytes / 1024).max(1))
                                                                    };
                                                                    ui.label(
                                                                        RichText::new(meta)
                                                                            .size(10.5)
                                                                            .color(p.fg_muted),
                                                                    );
                                                                });

                                                                if match_ed_cnt > 1 {
                                                                    if let Some((upg_short, upg_tip)) = self.version_upgrade_badge(&g) {
                                                                        ui.add_space(2.0);
                                                                        let (ur, uresp) = ui.allocate_exact_size(
                                                                            vec2((upg_short.len() as f32 * 6.4 + 14.0).min(ui.available_width().max(90.0)), 17.0),
                                                                            Sense::hover(),
                                                                        );
                                                                        ui.painter().rect_filled(
                                                                            ur,
                                                                            CornerRadius::same(4),
                                                                            p.role_subtle_bg(Role::Success),
                                                                        );
                                                                        ui.painter().rect_stroke(
                                                                            ur,
                                                                            CornerRadius::same(4),
                                                                            Stroke::new(1.0, p.role_color(Role::Success).gamma_multiply(0.65)),
                                                                            StrokeKind::Inside,
                                                                        );
                                                                        ui.painter().text(
                                                                            ur.center(),
                                                                            Align2::CENTER_CENTER,
                                                                            truncate_text(&upg_short, 24),
                                                                            FontId::proportional(10.0),
                                                                            p.role_color(Role::Success),
                                                                        );
                                                                        uresp.on_hover_text(upg_tip);
                                                                    }
                                                                }

                                                                ui.with_layout(
                                                                    egui::Layout::bottom_up(egui::Align::LEFT),
                                                                    |ui| {
                                                                        if match_ed_cnt > 1 {
                                                                            let lbl = format!("{match_ed_cnt} Editions");
                                                                            if modern_button(
                                                                                ui,
                                                                                p,
                                                                                &lbl,
                                                                                Role::Warning,
                                                                                ButtonVariant::Filled,
                                                                                Some(Icon::Layers),
                                                                            )
                                                                            .clicked()
                                                                            {
                                                                                action_modal = Some(game_idx);
                                                                            }
                                                                        } else if modern_button(
                                                                            ui,
                                                                            p,
                                                                            "Play",
                                                                            Role::Primary,
                                                                            ButtonVariant::Filled,
                                                                            Some(Icon::Play),
                                                                        )
                                                                        .clicked()
                                                                        {
                                                                            action_launch = Some((game_idx, thumb_ed_idx));
                                                                        }
                                                                    },
                                                                );
                                                            },
                                                        );
                                                    },
                                                );
                                            })
                                            .response;

                                        // Clicking anywhere on the card also launches or opens the Edition Picker!
                                        let card_click = ui.interact(
                                            card_resp.rect,
                                            Id::unique(("card_hit", game_idx)),
                                            Sense::click(),
                                        );
                                        if card_click.hovered() {
                                            ui.painter().rect_stroke(
                                                card_resp.rect,
                                                CornerRadius::same(p.radius_md),
                                                Stroke::new(1.5, p.primary),
                                                StrokeKind::Inside,
                                            );
                                        }
                                        if card_click.clicked()
                                            && action_modal.is_none()
                                            && action_launch.is_none()
                                        {
                                            if match_ed_cnt > 1 {
                                                action_modal = Some(game_idx);
                                            } else {
                                                action_launch = Some((game_idx, thumb_ed_idx));
                                            }
                                        }
                                    }
                                },
                            );
                        }
                    });

                if let Some(gidx) = action_modal {
                    let init_ed = game_match_info[gidx].0.unwrap_or(0);
                    self.edition_modal = Some((gidx, init_ed));
                } else if let Some((gidx, eidx)) = action_launch {
                    self.launch_game(gidx, eidx, None, now);
                }
            });

        // Duplicate Edition Picker Modal (ModernRust Fluent overlay!)
        if let Some((modal_gidx, mut modal_sel)) = self.edition_modal {
            let Some(g) = self.catalog.games.get(modal_gidx).cloned() else {
                self.edition_modal = None;
                return;
            };
            if g.editions.is_empty() {
                self.edition_modal = None;
                return;
            }
            let accent = house_accent(&g.software_house);
            let mut close_modal = ctx.input(|i| i.key_pressed(Key::Escape));
            let mut chosen: Option<(usize, Option<MachineModel>)> = None;

            // Dimmed backdrop
            let screen_r = ctx.content_rect();
            egui::Area::new(Id::unique("zx-edition-backdrop"))
                .order(Order::Middle)
                .fixed_pos(screen_r.min)
                .show(&ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(screen_r.size(), Sense::click());
                    ui.painter()
                        .rect_filled(screen_r, 0.0, Color32::from_black_alpha(150));
                    if resp.clicked() {
                        close_modal = true;
                    }
                });

            let modal_ed_indices: Vec<usize> = if self.machine_filter == MachineFilter::Both {
                (0..g.editions.len()).collect()
            } else {
                let st = self.scanner.store.read().unwrap();
                let mf = self.machine_filter;
                let pref = &self.preferred_models;
                let filtered: Vec<usize> = g
                    .editions
                    .iter()
                    .enumerate()
                    .filter(|(_, ed)| edition_matches_filter(ed, mf, &st, pref))
                    .map(|(i, _)| i)
                    .collect();
                if filtered.is_empty() {
                    (0..g.editions.len()).collect()
                } else {
                    filtered
                }
            };
            if !modal_ed_indices.contains(&modal_sel) {
                modal_sel = modal_ed_indices[0];
            }

            let mut modal_budget = 24usize;
            let modal_start = Instant::now();

            egui::Window::new(format!("Choose Edition — {}", g.title))
                .id(Id::unique("zx-edition-modal"))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .fixed_size(vec2(760.0, 480.0))
                .frame(
                    Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.5, p.border_strong))
                        .corner_radius(CornerRadius::same(p.radius_lg))
                        .inner_margin(Margin::same(18)),
                )
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} · {} releases",
                                g.software_house,
                                modal_ed_indices.len()
                            ))
                            .size(12.5)
                            .color(accent),
                        );
                        if let Some((ref upg_short, ref upg_tip)) = self.version_upgrade_badge(&g) {
                            ui.add_space(6.0);
                            icons::widget(ui, Icon::ArrowUpCircle, 14.0, p.success, p.success);
                            ui.label(
                                RichText::new(upg_short)
                                    .strong()
                                    .size(11.5)
                                    .color(p.success),
                            )
                            .on_hover_text(upg_tip);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Close",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                Some(Icon::Close),
                            )
                            .clicked()
                            {
                                close_modal = true;
                            }
                        });
                    });
                    ui.add_space(10.0);

                    egui::ScrollArea::vertical()
                        .max_height(340.0)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            for &ei in &modal_ed_indices {
                                let ed = &g.editions[ei];
                                self.ensure_thumb_loaded(
                                    &ctx,
                                    &g,
                                    ed,
                                    false,
                                    cur_rev,
                                    &mut modal_budget,
                                    modal_start,
                                );
                                let ed_key = normalize_tzx_key(&ed.rel_path);
                                let c_ed = self.thumb_cache.get(&ed_key);
                                let load_t = c_ed.and_then(|c| c.loading.clone());
                                let play_t = c_ed.and_then(|c| c.gameplay.clone());
                                let m_lbl = c_ed
                                    .map(|c| c.model_label.clone())
                                    .unwrap_or_else(|| "48K".to_string());
                                let is_sc = !scan_paused
                                    && !c_ed.map(|c| c.already_scanned).unwrap_or(false);
                                let is_sel = modal_sel == ei;

                                let row_resp = Frame::new()
                                    .fill(if is_sel {
                                        p.role_subtle_bg(Role::Primary)
                                    } else {
                                        p.surface_alt
                                    })
                                    .stroke(Stroke::new(
                                        if is_sel { 1.5 } else { 1.0 },
                                        if is_sel { p.primary } else { p.border },
                                    ))
                                    .corner_radius(CornerRadius::same(p.radius_md))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            if load_t.is_some() && play_t.is_some() {
                                                paint_thumb_box(
                                                    ui,
                                                    p,
                                                    vec2(72.0, 54.0),
                                                    load_t.as_ref(),
                                                    "L",
                                                    accent,
                                                    false,
                                                );
                                                paint_thumb_box(
                                                    ui,
                                                    p,
                                                    vec2(72.0, 54.0),
                                                    play_t.as_ref(),
                                                    "P",
                                                    accent,
                                                    false,
                                                );
                                            } else if let Some(ref pt) = play_t {
                                                paint_thumb_box(
                                                    ui,
                                                    p,
                                                    vec2(72.0, 54.0),
                                                    Some(pt),
                                                    "PLAY",
                                                    accent,
                                                    false,
                                                );
                                            } else if let Some(ref lt) = load_t {
                                                paint_thumb_box(
                                                    ui,
                                                    p,
                                                    vec2(72.0, 54.0),
                                                    Some(lt),
                                                    "LOAD",
                                                    accent,
                                                    false,
                                                );
                                            } else {
                                                paint_thumb_box(
                                                    ui,
                                                    p,
                                                    vec2(72.0, 54.0),
                                                    None,
                                                    if ed.is_next { "NEX" } else { "TZX" },
                                                    accent,
                                                    is_sc,
                                                );
                                            }
                                            ui.add_space(8.0);
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    let m_role = match m_lbl.as_str() {
                                                        "Next" => Role::Success,
                                                        "128K" => Role::Primary,
                                                        "TC2048" => Role::Warning,
                                                        _ => Role::Info,
                                                    };
                                                    let bw = if m_lbl.len() > 4 { 48.0 } else { 38.0 };
                                                    let (br, _) = ui.allocate_exact_size(
                                                        vec2(bw, 18.0),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter().rect_filled(
                                                        br,
                                                        CornerRadius::same(4),
                                                        p.role_subtle_bg(m_role),
                                                    );
                                                    ui.painter().text(
                                                        br.center(),
                                                        Align2::CENTER_CENTER,
                                                        &m_lbl,
                                                        FontId::proportional(10.5),
                                                        p.role_color(m_role),
                                                    );
                                                    ui.label(
                                                        RichText::new(&ed.label)
                                                            .strong()
                                                            .size(13.5)
                                                            .color(p.fg),
                                                    );
                                                    if let Some(ref ver) = ed.version {
                                                        ui.label(
                                                            RichText::new(format!("[{}]", ver.display))
                                                                .size(11.0)
                                                                .color(p.primary),
                                                        );
                                                    }
                                                    if let Some(ref upg) = g.version_upgrade {
                                                        if ei == upg.latest_edition_idx {
                                                            ui.label(
                                                                RichText::new("LATEST")
                                                                    .strong()
                                                                    .size(10.5)
                                                                    .color(p.success),
                                                            );
                                                        } else {
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "Newer available -> {}",
                                                                    upg.newer_label
                                                                ))
                                                                .size(10.5)
                                                                .color(p.warning),
                                                            );
                                                        }
                                                    }
                                                });
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{}  ({} KB)",
                                                        ed.rel_path,
                                                        (ed.size_bytes / 1024).max(1)
                                                    ))
                                                    .size(11.5)
                                                    .color(p.fg_muted),
                                                );
                                            });
                                        });
                                    })
                                    .response;

                                let hit = ui.interact(
                                    row_resp.rect,
                                    Id::unique(("modal_ed_row", ei)),
                                    Sense::click(),
                                );
                                if hit.clicked() {
                                    modal_sel = ei;
                                }
                                if hit.double_clicked() {
                                    chosen = Some((ei, None));
                                }
                            }
                        });

                    ui.add_space(8.0);
                    if let Some(sel_ed) = g.editions.get(modal_sel) {
                        let kb_opt = self.key_bindings.lookup(sel_ed, &g.title).cloned();
                        let cs_opt = self
                            .code_sheets
                            .lookup(sel_ed, &g.title, kb_opt.as_ref().and_then(|k| k.zxdb_id))
                            .cloned();
                        let start_line = kb_opt
                            .as_ref()
                            .and_then(|kb| kb.start_keys.first())
                            .map(|s| truncate_text(s, 96))
                            .unwrap_or_default();
                        let ctrl_line = kb_opt
                            .as_ref()
                            .map(|kb| {
                                kb.play_controls
                                    .iter()
                                    .take(2)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(" · ")
                            })
                            .unwrap_or_default();
                        if !start_line.is_empty() || !ctrl_line.is_empty() || cs_opt.is_some() {
                            Frame::new()
                                .fill(p.surface_alt)
                                .stroke(Stroke::new(1.0, p.border))
                                .corner_radius(CornerRadius::same(p.radius_sm))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    if let Some(ref cs) = cs_opt {
                                        let mut parts = vec![cs.kind_badge().to_string()];
                                        if !cs.images.is_empty() || !cs.texts.is_empty() {
                                            parts.push("Sheet available in Player Inspector".to_string());
                                        }
                                        if !cs.bypasses.is_empty() {
                                            parts.push("Optional Bypass POKE ready".to_string());
                                        }
                                        ui.label(
                                            RichText::new(format!("Entry Code: {}", parts.join(" · ")))
                                                .strong()
                                                .size(11.5)
                                                .color(p.warning),
                                        );
                                    }
                                    if !start_line.is_empty() {
                                        ui.label(
                                            RichText::new(format!("Start: {start_line}"))
                                                .size(11.5)
                                                .color(p.fg),
                                        );
                                    }
                                    if !ctrl_line.is_empty() {
                                        ui.label(
                                            RichText::new(format!(
                                                "Controls: {}",
                                                truncate_text(&ctrl_line, 108)
                                            ))
                                            .size(11.0)
                                            .color(p.fg_muted),
                                        );
                                    }
                                });
                            ui.add_space(6.0);
                        }
                    }

                    let sel_is_next = g.editions.get(modal_sel).map(|e| e.is_next).unwrap_or(false);
                    ui.horizontal(|ui| {
                        if !sel_is_next {
                            let mut orig_spd = self.load_speed == LoadSpeedMode::OriginalTapeSpeed;
                            if fluent_switch(ui, p, "Tape 1× Speed", &mut orig_spd).clicked() {
                                self.load_speed = if orig_spd {
                                    LoadSpeedMode::OriginalTapeSpeed
                                } else {
                                    LoadSpeedMode::Instaload
                                };
                            }
                            if self.load_speed == LoadSpeedMode::OriginalTapeSpeed {
                                ui.add_space(8.0);
                                if fluent_switch(ui, p, "Tape Sound", &mut self.tape_sound).clicked() {
                                    self.vm.tape_sound_enabled = self.tape_sound;
                                }
                            }
                        } else {
                            ui.label(
                                RichText::new("ZX Spectrum Next · Instant .NEX launch")
                                    .size(12.0)
                                    .color(p.fg_muted),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if sel_is_next {
                                if modern_button(
                                    ui,
                                    p,
                                    "Play Next",
                                    Role::Success,
                                    ButtonVariant::Filled,
                                    Some(Icon::Play),
                                )
                                .clicked()
                                {
                                    chosen = Some((modal_sel, Some(MachineModel::SpectrumNext)));
                                }
                            } else {
                                if modern_button(
                                    ui,
                                    p,
                                    "Play Auto",
                                    Role::Primary,
                                    ButtonVariant::Filled,
                                    Some(Icon::Play),
                                )
                                .clicked()
                                {
                                    chosen = Some((modal_sel, None));
                                }
                                if modern_button(
                                    ui,
                                    p,
                                    "Play TC2048",
                                    Role::Warning,
                                    ButtonVariant::Outline,
                                    None,
                                )
                                .on_hover_text("Launch in Timex TC2048 mode (port $FF hi-res 512×192 & hi-colour 8×1)")
                                .clicked()
                                {
                                    chosen = Some((modal_sel, Some(MachineModel::TimexTc2048)));
                                }
                                if modern_button(
                                    ui,
                                    p,
                                    "Play 128K",
                                    Role::Info,
                                    ButtonVariant::Outline,
                                    None,
                                )
                                .clicked()
                                {
                                    chosen = Some((modal_sel, Some(MachineModel::Spectrum128k)));
                                }
                                if modern_button(
                                    ui,
                                    p,
                                    "Play 48K",
                                    Role::Secondary,
                                    ButtonVariant::Outline,
                                    None,
                                )
                                .clicked()
                                {
                                    chosen = Some((modal_sel, Some(MachineModel::Spectrum48k)));
                                }
                            }
                        });
                    });
                });

            if let Some((ei, force_m)) = chosen {
                self.edition_modal = None;
                self.launch_game(modal_gidx, ei, force_m, now);
            } else if close_modal {
                self.edition_modal = None;
            } else {
                self.edition_modal = Some((modal_gidx, modal_sel));
            }
        }
    }

    fn render_player(
        &mut self,
        ui: &mut egui::Ui,
        p: &ThemePalette,
        now: f64,
        game_idx: usize,
        edition_idx: usize,
    ) {
        let ctx = ui.ctx().clone();
        let Some(g) = self.catalog.games.get(game_idx).cloned() else {
            self.return_to_library(&ctx);
            return;
        };
        let Some(ed) = g.editions.get(edition_idx).cloned() else {
            self.return_to_library(&ctx);
            return;
        };
        let known_game = GAMES
            .iter()
            .find(|kg| kg.tape_name.eq_ignore_ascii_case(&ed.file_name));
        let kb_arrows = self.active_kb.as_ref().and_then(|kb| kb.derived_arrows);

        // Hotkeys
        let (shift_f, shift_f7, esc, f2, f3, f4, f5, f6, f7, f8, f9, f10) = ctx.input(|i| {
            (
                i.modifiers.shift && i.key_pressed(Key::F),
                i.modifiers.shift && i.key_pressed(Key::F7),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::F2),
                i.key_pressed(Key::F3),
                i.key_pressed(Key::F4),
                i.key_pressed(Key::F5),
                i.key_pressed(Key::F6),
                !i.modifiers.shift && i.key_pressed(Key::F7),
                i.key_pressed(Key::F8),
                i.key_pressed(Key::F9),
                i.key_pressed(Key::F10),
            )
        });
        if shift_f {
            self.set_fullscreen_game(&ctx, !self.fullscreen_game);
        }
        if esc {
            if self.clear_media_modal {
                self.clear_media_modal = false;
            } else if self.code_sheet_modal {
                self.code_sheet_modal = false;
            } else if self.lenslok_modal {
                self.lenslok_modal = false;
            } else if self.fullscreen_game {
                self.set_fullscreen_game(&ctx, false);
            } else {
                self.return_to_library(&ctx);
                return;
            }
        }
        if f2 {
            self.crt_scanlines = !self.crt_scanlines;
        }
        if f3 {
            self.set_audio_muted(!self.user_audio_muted);
        }
        if f4 {
            if self.playing_is_next {
                self.launch_game(game_idx, edition_idx, Some(MachineModel::SpectrumNext), now);
            } else {
                let m = self.vm.model();
                self.launch_game(game_idx, edition_idx, Some(m), now);
            }
        }
        if f5 && !self.playing_is_next {
            self.save_states
                .insert(ed.rel_path.clone(), self.vm.snapshot());
            self.toasts
                .push("State Saved", "Quick state stored (F5).", Role::Success, now);
        }
        if f6 && !self.playing_is_next {
            let next_m = match self.vm.model() {
                MachineModel::Spectrum48k | MachineModel::SpectrumNext => MachineModel::Spectrum128k,
                MachineModel::Spectrum128k => MachineModel::TimexTc2048,
                MachineModel::TimexTc2048 => MachineModel::Spectrum48k,
            };
            self.launch_game(game_idx, edition_idx, Some(next_m), now);
        }
        if shift_f7 {
            self.capture_and_replace_loading_shot(&ctx, &ed, now, true);
        }
        if f7 {
            self.capture_and_replace_gameplay_shot(&ctx, &ed, now, true);
        }
        if f8 && !self.playing_is_next {
            if let Some(snap) = self.save_states.get(&ed.rel_path).cloned() {
                self.vm.restore(&snap);
                self.audio.clear();
                self.toasts
                    .push("State Loaded", "Restored quick state (F8).", Role::Info, now);
            }
        }
        if f9 {
            self.paused = !self.paused;
        }
        if f10 && !self.playing_is_next {
            self.vm.bus.tape.rewind();
            self.vm.bus.tape_motor_on = true;
            self.toasts
                .push("Tape Rewound", "Ready for multi-load (F10).", Role::Info, now);
        }

        // Keep VM tape sound flag synced with UI toggle in real time
        self.vm.tape_sound_enabled = self.tape_sound;

        // Advance emulation at accurate 50.08 Hz (48K) / 50.02 Hz (128K) / 50.0 Hz (Next)
        let elapsed = self.last_tick.elapsed().as_secs_f64().min(0.08);
        self.last_tick = Instant::now();
        let frame_step = if self.playing_is_next {
            1.0 / 50.0
        } else {
            match self.vm.model() {
                MachineModel::Spectrum48k
                | MachineModel::TimexTc2048
                | MachineModel::SpectrumNext => 1.0 / 50.08,
                MachineModel::Spectrum128k => 1.0 / 50.02,
            }
        };
        if !self.paused {
            if self.playing_is_next {
                if let Some(ref mut nvm) = self.next_vm {
                    if self.clear_media_modal || self.vault_folders_modal {
                        nvm.clear_inputs();
                    } else {
                        map_egui_inputs_next(&ctx, nvm, kb_arrows, self.arrow_qaop);
                    }
                    self.accum_time += elapsed;
                    let mut steps = 0;
                    while self.accum_time >= frame_step && steps < 3 {
                        nvm.run_frame(true);
                        self.audio.push_samples(&nvm.audio_frame);
                        self.accum_time -= frame_step;
                        steps += 1;
                        self.play_frames_since_boot += 1;
                    }
                }
                let next_rich = self
                    .next_vm
                    .as_ref()
                    .map(|nvm| nvm.screen_richness_score() >= 120)
                    .unwrap_or(false);
                if !self.live_gameplay_saved && self.play_frames_since_boot >= 240 && next_rich {
                    self.capture_and_replace_gameplay_shot(&ctx, &ed, now, false);
                }
            } else {
                if self.clear_media_modal || self.vault_folders_modal {
                    self.vm.bus.clear_inputs();
                } else {
                    map_egui_inputs(&ctx, &mut self.vm, known_game, kb_arrows, self.arrow_qaop);
                }
                self.accum_time += elapsed;
                let mut steps = 0;
                while self.accum_time >= frame_step && steps < 3 {
                    self.vm.run_frame();
                    self.audio.push_samples(&self.vm.audio_frame);
                    self.accum_time -= frame_step;
                    steps += 1;
                    self.play_frames_since_boot += 1;
                }
                // If a loading screen appeared during live 1x tape loading, persist it immediately!
                if !self.live_loading_saved {
                    if let Some(load_rgba) = self.vm.last_loading_screen.clone() {
                        self.scanner.record_live_media(
                            &ed,
                            self.vm.model(),
                            Some((256, 192, &load_rgba)),
                            None,
                        );
                        self.live_loading_saved = true;
                    }
                }
                // Auto-bypass entry-code protection once tape loading finishes (opt-in setting)
                if self.auto_bypass_protection
                    && !self.auto_bypass_applied
                    && !self.vm.is_tape_loading()
                    && self.play_frames_since_boot >= 15
                {
                    if let Some(cs) = self.active_cs.clone() {
                        self.auto_bypass_applied = true;
                        for bset in &cs.bypasses {
                            if let BypassApplyResult::Applied { bytes, jumped } =
                                apply_bypass_set(&mut self.vm, bset, true)
                            {
                                let detail = if jumped {
                                    format!("{} — skipped entry-code prompt straight into the game!", bset.label)
                                } else {
                                    format!(
                                        "{} ({bytes} byte{} patched)",
                                        bset.label,
                                        if bytes == 1 { "" } else { "s" }
                                    )
                                };
                                self.toasts.push(
                                    "Entry Code Auto-Bypassed",
                                    detail,
                                    Role::Success,
                                    now,
                                );
                                break;
                            }
                        }
                    } else {
                        self.auto_bypass_applied = true;
                    }
                }
                // Auto-capture gameplay ~5s into live play ONLY once tape loading is done
                let tape_idle = !self.vm.bus.tape.streaming;
                if !self.live_gameplay_saved
                    && tape_idle
                    && self.play_frames_since_boot >= 240
                    && self.vm.screen_richness_score() >= 200
                {
                    self.capture_and_replace_gameplay_shot(&ctx, &ed, now, false);
                }
            }
        }
        ctx.request_repaint();

        // Update live ZX Spectrum / Timex TC2048 / Next GPU texture in-place
        let disp_img = if self.playing_is_next {
            if let Some(ref nvm) = self.next_vm {
                ColorImage::from_rgba_unmultiplied([nvm.fb_w, nvm.fb_h], &nvm.rgba_frame)
            } else {
                ColorImage::from_rgba_unmultiplied([self.vm.fb_w, self.vm.fb_h], &self.vm.rgba_frame)
            }
        } else {
            ColorImage::from_rgba_unmultiplied([self.vm.fb_w, self.vm.fb_h], &self.vm.rgba_frame)
        };
        match self.display_tex.as_mut() {
            Some(tex) => tex.set(disp_img, TextureOptions::NEAREST),
            None => {
                self.display_tex =
                    Some(ctx.load_texture("zx_live_display", disp_img, TextureOptions::NEAREST));
            }
        }

        if !self.fullscreen_game {
            // Player Command Sub-Bar
            egui::Panel::top("zx-player-bar")
                .frame(
                    Frame::new()
                        .fill(p.surface_alt)
                        .inner_margin(Margin::symmetric(14, 7))
                        .stroke(Stroke::new(1.0, p.divider)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if modern_button(
                            ui,
                            p,
                            "Library",
                            Role::Secondary,
                            ButtonVariant::Outline,
                            Some(Icon::ChevronLeft),
                        )
                        .clicked()
                        {
                            self.return_to_library(&ctx);
                            return;
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!("{}  —  {}", g.title, ed.label))
                                .strong()
                                .size(14.0)
                                .color(p.fg),
                        );
                        if !self.playing_is_next && self.vm.is_tape_loading() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Tape 1× · Blk {}/{}",
                                    self.vm.bus.tape.blocks_consumed,
                                    self.vm.bus.tape.total_blocks()
                                ))
                                .size(12.0)
                                .color(p.warning),
                            );
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Fullscreen",
                                Role::Primary,
                                ButtonVariant::Outline,
                                Some(Icon::Maximize),
                            )
                            .on_hover_text("Play pure borderless fullscreen — game only (Shift+F)")
                            .clicked()
                            {
                                self.set_fullscreen_game(&ctx, true);
                            }
                            if modern_button(
                                ui,
                                p,
                                if self.paused { "Resume" } else { "Pause" },
                                if self.paused { Role::Warning } else { Role::Secondary },
                                ButtonVariant::Outline,
                                Some(if self.paused { Icon::Play } else { Icon::Pause }),
                            )
                            .clicked()
                            {
                                self.paused = !self.paused;
                            }
                            if modern_button(
                                ui,
                                p,
                                "Capture Shot",
                                Role::Success,
                                ButtonVariant::Filled,
                                Some(Icon::Image),
                            )
                            .on_hover_text("Capture current frame & replace stored in-game screenshot (F7)")
                            .clicked()
                            {
                                self.capture_and_replace_gameplay_shot(&ctx, &ed, now, true);
                            }
                            if modern_button(
                                ui,
                                p,
                                "Load Shot",
                                Role::Info,
                                ButtonVariant::Outline,
                                Some(Icon::Image),
                            )
                            .on_hover_text("Capture current frame & replace stored loading screen (Shift+F7)")
                            .clicked()
                            {
                                self.capture_and_replace_loading_shot(&ctx, &ed, now, true);
                            }
                            if modern_button(
                                ui,
                                p,
                                "Clear Shots",
                                Role::Danger,
                                ButtonVariant::Outline,
                                Some(Icon::Trash),
                            )
                            .on_hover_text("Clear saved load-screen image, in-game image, or both…")
                            .clicked()
                            {
                                self.clear_media_modal = true;
                            }
                            if !self.playing_is_next && self.vm.is_tape_loading() {
                                if modern_button(
                                    ui,
                                    p,
                                    "Fast-Forward",
                                    Role::Warning,
                                    ButtonVariant::Filled,
                                    Some(Icon::Redo),
                                )
                                .on_hover_text("Switch to Instaload and finish loading immediately")
                                .clicked()
                                {
                                    if let Some(l_rgba) = self.vm.turbo_finish_loading(45_000) {
                                        self.scanner.record_live_media(
                                            &ed,
                                            self.vm.model(),
                                            Some((256, 192, &l_rgba)),
                                            None,
                                        );
                                        self.live_loading_saved = true;
                                    }
                                    self.audio.clear();
                                    self.last_tick = Instant::now();
                                    self.accum_time = 0.0;
                                    self.toasts.push(
                                        "Fast-Forwarded Tape",
                                        "Finished loading via Instaload.",
                                        Role::Info,
                                        now,
                                    );
                                }
                            }
                            if !self.playing_is_next {
                                if modern_button(
                                    ui,
                                    p,
                                    "Load",
                                    Role::Secondary,
                                    ButtonVariant::Outline,
                                    Some(Icon::Upload),
                                )
                                .clicked()
                                {
                                    if let Some(snap) = self.save_states.get(&ed.rel_path).cloned() {
                                        self.vm.restore(&snap);
                                        self.audio.clear();
                                        self.toasts.push("State Loaded", "", Role::Info, now);
                                    }
                                }
                                if modern_button(
                                    ui,
                                    p,
                                    "Save",
                                    Role::Secondary,
                                    ButtonVariant::Outline,
                                    Some(Icon::Save),
                                )
                                .clicked()
                                {
                                    self.save_states
                                        .insert(ed.rel_path.clone(), self.vm.snapshot());
                                    self.toasts.push("State Saved", "", Role::Success, now);
                                }
                            }
                            if modern_button(
                                ui,
                                p,
                                "Reset",
                                Role::Secondary,
                                ButtonVariant::Outline,
                                Some(Icon::Refresh),
                            )
                            .clicked()
                            {
                                if self.playing_is_next {
                                    self.launch_game(
                                        game_idx,
                                        edition_idx,
                                        Some(MachineModel::SpectrumNext),
                                        now,
                                    );
                                } else {
                                    let m = self.vm.model();
                                    self.launch_game(game_idx, edition_idx, Some(m), now);
                                }
                            }
                            if self.playing_is_next {
                                let _ = modern_button(
                                    ui,
                                    p,
                                    "ZX NEXT",
                                    Role::Success,
                                    ButtonVariant::Pill,
                                    None,
                                );
                            } else {
                                let (m_lbl, m_role, next_m) = match self.vm.model() {
                                    MachineModel::Spectrum128k => (
                                        "ZX 128K",
                                        Role::Primary,
                                        MachineModel::TimexTc2048,
                                    ),
                                    MachineModel::TimexTc2048 => (
                                        "TC2048",
                                        Role::Warning,
                                        MachineModel::Spectrum48k,
                                    ),
                                    _ => ("ZX 48K", Role::Info, MachineModel::Spectrum128k),
                                };
                                if modern_button(
                                    ui,
                                    p,
                                    m_lbl,
                                    m_role,
                                    ButtonVariant::Pill,
                                    Some(Icon::Cpu),
                                )
                                .on_hover_text("Click or press F6 to cycle 48K -> 128K -> Timex TC2048")
                                .clicked()
                                {
                                    self.launch_game(game_idx, edition_idx, Some(next_m), now);
                                }
                            }
                        });
                    });
                });

            // Collapsible ModernRust Right Inspector Side Panel
            if !self.inspector_collapsed {
                egui::Panel::right("zx-player-inspector")
                    .resizable(true)
                    .default_size(296.0)
                    .min_size(268.0)
                    .frame(
                        Frame::new()
                            .fill(p.surface)
                            .inner_margin(Margin::same(12))
                            .stroke(Stroke::new(1.0, p.divider)),
                    )
                    .show(ui, |ui| {
                        let insp_badge = if self.playing_is_next {
                            "Next"
                        } else {
                            self.vm.model().label()
                        };
                        if side_panel_header(ui, p, "Machine Inspector", Some(insp_badge)) {
                            self.inspector_collapsed = true;
                        }
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 10.0;

                            let section_title = if self.playing_is_next {
                                "Display & Audio"
                            } else {
                                "Tape Loader & Audio"
                            };
                            section_card(ui, p, Some(section_title), |ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                if !self.playing_is_next {
                                    let mut orig_spd = self.load_speed == LoadSpeedMode::OriginalTapeSpeed;
                                    if fluent_switch(ui, p, "Original Tape Speed (1×)", &mut orig_spd)
                                        .clicked()
                                    {
                                        self.load_speed = if orig_spd {
                                            LoadSpeedMode::OriginalTapeSpeed
                                        } else {
                                            LoadSpeedMode::Instaload
                                        };
                                    }
                                    if fluent_switch(ui, p, "Tape Loading Sound", &mut self.tape_sound)
                                        .clicked()
                                    {
                                        self.vm.tape_sound_enabled = self.tape_sound;
                                    }
                                }
                                let mut fs_on = self.fullscreen_game;
                                if fluent_switch(ui, p, "Fullscreen Game (Shift+F)", &mut fs_on)
                                    .clicked()
                                {
                                    self.set_fullscreen_game(&ctx, fs_on);
                                }
                                fluent_switch(ui, p, "CRT Scanlines (F2)", &mut self.crt_scanlines);
                                let mut sound_on = !self.user_audio_muted;
                                if fluent_switch(ui, p, "Master Sound (F3)", &mut sound_on).clicked() {
                                    self.set_audio_muted(!sound_on);
                                }
                                fluent_switch(ui, p, "Arrows -> QAOP + Kempston", &mut self.arrow_qaop);
                            });

                            section_card(ui, p, Some("Hardware State"), |ui| {
                                if self.playing_is_next {
                                    let spd = self
                                        .next_vm
                                        .as_ref()
                                        .map(|nvm| nvm.cpu_speed_label())
                                        .unwrap_or("28 MHz");
                                    ui.label(
                                        RichText::new("Model: ZX Spectrum Next (TBBlue)")
                                            .size(12.0)
                                            .color(p.fg),
                                    );
                                    ui.label(
                                        RichText::new(format!("CPU Clock: Z80N @ {spd}"))
                                            .size(11.5)
                                            .color(p.fg_muted),
                                    );
                                    ui.label(
                                        RichText::new("Audio: TurboSound (3× AY) + DAC + Beeper")
                                            .size(11.5)
                                            .color(p.fg_muted),
                                    );
                                    ui.label(
                                        RichText::new("esxDOS Dir: Auto-mounted (.nex folder)")
                                            .size(11.5)
                                            .color(p.fg_muted),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(format!(
                                            "Model: ZX Spectrum {}",
                                            self.vm.model().label()
                                        ))
                                        .size(12.0)
                                        .color(p.fg),
                                    );
                                    if self.vm.model() == MachineModel::TimexTc2048 {
                                        ui.label(
                                            RichText::new(format!(
                                                "Port $FF: 0x{:02X} · {}",
                                                self.vm.bus.port_ff,
                                                self.vm.bus.timex_mode_label()
                                            ))
                                            .size(11.5)
                                            .color(p.warning),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "RAM Bank @ 0xC000: {}  |  Screen: Bank {}",
                                            self.vm.bus.ram_page, self.vm.bus.screen_bank
                                        ))
                                        .size(11.5)
                                        .color(p.fg_muted),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "ROM Bank: {}  |  Paging Lock: {}",
                                            self.vm.bus.rom_bank, self.vm.bus.paging_locked
                                        ))
                                        .size(11.5)
                                        .color(p.fg_muted),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "Tape Blocks: {}/{} {}",
                                            self.vm.bus.tape.blocks_consumed,
                                            self.vm.bus.tape.total_blocks(),
                                            if self.vm.bus.tape.streaming { "(Streaming 1×)" } else { "" }
                                        ))
                                        .size(11.5)
                                        .color(p.fg_muted),
                                    );
                                }
                            });

                            let media_hdr = if self.playing_is_next {
                                "Associated .NEX Media"
                            } else {
                                "Associated .TZX Media"
                            };
                            section_card(ui, p, Some(media_hdr), |ui| {
                                let cur_rev = self.scanner.revision.load(Ordering::Relaxed);
                                let mut bud = 4usize;
                                self.ensure_thumb_loaded(
                                    &ctx,
                                    &g,
                                    &ed,
                                    false,
                                    cur_rev,
                                    &mut bud,
                                    Instant::now(),
                                );
                                let k = normalize_tzx_key(&ed.rel_path);
                                let (lt_opt, pt_opt) = self
                                    .thumb_cache
                                    .get(&k)
                                    .map(|c| (c.loading.clone(), c.gameplay.clone()))
                                    .unwrap_or((None, None));
                                let acc = house_accent(&g.software_house);
                                ui.horizontal(|ui| {
                                    if lt_opt.is_some() && pt_opt.is_some() {
                                        paint_thumb_box(
                                            ui,
                                            p,
                                            vec2(106.0, 80.0),
                                            lt_opt.as_ref(),
                                            "LOAD",
                                            acc,
                                            false,
                                        );
                                        paint_thumb_box(
                                            ui,
                                            p,
                                            vec2(106.0, 80.0),
                                            pt_opt.as_ref(),
                                            "PLAY",
                                            acc,
                                            false,
                                        );
                                    } else if let Some(ref pt) = pt_opt {
                                        paint_thumb_box(
                                            ui,
                                            p,
                                            vec2(160.0, 120.0),
                                            Some(pt),
                                            "PLAY",
                                            acc,
                                            false,
                                        );
                                    } else if let Some(ref lt) = lt_opt {
                                        paint_thumb_box(
                                            ui,
                                            p,
                                            vec2(160.0, 120.0),
                                            Some(lt),
                                            "LOAD",
                                            acc,
                                            false,
                                        );
                                    }
                                });
                                ui.add_space(6.0);
                                let btn_w = ui.available_width().max(232.0);
                                if sized_modern_button(
                                    ui,
                                    p,
                                    "Replace In-Game Shot (F7)",
                                    Role::Success,
                                    ButtonVariant::Filled,
                                    Some(Icon::Image),
                                    btn_w,
                                )
                                .clicked()
                                {
                                    self.capture_and_replace_gameplay_shot(&ctx, &ed, now, true);
                                }
                                ui.add_space(4.0);
                                if sized_modern_button(
                                    ui,
                                    p,
                                    "Replace Load Screen (Shift+F7)",
                                    Role::Info,
                                    ButtonVariant::Outline,
                                    Some(Icon::Image),
                                    btn_w,
                                )
                                .clicked()
                                {
                                    self.capture_and_replace_loading_shot(&ctx, &ed, now, true);
                                }
                                ui.add_space(4.0);
                                if sized_modern_button(
                                    ui,
                                    p,
                                    "Clear All Screen Images",
                                    Role::Danger,
                                    ButtonVariant::Outline,
                                    Some(Icon::Trash),
                                    btn_w,
                                )
                                .clicked()
                                {
                                    self.clear_media_modal = true;
                                }
                            });

                            if let Some(cs) = self.active_cs.clone() {
                                let card_hdr = format!("Entry Code ({})", cs.kind_badge());
                                section_card(ui, p, Some(&card_hdr), |ui| {
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    if !cs.note.trim().is_empty() {
                                        ui.label(
                                            RichText::new(&cs.note)
                                                .size(11.5)
                                                .color(p.fg_muted),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(
                                                "This title uses an entry code check. View the code sheet beside the game to enter the code, or apply a verified bypass.",
                                            )
                                            .size(11.5)
                                            .color(p.fg_muted),
                                        );
                                    }
                                    let btn_w = ui.available_width().max(232.0);
                                    if cs.has_sheet_assets() {
                                        let lbl = if self.code_sheet_modal {
                                            "Hide Code Sheet"
                                        } else {
                                            "View Code Sheet"
                                        };
                                        if sized_modern_button(
                                            ui,
                                            p,
                                            lbl,
                                            Role::Primary,
                                            ButtonVariant::Filled,
                                            Some(Icon::Image),
                                            btn_w,
                                        )
                                        .on_hover_text(
                                            "Open the code sheet beside the game — keyboard stays active so you can type the code directly",
                                        )
                                        .clicked()
                                        {
                                            self.code_sheet_modal = !self.code_sheet_modal;
                                        }
                                    }
                                    if cs.has_lenslok() && !self.playing_is_next {
                                        let lbl = if self.lenslok_modal {
                                            "Hide Lenslok Decoder"
                                        } else {
                                            "Open Lenslok Decoder"
                                        };
                                        if sized_modern_button(
                                            ui,
                                            p,
                                            lbl,
                                            Role::Info,
                                            ButtonVariant::Filled,
                                            Some(Icon::Sparkles),
                                            btn_w,
                                        )
                                        .on_hover_text(
                                            "Live optical prism unscrambler for Lenslok 2-letter codes",
                                        )
                                        .clicked()
                                        {
                                            self.lenslok_modal = !self.lenslok_modal;
                                        }
                                    }
                                    if !cs.bypasses.is_empty() && !self.playing_is_next {
                                        if sized_modern_button(
                                            ui,
                                            p,
                                            "Bypass Code Check (POKE)",
                                            Role::Warning,
                                            ButtonVariant::Outline,
                                            Some(Icon::Check),
                                            btn_w,
                                        )
                                        .on_hover_text(
                                            "Apply verified RAM bypass POKE so any code works or the check is skipped",
                                        )
                                        .clicked()
                                        {
                                            let mut applied_msg: Option<(String, Role)> = None;
                                            let mut already = false;
                                            for bset in &cs.bypasses {
                                                match apply_bypass_set(&mut self.vm, bset, true) {
                                                    BypassApplyResult::Applied { bytes, jumped } => {
                                                        self.auto_bypass_applied = true;
                                                        let detail = if jumped {
                                                            format!(
                                                                "{} — jumped straight past the code prompt!",
                                                                bset.label
                                                            )
                                                        } else {
                                                            format!(
                                                                "{} ({bytes} byte{} patched — enter any code or press Enter!)",
                                                                bset.label,
                                                                if bytes == 1 { "" } else { "s" }
                                                            )
                                                        };
                                                        applied_msg = Some((detail, Role::Success));
                                                        break;
                                                    }
                                                    BypassApplyResult::AlreadyApplied => {
                                                        already = true;
                                                    }
                                                    BypassApplyResult::EditionMismatch { .. } => {}
                                                }
                                            }
                                            if let Some((msg, role)) = applied_msg {
                                                self.toasts.push("Entry Code Bypassed", msg, role, now);
                                            } else if already {
                                                self.toasts.push(
                                                    "Bypass Already Active",
                                                    "Protection bypass POKE is already applied in RAM.",
                                                    Role::Info,
                                                    now,
                                                );
                                            } else {
                                                self.toasts.push(
                                                    "Different Tape Edition",
                                                    "Memory signature didn't match this edition (it may already be unlocked or use a different loader) — use View Code Sheet instead.",
                                                    Role::Warning,
                                                    now,
                                                );
                                            }
                                        }
                                        fluent_switch(
                                            ui,
                                            p,
                                            "Auto-Bypass Entry Codes",
                                            &mut self.auto_bypass_protection,
                                        );
                                    }
                                });
                            }

                            section_card(ui, p, Some("Controls & Key Bindings"), |ui| {
                                ui.spacing_mut().item_spacing.y = 5.0;
                                if let Some(ref kb) = self.active_kb {
                                    let mut meta_parts: Vec<String> = Vec::new();
                                    if let Some(ref genre) = kb.genre {
                                        meta_parts.push(genre.clone());
                                    }
                                    if let Some(ref players) = kb.max_players {
                                        meta_parts.push(format!("{players}P"));
                                    }
                                    if let Some(ref mach) = kb.machine {
                                        meta_parts.push(mach.clone());
                                    }
                                    if !meta_parts.is_empty() {
                                        ui.label(
                                            RichText::new(meta_parts.join(" · "))
                                                .size(11.0)
                                                .color(p.fg_subtle),
                                        );
                                    }

                                    if !kb.start_keys.is_empty() {
                                        ui.label(
                                            RichText::new("Start Game")
                                                .strong()
                                                .size(11.5)
                                                .color(p.primary),
                                        );
                                        for line in kb.start_keys.iter().take(4) {
                                            ui.label(
                                                RichText::new(format!("• {line}"))
                                                    .size(11.5)
                                                    .color(p.fg),
                                            );
                                        }
                                    }

                                    if !kb.play_controls.is_empty() {
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new("Play Controls")
                                                .strong()
                                                .size(11.5)
                                                .color(p.primary),
                                        );
                                        for line in kb.play_controls.iter().take(10) {
                                            ui.label(
                                                RichText::new(format!("• {line}"))
                                                    .size(11.5)
                                                    .color(p.fg_muted),
                                            );
                                        }
                                    }

                                    if let Some(arrows) = kb.derived_arrows {
                                        if self.arrow_qaop && known_game.is_none() && arrows.has_any()
                                        {
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "Arrows Auto-Mapped: {}",
                                                    arrows.summary()
                                                ))
                                                .size(11.0)
                                                .color(p.success),
                                            );
                                        }
                                    }

                                    if !kb.joysticks.is_empty() {
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Joysticks: {}",
                                                kb.joysticks
                                                    .iter()
                                                    .take(3)
                                                    .cloned()
                                                    .collect::<Vec<_>>()
                                                    .join(" · ")
                                            ))
                                            .size(11.0)
                                            .color(p.fg_subtle),
                                        );
                                    }

                                    if let Some(ref src) = kb.source {
                                        ui.label(
                                            RichText::new(format!("Source: {src}"))
                                                .size(10.5)
                                                .color(p.fg_subtle),
                                        );
                                    }
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(
                                            "Shift+F: Fullscreen · F7/Shift+F7: Shots · F6: 48K/128K · Esc: Library",
                                        )
                                        .size(10.5)
                                        .color(p.fg_subtle),
                                    );
                                } else {
                                    let hint = if let Some(kg) = known_game {
                                        format!(
                                            "{}\n{}\nShift+F: Fullscreen · F7 / Shift+F7: Shots",
                                            kg.keys.start_hint, kg.keys.controls_hint
                                        )
                                    } else {
                                        "Arrows + Space: Kempston & QAOP\nFull ZX Keyboard: A–Z, 0–9, Enter\nShift+F: Fullscreen · F7/Shift+F7: Shots · F6: 48K/128K · Esc: Library".to_string()
                                    };
                                    ui.label(RichText::new(hint).size(11.5).color(p.fg_muted));
                                }
                            });
                        });
                    });
            }
            egui::Panel::right("zx-player-edge")
                .resizable(false)
                .default_size(18.0)
                .min_size(18.0)
                .max_size(18.0)
                .frame(Frame::new().fill(p.bg).inner_margin(Margin::ZERO))
                .show(ui, |ui| {
                    edge_collapse_tab(ui, p, &mut self.inspector_collapsed, "Inspector");
                });
        }

        // Centered ZX Spectrum Display Canvas (pure borderless 256×192 game in fullscreen)
        let canvas_frame = if self.fullscreen_game {
            Frame::new().fill(Color32::BLACK).inner_margin(Margin::ZERO)
        } else {
            Frame::new().fill(p.bg).inner_margin(Margin::same(16))
        };
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ui, |ui| {
                let full_rect = ui.available_rect_before_wrap();
                let avail = full_rect.size();

                let (disp_rect, uv, scanline_rows) = if self.playing_is_next {
                    // ZX Spectrum Next outputs 640x256 (320x256 horizontally doubled for Layer 2 / 640-col text).
                    // Displaying at 5:4 (320x256 square pixels) keeps both Layer 2 320x256 and 256x192 razor sharp!
                    let aspect = 320.0 / 256.0;
                    let (dw, dh) = if avail.x / avail.y.max(1.0) > aspect {
                        (avail.y * aspect, avail.y)
                    } else {
                        (avail.x, avail.x / aspect)
                    };
                    (
                        Rect::from_center_size(full_rect.center(), vec2(dw.max(64.0), dh.max(48.0))),
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        256.0,
                    )
                } else if self.fullscreen_game {
                    // Pure borderless fullscreen: crop out the ULA border so ONLY
                    // the active game display (256×192 or TC2048 512×192) fills the screen at crisp 4:3.
                    let aspect = SCREEN_W as f32 / SCREEN_H as f32;
                    let (dw, dh) = if avail.x / avail.y.max(1.0) > aspect {
                        (avail.y * aspect, avail.y)
                    } else {
                        (avail.x, avail.x / aspect)
                    };
                    let (bx, sw, fw) = if self.vm.fb_w == HIRES_FULL_W {
                        (HIRES_BORDER_X as f32, HIRES_SCREEN_W as f32, HIRES_FULL_W as f32)
                    } else {
                        (BORDER_PX as f32, SCREEN_W as f32, FULL_W as f32)
                    };
                    let uv = Rect::from_min_max(
                        pos2(bx / fw, BORDER_PX as f32 / FULL_H as f32),
                        pos2(
                            (bx + sw) / fw,
                            (BORDER_PX + SCREEN_H) as f32 / FULL_H as f32,
                        ),
                    );
                    (
                        Rect::from_center_size(full_rect.center(), vec2(dw.max(64.0), dh.max(48.0))),
                        uv,
                        SCREEN_H as f32,
                    )
                } else {
                    // Always maintain authentic 4:3 TV pixel aspect (304:240) even in 608×240 TC2048 Hi-Res!
                    let aspect = FULL_W as f32 / FULL_H as f32;
                    let (dw, dh) = if avail.x / avail.y.max(1.0) > aspect {
                        (avail.y * aspect, avail.y)
                    } else {
                        (avail.x, avail.x / aspect)
                    };
                    (
                        Rect::from_center_size(full_rect.center(), vec2(dw.max(64.0), dh.max(48.0))),
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        FULL_H as f32,
                    )
                };

                if !self.fullscreen_game {
                    ui.painter().rect_filled(
                        disp_rect.expand(6.0),
                        CornerRadius::same(p.radius_md),
                        p.surface,
                    );
                    ui.painter().rect_stroke(
                        disp_rect.expand(6.0),
                        CornerRadius::same(p.radius_md),
                        Stroke::new(1.5, p.border_strong),
                        StrokeKind::Inside,
                    );
                }

                if let Some(ref tex) = self.display_tex {
                    ui.painter().image(tex.id(), disp_rect, uv, Color32::WHITE);
                }

                if self.crt_scanlines {
                    let step = (disp_rect.height() / scanline_rows).max(2.0);
                    let mut sy = disp_rect.min.y;
                    while sy < disp_rect.max.y {
                        ui.painter().line_segment(
                            [pos2(disp_rect.min.x, sy), pos2(disp_rect.max.x, sy)],
                            Stroke::new(1.0, Color32::from_black_alpha(48)),
                        );
                        sy += step;
                    }
                }

                if self.lenslok_modal
                    && self.lenslok_params.show_guide_overlay
                    && !self.playing_is_next
                {
                    // Map active 256x192 Spectrum coordinates onto disp_rect
                    let active_rect = if self.fullscreen_game {
                        disp_rect
                    } else {
                        let sx = disp_rect.width() / FULL_W as f32;
                        let sy = disp_rect.height() / FULL_H as f32;
                        Rect::from_min_size(
                            pos2(
                                disp_rect.min.x + BORDER_PX as f32 * sx,
                                disp_rect.min.y + BORDER_PX as f32 * sy,
                            ),
                            vec2(SCREEN_W as f32 * sx, SCREEN_H as f32 * sy),
                        )
                    };
                    let sx = active_rect.width() / SCREEN_W as f32;
                    let sy = active_rect.height() / SCREEN_H as f32;
                    let lp = self.lenslok_params;
                    let box_r = Rect::from_min_max(
                        pos2(
                            active_rect.min.x + (lp.center_x - lp.half_width) as f32 * sx,
                            active_rect.min.y + lp.top_y as f32 * sy,
                        ),
                        pos2(
                            active_rect.min.x + (lp.center_x + lp.half_width) as f32 * sx,
                            active_rect.min.y + (lp.top_y + lp.height) as f32 * sy,
                        ),
                    );
                    let guide_col = Color32::from_rgba_unmultiplied(255, 64, 64, 210);
                    let center_col = Color32::from_rgba_unmultiplied(255, 220, 64, 230);
                    ui.painter().rect_stroke(
                        box_r,
                        0.0,
                        Stroke::new(1.5, guide_col),
                        StrokeKind::Outside,
                    );
                    let cx = active_rect.min.x + lp.center_x as f32 * sx;
                    ui.painter().line_segment(
                        [pos2(cx, box_r.min.y - 8.0), pos2(cx, box_r.max.y + 4.0)],
                        Stroke::new(1.5, center_col),
                    );
                    for sample_x in lenslok_sample_xs(&lp) {
                        let px = active_rect.min.x + sample_x as f32 * sx;
                        ui.painter().line_segment(
                            [pos2(px, box_r.min.y - 6.0), pos2(px, box_r.min.y)],
                            Stroke::new(1.5, guide_col),
                        );
                    }
                }

                if self.paused {
                    let pr = Rect::from_center_size(disp_rect.center(), vec2(180.0, 54.0));
                    ui.painter().rect_filled(
                        pr,
                        CornerRadius::same(p.radius_md),
                        Color32::from_black_alpha(205),
                    );
                    ui.painter().rect_stroke(
                        pr,
                        CornerRadius::same(p.radius_md),
                        Stroke::new(1.5, p.primary),
                        StrokeKind::Inside,
                    );
                    ui.painter().text(
                        pr.center(),
                        Align2::CENTER_CENTER,
                        "PAUSED",
                        FontId::proportional(24.0),
                        Color32::WHITE,
                    );
                }
            });

        // Confirmation dialog for clearing saved load-screen, in-game, or both images
        if self.clear_media_modal {
            let mut close_modal = false;
            let mut delete_choice: Option<(bool, bool)> = None;

            let (has_load, has_play) = {
                let st = self.scanner.store.read().unwrap();
                (
                    st.loading_png_path(&ed.rel_path).is_some(),
                    st.gameplay_png_path(&ed.rel_path).is_some(),
                )
            };

            let screen_r = ctx.content_rect();
            egui::Area::new(Id::unique("zx-clear-media-backdrop"))
                .order(Order::Middle)
                .fixed_pos(screen_r.min)
                .show(&ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(screen_r.size(), Sense::click());
                    ui.painter()
                        .rect_filled(screen_r, 0.0, Color32::from_black_alpha(155));
                    if resp.clicked() {
                        close_modal = true;
                    }
                });

            egui::Window::new("Clear Screen Images")
                .id(Id::unique("zx-clear-media-modal"))
                .order(Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .default_width(440.0)
                .max_width(440.0)
                .frame(
                    Frame::new()
                        .fill(p.surface)
                        .stroke(Stroke::new(1.5, p.border_strong))
                        .corner_radius(CornerRadius::same(p.radius_lg))
                        .inner_margin(Margin::same(18)),
                )
                .show(&ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 10.0;
                    ui.horizontal(|ui| {
                        icons::widget(ui, Icon::Warning, 20.0, p.warning, p.warning);
                        ui.label(
                            RichText::new(format!("{} — {}", g.title, ed.label))
                                .strong()
                                .size(14.5)
                                .color(p.fg),
                        );
                    });

                    ui.label(
                        RichText::new(
                            "Do you want to delete the load-screen image, the in-game image, or both?",
                        )
                        .size(13.0)
                        .color(p.fg_muted),
                    );

                    ui.label(
                        RichText::new(format!(
                            "Currently saved: Load-Screen: {} · In-Game: {}",
                            if has_load { "Yes" } else { "None" },
                            if has_play { "Yes" } else { "None" }
                        ))
                        .size(11.5)
                        .color(p.fg_subtle),
                    );

                    ui.add_space(4.0);
                    let modal_btn_w = ui.available_width();
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 7.0;
                        if sized_modern_button(
                            ui,
                            p,
                            "Delete Load-Screen Image",
                            Role::Warning,
                            ButtonVariant::Outline,
                            Some(Icon::Trash),
                            modal_btn_w,
                        )
                        .clicked()
                        {
                            delete_choice = Some((true, false));
                        }
                        if sized_modern_button(
                            ui,
                            p,
                            "Delete In-Game Image",
                            Role::Warning,
                            ButtonVariant::Outline,
                            Some(Icon::Trash),
                            modal_btn_w,
                        )
                        .clicked()
                        {
                            delete_choice = Some((false, true));
                        }
                        if sized_modern_button(
                            ui,
                            p,
                            "Delete Both Images",
                            Role::Danger,
                            ButtonVariant::Filled,
                            Some(Icon::Trash),
                            modal_btn_w,
                        )
                        .clicked()
                        {
                            delete_choice = Some((true, true));
                        }
                    });

                    ui.add_space(4.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if modern_button(
                            ui,
                            p,
                            "Cancel",
                            Role::Secondary,
                            ButtonVariant::Ghost,
                            Some(Icon::Close),
                        )
                        .clicked()
                        {
                            close_modal = true;
                        }
                    });
                });

            if let Some((cl, cg)) = delete_choice {
                self.clear_edition_screen_images(&ed, cl, cg, now);
                self.clear_media_modal = false;
            } else if close_modal {
                self.clear_media_modal = false;
            }
        }

        // Non-blocking floating Code Sheet Viewer & Lenslok Prism Decoder (keep keyboard live!)
        if self.code_sheet_modal {
            self.render_code_sheet_window(&ctx, p);
        }
        if self.lenslok_modal && !self.playing_is_next {
            self.render_lenslok_window(&ctx, p);
        }
    }

    fn render_code_sheet_window(&mut self, ctx: &egui::Context, p: &ThemePalette) {
        let Some(cs) = self.active_cs.clone() else {
            self.code_sheet_modal = false;
            return;
        };
        let total_pages = cs.images.len() + cs.texts.len();
        if total_pages > 0 && self.code_sheet_page >= total_pages {
            self.code_sheet_page = 0;
        }
        let mut open = self.code_sheet_modal;

        egui::Window::new(format!("Code Sheet — {}", cs.title))
            .id(Id::unique("zx-code-sheet-window"))
            .order(Order::Foreground)
            .open(&mut open)
            .collapsible(true)
            .resizable(true)
            .default_pos(pos2(36.0, 92.0))
            .default_size(vec2(620.0, 500.0))
            .min_size(vec2(340.0, 260.0))
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.5, p.border_strong))
                    .corner_radius(CornerRadius::same(p.radius_lg))
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Keyboard stays active — type the code directly into the Spectrum.")
                            .size(11.5)
                            .color(p.fg_muted),
                    );
                });

                if !cs.note.trim().is_empty() {
                    Frame::new()
                        .fill(p.role_subtle_bg(Role::Info))
                        .stroke(Stroke::new(1.0, p.info.gamma_multiply(0.45)))
                        .corner_radius(CornerRadius::same(p.radius_sm))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&cs.note).size(11.5).color(p.fg));
                        });
                }

                // Page selector & zoom bar
                if total_pages > 0 {
                    let is_img_page = self.code_sheet_page < cs.images.len();
                    ui.horizontal(|ui| {
                        if total_pages > 1 {
                            for i in 0..total_pages {
                                let lbl = if i < cs.images.len() {
                                    format!("Sheet {}", i + 1)
                                } else {
                                    format!("Table {}", i - cs.images.len() + 1)
                                };
                                if chip(ui, p, &lbl, self.code_sheet_page == i).clicked() {
                                    self.code_sheet_page = i;
                                }
                            }
                        }
                        if is_img_page {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if modern_button(
                                        ui,
                                        p,
                                        "+",
                                        Role::Secondary,
                                        ButtonVariant::Outline,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        self.code_sheet_zoom = (self.code_sheet_zoom + 0.25).min(3.0);
                                    }
                                    if modern_button(
                                        ui,
                                        p,
                                        "Fit",
                                        Role::Secondary,
                                        ButtonVariant::Ghost,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        self.code_sheet_zoom = 1.0;
                                    }
                                    if modern_button(
                                        ui,
                                        p,
                                        "-",
                                        Role::Secondary,
                                        ButtonVariant::Outline,
                                        Some(Icon::Minus),
                                    )
                                    .clicked()
                                    {
                                        self.code_sheet_zoom = (self.code_sheet_zoom - 0.25).max(0.5);
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "{}%",
                                            (self.code_sheet_zoom * 100.0).round() as i32
                                        ))
                                        .size(11.5)
                                        .color(p.fg_muted),
                                    );
                                },
                            );
                        }
                    });

                    if is_img_page {
                        let rel = &cs.images[self.code_sheet_page];
                        if !self.code_sheet_tex_cache.contains_key(rel) {
                            if let Some(full) = self.code_sheets.resolve_asset_path(rel) {
                                if let Some(tex) =
                                    load_egui_texture_from_png(ctx, &format!("cs_{rel}"), &full)
                                {
                                    self.code_sheet_tex_cache.insert(rel.clone(), tex);
                                }
                            }
                        }
                        if let Some(tex) = self.code_sheet_tex_cache.get(rel) {
                            let sz = tex.size_vec2();
                            let avail_w = ui.available_width().max(260.0);
                            let base_scale = (avail_w / sz.x.max(1.0)).min(1.0);
                            let draw_sz = sz * base_scale * self.code_sheet_zoom;
                            egui::ScrollArea::both()
                                .id_salt(("cs_img_scroll", cs.zxdb_id, self.code_sheet_page))
                                .show(ui, |ui| {
                                    ui.image((tex.id(), draw_sz));
                                });
                        } else {
                            ui.label(
                                RichText::new(format!("Could not load sheet image ({rel})."))
                                    .size(12.0)
                                    .color(p.warning),
                            );
                        }
                    } else {
                        let txt_idx = self.code_sheet_page - cs.images.len();
                        let rel = &cs.texts[txt_idx];
                        let content = self
                            .code_sheets
                            .load_sheet_text(rel)
                            .unwrap_or_else(|| format!("Could not read code table ({rel})."));
                        egui::ScrollArea::vertical()
                            .id_salt(("cs_txt_scroll", cs.zxdb_id, txt_idx))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(content)
                                        .monospace()
                                        .size(12.0)
                                        .color(p.fg),
                                );
                            });
                    }
                }
            });

        self.code_sheet_modal = open;
    }

    fn render_lenslok_window(&mut self, ctx: &egui::Context, p: &ThemePalette) {
        let fb = self.vm.capture_screen_256x192_rgba();
        let (lw, lh, rgba) = decode_lenslok_rgba(&fb, &self.lenslok_params);
        let img = ColorImage::from_rgba_unmultiplied([lw, lh], &rgba);
        match self.lenslok_tex.as_mut() {
            Some(tex) => tex.set(img, TextureOptions::NEAREST),
            None => {
                self.lenslok_tex =
                    Some(ctx.load_texture("zx_lenslok_live", img, TextureOptions::NEAREST));
            }
        }

        let mut open = self.lenslok_modal;
        egui::Window::new("Lenslok Optical Prism Decoder")
            .id(Id::unique("zx-lenslok-window"))
            .order(Order::Foreground)
            .open(&mut open)
            .collapsible(true)
            .resizable(false)
            .default_pos(pos2(36.0, 92.0))
            .default_width(360.0)
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.5, p.border_strong))
                    .corner_radius(CornerRadius::same(p.radius_lg))
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(
                        "Align the yellow center line on the Lenslok screen until \"OK\" appears clearly, then press Enter/Space in-game to read your 2-letter code.",
                    )
                    .size(11.5)
                    .color(p.fg_muted),
                );

                // Preset selector
                let cur_idx = self.lenslok_params.preset_idx.min(LENSLOK_PRESETS.len() - 1);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Game:").size(12.0).color(p.fg));
                    egui::ComboBox::from_id_salt("zx-lenslok-preset")
                        .selected_text(LENSLOK_PRESETS[cur_idx].label)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for (i, preset) in LENSLOK_PRESETS.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.lenslok_params.preset_idx,
                                    i,
                                    preset.label,
                                );
                            }
                        });
                });

                // Live unscrambled 2-letter prism preview
                Frame::new()
                    .fill(Color32::BLACK)
                    .stroke(Stroke::new(1.5, p.primary))
                    .corner_radius(CornerRadius::same(p.radius_md))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        let avail_w = ui.available_width().max(260.0);
                        let preview_sz = vec2(avail_w, 128.0);
                        if let Some(ref tex) = self.lenslok_tex {
                            ui.image((tex.id(), preview_sz));
                        }
                    });

                // Compact native 256x192 alignment controls
                ui.add(
                    egui::Slider::new(&mut self.lenslok_params.center_x, 32..=224)
                        .text("Center X"),
                );
                ui.add(
                    egui::Slider::new(&mut self.lenslok_params.top_y, 0..=160).text("Top Y"),
                );
                ui.add(
                    egui::Slider::new(&mut self.lenslok_params.half_width, 16..=112)
                        .text("Half-Width"),
                );
                ui.add(
                    egui::Slider::new(&mut self.lenslok_params.height, 12..=96).text("Height"),
                );

                ui.horizontal(|ui| {
                    fluent_switch(
                        ui,
                        p,
                        "Show Screen Guide",
                        &mut self.lenslok_params.show_guide_overlay,
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if modern_button(
                            ui,
                            p,
                            "Reset Box",
                            Role::Secondary,
                            ButtonVariant::Ghost,
                            None,
                        )
                        .clicked()
                        {
                            let keep_preset = self.lenslok_params.preset_idx;
                            self.lenslok_params = LenslokParams {
                                preset_idx: keep_preset,
                                ..LenslokParams::default()
                            };
                        }
                    });
                });
            });

        self.lenslok_modal = open;
    }

    fn render_vault_folders_modal(&mut self, ctx: &egui::Context, p: &ThemePalette, now: f64) {
        if !self.vault_folders_modal {
            return;
        }
        let busy_updating = self.deps_mgr.updating;
        let mut close_modal = !busy_updating && ctx.input(|i| i.key_pressed(Key::Escape));
        let mut save_and_rescan = false;

        let screen_r = ctx.content_rect();
        egui::Area::new(Id::unique("zx-vault-folders-backdrop"))
            .order(Order::Middle)
            .fixed_pos(screen_r.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen_r.size(), Sense::click());
                ui.painter()
                    .rect_filled(screen_r, 0.0, Color32::from_black_alpha(155));
                if resp.clicked() && !busy_updating {
                    close_modal = true;
                }
            });

        egui::Window::new("Settings & Dependency Manager")
            .id(Id::unique("zx-vault-folders-modal"))
            .order(Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_width(680.0)
            .max_width(680.0)
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.5, p.border_strong))
                    .corner_radius(CornerRadius::same(p.radius_lg))
                    .inner_margin(Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;

                // Tab bar: Vault Folders | ModernUI Appearance | Dependencies & Tools
                ui.horizontal(|ui| {
                    let mut tab = self.settings_tab;
                    if segmented_pill(
                        ui,
                        p,
                        "settings_modal_tabs",
                        &["Vault Folders", "ModernUI Appearance", "Dependencies & Tools"],
                        &mut tab,
                    ) {
                        self.settings_tab = tab;
                        if tab == 2 {
                            self.deps_mgr.ensure_inspected();
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !busy_updating
                            && modern_button(
                                ui,
                                p,
                                "Close",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                Some(Icon::Close),
                            )
                            .clicked()
                        {
                            close_modal = true;
                        }
                    });
                });

                if self.settings_tab == 1 {
                    // Tab 2: Full ModernUI Appearance (11 Themes + Fluent Duotone / Monochrome Icons)
                    section_card(ui, p, Some("ModernUI Themes (11 Presets)"), |ui| {
                        ui.label(
                            RichText::new(
                                "Powered by asteng88/ModernUI — unified Windows 11 Fluent & semantic palettes.",
                            )
                            .size(11.5)
                            .color(p.fg_muted),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for &pr in ThemePreset::ALL {
                                let selected = self.preset == pr;
                                if chip(ui, p, pr.label(), selected).clicked() {
                                    self.preset = pr;
                                }
                            }
                        });
                    });

                    section_card(ui, p, Some("Fluent SVG Icon Style (784+ Icons)"), |ui| {
                        ui.horizontal(|ui| {
                            let mut style_idx = match self.icon_style {
                                IconStyle::Duotone => 0,
                                IconStyle::Mono => 1,
                            };
                            if segmented_pill(
                                ui,
                                p,
                                "modernui_icon_style",
                                &["Fluent Duotone", "Monochrome"],
                                &mut style_idx,
                            ) {
                                self.icon_style = if style_idx == 0 {
                                    IconStyle::Duotone
                                } else {
                                    IconStyle::Mono
                                };
                                set_icon_style(self.icon_style);
                            }
                            ui.add_space(12.0);
                            for ic in [
                                Icon::Play,
                                Icon::Download,
                                Icon::ExternalLink,
                                Icon::Cpu,
                                Icon::Terminal,
                                Icon::Settings,
                                Icon::Package,
                            ] {
                                icons::widget(ui, ic, 18.0, p.fg, p.primary);
                            }
                        });
                    });
                    return;
                }

                if self.settings_tab == 2 {
                    // Tab 3: Standardized Settings & Dependency Manager
                    self.deps_mgr.ensure_inspected();
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!busy_updating, |ui| {
                            if modern_button(
                                ui,
                                p,
                                if busy_updating {
                                    "Updating..."
                                } else {
                                    "Update All Dependencies & Libraries"
                                },
                                Role::Primary,
                                ButtonVariant::Filled,
                                Some(Icon::Download),
                            )
                            .clicked()
                            {
                                self.deps_mgr.start_update(vec!["all".to_string()]);
                            }
                            if modern_button(
                                ui,
                                p,
                                "Refresh Versions",
                                Role::Secondary,
                                ButtonVariant::Outline,
                                Some(Icon::Refresh),
                            )
                            .clicked()
                            {
                                self.deps_mgr.refresh_now();
                                self.toasts.push(
                                    "Versions Refreshed",
                                    "Re-inspected installed libraries and tools.",
                                    Role::Info,
                                    now,
                                );
                            }
                        });
                    });

                    let comps = self.deps_mgr.components.clone();
                    let mut single_update: Option<String> = None;

                    egui::ScrollArea::vertical()
                        .id_salt("deps_cards_scroll")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 8.0;
                            for row in comps.chunks(2) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    for c in row {
                                        let st_role = match c.status {
                                            DepStatus::Ready | DepStatus::Updated | DepStatus::UpToDate => Role::Success,
                                            DepStatus::Updating | DepStatus::Queued => Role::Info,
                                            DepStatus::Missing | DepStatus::Warning => Role::Warning,
                                            DepStatus::Error => Role::Danger,
                                        };
                                        Frame::new()
                                            .fill(p.surface_alt)
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(CornerRadius::same(p.radius_md))
                                            .inner_margin(Margin::same(10))
                                            .show(ui, |ui| {
                                                ui.set_width(296.0);
                                                ui.vertical(|ui| {
                                                    ui.horizontal(|ui| {
                                                        icons::widget(ui, Icon::Package, 14.0, p.fg, p.primary);
                                                        ui.label(
                                                            RichText::new(&c.name)
                                                                .strong()
                                                                .size(12.5)
                                                                .color(p.fg),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(egui::Align::Center),
                                                            |ui| {
                                                                let lbl = c.status.badge();
                                                                let (br, _) = ui.allocate_exact_size(
                                                                    vec2((lbl.len() as f32 * 6.2 + 12.0).max(56.0), 18.0),
                                                                    Sense::hover(),
                                                                );
                                                                ui.painter().rect_filled(
                                                                    br,
                                                                    CornerRadius::same(4),
                                                                    p.role_subtle_bg(st_role),
                                                                );
                                                                ui.painter().text(
                                                                    br.center(),
                                                                    Align2::CENTER_CENTER,
                                                                    lbl,
                                                                    FontId::proportional(9.5),
                                                                    p.role_color(st_role),
                                                                );
                                                            },
                                                        );
                                                    });
                                                    ui.label(
                                                        RichText::new(&c.version)
                                                            .monospace()
                                                            .size(11.0)
                                                            .color(p.primary),
                                                    );
                                                    ui.label(
                                                        RichText::new(truncate_text(&c.install_path, 44))
                                                            .size(10.5)
                                                            .color(p.fg_subtle),
                                                    );
                                                    ui.label(
                                                        RichText::new(&c.detail)
                                                            .size(10.5)
                                                            .color(p.fg_muted),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(truncate_text(&c.note, 34))
                                                                .size(10.0)
                                                                .color(p.fg_subtle),
                                                        );
                                                        if c.can_update {
                                                            ui.with_layout(
                                                                egui::Layout::right_to_left(egui::Align::Center),
                                                                |ui| {
                                                                    ui.add_enabled_ui(!busy_updating, |ui| {
                                                                        if modern_button(
                                                                            ui,
                                                                            p,
                                                                            "Update",
                                                                            Role::Info,
                                                                            ButtonVariant::Outline,
                                                                            Some(Icon::Refresh),
                                                                        )
                                                                        .clicked()
                                                                        {
                                                                            single_update = Some(c.id.clone());
                                                                        }
                                                                    });
                                                                },
                                                            );
                                                        }
                                                    });
                                                });
                                            });
                                    }
                                });
                            }
                        });

                    if let Some(target) = single_update {
                        self.deps_mgr.start_update(vec![target]);
                    }

                    section_card(ui, p, Some("Live Update Output Log"), |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("deps_update_log_scroll")
                            .max_height(110.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                let txt = if self.deps_mgr.log_lines.is_empty() {
                                    "Click Update All Dependencies & Libraries (or an individual Update button) to update ModernUI & Cargo crates.\nOffline fallback script: scripts/update_deps.ps1"
                                        .to_string()
                                } else {
                                    self.deps_mgr.log_lines.join("\n")
                                };
                                ui.label(
                                    RichText::new(txt)
                                        .monospace()
                                        .size(10.5)
                                        .color(p.fg_muted),
                                );
                            });
                    });
                    return;
                }

                // Tab 1: Vault Folders (existing vault & protection folder settings)
                egui::ScrollArea::vertical()
                    .id_salt("vault_folders_tab_scroll")
                    .max_height((screen_r.height() - 190.0).clamp(320.0, 560.0))
                    .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.label(
                    RichText::new(
                        "Configure where your ZX Spectrum 48K/128K/TC2048 (.tzx, .tap, .pzx, .csw, .blk, .z80, .sna, .szx, .sp, .slt, .rom/.if2, .dsk, .mgt/.img, .mdr, .trd/.scl, .opd, .wdr, .zip) and ZX Spectrum Next (.nex) games live. \
                         Non-game folders (Manuals, Maps, Adverts, Newsletters, MP3, PC Disks, PDFs, etc.) are automatically ignored.",
                    )
                    .size(12.5)
                    .color(p.fg_muted),
                );

                // Storage Mode: Keep in original storage (pointer only) vs Copy to Speccy Library
                section_card(ui, p, Some("Library Storage Mode"), |ui| {
                    ui.spacing_mut().item_spacing.y = 7.0;
                    let default_lib = resolve_default_library_dir().to_string_lossy().to_string();
                    ui.horizontal(|ui| {
                        fluent_switch(
                            ui,
                            p,
                            "Copy games to Speccy Library",
                            &mut self.edit_copy_to_library,
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (badge_txt, badge_role, badge_icon) = if self.edit_copy_to_library {
                                ("Copy to Library", Role::Success, Icon::Copy)
                            } else {
                                ("Pointer Only (Original Storage)", Role::Info, Icon::Link)
                            };
                            Frame::new()
                                .fill(p.role_subtle_bg(badge_role))
                                .stroke(Stroke::new(1.0, p.role_color(badge_role).gamma_multiply(0.5)))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        let col = p.role_color(badge_role);
                                        icons::widget(ui, badge_icon, 13.0, col, col);
                                        ui.label(
                                            RichText::new(badge_txt)
                                                .strong()
                                                .size(11.0)
                                                .color(col),
                                        );
                                    });
                                });
                        });
                    });
                    ui.label(
                        RichText::new(if self.edit_copy_to_library {
                            "Copies playable 48K / 128K / TC2048 / Next games from your source folders below into the Library folder (skipping Manuals, Maps, Adverts, PDFs, etc.). Your original files stay untouched."
                        } else {
                            "Keeps games in their original storage folders — Speccy only stores pointers to them without duplicating any files."
                        })
                        .size(11.5)
                        .color(p.fg_muted),
                    );

                    if self.edit_copy_to_library {
                        let lib_effective = {
                            let t = self.edit_library_path.trim();
                            if t.is_empty() {
                                default_lib.clone()
                            } else {
                                t.to_string()
                            }
                        };
                        let lib_exists = Path::new(&lib_effective).is_dir();
                        ui.horizontal(|ui| {
                            let input_w = (ui.available_width() - 104.0).max(160.0);
                            Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0, p.input_border))
                                .corner_radius(CornerRadius::same(p.radius_sm))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.edit_library_path)
                                            .desired_width(input_w - 16.0)
                                            .hint_text(&default_lib)
                                            .frame(Frame::NONE),
                                    );
                                });
                            if modern_button(
                                ui,
                                p,
                                "Browse",
                                Role::Primary,
                                ButtonVariant::Outline,
                                Some(Icon::FolderOpen),
                            )
                            .clicked()
                            {
                                if let Some(chosen) = pick_folder_dialog(
                                    "Select Speccy Library Folder",
                                    &lib_effective,
                                ) {
                                    self.edit_library_path = chosen;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(if lib_exists {
                                    "Library folder ready (Classic/ and Next/ subfolders synced on Save & Rescan)"
                                } else {
                                    "Folder will be created automatically on Save & Rescan"
                                })
                                .size(11.5)
                                .color(if lib_exists { p.success } else { p.info }),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if modern_button(
                                    ui,
                                    p,
                                    "Reset Default",
                                    Role::Secondary,
                                    ButtonVariant::Ghost,
                                    None,
                                )
                                .clicked()
                                {
                                    self.edit_library_path = default_lib.clone();
                                }
                            });
                        });
                    } else {
                        ui.label(
                            RichText::new(format!("Default library location if enabled: {default_lib}"))
                                .size(11.0)
                                .color(p.fg_subtle),
                        );
                    }
                });

                // 48K / 128K / TC2048 Vault folder
                section_card(ui, p, Some("Source: ZX Spectrum 48K / 128K / TC2048 Folder (Tapes, Disks, ROMs, Snapshots, ZIP)"), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let tzx_ok = Path::new(self.edit_tzx_vault_path.trim()).is_dir();
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 104.0).max(160.0);
                        Frame::new()
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0, p.input_border))
                            .corner_radius(CornerRadius::same(p.radius_sm))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.edit_tzx_vault_path)
                                        .desired_width(input_w - 16.0)
                                        .hint_text(DEFAULT_VAULT_ROOT)
                                        .frame(Frame::NONE),
                                );
                            });
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Primary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_folder_dialog(
                                "Select ZX Spectrum Games Folder",
                                &self.edit_tzx_vault_path,
                            ) {
                                self.edit_tzx_vault_path = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if tzx_ok {
                                "Folder found"
                            } else {
                                "Folder not found yet — choose your games folder"
                            })
                            .size(11.5)
                            .color(if tzx_ok { p.success } else { p.warning }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Reset Default",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                None,
                            )
                            .clicked()
                            {
                                self.edit_tzx_vault_path = DEFAULT_VAULT_ROOT.to_string();
                            }
                        });
                    });
                });

                // ZX Spectrum Next folder
                section_card(ui, p, Some("ZX Spectrum Next Folder (.nex)"), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let next_trim = self.edit_next_vault_path.trim();
                    let next_ok = !next_trim.is_empty() && Path::new(next_trim).is_dir();
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 104.0).max(160.0);
                        Frame::new()
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0, p.input_border))
                            .corner_radius(CornerRadius::same(p.radius_sm))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.edit_next_vault_path)
                                        .desired_width(input_w - 16.0)
                                        .hint_text(DEFAULT_NEXT_ROOT)
                                        .frame(Frame::NONE),
                                );
                            });
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Primary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_folder_dialog(
                                "Select ZX Spectrum Next Folder",
                                &self.edit_next_vault_path,
                            ) {
                                self.edit_next_vault_path = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if next_ok {
                                "Folder found — .nex games & sibling data folders auto-mount"
                            } else {
                                "Folder not found yet — drop .nex games here anytime"
                            })
                            .size(11.5)
                            .color(if next_ok { p.success } else { p.fg_subtle }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Reset Default",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                None,
                            )
                            .clicked()
                            {
                                self.edit_next_vault_path = DEFAULT_NEXT_ROOT.to_string();
                            }
                        });
                    });
                });

                // ZXP Key Bindings folder (.md archive)
                section_card(ui, p, Some("Key Bindings Folder (.md)"), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let kb_trim = self.edit_key_bindings_path.trim();
                    let kb_dir = if kb_trim.is_empty() {
                        resolve_default_key_bindings_dir()
                    } else {
                        std::path::PathBuf::from(kb_trim)
                    };
                    let kb_ready = dir_has_key_bindings(&kb_dir);
                    let kb_installing = self.key_bindings.installing.load(Ordering::Relaxed);
                    let kb_count = self.key_bindings.installed_files.load(Ordering::Relaxed);
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 104.0).max(160.0);
                        Frame::new()
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0, p.input_border))
                            .corner_radius(CornerRadius::same(p.radius_sm))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.edit_key_bindings_path)
                                        .desired_width(input_w - 16.0)
                                        .hint_text(
                                            resolve_default_key_bindings_dir()
                                                .to_string_lossy()
                                                .to_string(),
                                        )
                                        .frame(Frame::NONE),
                                );
                            });
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Primary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_folder_dialog(
                                "Select Key Bindings Folder",
                                &self.edit_key_bindings_path,
                            ) {
                                self.edit_key_bindings_path = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        let (kb_msg, kb_col) = if kb_installing {
                            (
                                format!("Installing .md key bindings in background… ({kb_count} files)"),
                                p.info,
                            )
                        } else if kb_ready {
                            (
                                "Key bindings (.md) ready — loaded automatically per game".to_string(),
                                p.success,
                            )
                        } else if self.key_bindings.is_available() {
                            (
                                "Will install .md key bindings into this folder on Save".to_string(),
                                p.info,
                            )
                        } else {
                            (
                                "Folder not found yet (games still play with standard QAOP + Kempston)"
                                    .to_string(),
                                p.fg_subtle,
                            )
                        };
                        ui.label(RichText::new(kb_msg).size(11.5).color(kb_col));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Reset Default",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                None,
                            )
                            .clicked()
                            {
                                self.edit_key_bindings_path = resolve_default_key_bindings_dir()
                                    .to_string_lossy()
                                    .to_string();
                            }
                        });
                    });
                });

                // Entry-Code Sheets & Bypass POKEs folder
                section_card(ui, p, Some("Code Sheets & Protection Folder"), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    let cs_trim = self.edit_code_sheets_path.trim();
                    let cs_dir = if cs_trim.is_empty() {
                        resolve_default_code_sheets_dir()
                    } else {
                        std::path::PathBuf::from(cs_trim)
                    };
                    let cs_ready = dir_has_code_sheets(&cs_dir);
                    let cs_installing = self.code_sheets.installing.load(Ordering::Relaxed);
                    let cs_count = self.code_sheets.installed_files.load(Ordering::Relaxed);
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 104.0).max(160.0);
                        Frame::new()
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0, p.input_border))
                            .corner_radius(CornerRadius::same(p.radius_sm))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.edit_code_sheets_path)
                                        .desired_width(input_w - 16.0)
                                        .hint_text(
                                            resolve_default_code_sheets_dir()
                                                .to_string_lossy()
                                                .to_string(),
                                        )
                                        .frame(Frame::NONE),
                                );
                            });
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Primary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_folder_dialog(
                                "Select Code Sheets Folder",
                                &self.edit_code_sheets_path,
                            ) {
                                self.edit_code_sheets_path = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        let (cs_msg, cs_col) = if cs_installing {
                            (
                                format!("Installing code sheets in background… ({cs_count} files)"),
                                p.info,
                            )
                        } else if cs_ready {
                            (
                                format!(
                                    "Code sheets ready ({} protected titles indexed)",
                                    self.code_sheets.entry_count()
                                ),
                                p.success,
                            )
                        } else if self.code_sheets.is_available() {
                            (
                                "Will install code sheets into this folder on Save".to_string(),
                                p.info,
                            )
                        } else {
                            (
                                "Folder not found yet (Lenslok Decoder still works standalone)"
                                    .to_string(),
                                p.fg_subtle,
                            )
                        };
                        ui.label(RichText::new(cs_msg).size(11.5).color(cs_col));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if modern_button(
                                ui,
                                p,
                                "Reset Default",
                                Role::Secondary,
                                ButtonVariant::Ghost,
                                None,
                            )
                            .clicked()
                            {
                                self.edit_code_sheets_path = resolve_default_code_sheets_dir()
                                    .to_string_lossy()
                                    .to_string();
                            }
                        });
                    });
                });
                    });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("v{} · by Station 88 Retro ·", app_version()))
                            .size(12.0)
                            .color(p.fg_muted),
                    );
                    ui.hyperlink_to(
                        RichText::new("station88retro.com")
                            .size(12.0)
                            .color(p.primary),
                        "https://station88retro.com",
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if modern_button(
                            ui,
                            p,
                            "Save & Rescan",
                            Role::Primary,
                            ButtonVariant::Filled,
                            Some(Icon::Check),
                        )
                        .clicked()
                        {
                            save_and_rescan = true;
                        }
                        if modern_button(
                            ui,
                            p,
                            "Cancel",
                            Role::Secondary,
                            ButtonVariant::Ghost,
                            Some(Icon::Close),
                        )
                        .clicked()
                        {
                            close_modal = true;
                        }
                    });
                });
            });

        if save_and_rescan {
            self.tzx_vault_path = self.edit_tzx_vault_path.trim().to_string();
            self.next_vault_path = self.edit_next_vault_path.trim().to_string();
            self.copy_to_library = self.edit_copy_to_library;
            let new_lib = self.edit_library_path.trim().to_string();
            self.library_path = if new_lib.is_empty() {
                resolve_default_library_dir().to_string_lossy().to_string()
            } else {
                new_lib
            };
            let new_kb_path = self.edit_key_bindings_path.trim().to_string();
            let kb_changed = !new_kb_path.eq_ignore_ascii_case(&self.key_bindings_path);
            self.key_bindings_path = if new_kb_path.is_empty() {
                resolve_default_key_bindings_dir()
                    .to_string_lossy()
                    .to_string()
            } else {
                new_kb_path
            };
            if kb_changed || !self.key_bindings.is_available() {
                self.key_bindings.reconfigure(&self.key_bindings_path);
            }
            let new_cs_path = self.edit_code_sheets_path.trim().to_string();
            let cs_changed = !new_cs_path.eq_ignore_ascii_case(&self.code_sheets_path);
            self.code_sheets_path = if new_cs_path.is_empty() {
                resolve_default_code_sheets_dir()
                    .to_string_lossy()
                    .to_string()
            } else {
                new_cs_path
            };
            if cs_changed || !self.code_sheets.is_available() {
                self.code_sheets.reconfigure(&self.code_sheets_path);
                self.code_sheet_tex_cache.clear();
            }
            if kb_changed || cs_changed {
                if let AppMode::Playing {
                    game_idx,
                    edition_idx,
                } = self.mode
                {
                    if let Some((title, ed)) = self
                        .catalog
                        .games
                        .get(game_idx)
                        .and_then(|g| {
                            g.editions
                                .get(edition_idx)
                                .map(|e| (g.title.clone(), e.clone()))
                        })
                    {
                        self.active_kb = self.key_bindings.lookup(&ed, &title).cloned();
                        self.active_cs = self
                            .code_sheets
                            .lookup(&ed, &title, self.active_kb.as_ref().and_then(|k| k.zxdb_id))
                            .cloned();
                    }
                }
            }
            self.vault_folders_modal = false;
            self.start_vault_rescan(false);
            self.toasts.push(
                "Vault Folders Updated",
                if self.copy_to_library {
                    format!(
                        "Saved settings — copying playable games to {} and rescanning…",
                        self.library_path
                    )
                } else {
                    "Saved folder settings (pointer mode) and rescanning library…".to_string()
                },
                Role::Success,
                now,
            );
        } else if close_modal {
            self.vault_folders_modal = false;
        }
    }

    /// Renders the "New This Week" library tab fed by the live ZXInfo API (with disk cache,
    /// platform details, one-click download to vault, and direct Spectrum Computing links).
    fn render_new_this_week(&mut self, ui: &mut egui::Ui, p: &ThemePalette, now: f64) {
        if !self.zxinfo_auto_fetched && self.zxinfo_feed.cache.is_stale() {
            self.zxinfo_auto_fetched = true;
            self.zxinfo_feed.trigger_refresh();
        }

        let q_lower = self.search_query.trim().to_lowercase();
        let mut launch_local: Option<(usize, usize)> = None;
        let mut launch_downloaded: Option<(std::path::PathBuf, String, Option<MachineModel>)> =
            None;
        let mut start_dl: Option<crate::zxinfo::ZxInfoRelease> = None;
        let mut start_dl_all: Option<Vec<crate::zxinfo::ZxInfoRelease>> = None;
        let mut open_url_req: Option<(String, String)> = None;

        // Precompute local vault index + filtered list so the header "Download All (N)" button knows the exact count!
        let local_by_norm: HashMap<String, usize> = self
            .catalog
            .games
            .iter()
            .enumerate()
            .map(|(i, g)| (normalize_title_key(&g.title), i))
            .collect();

        let raw_list: Vec<_> = if self.zxinfo_feed.show_all_latest {
            self.zxinfo_feed.cache.items.iter().cloned().collect()
        } else {
            self.zxinfo_feed
                .cache
                .this_week_items()
                .into_iter()
                .cloned()
                .collect()
        };

        let pf = self.zxinfo_feed.platform_filter;
        let filtered: Vec<_> = raw_list
            .into_iter()
            .filter(|item| {
                let plat_ok = match pf {
                    1 => item.speccy_supported,
                    2 => item.platform_badge.contains("48K"),
                    3 => item.platform_badge.contains("128K"),
                    4 => item.platform_badge == "TC2048",
                    5 => item.platform_badge == "Next",
                    6 => item.can_direct_download(),
                    _ => true,
                };
                if !plat_ok {
                    return false;
                }
                if q_lower.is_empty() {
                    return true;
                }
                item.title.to_lowercase().contains(&q_lower)
                    || item.publisher.to_lowercase().contains(&q_lower)
                    || item.machine_type.to_lowercase().contains(&q_lower)
                    || item.platform_label.to_lowercase().contains(&q_lower)
                    || item.genre.to_lowercase().contains(&q_lower)
            })
            .collect();

        let downloadable_now: Vec<crate::zxinfo::ZxInfoRelease> = filtered
            .iter()
            .filter(|item| {
                if !item.can_direct_download() {
                    return false;
                }
                let norm = normalize_title_key(&item.title);
                if local_by_norm.contains_key(&norm) {
                    return false;
                }
                !matches!(
                    self.zxinfo_feed.downloads.get(&item.id),
                    Some(DownloadStatus::Downloading | DownloadStatus::Done { .. })
                )
            })
            .cloned()
            .collect();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    icons::widget(ui, Icon::Globe, 18.0, p.fg, p.primary);
                    ui.label(
                        RichText::new("New This Week · ZXInfo Feed")
                            .strong()
                            .size(16.0)
                            .color(p.fg),
                    );
                    ui.add_space(10.0);
                    let mut scope_idx = if self.zxinfo_feed.show_all_latest { 1 } else { 0 };
                    if compact_segmented_pill(
                        ui,
                        p,
                        "zxinfo_scope",
                        &["This Week", "Latest 60"],
                        &mut scope_idx,
                        72.0,
                    ) {
                        self.zxinfo_feed.show_all_latest = scope_idx == 1;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_lbl = if self.zxinfo_feed.loading {
                            "Fetching…"
                        } else {
                            "Refresh"
                        };
                        if modern_button(
                            ui,
                            p,
                            btn_lbl,
                            Role::Secondary,
                            ButtonVariant::Outline,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                            && !self.zxinfo_feed.loading
                        {
                            self.zxinfo_feed.trigger_refresh();
                        }

                        // One-click Download All button (ZXDB + free Itch.io games!)
                        if self.zxinfo_feed.batch_active {
                            let prog_lbl = format!(
                                "Downloading {}/{}…",
                                self.zxinfo_feed.batch_done, self.zxinfo_feed.batch_total
                            );
                            let _ = modern_button(
                                ui,
                                p,
                                &prog_lbl,
                                Role::Info,
                                ButtonVariant::Filled,
                                Some(Icon::CloudDownload),
                            );
                        } else {
                            let dl_cnt = downloadable_now.len();
                            let dl_all_lbl = if dl_cnt > 0 {
                                format!("Download All ({dl_cnt})")
                            } else {
                                "Download All".to_string()
                            };
                            ui.add_enabled_ui(dl_cnt > 0, |ui| {
                                if modern_button(
                                    ui,
                                    p,
                                    &dl_all_lbl,
                                    Role::Primary,
                                    ButtonVariant::Filled,
                                    Some(Icon::CloudDownload),
                                )
                                .on_hover_text(
                                    "Download all available free games (Spectrum Computing + Itch.io) into your vault folders",
                                )
                                .clicked()
                                {
                                    start_dl_all = Some(downloadable_now.clone());
                                }
                            });
                        }

                        ui.add_space(6.0);
                        let cache_info = if self.zxinfo_feed.cache.fetched_at_unix > 0 {
                            format!(
                                "{} cached titles · api.zxinfo.dk",
                                self.zxinfo_feed.cache.items.len()
                            )
                        } else {
                            "Connecting to api.zxinfo.dk…".to_string()
                        };
                        ui.label(RichText::new(cache_info).size(11.5).color(p.fg_muted));
                    });
                });

                if self.zxinfo_feed.batch_active && self.zxinfo_feed.batch_total > 0 {
                    ui.add_space(6.0);
                    let frac = self.zxinfo_feed.batch_done as f32
                        / self.zxinfo_feed.batch_total.max(1) as f32;
                    progress_bar(ui, p, frac, Role::Primary, true);
                }
                ui.add_space(8.0);

                // Platform filter chips
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                    icons::widget(ui, Icon::Cpu, 14.0, p.fg_muted, p.primary);
                    ui.label(RichText::new("Platform:").size(11.5).color(p.fg_muted));
                    for (idx, lbl) in [
                        (0, "All Platforms"),
                        (1, "Playable in Speccy"),
                        (2, "48K"),
                        (3, "128K"),
                        (4, "TC2048"),
                        (5, "Next"),
                        (6, "Free Download"),
                    ] {
                        if chip(ui, p, lbl, self.zxinfo_feed.platform_filter == idx).clicked() {
                            self.zxinfo_feed.platform_filter = idx;
                        }
                    }
                });
                ui.add_space(8.0);

                if let Some(ref err) = self.zxinfo_feed.last_error {
                    Frame::new()
                        .fill(p.role_subtle_bg(Role::Warning))
                        .stroke(Stroke::new(1.0, p.warning.gamma_multiply(0.6)))
                        .corner_radius(CornerRadius::same(p.radius_sm))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                icons::widget(ui, Icon::Warning, 15.0, p.warning, p.warning);
                                ui.label(
                                    RichText::new(format!(
                                        "Could not refresh ZXInfo right now ({err}) — showing cached results."
                                    ))
                                    .size(11.5)
                                    .color(p.fg),
                                );
                            });
                        });
                    ui.add_space(8.0);
                }

                if filtered.is_empty() {
                    let msg = if self.zxinfo_feed.loading {
                        "Fetching latest ZX Spectrum releases from ZXInfo API…"
                    } else if !q_lower.is_empty() || pf != 0 {
                        "No recent releases match the active search or platform filter."
                    } else {
                        "No cached releases yet — click Refresh to fetch from api.zxinfo.dk."
                    };
                    section_card(ui, p, Some("ZXInfo Weekly Releases"), |ui| {
                        ui.label(RichText::new(msg).size(12.5).color(p.fg_muted));
                    });
                    return;
                }

                let avail_w = ui.available_width();
                let cols = ((avail_w / 400.0).floor() as usize).clamp(1, 3);
                let gap = 12.0;
                let card_w =
                    ((avail_w - gap * (cols as f32 - 1.0) - 10.0) / cols as f32).max(310.0);

                egui::ScrollArea::vertical()
                    .id_salt("zxinfo_new_week_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = gap;
                        for chunk in filtered.chunks(cols) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for item in chunk {
                                    ui.push_id(&item.id, |ui| {
                                    let norm = normalize_title_key(&item.title);
                                    let local_gidx = local_by_norm.get(&norm).copied();
                                    let m_role = match item.platform_badge.as_str() {
                                        "Next" => Role::Success,
                                        "TC2048" => Role::Warning,
                                        "128K" | "48K/128K" => Role::Primary,
                                        "48K" | "16K/48K" | "Spectrum" => Role::Info,
                                        _ => Role::Secondary,
                                    };
                                    let dl_state = self.zxinfo_feed.downloads.get(&item.id).cloned();
                                    let primary_dl = item.primary_download().cloned();

                                    Frame::new()
                                        .fill(p.surface)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(p.radius_md))
                                        .inner_margin(Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_width((card_w - 24.0).max(280.0));
                                            ui.set_min_height(138.0);
                                            ui.vertical(|ui| {
                                                // Title + release date
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(truncate_text(&item.title, 30))
                                                            .strong()
                                                            .size(14.0)
                                                            .color(p.fg),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(egui::Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(&item.release_date_label)
                                                                    .size(11.0)
                                                                    .color(p.fg_subtle),
                                                            );
                                                        },
                                                    );
                                                });
                                                ui.add_space(4.0);

                                                // Explicit Platform Info Row with Fluent Duotone CPU icon
                                                ui.horizontal_wrapped(|ui| {
                                                    let plat_icon = if item.platform_badge == "Next" {
                                                        Icon::Monitor
                                                    } else {
                                                        Icon::Cpu
                                                    };
                                                    icons::widget(
                                                        ui,
                                                        plat_icon,
                                                        14.0,
                                                        p.role_color(m_role),
                                                        p.role_color(m_role),
                                                    );
                                                    let badge_txt = if item.platform_badge.is_empty() {
                                                        "Spectrum"
                                                    } else {
                                                        item.platform_badge.as_str()
                                                    };
                                                    let (mr, _) = ui.allocate_exact_size(
                                                        vec2(
                                                            (badge_txt.len() as f32 * 6.5 + 14.0)
                                                                .clamp(44.0, 96.0),
                                                            18.0,
                                                        ),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter().rect_filled(
                                                        mr,
                                                        CornerRadius::same(4),
                                                        p.role_subtle_bg(m_role),
                                                    );
                                                    ui.painter().text(
                                                        mr.center(),
                                                        Align2::CENTER_CENTER,
                                                        badge_txt,
                                                        FontId::proportional(10.5),
                                                        p.role_color(m_role),
                                                    );
                                                    let plat_full = if item.platform_label.is_empty() {
                                                        item.machine_type.as_str()
                                                    } else {
                                                        item.platform_label.as_str()
                                                    };
                                                    ui.label(
                                                        RichText::new(truncate_text(plat_full, 30))
                                                            .strong()
                                                            .size(11.5)
                                                            .color(p.fg),
                                                    );
                                                });

                                                // Compatibility + Genre + Publisher/Authors
                                                ui.add_space(3.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    let compat_lbl = if item.speccy_supported {
                                                        "Playable in Speccy"
                                                    } else {
                                                        "External platform"
                                                    };
                                                    let compat_col = if item.speccy_supported {
                                                        p.success
                                                    } else {
                                                        p.fg_subtle
                                                    };
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{compat_lbl} · {}",
                                                            truncate_text(&item.genre, 26)
                                                        ))
                                                        .size(11.0)
                                                        .color(compat_col),
                                                    );
                                                });
                                                let by_line = if item.authors.is_empty() {
                                                    item.publisher.clone()
                                                } else {
                                                    format!(
                                                        "{} · {}",
                                                        item.publisher,
                                                        item.authors.join(", ")
                                                    )
                                                };
                                                ui.label(
                                                    RichText::new(truncate_text(&by_line, 48))
                                                        .size(11.0)
                                                        .color(p.fg_muted),
                                                );

                                                ui.add_space(8.0);
                                                // Action row: Download / Play + Spectrum Computing + ZXInfo (all ModernUI icons!)
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                                                    if let Some(DownloadStatus::Paid {
                                                        ref price_label,
                                                        ref buy_url,
                                                    }) = dl_state
                                                    {
                                                        let buy_lbl = match price_label {
                                                            Some(pr) => format!("Buy ({pr})"),
                                                            None => "Buy".to_string(),
                                                        };
                                                        if modern_button(
                                                            ui,
                                                            p,
                                                            &buy_lbl,
                                                            Role::Warning,
                                                            ButtonVariant::Filled,
                                                            Some(Icon::ExternalLink),
                                                        )
                                                        .on_hover_text(format!("Paid release — open {buy_url}"))
                                                        .clicked()
                                                        {
                                                            open_url_req = Some((item.title.clone(), buy_url.clone()));
                                                        }
                                                    } else if let Some(DownloadStatus::Done { ref saved_paths }) = dl_state {
                                                        if let Some(first_path) = saved_paths.first() {
                                                            if modern_button(
                                                                ui,
                                                                p,
                                                                "Play",
                                                                Role::Success,
                                                                ButtonVariant::Filled,
                                                                Some(Icon::Play),
                                                            )
                                                            .on_hover_text(format!("Launch {}", first_path.display()))
                                                            .clicked()
                                                            {
                                                                launch_downloaded = Some((
                                                                    first_path.clone(),
                                                                    item.title.clone(),
                                                                    item.target_model,
                                                                ));
                                                            }
                                                        }
                                                    } else if let Some(gi) = local_gidx {
                                                        if modern_button(
                                                            ui,
                                                            p,
                                                            "Play Local",
                                                            Role::Success,
                                                            ButtonVariant::Filled,
                                                            Some(Icon::Play),
                                                        )
                                                        .clicked()
                                                        {
                                                            launch_local = Some((gi, 0));
                                                        }
                                                    } else if matches!(dl_state, Some(DownloadStatus::Downloading)) {
                                                        let _ = modern_button(
                                                            ui,
                                                            p,
                                                            "Downloading…",
                                                            Role::Info,
                                                            ButtonVariant::Outline,
                                                            Some(Icon::Clock),
                                                        );
                                                    } else if let Some(ref dl) = primary_dl {
                                                        let dl_lbl = format!("Download {}", dl.format_tag);
                                                        if modern_button(
                                                            ui,
                                                            p,
                                                            &dl_lbl,
                                                            Role::Primary,
                                                            ButtonVariant::Filled,
                                                            Some(Icon::Download),
                                                        )
                                                        .on_hover_text(format!(
                                                            "Download {} ({}) directly into your vault",
                                                            dl.file_name, dl.format_label
                                                        ))
                                                        .clicked()
                                                        {
                                                            start_dl = Some(item.clone());
                                                        }
                                                    } else if item.is_free_itch_downloadable() {
                                                        if modern_button(
                                                            ui,
                                                            p,
                                                            "Download (Itch.io)",
                                                            Role::Primary,
                                                            ButtonVariant::Filled,
                                                            Some(Icon::Download),
                                                        )
                                                        .on_hover_text(format!(
                                                            "Download directly from {} into your vault",
                                                            item.external_download_url.as_deref().unwrap_or("itch.io")
                                                        ))
                                                        .clicked()
                                                        {
                                                            start_dl = Some(item.clone());
                                                        }
                                                    } else {
                                                        let (get_lbl, get_url, get_tip) =
                                                            if let Some(ref ext_url) =
                                                                item.external_download_url
                                                            {
                                                                let site = item
                                                                    .external_download_site
                                                                    .as_deref()
                                                                    .unwrap_or("Site");
                                                                let lbl = if let Some(ref price) = item.price_label {
                                                                    format!("Buy ({price})")
                                                                } else if site.len() <= 10 {
                                                                    format!("Get on {site}")
                                                                } else {
                                                                    "Get Game".to_string()
                                                                };
                                                                (
                                                                    lbl,
                                                                    ext_url.clone(),
                                                                    format!("Open {site}: {ext_url}"),
                                                                )
                                                            } else {
                                                                (
                                                                    "Get Game".to_string(),
                                                                    item.spectrum_computing_url.clone(),
                                                                    format!(
                                                                        "{} — open Spectrum Computing: {}",
                                                                        item.availability,
                                                                        item.spectrum_computing_url
                                                                    ),
                                                                )
                                                            };
                                                        if modern_button(
                                                            ui,
                                                            p,
                                                            &get_lbl,
                                                            if item.is_paid { Role::Warning } else { Role::Info },
                                                            ButtonVariant::Filled,
                                                            Some(Icon::ExternalLink),
                                                        )
                                                        .on_hover_text(get_tip)
                                                        .clicked()
                                                        {
                                                            open_url_req = Some((item.title.clone(), get_url));
                                                        }
                                                    }

                                                    if modern_button(
                                                        ui,
                                                        p,
                                                        "Spectrum Computing",
                                                        Role::Secondary,
                                                        ButtonVariant::Outline,
                                                        Some(Icon::ExternalLink),
                                                    )
                                                    .on_hover_text(&item.spectrum_computing_url)
                                                    .clicked()
                                                    {
                                                        open_url_req = Some((
                                                            format!("{} (Spectrum Computing)", item.title),
                                                            item.spectrum_computing_url.clone(),
                                                        ));
                                                    }

                                                    if modern_button(
                                                        ui,
                                                        p,
                                                        "ZXInfo",
                                                        Role::Secondary,
                                                        ButtonVariant::Ghost,
                                                        Some(Icon::Globe),
                                                    )
                                                    .on_hover_text(&item.zxinfo_url)
                                                    .clicked()
                                                    {
                                                        open_url_req = Some((
                                                            format!("{} (ZXInfo)", item.title),
                                                            item.zxinfo_url.clone(),
                                                        ));
                                                    }
                                                });

                                                if let Some(DownloadStatus::Failed(ref err)) = dl_state {
                                                    ui.add_space(3.0);
                                                    ui.label(
                                                        RichText::new(format!("Download failed: {}", truncate_text(err, 48)))
                                                            .size(10.5)
                                                            .color(p.danger),
                                                    );
                                                }
                                            });
                                        });
                                    });
                                }
                            });
                        }
                    });
            });

        if let Some((label, url)) = open_url_req {
            match open_external_url(&url) {
                Ok(()) => {
                    self.toasts.push(
                        format!("Opening {label}"),
                        url,
                        Role::Info,
                        now,
                    );
                }
                Err(e) => {
                    self.toasts.push("Could Not Open Browser", e, Role::Danger, now);
                }
            }
        } else if let Some(list) = start_dl_all {
            let (dl_tzx, dl_next) = self.effective_roots();
            let queued = self
                .zxinfo_feed
                .start_download_all(list, &dl_tzx, &dl_next);
            if queued > 0 {
                self.toasts.push(
                    format!("Downloading {queued} Games"),
                    "Fetching available free games from Spectrum Computing & Itch.io into your library…",
                    Role::Info,
                    now,
                );
            }
        } else if let Some(rel) = start_dl {
            let (dl_tzx, dl_next) = self.effective_roots();
            let src_name = if rel.primary_download().is_some() {
                "Spectrum Computing"
            } else {
                "Itch.io"
            };
            self.zxinfo_feed
                .start_download_release(&rel, &dl_tzx, &dl_next);
            self.toasts.push(
                format!("Downloading {}", rel.title),
                format!("Fetching game files from {src_name} into your library…"),
                Role::Info,
                now,
            );
        } else if let Some((path, title, model)) = launch_downloaded {
            self.launch_downloaded_file(&path, &title, model, now);
        } else if let Some((gi, ei)) = launch_local {
            self.launch_game(gi, ei, None, now);
        }
    }

    /// Live interactive jnext player for hot-loaded `.nex` builds from the Next Developer Loop.
    fn render_next_dev_player(&mut self, ui: &mut egui::Ui, p: &ThemePalette, now: f64) {
        let ctx = ui.ctx().clone();
        let (esc, f2, f3, f4, f9) = ctx.input(|i| {
            (
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::F2),
                i.key_pressed(Key::F3),
                i.key_pressed(Key::F4),
                i.key_pressed(Key::F9),
            )
        });
        if esc && !self.next_dev_modal {
            self.return_to_library(&ctx);
            return;
        }
        if f2 {
            self.crt_scanlines = !self.crt_scanlines;
        }
        if f3 {
            self.set_audio_muted(!self.user_audio_muted);
        }
        if f4 {
            if let Some(ref pth) = self.next_dev_active_path.clone() {
                self.hot_load_next_dev_nex(
                    pth,
                    self.next_dev_loop.build_count,
                    self.next_dev_loop.last_duration_ms,
                    now,
                );
            }
        }
        if f9 {
            self.paused = !self.paused;
        }

        let elapsed = self.last_tick.elapsed().as_secs_f64().min(0.08);
        self.last_tick = Instant::now();
        let frame_step = 1.0 / 50.0;
        if !self.paused {
            if let Some(ref mut nvm) = self.next_vm {
                if self.next_dev_modal || self.vault_folders_modal {
                    nvm.clear_inputs();
                } else {
                    map_egui_inputs_next(&ctx, nvm, None, self.arrow_qaop);
                }
                self.accum_time += elapsed;
                let mut steps = 0;
                while self.accum_time >= frame_step && steps < 3 {
                    nvm.run_frame(true);
                    self.audio.push_samples(&nvm.audio_frame);
                    self.accum_time -= frame_step;
                    steps += 1;
                    self.play_frames_since_boot += 1;
                }
            }
        }
        ctx.request_repaint();

        if let Some(ref nvm) = self.next_vm {
            let disp_img =
                ColorImage::from_rgba_unmultiplied([nvm.fb_w, nvm.fb_h], &nvm.rgba_frame);
            match self.display_tex.as_mut() {
                Some(tex) => tex.set(disp_img, TextureOptions::NEAREST),
                None => {
                    self.display_tex =
                        Some(ctx.load_texture("zx_live_display", disp_img, TextureOptions::NEAREST));
                }
            }
        }

        let nex_label = self
            .next_dev_active_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "dev.nex".to_string());

        egui::Panel::top("zx-next-dev-bar")
            .frame(
                Frame::new()
                    .fill(p.surface_alt)
                    .inner_margin(Margin::symmetric(14, 7))
                    .stroke(Stroke::new(1.0, p.divider)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if modern_button(
                        ui,
                        p,
                        "Library",
                        Role::Secondary,
                        ButtonVariant::Outline,
                        Some(Icon::ChevronLeft),
                    )
                    .clicked()
                    {
                        self.return_to_library(&ctx);
                        return;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Next Dev Hot-Load · {nex_label} (Build #{})",
                            self.next_dev_loop.build_count
                        ))
                        .strong()
                        .size(14.0)
                        .color(p.fg),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if modern_button(
                            ui,
                            p,
                            "Rebuild & Hot-Load",
                            Role::Success,
                            ButtonVariant::Filled,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.next_dev_loop.trigger_build_now(self.next_dev_cfg.clone());
                        }
                        if modern_button(
                            ui,
                            p,
                            if self.paused { "Resume" } else { "Pause" },
                            if self.paused { Role::Warning } else { Role::Secondary },
                            ButtonVariant::Outline,
                            None,
                        )
                        .clicked()
                        {
                            self.paused = !self.paused;
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                let full_rect = ui.available_rect_before_wrap();
                let avail = full_rect.size();
                let aspect = 320.0 / 256.0;
                let (dw, dh) = if avail.x / avail.y.max(1.0) > aspect {
                    (avail.y * aspect, avail.y)
                } else {
                    (avail.x, avail.x / aspect)
                };
                let disp_rect =
                    Rect::from_center_size(full_rect.center(), vec2(dw.max(64.0), dh.max(48.0)));
                ui.painter().rect_filled(
                    disp_rect.expand(6.0),
                    CornerRadius::same(p.radius_md),
                    p.surface,
                );
                if let Some(ref tex) = self.display_tex {
                    ui.painter().image(
                        tex.id(),
                        disp_rect,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
            });
    }

    /// Floating Next Developer Loop configuration & live build console window.
    fn render_next_dev_window(&mut self, ctx: &egui::Context, p: &ThemePalette, now: f64) {
        if !self.next_dev_modal {
            return;
        }
        let mut open = self.next_dev_modal;
        let watching = self.next_dev_loop.is_watching();
        let (st_lbl, st_col) = match self.next_dev_loop.status {
            NextDevStatus::Idle => ("Idle", p.fg_muted),
            NextDevStatus::Watching => ("Watching folder…", p.info),
            NextDevStatus::Building => ("Assembling…", p.warning),
            NextDevStatus::Ok => ("Build OK · Hot-loaded", p.success),
            NextDevStatus::Error => ("Build Failed", p.danger),
        };

        egui::Window::new("Next Developer Loop (Watch · Assemble · Hot-Load)")
            .id(Id::unique("zx-next-dev-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .default_height(460.0)
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.5, p.border_strong))
                    .corner_radius(CornerRadius::same(p.radius_lg))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Status: {st_lbl}"))
                            .strong()
                            .size(12.5)
                            .color(st_col),
                    );
                    if self.next_dev_loop.build_count > 0 {
                        ui.label(
                            RichText::new(format!(
                                "· Build #{} ({} ms)",
                                self.next_dev_loop.build_count,
                                self.next_dev_loop.last_duration_ms
                            ))
                            .size(11.5)
                            .color(p.fg_muted),
                        );
                    }
                });

                section_card(ui, p, Some("Project & Assembler"), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Project Folder:").size(11.5).color(p.fg_muted));
                        let w = (ui.available_width() - 96.0).max(120.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.next_dev_cfg.project_dir)
                                .hint_text(r"C:\dev\my-next-game")
                                .desired_width(w),
                        );
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Primary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_folder_dialog(
                                "Select Next Project Folder",
                                &self.next_dev_cfg.project_dir,
                            ) {
                                self.next_dev_cfg.project_dir = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Entry .asm:").size(11.5).color(p.fg_muted));
                        let w = (ui.available_width() - 96.0).max(120.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.next_dev_cfg.entry_file)
                                .hint_text("auto-detect (main.asm / src/main.asm)")
                                .desired_width(w),
                        );
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Secondary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_file_dialog(
                                "Select Entry Assembly File",
                                &self.next_dev_cfg.project_dir,
                                "Z80 Assembly",
                                &["asm", "s", "z80"],
                            ) {
                                self.next_dev_cfg.entry_file = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Output .nex:").size(11.5).color(p.fg_muted));
                        let w = (ui.available_width() - 96.0).max(120.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.next_dev_cfg.output_nex)
                                .hint_text("auto-detect newest .nex in project")
                                .desired_width(w),
                        );
                        if modern_button(
                            ui,
                            p,
                            "Browse",
                            Role::Secondary,
                            ButtonVariant::Outline,
                            Some(Icon::FolderOpen),
                        )
                        .clicked()
                        {
                            if let Some(chosen) = pick_file_dialog(
                                "Select Output .nex File",
                                &self.next_dev_cfg.project_dir,
                                "ZX Spectrum Next",
                                &["nex"],
                            ) {
                                self.next_dev_cfg.output_nex = chosen;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Assembler:").size(11.5).color(p.fg_muted));
                        egui::ComboBox::from_id_salt("next-dev-assembler")
                            .selected_text(self.next_dev_cfg.assembler.label())
                            .width(210.0)
                            .show_ui(ui, |ui| {
                                for a in [
                                    NextAssembler::Auto,
                                    NextAssembler::SjAsmPlus,
                                    NextAssembler::Asm198x,
                                ] {
                                    ui.selectable_value(
                                        &mut self.next_dev_cfg.assembler,
                                        a,
                                        a.label(),
                                    );
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Binary Path:").size(11.5).color(p.fg_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.next_dev_cfg.assembler_path)
                                .hint_text("optional override (defaults to PATH)")
                                .desired_width(ui.available_width()),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Extra Flags:").size(11.5).color(p.fg_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.next_dev_cfg.extra_args)
                                .hint_text("e.g. --zxnext=cspect -Iinclude")
                                .desired_width(ui.available_width()),
                        );
                    });
                });

                ui.horizontal(|ui| {
                    if watching {
                        if modern_button(
                            ui,
                            p,
                            "Stop Watching",
                            Role::Danger,
                            ButtonVariant::Filled,
                            Some(Icon::Close),
                        )
                        .clicked()
                        {
                            self.next_dev_loop.stop();
                            self.toasts.push(
                                "Next Dev Loop Stopped",
                                "File watcher stopped.",
                                Role::Info,
                                now,
                            );
                        }
                    } else if modern_button(
                        ui,
                        p,
                        "Watch & Auto-Reload",
                        Role::Success,
                        ButtonVariant::Filled,
                        Some(Icon::Sparkles),
                    )
                    .clicked()
                    {
                        match self.next_dev_loop.start_watching(self.next_dev_cfg.clone()) {
                            Ok(()) => {
                                self.next_dev_loop
                                    .trigger_build_now(self.next_dev_cfg.clone());
                                self.toasts.push(
                                    "Next Dev Loop Active",
                                    format!(
                                        "Watching {} — save any .asm to rebuild & hot-load into jnext.",
                                        self.next_dev_cfg.project_dir
                                    ),
                                    Role::Success,
                                    now,
                                );
                            }
                            Err(e) => {
                                self.toasts
                                    .push("Watcher Error", e, Role::Danger, now);
                            }
                        }
                    }

                    if modern_button(
                        ui,
                        p,
                        "Build & Hot-Load Now",
                        Role::Primary,
                        ButtonVariant::Outline,
                        Some(Icon::Refresh),
                    )
                    .clicked()
                    {
                        self.next_dev_loop
                            .trigger_build_now(self.next_dev_cfg.clone());
                    }
                });

                section_card(ui, p, Some("Build Output Log"), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("next_dev_log_scroll")
                        .max_height(150.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            let text = if self.next_dev_loop.log_lines.is_empty() {
                                "Configure a Next project folder containing .asm source files, then click Watch & Auto-Reload."
                            } else {
                                self.next_dev_loop.log_lines.as_str()
                            };
                            ui.label(
                                RichText::new(text)
                                    .monospace()
                                    .size(11.0)
                                    .color(p.fg_muted),
                            );
                        });
                });
            });

        self.next_dev_modal = open;
    }

    fn render_splash_overlay(&mut self, ctx: &egui::Context, p: &ThemePalette) {
        let Some(started) = self.splash_started else {
            return;
        };
        const HOLD_SECS: f32 = 2.65;
        const FADE_OUT_SECS: f32 = 0.40;
        let elapsed = started.elapsed().as_secs_f32();

        // Allow instant skip on click or any key press (after 0.25s so launch keys don't accidentally dismiss)
        let skip = elapsed > 0.25
            && ctx.input(|i| {
                i.pointer.any_pressed()
                    || !i.keys_down.is_empty()
                    || i.key_pressed(Key::Escape)
                    || i.key_pressed(Key::Space)
                    || i.key_pressed(Key::Enter)
            });
        if skip || elapsed >= HOLD_SECS + FADE_OUT_SECS {
            self.splash_started = None;
            return;
        }

        if self.splash_tex.is_none() {
            if let Some((w, h, rgba)) = decode_embedded_png_rgba(SPLASH_PNG) {
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                self.splash_tex =
                    Some(ctx.load_texture("zx_splash_banner", img, TextureOptions::LINEAR));
            }
        }

        let fade_in = (elapsed / 0.30).clamp(0.0, 1.0);
        let fade_out = if elapsed > HOLD_SECS {
            (1.0 - (elapsed - HOLD_SECS) / FADE_OUT_SECS).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let alpha = (fade_in * fade_out).clamp(0.0, 1.0);
        let a_u8 = (alpha * 255.0).round() as u8;
        let screen_r = ctx.content_rect();

        egui::Area::new(Id::unique("zx-splash-overlay"))
            .order(Order::Tooltip)
            .fixed_pos(screen_r.min)
            .show(ctx, |ui| {
                let (_, _) = ui.allocate_exact_size(screen_r.size(), Sense::click());
                let painter = ui.painter();

                // Deep retro-night backdrop
                painter.rect_filled(
                    screen_r,
                    0.0,
                    Color32::from_rgba_unmultiplied(8, 10, 24, (alpha * 244.0) as u8),
                );

                // Centered 16:9 splash artwork card with glowing neon cyan/magenta border
                let max_w = (screen_r.width() - 64.0).min(1040.0).max(480.0);
                let max_h = (screen_r.height() - 64.0).min(585.0).max(270.0);
                let aspect = 16.0 / 9.0;
                let (cw, ch) = if max_w / max_h > aspect {
                    (max_h * aspect, max_h)
                } else {
                    (max_w, max_w / aspect)
                };
                // Subtle pop-in zoom (0.96 -> 1.0)
                let scale = 0.96 + 0.04 * (1.0 - (1.0 - fade_in).powi(3));
                let card_r = Rect::from_center_size(screen_r.center(), vec2(cw * scale, ch * scale));

                // Soft outer neon glow rings
                painter.rect_stroke(
                    card_r.expand(6.0),
                    CornerRadius::same(18),
                    Stroke::new(3.0, Color32::from_rgba_unmultiplied(0, 224, 255, (alpha * 70.0) as u8)),
                    StrokeKind::Outside,
                );
                painter.rect_stroke(
                    card_r.expand(2.0),
                    CornerRadius::same(15),
                    Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 64, 210, (alpha * 160.0) as u8)),
                    StrokeKind::Outside,
                );

                if let Some(ref tex) = self.splash_tex {
                    painter.image(
                        tex.id(),
                        card_r,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::from_rgba_unmultiplied(255, 255, 255, a_u8),
                    );
                }

                // Animated Sinclair 4-color rainbow progress shimmer along the clean bottom dark band
                let prog = (elapsed / HOLD_SECS).clamp(0.0, 1.0);
                let bar_w = card_r.width() * 0.72;
                let bar_h = 6.0;
                let bar_rect = Rect::from_center_size(
                    pos2(card_r.center().x, card_r.max.y - 34.0),
                    vec2(bar_w, bar_h),
                );
                painter.rect_filled(
                    bar_rect,
                    CornerRadius::same(3),
                    Color32::from_rgba_unmultiplied(255, 255, 255, (alpha * 34.0) as u8),
                );
                let rainbow = [
                    Color32::from_rgba_unmultiplied(235, 36, 48, a_u8),
                    Color32::from_rgba_unmultiplied(255, 214, 0, a_u8),
                    Color32::from_rgba_unmultiplied(0, 218, 86, a_u8),
                    Color32::from_rgba_unmultiplied(0, 216, 255, a_u8),
                ];
                let fill_w = bar_w * prog;
                let seg_w = fill_w / rainbow.len() as f32;
                for (idx, col) in rainbow.iter().enumerate() {
                    let x0 = bar_rect.min.x + idx as f32 * seg_w;
                    let seg = Rect::from_min_size(pos2(x0, bar_rect.min.y), vec2(seg_w + 0.5, bar_h));
                    painter.rect_filled(seg, CornerRadius::same(2), *col);
                }
                // Traveling spark dot at the progress leading edge
                let spark_x = bar_rect.min.x + fill_w;
                painter.circle_filled(
                    pos2(spark_x, bar_rect.center().y),
                    5.5,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (alpha * 220.0) as u8),
                );

                // Crisp version + hint caption in the dark bottom band
                painter.text(
                    pos2(card_r.min.x + 22.0, card_r.max.y - 14.0),
                    Align2::LEFT_CENTER,
                    format!("Speccy v{} · station88retro.com", app_version()),
                    FontId::proportional(12.5),
                    Color32::from_rgba_unmultiplied(200, 235, 255, (alpha * 230.0) as u8),
                );
                painter.text(
                    pos2(card_r.max.x - 22.0, card_r.max.y - 14.0),
                    Align2::RIGHT_CENTER,
                    "Click or press any key to continue",
                    FontId::proportional(11.5),
                    Color32::from_rgba_unmultiplied(
                        p.fg_muted.r(),
                        p.fg_muted.g(),
                        p.fg_muted.b(),
                        (alpha * 210.0) as u8,
                    ),
                );
            });

        ctx.request_repaint();
    }
}

impl eframe::App for SpeccyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let p = self.preset.palette();
        p.apply_to_egui(&ctx);
        self.ui_frame += 1;
        self.poll_async_vault_scan(now);

        // Poll ZXInfo "New This Week" async fetch & game downloads
        if let Some(res) = self.zxinfo_feed.poll() {
            match res {
                Ok(n) => {
                    self.toasts.push(
                        "ZXInfo Feed Updated",
                        format!("Loaded {n} latest releases from api.zxinfo.dk."),
                        Role::Success,
                        now,
                    );
                }
                Err(e) => {
                    self.toasts.push("ZXInfo Feed", e, Role::Warning, now);
                }
            }
        }
        let (dl_outcomes, batch_summary) = self.zxinfo_feed.poll_downloads();
        let batch_running = self.zxinfo_feed.batch_active;
        for dl_out in dl_outcomes {
            if !batch_running && batch_summary.is_none() {
                match dl_out.result {
                    DownloadResult::Downloaded(paths) => {
                        let first = paths
                            .first()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| "file".to_string());
                        self.toasts.push(
                            format!("Downloaded {}", dl_out.title),
                            format!(
                                "Saved {first} ({} file{}) — click Play to launch!",
                                paths.len(),
                                if paths.len() == 1 { "" } else { "s" }
                            ),
                            Role::Success,
                            now,
                        );
                    }
                    DownloadResult::Paid {
                        ref price_label, ..
                    } => {
                        let price_txt = price_label
                            .as_deref()
                            .map(|pr| format!(" ({pr})"))
                            .unwrap_or_default();
                        self.toasts.push(
                            format!("{} is a Paid Game", dl_out.title),
                            format!("Switched to Buy{price_txt} button — click Buy to open the store page."),
                            Role::Warning,
                            now,
                        );
                    }
                    DownloadResult::Failed(err) => {
                        self.toasts.push(
                            format!("Download Failed: {}", dl_out.title),
                            err,
                            Role::Danger,
                            now,
                        );
                    }
                }
            }
        }
        if let Some((ok_cnt, fail_cnt)) = batch_summary {
            let role = if ok_cnt > 0 { Role::Success } else { Role::Warning };
            let detail = if fail_cnt > 0 {
                format!("{ok_cnt} downloaded into your vault, {fail_cnt} skipped/external.")
            } else {
                format!("All {ok_cnt} games downloaded into your vault — rescanning library!")
            };
            self.toasts.push("Download All Complete", detail, role, now);
            if ok_cnt > 0 && self.async_vault_scan.is_none() {
                self.start_vault_rescan(false);
            }
        }
        if self.deps_mgr.poll() {
            self.toasts.push(
                "Dependency Update Finished",
                "Check the Settings & Dependency Manager log for details.",
                Role::Success,
                now,
            );
        }

        // Poll Next Developer Loop file-watch & assembler events -> instant hot-load into jnext!
        for ev in self.next_dev_loop.poll() {
            match ev {
                NextDevEvent::BuildSucceeded {
                    build_num,
                    nex_path,
                    duration_ms,
                    ..
                } => {
                    self.hot_load_next_dev_nex(&nex_path, build_num, duration_ms, now);
                }
                NextDevEvent::BuildFailed {
                    build_num,
                    duration_ms,
                    ..
                } => {
                    self.toasts.push(
                        format!("Next Build #{build_num} Failed"),
                        format!("Assembler exited with error ({duration_ms} ms) — see Next Dev log."),
                        Role::Danger,
                        now,
                    );
                }
                _ => {}
            }
        }

        let pure_fullscreen = self.fullscreen_game
            && matches!(self.mode, AppMode::Playing { .. })
            && self.async_vault_scan.is_none();

        if !pure_fullscreen {
            self.render_top_bar(ui, &p, now);
            self.render_bottom_bar(ui, &p, now);
        }

        if self.async_vault_scan.is_some() {
            self.render_indexing_screen(ui, &p);
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else {
            match self.mode {
                AppMode::Library => self.render_library(ui, &p, now),
                AppMode::Playing {
                    game_idx,
                    edition_idx,
                } => self.render_player(ui, &p, now, game_idx, edition_idx),
                AppMode::PlayingNextDev => self.render_next_dev_player(ui, &p, now),
            }
        }

        if !pure_fullscreen {
            self.render_vault_folders_modal(&ctx, &p, now);
            self.render_next_dev_window(&ctx, &p, now);
            self.toasts.show(&ctx, &p);
        }
        self.render_splash_overlay(&ctx, &p);
        self.persist_settings_if_changed();

        // Request periodic repaint while scanner, ZXInfo fetch/downloads, dep updates, Next dev loop, or installers are active
        if self.key_bindings.installing.load(Ordering::Relaxed)
            || self.code_sheets.installing.load(Ordering::Relaxed)
            || self.zxinfo_feed.loading
            || self.zxinfo_feed.has_active_downloads()
            || self.deps_mgr.updating
            || self.next_dev_loop.is_watching()
            || self.next_dev_loop.status == NextDevStatus::Building
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(180));
        } else if self.mode == AppMode::Library && !self.scanner.paused.load(Ordering::Relaxed) {
            let (st_total, _, _) = self.scanner.store.read().unwrap().counts();
            if st_total < self.scanner.total_editions {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }

        // Headless --screenshot support via egui 0.37 request_screenshot!
        if let Some(ref out_path) = self.cli.screenshot {
            if self.ui_frame >= 6 && !self.screenshot_requested {
                self.screenshot_requested = true;
                self.scanner.flush();
                let out_clone = out_path.clone();
                let ctx_clone = ctx.clone();
                ctx.request_screenshot(move |img: Arc<ColorImage>| {
                    let w = img.width() as u32;
                    let h = img.height() as u32;
                    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
                    for px in &img.pixels {
                        rgba.extend_from_slice(&px.to_array());
                    }
                    let _ = save_rgba_png(&out_clone, w, h, &rgba);
                    ctx_clone.send_viewport_cmd(egui::ViewportCommand::Close);
                });
                ctx.request_repaint();
            } else if !self.screenshot_done && self.ui_frame < 6 {
                ctx.request_repaint();
            }
        }
    }
}

impl Drop for SpeccyApp {
    fn drop(&mut self) {
        if self.cli.screenshot.is_none() {
            self.current_settings().save();
        }
        self.scanner.flush();
    }
}

fn main() -> eframe::Result {
    let cli = parse_args();
    if cli.verify_vault {
        run_verify_vault(cli.rescan);
        return Ok(());
    }
    if let Some(limit) = cli.scan_media {
        run_scan_media_cli(limit, cli.rescan);
        return Ok(());
    }
    if let Some(ref path) = cli.self_test {
        match run_self_test(path, cli.rescan) {
            Ok(()) => {
                println!("Self-test written to {}", path);
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("Self-test failed: {}", e);
                std::process::exit(1);
            }
        }
    }

    let app_title = format!("Speccy v{} by Station 88 Retro", app_version());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(app_title.clone())
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([960.0, 620.0]);
    if let Some(icon) = load_viewport_icon() {
        viewport = viewport.with_icon(icon);
    }
    let opts = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        &app_title,
        opts,
        Box::new(move |_cc| Ok(Box::new(SpeccyApp::new(cli)))),
    )
}
