//! Steam library discovery (libraryfolders.vdf), used to find the CatTuber
//! install (app 1337970), its workshop content, and VTube Studio's Cubism Core.

use std::path::{Path, PathBuf};

pub const CATTUBER_APPID: &str = "1337970";

fn steam_root() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(&mut len),
        );
        if ok.is_ok() {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
            return Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])));
        }
    }
    let p = PathBuf::from(r"C:\Program Files (x86)\Steam");
    p.is_dir().then_some(p)
}

/// All Steam library folders (each contains `steamapps/`).
pub fn library_folders() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(root) = steam_root() {
        out.push(root.clone());
        if let Ok(txt) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            for line in txt.lines() {
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("\"path\"") {
                    let v = rest.trim().trim_matches('"').replace("\\\\", "\\");
                    let p = PathBuf::from(v);
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
    }
    // common fallbacks
    for d in ["C", "D", "E", "F", "G"] {
        let p = PathBuf::from(format!("{d}:\\SteamLibrary"));
        if p.is_dir() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Locate the original CatTuber install directory.
pub fn find_cattuber() -> Option<PathBuf> {
    for lib in library_folders() {
        let p = lib.join("steamapps/common/CatTuber");
        if p.join("Resources").is_dir() {
            return Some(p);
        }
    }
    None
}

/// Workshop content folder for CatTuber (subscribed items live in numbered dirs).
pub fn workshop_dirs() -> Vec<PathBuf> {
    library_folders()
        .into_iter()
        .map(|l| l.join("steamapps/workshop/content").join(CATTUBER_APPID))
        .filter(|p| p.is_dir())
        .collect()
}

pub fn is_dir(p: &Path) -> bool {
    p.is_dir()
}
