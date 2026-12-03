//! One-time move into PawDesk's own data folder.
//!
//! On the first start (no `migration.json` in the data folder) PawDesk copies
//! from an installed CatTuber, if there is one:
//! * `Resources/**` (model packs and their mapping JSONs),
//! * subscribed Steam Workshop packs, sorted into the matching Resources folder,
//! * `Presets/*.json` (not backups),
//! * the last scene (cattuber-rs's own, else CatTuber's `_lastexit.json`),
//! * cattuber-rs settings (`cattuber-rs.json` next to the old exe) or CatTuber's
//!   language / network settings from `appcfg.ini`,
//! * the "start with Windows" entry (renamed to PawDesk).
//! Then it writes `migration.json` and never looks at CatTuber's folder again.
//! Files that already exist in the data folder are never overwritten.

use crate::config::{self, Config};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Stats {
    files: usize,
    bytes: u64,
    skipped: usize,
}

fn copy_file(from: &Path, to: &Path, st: &mut Stats) {
    if to.exists() {
        st.skipped += 1;
        return;
    }
    if let Some(d) = to.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::copy(from, to) {
        Ok(n) => {
            st.files += 1;
            st.bytes += n;
        }
        Err(e) => crate::engine::log(format!("migrate: {} -> {}: {e}", from.display(), to.display())),
    }
}

fn copy_tree(from: &Path, to: &Path, st: &mut Stats, depth: u32) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(from) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let dst = to.join(e.file_name());
        if p.is_dir() {
            copy_tree(&p, &dst, st, depth + 1);
        } else {
            copy_file(&p, &dst, st);
        }
    }
}

fn folder_for_item_type(t: &str) -> &'static str {
    let t = t.to_lowercase();
    if t.contains("bongocat model") {
        "BongoCat"
    } else if t.contains("bongo") {
        "BCM016"
    } else if t.contains("character") {
        "Character"
    } else if t.contains("handheld") || t.contains("item") {
        "HandheldItem"
    } else if t.contains("kps") {
        "KPS"
    } else {
        "Table"
    }
}

/// Settings from cattuber-rs (same field names) or CatTuber's appcfg.ini.
fn import_settings(cattuber: Option<&Path>) -> bool {
    if config::data_dir().join("pawdesk.json").exists() {
        return false;
    }
    let mut c = Config::default();
    let old = config::exe_dir().join("cattuber-rs.json");
    let mut found = false;
    if let Some(v) = std::fs::read(&old).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        // copy every field PawDesk still has; unknown / CatTuber-only fields are dropped
        let mut cur = serde_json::to_value(&c).unwrap_or(json!({}));
        if let (Some(dst), Some(src)) = (cur.as_object_mut(), v.as_object()) {
            for (k, val) in src {
                if dst.contains_key(k) && !val.is_null() {
                    dst.insert(k.clone(), val.clone());
                }
            }
        }
        if let Ok(n) = serde_json::from_value::<Config>(cur) {
            c = n;
            found = true;
        }
    }
    if !found {
        if let Some(ini) = cattuber.and_then(|d| std::fs::read_to_string(d.join("appcfg.ini")).ok()) {
            for l in ini.lines() {
                if let Some((k, v)) = l.split_once('=') {
                    let v = v.trim();
                    match k.trim() {
                        "Language" if !v.is_empty() => c.language = v.into(),
                        "TargetIP" if v != "NULL" && !v.is_empty() => c.target_ip = Some(v.into()),
                        "TargetPort" => c.target_port = v.parse().unwrap_or(-1),
                        "ReceivePort" => c.receive_port = v.parse().unwrap_or(-1),
                        "TaskbarIcon" => c.taskbar_icon = v.eq_ignore_ascii_case("true"),
                        "StartOnBoot" => c.start_on_boot = v.eq_ignore_ascii_case("true"),
                        _ => {}
                    }
                }
            }
            found = true;
        }
    }
    config::set(c);
    found
}

/// Move a "start with Windows" entry from cattuber-rs to PawDesk.
fn move_autostart() {
    use windows::core::w;
    use windows::Win32::System::Registry::*;
    unsafe {
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let mut size = 0u32;
        let had = RegGetValueW(HKEY_CURRENT_USER, key, w!("CatTuber-rs"), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_ok();
        if had {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("CatTuber-rs"));
            if config::get().start_on_boot {
                crate::ui::set_autostart(true);
            }
        }
    }
}

/// Run once; returns a human-readable summary when something was migrated.
pub fn run_if_needed() -> Option<String> {
    let data = config::data_dir();
    let marker = data.join("migration.json");
    if marker.exists() {
        return None;
    }
    let _ = std::fs::create_dir_all(&data);
    let src = crate::steam::find_cattuber();
    let mut st = Stats::default();
    let settings = import_settings(src.as_deref());

    if let Some(ct) = &src {
        copy_tree(&ct.join("Resources"), &config::resources_dir(), &mut st, 0);
        // presets, without backups; CatTuber's _lastexit becomes PawDesk's last scene
        if let Ok(rd) = std::fs::read_dir(ct.join("Presets")) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.to_lowercase().ends_with(".json") || name.contains(".bak") {
                    continue;
                }
                if name.eq_ignore_ascii_case("_lastexit.json") {
                    continue;
                }
                copy_file(&p, &data.join("Presets").join(&name), &mut st);
            }
        }
    }
    // subscribed Workshop items
    for w in crate::steam::workshop_dirs() {
        let Ok(items) = std::fs::read_dir(&w) else { continue };
        for item in items.flatten() {
            let Ok(files) = std::fs::read_dir(item.path()) else { continue };
            for f in files.flatten() {
                let p = f.path();
                if p.extension().map(|x| x.eq_ignore_ascii_case("pack")).unwrap_or(false) {
                    let folder = crate::pack::Pack::open(&p).map(|pk| folder_for_item_type(&pk.info().item_type)).unwrap_or("Table");
                    let dst = config::resources_dir().join(folder).join(f.file_name());
                    copy_file(&p, &dst, &mut st);
                    let side = p.with_extension("json");
                    if side.is_file() {
                        copy_file(&side, &dst.with_extension("json"), &mut st);
                    }
                }
            }
        }
    }
    // last scene: cattuber-rs's own, else CatTuber's
    let last = config::last_exit_path();
    let old_last: Option<PathBuf> = [
        Some(config::exe_dir().join("cattuber-rs-lastexit.json")),
        src.as_ref().map(|d| d.join("Presets").join("_lastexit.json")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file());
    if let Some(p) = &old_last {
        copy_file(p, &last, &mut st);
    }
    move_autostart();

    let summary = json!({
        "from": src.as_ref().map(|p| p.display().to_string()),
        "files": st.files,
        "bytes": st.bytes,
        "skipped_existing": st.skipped,
        "settings_imported": settings,
        "last_scene": old_last.map(|p| p.display().to_string()),
        "time": crate::preset::now_stamp(),
    });
    let _ = std::fs::write(&marker, serde_json::to_string_pretty(&summary).unwrap_or_default());
    src.map(|s| {
        let mb = st.bytes as f64 / 1048576.0;
        if config::zh() {
            format!("已从 {} 复制 {} 个文件（{mb:.1} MB）到 {}", s.display(), st.files, data.display())
        } else {
            format!("Copied {} files ({mb:.1} MB) from {} into {}", st.files, s.display(), data.display())
        }
    })
}
