//! "New This Week" library feed powered by the ZXInfo API (`https://api.zxinfo.dk/v5`).
//!
//! Fetches recent ZX Spectrum software releases (`mode=full`) via `reqwest` + `serde_json`,
//! caches results atomically to `media_cache/zxinfo_new_this_week.json`, exposes detailed
//! platform metadata, builds direct Spectrum Computing entry links, and supports one-click
//! game downloads (including automatic `.zip` extraction into the user's vault folders).

use crate::media::resolve_media_dir;
use crate::spectrum::MachineModel;
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ZXINFO_API_URL: &str =
    "https://api.zxinfo.dk/v5/search/*?size=60&offset=0&mode=full&sort=date_desc&contenttype=SOFTWARE";
const CACHE_VERSION: u32 = 4;
const CACHE_TTL_SECS: u64 = 6 * 3600;

/// Downloadable release file discovered in ZXInfo / ZXDB metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZxInfoDownload {
    /// Archive path from ZXDB (e.g. `/zxdb/sinclair/entries/0046550/ClockworkPip.tap.zip`).
    pub path: String,
    pub file_name: String,
    /// Short format tag (`TAP`, `TZX`, `Z80`, `SNA`, `SZX`, `NEX`, `ZIP`, etc.).
    pub format_tag: String,
    pub format_label: String,
    pub download_url: String,
    pub mirror_url: String,
    pub size_bytes: Option<u64>,
    pub playable_in_speccy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZxInfoRelease {
    /// Raw ZXDB ID (e.g. `"0046559"`).
    pub id: String,
    /// Numeric Spectrum Computing entry ID (e.g. `"46559"`).
    pub numeric_id: String,
    pub title: String,
    pub release_year: Option<u32>,
    pub release_month: Option<u32>,
    pub release_day: Option<u32>,
    pub release_date_label: String,
    /// Raw machineType from ZXDB (e.g. `"ZX-Spectrum 48K/128K"`, `"Timex TC2048"`, `"ZX-Spectrum Next"`).
    pub machine_type: String,
    /// Human-readable platform summary (e.g. `"ZX Spectrum 48K / 128K"`, `"Timex TC2048 (Hi-Res/Hi-Col)"`).
    #[serde(default)]
    pub platform_label: String,
    /// Compact platform badge (`"48K"`, `"128K"`, `"48K/128K"`, `"TC2048"`, `"Next"`, `"ZX81"`, etc.).
    #[serde(default)]
    pub platform_badge: String,
    /// Whether Speccy's built-in emulators (48K / 128K / TC2048 / Next) can run this platform natively.
    #[serde(default)]
    pub speccy_supported: bool,
    /// Preferred Speccy machine model for launching downloaded files.
    #[serde(default)]
    pub target_model: Option<MachineModel>,
    pub genre: String,
    pub publisher: String,
    pub authors: Vec<String>,
    pub availability: String,
    pub spectrum_computing_url: String,
    pub zxinfo_url: String,
    pub screen_url: Option<String>,
    /// Direct downloadable tape/snapshot/Next files from ZXDB (sorted with directly playable formats first).
    #[serde(default)]
    pub downloads: Vec<ZxInfoDownload>,
    /// External official/store download link from ZXDB `relatedLinks` (e.g. Itch.io, GitHub, author site).
    #[serde(default)]
    pub external_download_url: Option<String>,
    /// Friendly site label for `external_download_url` (e.g. `"Itch.io"`, `"GitHub"`).
    #[serde(default)]
    pub external_download_site: Option<String>,
    /// Formatted retail/store price from ZXDB when paid (e.g. `"US$4.9"`).
    #[serde(default)]
    pub price_label: Option<String>,
    /// True when ZXDB lists a non-zero price (paid release).
    #[serde(default)]
    pub is_paid: bool,
}

impl ZxInfoRelease {
    pub fn date_tuple(&self) -> (u32, u32, u32) {
        (
            self.release_year.unwrap_or(0),
            self.release_month.unwrap_or(0),
            self.release_day.unwrap_or(0),
        )
    }

    pub fn approx_day_ordinal(&self) -> Option<i64> {
        let y = self.release_year? as i64;
        let m = self.release_month.unwrap_or(1).clamp(1, 12) as i64;
        let d = self.release_day.unwrap_or(1).clamp(1, 31) as i64;
        Some(days_from_civil(y, m, d))
    }

    pub fn primary_download(&self) -> Option<&ZxInfoDownload> {
        self.downloads
            .iter()
            .find(|d| d.playable_in_speccy)
            .or_else(|| self.downloads.first())
    }

    /// True if this release has a free itch.io page from which Speccy can download directly.
    pub fn is_free_itch_downloadable(&self) -> bool {
        if self.is_paid {
            return false;
        }
        self.external_download_url
            .as_deref()
            .map_or(false, |u| u.to_ascii_lowercase().contains("itch.io"))
    }

    /// True if Speccy can download this title directly (either from ZXDB/Spectrum Computing or free Itch.io).
    pub fn can_direct_download(&self) -> bool {
        self.primary_download().is_some() || self.is_free_itch_downloadable()
    }
}

/// Classifies a ZXDB `machineType` string into `(platform_label, platform_badge, speccy_supported, target_model)`.
pub fn classify_platform(machine_type: &str) -> (String, String, bool, Option<MachineModel>) {
    let raw = machine_type.trim();
    let lower = raw.to_ascii_lowercase();

    if lower.contains("next") {
        (
            "ZX Spectrum Next (TBBlue)".to_string(),
            "Next".to_string(),
            true,
            Some(MachineModel::SpectrumNext),
        )
    } else if lower.contains("tc2048")
        || lower.contains("tc-2048")
        || lower.contains("ts2068")
        || lower.contains("tc2068")
        || lower.contains("timex")
    {
        (
            format!("Timex {} (Hi-Res / Hi-Colour)", if lower.contains("2068") { "TS/TC2068" } else { "TC2048" }),
            "TC2048".to_string(),
            true,
            Some(MachineModel::TimexTc2048),
        )
    } else if lower.contains("48k/128k") || (lower.contains("48") && lower.contains("128")) {
        (
            "ZX Spectrum 48K / 128K".to_string(),
            "48K/128K".to_string(),
            true,
            Some(MachineModel::Spectrum128k),
        )
    } else if lower.contains("128") || lower.contains("+2") || lower.contains("+3") || lower.contains("pentagon") {
        let clean = raw.replace("ZX-Spectrum", "ZX Spectrum");
        (
            if clean.is_empty() { "ZX Spectrum 128K".to_string() } else { clean },
            "128K".to_string(),
            true,
            Some(MachineModel::Spectrum128k),
        )
    } else if lower.contains("16k/48k") || lower.contains("48k") {
        (
            "ZX Spectrum 48K".to_string(),
            "48K".to_string(),
            true,
            Some(MachineModel::Spectrum48k),
        )
    } else if lower.contains("16k") && lower.contains("spectrum") {
        (
            "ZX Spectrum 16K (48K compat)".to_string(),
            "16K/48K".to_string(),
            true,
            Some(MachineModel::Spectrum48k),
        )
    } else if lower.contains("zx81") {
        (
            raw.to_string(),
            "ZX81".to_string(),
            false,
            None,
        )
    } else if lower.contains("zx80") {
        (
            "Sinclair ZX80".to_string(),
            "ZX80".to_string(),
            false,
            None,
        )
    } else if lower.contains("spectrum") {
        (
            raw.replace("ZX-Spectrum", "ZX Spectrum"),
            "Spectrum".to_string(),
            true,
            Some(MachineModel::Spectrum48k),
        )
    } else {
        let lbl = if raw.is_empty() { "ZX Spectrum" } else { raw };
        (lbl.to_string(), "Other".to_string(), false, None)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZxInfoFeedCache {
    pub version: u32,
    pub fetched_at_unix: u64,
    pub items: Vec<ZxInfoRelease>,
}

impl Default for ZxInfoFeedCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            fetched_at_unix: 0,
            items: Vec::new(),
        }
    }
}

impl ZxInfoFeedCache {
    pub fn cache_path() -> PathBuf {
        resolve_media_dir().join("zxinfo_new_this_week.json")
    }

    pub fn load_from_disk() -> Option<Self> {
        let text = fs::read_to_string(Self::cache_path()).ok()?;
        let parsed: Self = serde_json::from_str(&text).ok()?;
        if parsed.version == CACHE_VERSION {
            Some(parsed)
        } else {
            None
        }
    }

    pub fn save_to_disk(&self) {
        let path = Self::cache_path();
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

    pub fn is_stale(&self) -> bool {
        if self.items.is_empty() || self.fetched_at_unix == 0 {
            return true;
        }
        unix_now().saturating_sub(self.fetched_at_unix) >= CACHE_TTL_SECS
    }

    pub fn this_week_items(&self) -> Vec<&ZxInfoRelease> {
        let newest_ord = self
            .items
            .iter()
            .filter_map(|i| i.approx_day_ordinal())
            .max();
        match newest_ord {
            Some(max_day) => {
                let cutoff = max_day - 7;
                let week: Vec<&ZxInfoRelease> = self
                    .items
                    .iter()
                    .filter(|i| i.approx_day_ordinal().map_or(false, |d| d >= cutoff))
                    .collect();
                if week.is_empty() {
                    self.items.iter().take(15).collect()
                } else {
                    week
                }
            }
            None => self.items.iter().take(15).collect(),
        }
    }
}

/// Download status for an individual ZXInfo entry.
#[derive(Debug, Clone)]
pub enum DownloadStatus {
    Downloading,
    Done { saved_paths: Vec<PathBuf> },
    /// Discovered at download time that the release is a paid game on itch.io / store.
    Paid {
        price_label: Option<String>,
        buy_url: String,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum DownloadResult {
    Downloaded(Vec<PathBuf>),
    Paid {
        price_label: Option<String>,
        buy_url: String,
    },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct DownloadOutcome {
    pub entry_id: String,
    pub title: String,
    pub result: DownloadResult,
}

/// Non-blocking state manager for the "New This Week" tab + background single & batch downloader.
pub struct ZxInfoFeedState {
    pub cache: ZxInfoFeedCache,
    pub loading: bool,
    pub last_error: Option<String>,
    pub show_all_latest: bool,
    pub platform_filter: usize, // 0=All, 1=Playable, 2=48K, 3=128K, 4=TC2048, 5=Next, 6=Downloadable
    pub downloads: HashMap<String, DownloadStatus>,
    pub batch_active: bool,
    pub batch_total: usize,
    pub batch_done: usize,
    pub batch_succeeded: usize,
    pub batch_failed: usize,
    rx: Option<mpsc::Receiver<Result<ZxInfoFeedCache, String>>>,
    dl_tx: mpsc::Sender<DownloadOutcome>,
    dl_rx: mpsc::Receiver<DownloadOutcome>,
    batch_queue: std::collections::VecDeque<(ZxInfoRelease, String, String)>,
}

impl ZxInfoFeedState {
    pub fn new() -> Self {
        let cache = ZxInfoFeedCache::load_from_disk().unwrap_or_default();
        let (dl_tx, dl_rx) = mpsc::channel();
        Self {
            cache,
            loading: false,
            last_error: None,
            show_all_latest: false,
            platform_filter: 0,
            downloads: HashMap::new(),
            batch_active: false,
            batch_total: 0,
            batch_done: 0,
            batch_succeeded: 0,
            batch_failed: 0,
            rx: None,
            dl_tx,
            dl_rx,
            batch_queue: std::collections::VecDeque::new(),
        }
    }

    pub fn has_active_downloads(&self) -> bool {
        self.batch_active
            || self
                .downloads
                .values()
                .any(|s| matches!(s, DownloadStatus::Downloading))
    }

    pub fn trigger_refresh(&mut self) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.last_error = None;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let res = fetch_zxinfo_latest();
            if let Ok(ref cache) = res {
                cache.save_to_disk();
            }
            let _ = tx.send(res);
        });
    }

    /// Starts a background download of a ZXInfo release (either from ZXDB/Spectrum Computing or free Itch.io).
    pub fn start_download_release(
        &mut self,
        release: &ZxInfoRelease,
        tzx_vault_root: &str,
        next_vault_root: &str,
    ) {
        if matches!(
            self.downloads.get(&release.id),
            Some(DownloadStatus::Downloading)
        ) {
            return;
        }
        self.downloads
            .insert(release.id.clone(), DownloadStatus::Downloading);
        let rel_clone = release.clone();
        let tzx_root = tzx_vault_root.to_string();
        let next_root = next_vault_root.to_string();
        let tx = self.dl_tx.clone();
        std::thread::spawn(move || {
            let res = download_release_any(&rel_clone, &tzx_root, &next_root);
            let _ = tx.send(DownloadOutcome {
                entry_id: rel_clone.id,
                title: rel_clone.title,
                result: res,
            });
        });
    }

    /// Queues a batch of downloadable releases and downloads them sequentially (respectful to servers).
    pub fn start_download_all(
        &mut self,
        releases: Vec<ZxInfoRelease>,
        tzx_vault_root: &str,
        next_vault_root: &str,
    ) -> usize {
        let mut added = 0usize;
        for rel in releases {
            if !rel.can_direct_download() {
                continue;
            }
            if matches!(
                self.downloads.get(&rel.id),
                Some(
                    DownloadStatus::Downloading
                        | DownloadStatus::Done { .. }
                        | DownloadStatus::Paid { .. }
                )
            ) {
                continue;
            }
            if self.batch_queue.iter().any(|(r, _, _)| r.id == rel.id) {
                continue;
            }
            self.batch_queue.push_back((
                rel,
                tzx_vault_root.to_string(),
                next_vault_root.to_string(),
            ));
            added += 1;
        }
        if added > 0 {
            if !self.batch_active {
                self.batch_active = true;
                self.batch_total = added;
                self.batch_done = 0;
                self.batch_succeeded = 0;
                self.batch_failed = 0;
                self.pump_batch_queue();
            } else {
                self.batch_total += added;
            }
        }
        added
    }

    fn pump_batch_queue(&mut self) {
        let in_flight = self
            .downloads
            .values()
            .filter(|s| matches!(s, DownloadStatus::Downloading))
            .count();
        if in_flight >= 2 {
            return;
        }
        while let Some((rel, tzx_root, next_root)) = self.batch_queue.pop_front() {
            if matches!(
                self.downloads.get(&rel.id),
                Some(DownloadStatus::Downloading | DownloadStatus::Done { .. })
            ) {
                self.batch_done += 1;
                continue;
            }
            self.start_download_release(&rel, &tzx_root, &next_root);
            let cur = self
                .downloads
                .values()
                .filter(|s| matches!(s, DownloadStatus::Downloading))
                .count();
            if cur >= 2 {
                break;
            }
        }
    }

    pub fn poll(&mut self) -> Option<Result<usize, String>> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(Ok(new_cache)) => {
                let count = new_cache.items.len();
                self.cache = new_cache;
                self.loading = false;
                self.last_error = None;
                self.rx = None;
                Some(Ok(count))
            }
            Ok(Err(err)) => {
                self.loading = false;
                self.last_error = Some(err.clone());
                self.rx = None;
                Some(Err(err))
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.loading = false;
                self.rx = None;
                None
            }
        }
    }

    /// Polls finished downloads and pumps the batch queue; returns `(outcomes, batch_just_finished_summary)`.
    pub fn poll_downloads(&mut self) -> (Vec<DownloadOutcome>, Option<(usize, usize)>) {
        let mut done = Vec::new();
        let mut cache_dirty = false;
        while let Ok(out) = self.dl_rx.try_recv() {
            match &out.result {
                DownloadResult::Downloaded(paths) => {
                    self.downloads.insert(
                        out.entry_id.clone(),
                        DownloadStatus::Done {
                            saved_paths: paths.clone(),
                        },
                    );
                    if self.batch_active {
                        self.batch_done += 1;
                        self.batch_succeeded += 1;
                    }
                }
                DownloadResult::Paid {
                    price_label,
                    buy_url,
                } => {
                    self.downloads.insert(
                        out.entry_id.clone(),
                        DownloadStatus::Paid {
                            price_label: price_label.clone(),
                            buy_url: buy_url.clone(),
                        },
                    );
                    // Persist paid status into the cached release so the card immediately becomes a Buy button!
                    if let Some(item) = self.cache.items.iter_mut().find(|i| i.id == out.entry_id) {
                        item.is_paid = true;
                        if price_label.is_some() {
                            item.price_label = price_label.clone();
                        }
                        if item.external_download_url.is_none() {
                            item.external_download_url = Some(buy_url.clone());
                        }
                        cache_dirty = true;
                    }
                    if self.batch_active {
                        self.batch_done += 1;
                        self.batch_failed += 1;
                    }
                }
                DownloadResult::Failed(e) => {
                    self.downloads
                        .insert(out.entry_id.clone(), DownloadStatus::Failed(e.clone()));
                    if self.batch_active {
                        self.batch_done += 1;
                        self.batch_failed += 1;
                    }
                }
            }
            done.push(out);
        }
        if cache_dirty {
            self.cache.save_to_disk();
        }
        let mut batch_summary = None;
        if self.batch_active {
            if !self.batch_queue.is_empty() {
                self.pump_batch_queue();
            } else if !self
                .downloads
                .values()
                .any(|s| matches!(s, DownloadStatus::Downloading))
            {
                self.batch_active = false;
                batch_summary = Some((self.batch_succeeded, self.batch_failed));
            }
        }
        (done, batch_summary)
    }
}

fn dest_root_for_release(
    release: &ZxInfoRelease,
    hint_name: &str,
    tzx_vault_root: &str,
    next_vault_root: &str,
) -> PathBuf {
    let is_next = release.target_model == Some(MachineModel::SpectrumNext)
        || hint_name.to_ascii_lowercase().contains(".nex");
    if is_next && !next_vault_root.trim().is_empty() {
        PathBuf::from(next_vault_root.trim())
    } else if !tzx_vault_root.trim().is_empty() {
        PathBuf::from(tzx_vault_root.trim()).join("Downloads")
    } else {
        resolve_media_dir().join("downloads")
    }
}

/// Downloads a release from ZXDB/Spectrum Computing OR directly from a free Itch.io game page.
pub fn download_release_any(
    release: &ZxInfoRelease,
    tzx_vault_root: &str,
    next_vault_root: &str,
) -> DownloadResult {
    if let Some(dl) = release.primary_download() {
        let dest_root =
            dest_root_for_release(release, &dl.file_name, tzx_vault_root, next_vault_root);
        return match download_and_extract_release(dl, &release.title, &dest_root) {
            Ok(paths) => DownloadResult::Downloaded(paths),
            Err(e) => DownloadResult::Failed(e),
        };
    }
    if release.is_free_itch_downloadable() {
        if let Some(ref itch_url) = release.external_download_url {
            let dest_root =
                dest_root_for_release(release, "", tzx_vault_root, next_vault_root);
            return download_from_itch_io(itch_url, &release.title, &dest_root);
        }
    }
    DownloadResult::Failed("No direct free download available for this release".to_string())
}

/// Downloads free game files directly from a public itch.io game page using itch.io's
/// standard free-download endpoint (`POST /download_url` -> `GET /download/...` -> `POST /file/<id>`).
/// Paid games (`actual_price > 0` or purchase-gated) are never bypassed and cleanly return
/// `DownloadResult::Paid` so the UI immediately switches the button to a **Buy** button.
pub fn download_from_itch_io(
    itch_url: &str,
    title: &str,
    dest_root: &Path,
) -> DownloadResult {
    let client = match reqwest::blocking::Client::builder()
        .cookie_store(true)
        .timeout(Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Speccy/1.0")
        .build()
    {
        Ok(c) => c,
        Err(e) => return DownloadResult::Failed(format!("HTTP client error: {e}")),
    };

    let page_url = itch_url.trim().trim_end_matches('/');
    let resp = match client.get(page_url).send() {
        Ok(r) => r,
        Err(e) => return DownloadResult::Failed(format!("Could not reach itch.io: {e}")),
    };
    if !resp.status().is_success() {
        return DownloadResult::Failed(format!("itch.io returned HTTP {}", resp.status()));
    }
    let final_page_url = resp.url().to_string();
    let base_url = final_page_url.trim_end_matches('/').to_string();
    let html = match resp.text() {
        Ok(h) => h,
        Err(e) => return DownloadResult::Failed(format!("Failed reading itch.io page: {e}")),
    };

    let display_price = extract_itch_display_price(&html);
    if let Some(price_cents) = extract_itch_actual_price(&html) {
        if price_cents > 0 {
            let label = display_price.or_else(|| Some(format!("${:.2}", price_cents as f64 / 100.0)));
            return DownloadResult::Paid {
                price_label: label,
                buy_url: final_page_url,
            };
        }
    }

    let Some(csrf1) = extract_itch_csrf(&html) else {
        if display_price.is_some() {
            return DownloadResult::Paid {
                price_label: display_price,
                buy_url: final_page_url,
            };
        }
        return DownloadResult::Failed("Could not find itch.io download session token".to_string());
    };
    let gen_url = extract_itch_generate_download_url(&html)
        .unwrap_or_else(|| format!("{base_url}/download_url"));

    // Step 1: Request the free download page URL
    let step1 = match client
        .post(&gen_url)
        .header("X-Requested-With", "XMLHttpRequest")
        .header("Referer", &final_page_url)
        .form(&[("csrf_token", csrf1.as_str())])
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            return DownloadResult::Failed(format!("itch.io download_url request failed: {e}"))
        }
    };
    if !step1.status().is_success() {
        if display_price.is_some() || html.contains("buy_btn") {
            return DownloadResult::Paid {
                price_label: display_price,
                buy_url: final_page_url,
            };
        }
        return DownloadResult::Failed(format!(
            "itch.io download page unavailable (HTTP {})",
            step1.status()
        ));
    }
    let step1_json: serde_json::Value = match step1.json() {
        Ok(j) => j,
        Err(e) => return DownloadResult::Failed(format!("Invalid itch.io download_url JSON: {e}")),
    };
    let Some(dl_page_url) = step1_json
        .get("url")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
    else {
        // itch.io omits `url` (or returns `errors` / purchase redirect) when payment is required!
        return DownloadResult::Paid {
            price_label: display_price,
            buy_url: final_page_url,
        };
    };

    // Step 2: Fetch the download page to list all free uploads & fresh CSRF token
    let step2 = match client
        .get(&dl_page_url)
        .header("Referer", &final_page_url)
        .send()
    {
        Ok(r) => r,
        Err(e) => return DownloadResult::Failed(format!("Failed fetching itch.io download list: {e}")),
    };
    if !step2.status().is_success() {
        return DownloadResult::Failed(format!("itch.io download page HTTP {}", step2.status()));
    }
    let dl_html = match step2.text() {
        Ok(h) => h,
        Err(e) => return DownloadResult::Failed(format!("Failed reading itch.io download page: {e}")),
    };
    let csrf2 = extract_itch_csrf(&dl_html).unwrap_or(csrf1);

    let mut uploads = extract_itch_uploads(&dl_html);
    if uploads.is_empty() {
        uploads = extract_itch_uploads(&html);
    }
    if uploads.is_empty() {
        // If itch.io redirected to a purchase/checkout page or displays a price, treat as Paid!
        let dl_price = display_price.or_else(|| extract_itch_display_price(&dl_html));
        if dl_price.is_some()
            || dl_html.contains("purchase_game")
            || dl_html.contains("buy_now_btn")
            || (html.contains("buy_btn") && !html.contains("download_btn"))
        {
            return DownloadResult::Paid {
                price_label: dl_price,
                buy_url: final_page_url,
            };
        }
        return DownloadResult::Failed(
            "No downloadable files found on this itch.io page".to_string(),
        );
    }

    // Rank uploads: playable Spectrum files (.nex, .tzx, .tap, .szx, .z80, .sna) first, then .zip archives, skipping docs/images!
    uploads.sort_by_key(|(_, fname)| itch_upload_priority(fname));
    let chosen: Vec<(String, String)> = {
        let primary: Vec<(String, String)> = uploads
            .iter()
            .filter(|(_, fname)| itch_upload_priority(fname) < 50)
            .cloned()
            .collect();
        if !primary.is_empty() {
            vec![primary[0].clone()]
        } else {
            vec![uploads[0].clone()]
        }
    };

    let mut all_saved = Vec::new();
    for (upload_id, fname) in chosen {
        let file_endpoint = format!("{base_url}/file/{upload_id}?source=game_download");
        let step3 = match client
            .post(&file_endpoint)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Referer", &dl_page_url)
            .form(&[("csrf_token", csrf2.as_str())])
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                return DownloadResult::Failed(format!("itch.io file link request failed: {e}"))
            }
        };
        if !step3.status().is_success() {
            return DownloadResult::Failed(format!(
                "itch.io file link returned HTTP {}",
                step3.status()
            ));
        }
        let step3_json: serde_json::Value = match step3.json() {
            Ok(j) => j,
            Err(e) => return DownloadResult::Failed(format!("Invalid itch.io file JSON: {e}")),
        };
        let Some(signed_url) = step3_json.get("url").and_then(|v| v.as_str()) else {
            return DownloadResult::Paid {
                price_label: display_price,
                buy_url: final_page_url,
            };
        };

        let file_resp = match client.get(signed_url).send() {
            Ok(r) => r,
            Err(e) => return DownloadResult::Failed(format!("Failed downloading {fname}: {e}")),
        };
        if !file_resp.status().is_success() {
            return DownloadResult::Failed(format!(
                "Download of {fname} returned HTTP {}",
                file_resp.status()
            ));
        }
        let bytes = match file_resp.bytes() {
            Ok(b) => b.to_vec(),
            Err(e) => return DownloadResult::Failed(format!("Read error downloading {fname}: {e}")),
        };

        match save_or_extract_downloaded_bytes(&bytes, &fname, title, dest_root) {
            Ok(saved) => all_saved.extend(saved),
            Err(e) => return DownloadResult::Failed(e),
        }
    }

    if all_saved.is_empty() {
        return DownloadResult::Failed("No playable files saved from itch.io".to_string());
    }
    DownloadResult::Downloaded(all_saved)
}

fn itch_upload_priority(file_name: &str) -> u8 {
    let l = file_name.to_ascii_lowercase();
    if let Some(fmt) = crate::snapshot::MediaFormat::from_file_name(file_name) {
        if fmt == crate::snapshot::MediaFormat::Zip {
            // Prefer ZIPs that mention spectrum/next/tap/tzx over source/manual zips
            if l.contains("source") || l.contains("src") || l.contains("manual") {
                return 40;
            }
            return 25;
        }
        return fmt.priority();
    }
    if l.ends_with(".txt") || l.ends_with(".pdf") || l.ends_with(".md") || l.ends_with(".png") || l.ends_with(".jpg") {
        90
    } else {
        60
    }
}

pub(crate) fn extract_itch_actual_price(html: &str) -> Option<u64> {
    let marker = "\"actual_price\":";
    let idx = html.find(marker)?;
    let rest = &html[idx + marker.len()..];
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok()
}

/// Extracts the displayed price badge from itch.io HTML (e.g. `"$3.99"`, `"£1.99"`, `"€4.50"`).
pub(crate) fn extract_itch_display_price(html: &str) -> Option<String> {
    let mut search = html;
    while let Some(pos) = search.find("class=\"dollars") {
        let after = &search[pos + 14..];
        let Some(gt) = after.find('>') else { break };
        let inner = &after[gt + 1..];
        if let Some(lt) = inner.find('<') {
            let txt = html_unescape(inner[..lt].trim());
            // Strip trailing currency code like " USD" / " GBP" for compact button label
            let compact = txt
                .split_whitespace()
                .next()
                .unwrap_or(txt.as_str())
                .trim()
                .to_string();
            if !compact.is_empty() && compact.chars().any(|c| c.is_ascii_digit()) {
                return Some(compact);
            }
        }
        search = &after[gt..];
    }
    None
}

/// Safely slices `s[start..]` up to `max_bytes` without ever panicking inside a multi-byte UTF-8 char (e.g. `🇬🇧`).
fn safe_window(s: &str, start: usize, max_bytes: usize) -> &str {
    let mut end = start.saturating_add(max_bytes).min(s.len());
    while end > start && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[start..end]
}

pub(crate) fn extract_itch_csrf(html: &str) -> Option<String> {
    // Match `<input ... name="csrf_token" value="...">` or `<meta name="csrf_token" value="...">`
    let mut search = html;
    while let Some(pos) = search.find("csrf_token") {
        let after = &search[pos + "csrf_token".len()..];
        let window = safe_window(after, 0, 200);
        if let Some(vpos) = window.find("value=\"") {
            let val_start = &window[vpos + 7..];
            if let Some(vend) = val_start.find('"') {
                let tok = &val_start[..vend];
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
        search = after;
    }
    None
}

pub(crate) fn extract_itch_generate_download_url(html: &str) -> Option<String> {
    let marker = "\"generate_download_url\":\"";
    let idx = html.find(marker)?;
    let rest = &html[idx + marker.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].replace("\\/", "/"))
}

/// Extracts `(upload_id, filename)` pairs from itch.io's upload list HTML.
pub(crate) fn extract_itch_uploads(html: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let marker = "data-upload_id=\"";
    let mut search = html;
    while let Some(pos) = search.find(marker) {
        let after = &search[pos + marker.len()..];
        let Some(id_end) = after.find('"') else { break };
        let upload_id = &after[..id_end];
        if !upload_id.is_empty() && upload_id.chars().all(|c| c.is_ascii_digit()) {
            let chunk = safe_window(after, id_end, 800);
            // Find `<strong ... title="FILENAME"` inside this upload card
            let fname = if let Some(spos) = chunk.find("<strong") {
                let schunk = safe_window(chunk, spos, 250);
                if let Some(tpos) = schunk.find("title=\"") {
                    let tstart = &schunk[tpos + 7..];
                    tstart.find('"').map(|e| html_unescape(&tstart[..e]))
                } else if let Some(gt) = schunk.find('>') {
                    let inner = &schunk[gt + 1..];
                    inner.find('<').map(|e| html_unescape(inner[..e].trim()))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(name) = fname {
                if !name.is_empty() && seen.insert(upload_id.to_string()) {
                    out.push((upload_id.to_string(), name));
                }
            }
        }
        search = &after[id_end..];
    }
    out
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Downloads a ZXDB file (trying Spectrum Computing first, then ZXInfo media mirror)
/// and extracts playable Spectrum files if the download is a `.zip` archive.
pub fn download_and_extract_release(
    dl: &ZxInfoDownload,
    title: &str,
    dest_root: &Path,
) -> Result<Vec<PathBuf>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("Speccy-ZX-Emulator/1.0")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let bytes = fetch_bytes_with_fallback(&client, &dl.download_url, &dl.mirror_url)?;
    save_or_extract_downloaded_bytes(&bytes, &dl.file_name, title, dest_root)
}

fn save_or_extract_downloaded_bytes(
    bytes: &[u8],
    file_name: &str,
    title: &str,
    dest_root: &Path,
) -> Result<Vec<PathBuf>, String> {
    if bytes.is_empty() {
        return Err("Downloaded file was empty".to_string());
    }

    fs::create_dir_all(dest_root)
        .map_err(|e| format!("Could not create {}: {e}", dest_root.display()))?;

    let is_zip = file_name.to_ascii_lowercase().ends_with(".zip")
        || (bytes.len() >= 4 && &bytes[0..4] == b"PK\x03\x04");

    if is_zip {
        let entries = extract_zip_entries(bytes)?;
        let has_nex = entries
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().ends_with(".nex"));
        let target_dir = if has_nex {
            let folder = sanitize_filename(title);
            let sub = dest_root.join(folder);
            fs::create_dir_all(&sub).map_err(|e| format!("Create dir failed: {e}"))?;
            sub
        } else {
            dest_root.to_path_buf()
        };

        let mut saved = Vec::new();
        for (name, data) in &entries {
            let safe_leaf = Path::new(name)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .trim();
            if safe_leaf.is_empty() || safe_leaf.starts_with('.') || safe_leaf.starts_with("._") {
                continue;
            }
            let is_playable = matches!(
                crate::snapshot::MediaFormat::from_file_name(safe_leaf),
                Some(fmt) if fmt != crate::snapshot::MediaFormat::Zip
                    && (fmt != crate::snapshot::MediaFormat::Rom || (!data.is_empty() && data.len() <= 16_384))
            );
            if is_playable || has_nex {
                let out_path = target_dir.join(safe_leaf);
                fs::write(&out_path, data)
                    .map_err(|e| format!("Failed writing {}: {e}", out_path.display()))?;
                if is_playable {
                    saved.push(out_path);
                }
            }
        }
        if !saved.is_empty() {
            return Ok(saved);
        }
        let zip_out = dest_root.join(sanitize_filename(file_name));
        fs::write(&zip_out, bytes).map_err(|e| format!("Failed saving archive: {e}"))?;
        return Ok(vec![zip_out]);
    }

    let out_name = sanitize_filename(file_name);
    let out_path = dest_root.join(out_name);
    fs::write(&out_path, bytes)
        .map_err(|e| format!("Failed writing {}: {e}", out_path.display()))?;
    Ok(vec![out_path])
}

fn fetch_bytes_with_fallback(
    client: &reqwest::blocking::Client,
    primary: &str,
    mirror: &str,
) -> Result<Vec<u8>, String> {
    let mut last_err = String::new();
    for url in [primary, mirror] {
        if url.is_empty() {
            continue;
        }
        match client.get(url).send() {
            Ok(resp) if resp.status().is_success() => {
                return resp
                    .bytes()
                    .map(|b| b.to_vec())
                    .map_err(|e| format!("Download read error: {e}"));
            }
            Ok(resp) => {
                last_err = format!("HTTP {} from {}", resp.status(), url);
            }
            Err(e) => {
                last_err = format!("{e}");
            }
        }
    }
    Err(if last_err.is_empty() {
        "Download failed".to_string()
    } else {
        last_err
    })
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "download.tap".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Zero-dependency pure-Rust ZIP extractor (supports Stored method 0 & Deflate method 8 via `flate2`),
/// reading from the ZIP End-of-Central-Directory so streaming/data-descriptor ZIPs work reliably!
pub fn extract_zip_entries(raw: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if raw.len() < 22 {
        return Err("ZIP archive too short".to_string());
    }
    // Locate EOCD signature 0x06054b50 scanning backwards from end
    let min_pos = raw.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (min_pos..=raw.len() - 22).rev() {
        if &raw[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "Invalid ZIP archive (missing EOCD)".to_string())?;
    let total_entries = u16::from_le_bytes([raw[eocd + 10], raw[eocd + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        raw[eocd + 16],
        raw[eocd + 17],
        raw[eocd + 18],
        raw[eocd + 19],
    ]) as usize;

    let mut pos = cd_offset;
    let mut out = Vec::new();
    for _ in 0..total_entries {
        if pos + 46 > raw.len() || &raw[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes([raw[pos + 10], raw[pos + 11]]);
        let comp_size = u32::from_le_bytes([
            raw[pos + 20],
            raw[pos + 21],
            raw[pos + 22],
            raw[pos + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([raw[pos + 28], raw[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([raw[pos + 30], raw[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([raw[pos + 32], raw[pos + 33]]) as usize;
        let local_hdr_off = u32::from_le_bytes([
            raw[pos + 42],
            raw[pos + 43],
            raw[pos + 44],
            raw[pos + 45],
        ]) as usize;

        if pos + 46 + name_len > raw.len() {
            break;
        }
        let name = String::from_utf8_lossy(&raw[pos + 46..pos + 46 + name_len]).to_string();
        pos += 46 + name_len + extra_len + comment_len;

        if name.ends_with('/') {
            continue;
        }
        if local_hdr_off + 30 > raw.len() || &raw[local_hdr_off..local_hdr_off + 4] != b"PK\x03\x04" {
            continue;
        }
        let lh_name_len =
            u16::from_le_bytes([raw[local_hdr_off + 26], raw[local_hdr_off + 27]]) as usize;
        let lh_extra_len =
            u16::from_le_bytes([raw[local_hdr_off + 28], raw[local_hdr_off + 29]]) as usize;
        let data_start = local_hdr_off + 30 + lh_name_len + lh_extra_len;
        if data_start + comp_size > raw.len() {
            continue;
        }
        let comp_slice = &raw[data_start..data_start + comp_size];

        let decoded = match method {
            0 => comp_slice.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(comp_slice);
                let mut buf = Vec::new();
                if dec.read_to_end(&mut buf).is_err() {
                    continue;
                }
                buf
            }
            _ => continue,
        };
        out.push((name, decoded));
    }
    Ok(out)
}

/// Raw ZXInfo API v5 JSON response structures (`mode=full` + `mode=compact` compatible).
#[derive(Debug, Deserialize)]
struct ApiResponse {
    hits: Option<ApiHitsOuter>,
}

#[derive(Debug, Deserialize)]
struct ApiHitsOuter {
    hits: Vec<ApiHit>,
}

#[derive(Debug, Deserialize)]
struct ApiHit {
    #[serde(rename = "_id")]
    id: String,
    #[serde(rename = "_source")]
    source: ApiSource,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiSource {
    title: Option<String>,
    original_year_of_release: Option<u32>,
    original_month_of_release: Option<u32>,
    original_day_of_release: Option<u32>,
    machine_type: Option<String>,
    genre: Option<String>,
    availability: Option<String>,
    original_price: Option<ApiPrice>,
    #[serde(default)]
    publishers: Vec<ApiNamed>,
    #[serde(default)]
    authors: Vec<ApiNamed>,
    #[serde(default)]
    screens: Vec<ApiScreen>,
    #[serde(default)]
    releases: Vec<ApiRelease>,
    #[serde(default)]
    related_links: Vec<ApiRelatedLink>,
}

#[derive(Debug, Deserialize)]
struct ApiPrice {
    amount: Option<serde_json::Value>,
    currency: Option<String>,
    prefix: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiRelatedLink {
    site_name: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiNamed {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiScreen {
    url: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiRelease {
    #[serde(default)]
    files: Vec<ApiFile>,
}

#[derive(Debug, Deserialize)]
struct ApiFile {
    path: Option<String>,
    format: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<u64>,
}

/// Builds the official Spectrum Computing entry URL from a ZXDB entry ID.
pub fn spectrum_computing_url(zxdb_id: &str) -> String {
    let trimmed = zxdb_id.trim().trim_start_matches('0');
    let num = if trimmed.is_empty() { "0" } else { trimmed };
    format!("https://spectrumcomputing.co.uk/entry/{num}")
}

fn format_tag_for_file(file_name: &str, fmt: &str) -> (&'static str, bool, u8) {
    let lower_name = file_name.to_ascii_lowercase();
    let lower_fmt = fmt.to_ascii_lowercase();
    if lower_name.contains(".nex") || lower_fmt.contains("nex") {
        ("NEX", true, 0)
    } else if lower_name.contains(".tzx") || lower_fmt.contains("tzx") {
        ("TZX", true, 1)
    } else if lower_name.contains(".tap") || lower_fmt.contains("tap") {
        ("TAP", true, 2)
    } else if lower_name.contains(".pzx") || lower_fmt.contains("pzx") {
        ("PZX", true, 3)
    } else if lower_name.contains(".csw") || lower_fmt.contains("csw") {
        ("CSW", true, 4)
    } else if lower_name.contains(".szx") || lower_fmt.contains("szx") {
        ("SZX", true, 5)
    } else if lower_name.contains(".z80") || lower_fmt.contains("z80") {
        ("Z80", true, 6)
    } else if lower_name.contains(".sna") || lower_fmt.contains("sna") {
        ("SNA", true, 7)
    } else if lower_name.contains(".rom") || lower_name.contains(".if2") || lower_fmt.contains("interface 2") {
        ("ROM", true, 8)
    } else if lower_name.contains(".dsk") || lower_fmt.contains("dsk") {
        ("DSK", true, 9)
    } else if lower_name.contains(".mgt") || lower_name.contains(".img") {
        ("MGT", true, 10)
    } else if lower_name.contains(".mdr") || lower_fmt.contains("microdrive") {
        ("MDR", true, 11)
    } else if lower_name.contains(".trd") || lower_name.contains(".scl") {
        ("TRD", true, 12)
    } else if lower_name.contains(".opd") || lower_name.contains(".opu") {
        ("OPD", true, 13)
    } else if lower_name.contains(".wdr") {
        ("WDR", true, 14)
    } else if lower_name.contains(".sp") || lower_name.contains(".slt") {
        ("SNAP", true, 15)
    } else if lower_name.ends_with(".zip") {
        ("ZIP", false, 20)
    } else {
        ("FILE", false, 25)
    }
}

/// Parses a ZXInfo API v5 search JSON payload into normalized `ZxInfoRelease` items.
pub fn parse_zxinfo_response(body: &str) -> Result<Vec<ZxInfoRelease>, String> {
    let parsed: ApiResponse =
        serde_json::from_str(body).map_err(|e| format!("ZXInfo JSON parse error: {e}"))?;
    let hits = parsed.hits.map(|h| h.hits).unwrap_or_default();
    let mut items = Vec::with_capacity(hits.len());

    for hit in hits {
        let src = hit.source;
        let title = match src.title {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => continue,
        };
        let numeric_id = {
            let t = hit.id.trim().trim_start_matches('0');
            if t.is_empty() {
                hit.id.clone()
            } else {
                t.to_string()
            }
        };
        let y = src.original_year_of_release;
        let m = src.original_month_of_release;
        let d = src.original_day_of_release;
        let release_date_label = match (y, m, d) {
            (Some(yy), Some(mm), Some(dd)) => format!("{yy:04}-{mm:02}-{dd:02}"),
            (Some(yy), Some(mm), None) => format!("{yy:04}-{mm:02}"),
            (Some(yy), None, None) => format!("{yy:04}"),
            _ => "Undated".to_string(),
        };
        let machine_type = src
            .machine_type
            .unwrap_or_else(|| "ZX-Spectrum".to_string());
        let (platform_label, platform_badge, speccy_supported, target_model) =
            classify_platform(&machine_type);

        let publisher = src
            .publishers
            .into_iter()
            .filter_map(|p| p.name)
            .find(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "Independent".to_string());
        let authors: Vec<String> = src
            .authors
            .into_iter()
            .filter_map(|a| a.name)
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        let screen_url = src
            .screens
            .iter()
            .find(|s| {
                s.kind
                    .as_deref()
                    .map_or(false, |k| k.eq_ignore_ascii_case("Running screen"))
            })
            .or_else(|| src.screens.first())
            .and_then(|s| s.url.clone())
            .map(|u| {
                if u.starts_with("http") {
                    u
                } else {
                    format!("https://zxinfo.dk/media{u}")
                }
            });

        // Collect direct downloadable game files from releases[]
        let mut dl_ranked: Vec<(u8, ZxInfoDownload)> = Vec::new();
        for rel in src.releases {
            for f in rel.files {
                let Some(path) = f.path else { continue };
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let kind_l = f.kind.as_deref().unwrap_or("").to_ascii_lowercase();
                if kind_l.contains("instructions")
                    || kind_l.contains("inlay")
                    || kind_l.contains("manual")
                    || kind_l.contains("map")
                    || kind_l.contains("screen")
                    || kind_l.contains("source")
                {
                    continue;
                }
                let file_name = trimmed
                    .rsplit('/')
                    .next()
                    .unwrap_or(trimmed)
                    .to_string();
                let fmt_label = f.format.unwrap_or_else(|| "Archive".to_string());
                let (tag, playable, prio) = format_tag_for_file(&file_name, &fmt_label);
                let (download_url, mirror_url) = if trimmed.starts_with("http") {
                    (trimmed.to_string(), String::new())
                } else {
                    let norm = if trimmed.starts_with('/') {
                        trimmed.to_string()
                    } else {
                        format!("/{trimmed}")
                    };
                    (
                        format!("https://spectrumcomputing.co.uk{norm}"),
                        format!("https://zxinfo.dk/media{norm}"),
                    )
                };
                dl_ranked.push((
                    prio,
                    ZxInfoDownload {
                        path: trimmed.to_string(),
                        file_name,
                        format_tag: tag.to_string(),
                        format_label: fmt_label,
                        download_url,
                        mirror_url,
                        size_bytes: f.size,
                        playable_in_speccy: playable,
                    },
                ));
            }
        }
        dl_ranked.sort_by_key(|(prio, _)| *prio);
        let mut seen_paths = std::collections::HashSet::new();
        let downloads: Vec<ZxInfoDownload> = dl_ranked
            .into_iter()
            .filter(|(_, d)| seen_paths.insert(d.path.clone()))
            .map(|(_, d)| d)
            .collect();

        let sc_url = spectrum_computing_url(&hit.id);
        let zx_url = format!("https://zxinfo.dk/details/{}", hit.id);

        // Pick best external download/store URL from `relatedLinks` (prefer Itch.io, GitHub, official site)
        let mut ext_candidates: Vec<(u8, String, String)> = src
            .related_links
            .into_iter()
            .filter_map(|rl| {
                let url = rl.url?.trim().to_string();
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return None;
                }
                let site = rl
                    .site_name
                    .unwrap_or_else(|| "Website".to_string())
                    .trim()
                    .to_string();
                let sl = site.to_ascii_lowercase();
                let ul = url.to_ascii_lowercase();
                let prio = if sl.contains("itch") || ul.contains("itch.io") {
                    0
                } else if sl.contains("github") || ul.contains("github.com") {
                    1
                } else if sl.contains("download") || sl.contains("official") || sl.contains("homepage") {
                    2
                } else {
                    3
                };
                Some((prio, site, url))
            })
            .collect();
        ext_candidates.sort_by_key(|(p, _, _)| *p);
        let (external_download_site, external_download_url) = match ext_candidates.into_iter().next() {
            Some((_, site, url)) => (Some(site), Some(url)),
            None => (None, None),
        };

        let (price_label, is_paid) = parse_api_price(src.original_price.as_ref());

        items.push(ZxInfoRelease {
            id: hit.id,
            numeric_id,
            title,
            release_year: y,
            release_month: m,
            release_day: d,
            release_date_label,
            machine_type,
            platform_label,
            platform_badge,
            speccy_supported,
            target_model,
            genre: src.genre.unwrap_or_else(|| "Software".to_string()),
            publisher,
            authors,
            availability: src
                .availability
                .unwrap_or_else(|| "Unknown".to_string()),
            spectrum_computing_url: sc_url,
            zxinfo_url: zx_url,
            screen_url,
            downloads,
            external_download_url,
            external_download_site,
            price_label,
            is_paid,
        });
    }

    items.sort_by(|a, b| b.date_tuple().cmp(&a.date_tuple()));
    Ok(items)
}

/// Executes a blocking HTTP GET against ZXInfo API v5 and builds a fresh `ZxInfoFeedCache`.
pub fn fetch_zxinfo_latest() -> Result<ZxInfoFeedCache, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Speccy-ZX-Emulator/1.0")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let resp = client
        .get(ZXINFO_API_URL)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("ZXInfo network error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("ZXInfo API returned HTTP {}", resp.status()));
    }

    let body = resp
        .text()
        .map_err(|e| format!("Failed reading ZXInfo response: {e}"))?;
    let items = parse_zxinfo_response(&body)?;

    Ok(ZxInfoFeedCache {
        version: CACHE_VERSION,
        fetched_at_unix: unix_now(),
        items,
    })
}

fn parse_api_price(p: Option<&ApiPrice>) -> (Option<String>, bool) {
    let Some(p) = p else {
        return (None, false);
    };
    let amt_str = match p.amount.as_ref() {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => return (None, false),
    };
    let val = amt_str.parse::<f64>().unwrap_or(0.0);
    if val <= 0.0 {
        return (None, false);
    }
    let cur = p.currency.as_deref().unwrap_or("$").trim();
    let label = if p.prefix.unwrap_or(1) != 0 {
        format!("{cur}{amt_str}")
    } else {
        format!("{amt_str} {cur}")
    };
    (Some(label), true)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zxinfo_v5_full_json_downloads_and_platforms() {
        let sample = r#"{
            "hits": {
                "hits": [
                    {
                        "_id": "0046559",
                        "_source": {
                            "title": "Zezito",
                            "originalYearOfRelease": 2026,
                            "originalMonthOfRelease": 12,
                            "originalDayOfRelease": 25,
                            "machineType": "Timex TC2048",
                            "genre": "Arcade Game: Platform",
                            "availability": "Available",
                            "publishers": [{"name": "Indie Retro"}],
                            "authors": [{"name": "Dev One"}],
                            "releases": [{
                                "files": [
                                    {"path": "/zxdb/sinclair/entries/0046559/Zezito.tap.zip", "format": "Tape (TAP)", "type": "Tape image", "size": 12345}
                                ]
                            }],
                            "relatedLinks": [
                                {"siteName": "Itch.io", "url": "https://example.itch.io/zezito"}
                            ],
                            "screens": [{"url": "/zxscreens/0046559/run.png", "type": "Running screen"}]
                        }
                    },
                    {
                        "_id": "0046550",
                        "_source": {
                            "title": "Cobra Command",
                            "originalYearOfRelease": 2026,
                            "originalMonthOfRelease": 12,
                            "originalDayOfRelease": 10,
                            "machineType": "ZX-Spectrum 48K/128K",
                            "genre": "Arcade Game: Shoot-em-up",
                            "availability": "Available",
                            "publishers": [],
                            "authors": [],
                            "releases": []
                        }
                    }
                ]
            }
        }"#;
        let items = parse_zxinfo_response(sample).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Zezito");
        assert_eq!(items[0].platform_badge, "TC2048");
        assert!(items[0].speccy_supported);
        assert_eq!(items[0].target_model, Some(MachineModel::TimexTc2048));
        assert_eq!(items[0].downloads.len(), 1);
        assert_eq!(items[0].downloads[0].format_tag, "TAP");
        assert_eq!(
            items[0].downloads[0].download_url,
            "https://spectrumcomputing.co.uk/zxdb/sinclair/entries/0046559/Zezito.tap.zip"
        );
        assert_eq!(
            items[0].spectrum_computing_url,
            "https://spectrumcomputing.co.uk/entry/46559"
        );
        assert_eq!(
            items[0].external_download_url.as_deref(),
            Some("https://example.itch.io/zezito")
        );
        assert_eq!(items[0].external_download_site.as_deref(), Some("Itch.io"));
        assert_eq!(items[1].platform_badge, "48K/128K");
    }

    #[test]
    fn extracts_stored_zip_archive() {
        // Minimal valid single-file Stored ZIP containing "demo.tap" -> [0x01, 0x02, 0x03]
        let name = b"demo.tap";
        let payload = b"\x01\x02\x03";
        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes()); // ver
        zip.extend_from_slice(&0u16.to_le_bytes());  // flags
        zip.extend_from_slice(&0u16.to_le_bytes());  // method = stored
        zip.extend_from_slice(&0u32.to_le_bytes());  // time/date
        zip.extend_from_slice(&0u32.to_le_bytes());  // crc
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(payload);
        let cd_off = zip.len() as u32;
        // Central directory header
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // stored
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes()); // local header offset = 0
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_off;
        // EOCD
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_off.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let entries = extract_zip_entries(&zip).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "demo.tap");
        assert_eq!(entries[0].1, payload);
    }

    #[test]
    fn parses_itch_io_free_uploads_csrf_and_paid_price() {
        let html = r#"
            <input name="csrf_token" value="TOKEN_ABC_123"/>
            <div class="upload"><a class="button download_btn" data-upload_id="21597413">Download</a>
            <div class="upload_name"><strong title="GO9NEXT.NEX">GO9NEXT.NEX</strong></div></div>
            <div class="upload"><a class="button download_btn" data-upload_id="21597412">Download</a>
            <div class="upload_name"><strong title="GO9NEXT.TXT">GO9NEXT.TXT</strong></div></div>
            <script>init_ViewGame('#x', {"generate_download_url":"https:\/\/lawlord.itch.io\/go-9x9-next\/download_url","game":{"actual_price":0}});</script>
        "#;
        assert_eq!(extract_itch_csrf(html).as_deref(), Some("TOKEN_ABC_123"));
        assert_eq!(extract_itch_actual_price(html), Some(0));
        assert_eq!(
            extract_itch_generate_download_url(html).as_deref(),
            Some("https://lawlord.itch.io/go-9x9-next/download_url")
        );
        let ups = extract_itch_uploads(html);
        assert_eq!(ups.len(), 2);
        assert_eq!(ups[0], ("21597413".to_string(), "GO9NEXT.NEX".to_string()));
        assert!(itch_upload_priority("GO9NEXT.NEX") < itch_upload_priority("GO9NEXT.TXT"));

        let paid_html = r#"<span class="dollars original_price">£1.99 GBP</span>{"actual_price":199}"#;
        assert_eq!(extract_itch_actual_price(paid_html), Some(199));
        assert_eq!(
            extract_itch_display_price(paid_html).as_deref(),
            Some("£1.99")
        );

        // Regression test: multi-byte emoji (`🇬🇧`) straddling byte 800 must never panic!
        let pad = " ".repeat(750);
        let emoji_html = format!(
            r#"<a data-upload_id="99999">Download</a><strong title="demo.tap">demo.tap</strong>{pad}🇬🇧"#
        );
        let emoji_ups = extract_itch_uploads(&emoji_html);
        assert_eq!(emoji_ups, vec![("99999".to_string(), "demo.tap".to_string())]);
    }
}
