//! PawDesk configuration and data folder.
//!
//! Everything PawDesk owns lives in one data folder, `%APPDATA%\PawDesk`
//! (override with the `PAWDESK_DATA` environment variable):
//! `pawdesk.json` (settings), `Resources/<Table|Character|...>/` (model packs),
//! `Presets/` and `lastexit.json`. Nothing is read from other programs' folders
//! at run time; see `migrate.rs` for the one-time copy from CatTuber.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const APP_NAME: &str = "PawDesk";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Explicit Live2DCubismCore.dll (x64). Auto-detected otherwise.
    pub core_dll: Option<PathBuf>,
    /// Where presets are read/written. Defaults to <data>/Presets.
    pub presets_dir: Option<PathBuf>,
    /// OpenSeeFace facetracker.exe (optional; for the "start tracker" button).
    pub facetracker: Option<PathBuf>,
    /// UI language: "zh_CN" or "en_US".
    pub language: String,
    /// Render frame-rate cap.
    pub fps_limit: u32,
    /// Lower cap while no input happened for `idle_after` seconds.
    pub fps_idle: u32,
    pub idle_after: f32,
    pub start_on_boot: bool,
    pub taskbar_icon: bool,
    pub show_lock_window_dlg: bool,
    /// Network input: send our input state to this peer.
    pub target_ip: Option<String>,
    pub target_port: i32,
    pub receive_port: i32,
    /// OpenSeeFace tracker UDP port.
    pub osf_port: u16,
    /// PawDesk virtual camera output.
    pub vcam: bool,
    /// Colour shown behind transparent pixels in the virtual camera (None = black).
    pub vcam_bg: Option<[u8; 3]>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            core_dll: None,
            presets_dir: None,
            facetracker: None,
            language: "zh_CN".into(),
            fps_limit: 60,
            fps_idle: 30,
            idle_after: 5.0,
            start_on_boot: false,
            taskbar_icon: true,
            show_lock_window_dlg: true,
            target_ip: None,
            target_port: -1,
            receive_port: -1,
            osf_port: 11573,
            vcam: false,
            vcam_bg: None,
        }
    }
}

static CFG: OnceLock<Mutex<Config>> = OnceLock::new();

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// PawDesk's own data folder.
pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PAWDESK_DATA") {
        return PathBuf::from(p);
    }
    std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join(APP_NAME))
        .unwrap_or_else(|| exe_dir().join("PawDeskData"))
}

fn path() -> PathBuf {
    data_dir().join("pawdesk.json")
}

pub fn get() -> Config {
    CFG.get_or_init(|| {
        let c: Config = std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Mutex::new(c)
    })
    .lock()
    .unwrap()
    .clone()
}

pub fn set(c: Config) {
    let _ = get();
    *CFG.get().unwrap().lock().unwrap() = c.clone();
    let _ = std::fs::create_dir_all(data_dir());
    if let Ok(s) = serde_json::to_string_pretty(&c) {
        let _ = std::fs::write(path(), s);
    }
}

pub fn core_dll() -> Option<PathBuf> {
    get().core_dll
}

pub fn resources_dir() -> PathBuf {
    data_dir().join("Resources")
}

pub fn presets_dir() -> PathBuf {
    get().presets_dir.unwrap_or_else(|| data_dir().join("Presets"))
}

pub fn last_exit_path() -> PathBuf {
    data_dir().join("lastexit.json")
}

pub fn zh() -> bool {
    get().language.starts_with("zh")
}

/// Resource sub-folder used by each draw-object module.
pub fn module_folder(module: &str) -> &'static str {
    match module {
        "Internal/Draw/Table" => "Table",
        "Internal/Input/Character" => "Character",
        "Internal/Input/HandheldItem" => "HandheldItem",
        "Internal/Input/KPS" => "KPS",
        "Internal/Draw/BCM016" => "BCM016",
        "Internal/Draw/BongoCat" => "BongoCat",
        _ => "",
    }
}

/// Resolve a PackFile name for a module: Resources/<folder>/, any Resources sub-folder, or absolute.
pub fn find_pack(module: &str, file: &str) -> Option<PathBuf> {
    let p = PathBuf::from(file);
    if p.is_absolute() && p.is_file() {
        return Some(p);
    }
    let folder = module_folder(module);
    let r = resources_dir();
    for cand in [r.join(folder).join(file), r.join(file)] {
        if cand.is_file() {
            return Some(cand);
        }
    }
    // search every resource folder
    if let Ok(rd) = std::fs::read_dir(&r) {
        for e in rd.flatten() {
            let c = e.path().join(file);
            if c.is_file() {
                return Some(c);
            }
        }
    }
    None
}

/// The plain-text JSON next to a pack (Resources/Table/X.json for X.pack).
pub fn sidecar_json(pack: &std::path::Path) -> Option<serde_json::Value> {
    let j = pack.with_extension("json");
    std::fs::read(&j).ok().and_then(|b| crate::json::parse_bytes(&b).ok())
}

/// List packs for a module (for the picker UI).
pub fn list_packs(module: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let folder = module_folder(module);
    if let Ok(rd) = std::fs::read_dir(resources_dir().join(folder)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "pack").unwrap_or(false) {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}

pub fn item_type_matches(module: &str, item_type: &str) -> bool {
    let t = item_type.to_lowercase();
    match module_folder(module) {
        "Table" => t.contains("table"),
        "Character" => t.contains("character"),
        "HandheldItem" => t.contains("handheld") || t.contains("item"),
        "KPS" => t.contains("kps"),
        "BCM016" => t.contains("bongo cat mver"),
        "BongoCat" => t.contains("bongocat model"),
        _ => true,
    }
}
