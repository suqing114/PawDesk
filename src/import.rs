//! One-click import of customised Bongo Cat setups.
//!
//! Supported sources (a folder or a .zip anywhere inside which the setup lives):
//! * **Bongo Cat Mver** — `config.json` with a `decoration` block and
//!   `img/standard|keyboard|gamepad/...` (Live2D `cat_model/`, backgrounds,
//!   mouse/tablet, paws, key highlights, emoticons, sounds). This is exactly
//!   the content of CatTuber's "Bongo Cat Mver0.1.6" packs, so it is packed
//!   as-is into `Resources/BCM016/<name>.pack`.
//! * **bongocat-osu** (kuroni) — `config.json` with `osu` / `decoration` and
//!   `img/osu/...`; its osu mode is converted to Mver standard mode
//!   (background + device + up/left/right paws, key bindings, offsets).
//!
//! The imported pack is then added to the current scene as a BCM016 object.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// In-memory file tree: '/'-separated relative path -> bytes.
type Tree = BTreeMap<String, Vec<u8>>;

pub struct Imported {
    pub pack: PathBuf,
    pub title: String,
    pub kind: &'static str,
    /// draw-object module the pack is used with
    pub module: &'static str,
    pub window_size: Option<(i32, i32)>,
    pub files: usize,
}

fn load_dir(dir: &Path) -> Result<Tree> {
    fn walk(base: &Path, d: &Path, out: &mut Tree, depth: u32) -> Result<()> {
        if depth > 12 {
            return Ok(());
        }
        for e in std::fs::read_dir(d)? {
            let p = e?.path();
            if p.is_dir() {
                walk(base, &p, out, depth + 1)?;
            } else if let Ok(rel) = p.strip_prefix(base) {
                let meta = std::fs::metadata(&p)?;
                if meta.len() > 256 * 1024 * 1024 {
                    continue;
                }
                out.insert(rel.to_string_lossy().replace('\\', "/"), std::fs::read(&p)?);
            }
        }
        Ok(())
    }
    let mut t = Tree::new();
    walk(dir, dir, &mut t, 0)?;
    Ok(t)
}

fn load_zip(path: &Path) -> Result<Tree> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f).context("not a readable zip")?;
    let mut t = Tree::new();
    let mut total = 0u64;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        if e.is_dir() {
            continue;
        }
        // names in archives made on Chinese/Japanese Windows are not UTF-8
        let name = match std::str::from_utf8(e.name_raw()) {
            Ok(s) => s.to_string(),
            Err(_) => decode_legacy(e.name_raw()),
        };
        let name = name.replace('\\', "/");
        if name.split('/').any(|s| s == "..") || name.starts_with("__MACOSX/") {
            continue;
        }
        total += e.size();
        if total > 1024 * 1024 * 1024 {
            bail!("archive too large");
        }
        let mut b = Vec::with_capacity(e.size() as usize);
        e.read_to_end(&mut b)?;
        t.insert(name, b);
    }
    Ok(t)
}

/// Strictly decode `b` in Windows code page `cp`; None if any byte is invalid.
fn decode_cp(b: &[u8], cp: u32) -> Option<String> {
    use windows::Win32::Globalization::{MultiByteToWideChar, MB_ERR_INVALID_CHARS};
    unsafe {
        let n = MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, b, None);
        if n <= 0 {
            return None;
        }
        let mut w = vec![0u16; n as usize];
        if MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, b, Some(&mut w)) <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&w))
    }
}

/// Zip entry names without the UTF-8 flag: Bongo Cat models are mostly made on
/// Chinese (GBK) or Japanese (Shift-JIS) Windows, independent of this PC's code page.
fn decode_legacy(b: &[u8]) -> String {
    let gbk = decode_cp(b, 936);
    let sjis = decode_cp(b, 932);
    let has_kana = |s: &str| s.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
    let has_halfwidth = |s: &str| s.chars().any(|c| ('\u{ff61}'..='\u{ff9f}').contains(&c));
    match (gbk, sjis) {
        (Some(g), Some(s)) => {
            if has_kana(&s) && !has_halfwidth(&s) {
                s
            } else {
                g
            }
        }
        (Some(g), None) => g,
        (None, Some(s)) => s,
        (None, None) => crate::json::decode_ansi(b),
    }
}

enum Flavor {
    Mver,
    Osu,
    /// BongoCat model folder (mode from `.bongo-cat-mode` / package, if given)
    BongoCat(Option<String>),
}

/// Every directory (prefix) holding a Bongo Cat config.json, outermost first;
/// setups nested inside another setup are skipped.
fn find_roots(t: &Tree) -> Vec<(String, Flavor)> {
    let mut all: Vec<(usize, String, Flavor)> = Vec::new();
    for (name, bytes) in t {
        let lower = name.to_lowercase();
        if !(lower == "config.json" || lower.ends_with("/config.json")) {
            continue;
        }
        let prefix = name[..name.len() - "config.json".len()].to_string();
        let Ok(j) = crate::json::parse_bytes(bytes) else { continue };
        let has = |m: &str| t.keys().any(|k| k.starts_with(&format!("{prefix}img/{m}/")));
        let flavor = if j.get("decoration").is_some() && (has("standard") || has("keyboard") || has("gamepad")) {
            Flavor::Mver
        } else if j.get("osu").is_some() && has("osu") {
            Flavor::Osu
        } else {
            continue;
        };
        all.push((prefix.matches('/').count(), prefix, flavor));
    }
    // BongoCat packages: .bongo-cat-package.json points at the model folder
    for (name, bytes) in t {
        if !name.to_lowercase().ends_with(".bongo-cat-package.json") {
            continue;
        }
        let dir = &name[..name.len() - ".bongo-cat-package.json".len()];
        let Ok(j) = crate::json::parse_bytes(bytes) else { continue };
        let Some(model) = j["directory"].as_str().filter(|d| !d.contains("..") && !d.starts_with('/') && !d.contains(':')) else { continue };
        let model_prefix = format!("{dir}{}/", model.trim_matches(|c| c == '/' || c == '\\').replace('\\', "/"));
        let mode = j["mode"].as_str().map(|s| s.to_string());
        all.push((model_prefix.matches('/').count(), model_prefix, Flavor::BongoCat(mode)));
    }
    // plain BongoCat model folders: a .model3.json next to resources/ with a background or key images
    for name in t.keys() {
        if !name.to_lowercase().ends_with(".model3.json") {
            continue;
        }
        let prefix = name.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
        let has = |rel: &str| t.keys().any(|k| k.to_lowercase().starts_with(&format!("{}{rel}", prefix.to_lowercase())));
        if !(has("resources/background.png") || has("resources/cover.png") || has("resources/left-keys/") || has("resources/right-keys/")) {
            continue;
        }
        if all.iter().any(|(_, p, _)| *p == prefix) {
            continue;
        }
        let stored = t
            .get(&format!("{prefix}.bongo-cat-mode"))
            .map(|b| String::from_utf8_lossy(b).trim().to_string());
        all.push((prefix.matches('/').count(), prefix, Flavor::BongoCat(stored)));
    }
    // hybrid packs made for BongoCat (bongocat.pet) wrap a BongoCat model folder in a
    // Mver-style config.json: the BongoCat model carries the key images, so it wins
    let bongo_prefixes: Vec<String> =
        all.iter().filter(|(_, _, f)| matches!(f, Flavor::BongoCat(_))).map(|(_, p, _)| p.clone()).collect();
    all.retain(|(_, p, f)| {
        !(matches!(f, Flavor::Mver | Flavor::Osu) && bongo_prefixes.iter().any(|b| b.starts_with(p.as_str()) && b != p))
    });
    all.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut out: Vec<(String, Flavor)> = Vec::new();
    for (_, p, f) in all {
        if !out.iter().any(|(q, _)| p.starts_with(q.as_str()) && p != *q) {
            out.push((p, f));
        }
    }
    out
}

fn safe_name(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() {
        "BongoCat".into()
    } else {
        s.chars().take(60).collect()
    }
}

/// bongocat-osu (osu mode) -> Mver standard-mode tree.
fn convert_osu(t: &Tree, prefix: &str, cfg: &Value) -> Result<(Tree, Value)> {
    let mut out = Tree::new();
    let get = |n: &str| t.get(&format!("{prefix}img/osu/{n}")).cloned();
    let mut put = |n: &str, b: Option<Vec<u8>>| {
        if let Some(b) = b {
            out.insert(format!("img/standard/{n}"), b);
        }
    };
    put("mousebg.png", get("mousebg.png"));
    put("tabletbg.png", get("tabletbg.png"));
    put("mouse.png", get("mouse.png"));
    put("tablet.png", get("tablet.png"));
    put("up.png", get("up.png"));
    // osu mode has two key states: left.png (key 1) and right.png (key 2)
    put("hand/0.png", get("left.png"));
    put("hand/1.png", get("right.png"));
    if !out.contains_key("img/standard/mousebg.png") && !out.contains_key("img/standard/tabletbg.png") {
        bail!("bongocat-osu folder has no img/osu/mousebg.png or tabletbg.png");
    }
    let osu = &cfg["osu"];
    let keys = |k: &str| -> Value {
        let v: Vec<Value> = osu[k].as_array().into_iter().flatten().filter_map(|x| x.as_i64()).map(|x| json!([x])).collect();
        json!(v)
    };
    let mut k1 = keys("key1");
    let mut k2 = keys("key2");
    if k1.as_array().map(|a| a.is_empty()).unwrap_or(true) {
        k1 = json!([[90]]); // Z
    }
    if k2.as_array().map(|a| a.is_empty()).unwrap_or(true) {
        k2 = json!([[88]]); // X
    }
    // any key of each list selects that paw image
    let hand: Vec<Value> = vec![
        json!(k1.as_array().unwrap().iter().flat_map(|c| c.as_array().cloned().unwrap_or_default()).collect::<Vec<_>>()),
        json!(k2.as_array().unwrap().iter().flat_map(|c| c.as_array().cloned().unwrap_or_default()).collect::<Vec<_>>()),
    ];
    // a combo in Mver is "all keys held"; split into one entry per key, mapping to the same image
    let mut hand_list = Vec::new();
    let mut idx_map = Vec::new();
    for (i, keys) in hand.iter().enumerate() {
        for k in keys.as_array().into_iter().flatten() {
            hand_list.push(json!([k]));
            idx_map.push(i);
        }
    }
    // re-number images so entry n shows hand/<idx_map[n]>.png
    let h0 = out.get("img/standard/hand/0.png").cloned();
    let h1 = out.get("img/standard/hand/1.png").cloned();
    out.retain(|k, _| !k.starts_with("img/standard/hand/"));
    for (n, i) in idx_map.iter().enumerate() {
        if let Some(b) = if *i == 0 { h0.clone() } else { h1.clone() } {
            out.insert(format!("img/standard/hand/{n}.png"), b);
        }
    }
    let dec = &cfg["decoration"];
    let mouse = !osu["tablet"].as_bool().unwrap_or(false) && !osu["mouse"].as_bool().map(|m| !m).unwrap_or(false);
    let rgb = dec["rgb"].clone();
    let config = json!({
        "decoration": {
            "armLineColor": [0, 0, 0],
            "emoticonClear": [],
            "emoticonKeep": true,
            "hand_offset": [0, 0],
            "leftHanded": dec["leftHanded"].as_bool().unwrap_or(false),
            "offsetX": dec["offsetX"].clone(),
            "offsetY": dec["offsetY"].clone(),
            "scalar": dec["scalar"].clone(),
            "rgb": rgb,
            "soundClear": [],
            "soundKeep": true,
            "window_size": [612, 354]
        },
        "mode": 1,
        "standard": {
            "face": [], "hand": hand_list, "keyboard": [], "l2d": false, "mouse": mouse,
            "mouse_left": [1], "mouse_right": [2], "mouse_side": [5, 6], "sounds": [],
            "l2d_expression": [], "l2d_motion": [], "l2d_motion_lockhand": []
        }
    });
    Ok((out, config))
}

/// Import the first setup found in `src` (kept for callers that want one).
pub fn import(src: &Path) -> Result<Imported> {
    import_all(src)?.into_iter().next().ok_or_else(|| anyhow!("nothing imported"))?
}

/// Import every Bongo Cat setup found in `src` (folder or .zip) into
/// Resources/BCM016. Each entry is that setup's own result.
pub fn import_all(src: &Path) -> Result<Vec<Result<Imported>>> {
    let tree = if src.is_dir() {
        load_dir(src)?
    } else if src.extension().map(|e| e.eq_ignore_ascii_case("zip")).unwrap_or(false) {
        load_zip(src)?
    } else if src.file_name().map(|n| n.eq_ignore_ascii_case("config.json")).unwrap_or(false) {
        load_dir(src.parent().ok_or_else(|| anyhow!("bad path"))?)?
    } else {
        bail!("choose a Bongo Cat folder, its config.json, or a .zip");
    };
    let roots = find_roots(&tree);
    if roots.is_empty() {
        bail!("no Bongo Cat setup found (expected config.json with img/standard|keyboard|gamepad or img/osu)");
    }
    Ok(roots.into_iter().map(|(prefix, flavor)| import_root(&tree, &prefix, flavor, src)).collect())
}

/// Write `entries` as `<dir>/<base>.pack`; identical earlier imports are reused.
fn write_pack(dir: &Path, base: &str, entries: &[(String, Vec<u8>)]) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{base}.importing"));
    // imports are PawDesk's own (unencrypted) packs, so they work without any key file
    crate::pack::write_plain(&tmp, entries)?;
    // an earlier import with the same contents (in either pack format) is reused
    let same_content = |p: &Path| -> bool {
        let Ok(old) = crate::pack::Pack::open(p) else { return false };
        old.names().count() == entries.len()
            && entries.iter().all(|(n, b)| old.read(n).map(|x| x == *b).unwrap_or(false))
    };
    let mut out = dir.join(format!("{base}.pack"));
    let mut k = 2;
    let mut reused = false;
    while out.exists() {
        if same_content(&out) {
            reused = true;
            break;
        }
        out = dir.join(format!("{base}_{k}.pack"));
        k += 1;
    }
    if reused {
        let _ = std::fs::remove_file(&tmp);
    } else {
        std::fs::rename(&tmp, &out)?;
    }
    let p = crate::pack::Pack::open(&out)?;
    if p.names().count() != entries.len() {
        bail!("pack verification failed");
    }
    Ok(out)
}

/// PNG width/height from the IHDR chunk.
fn png_size(b: &[u8]) -> Option<(i32, i32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().ok()?) as i32;
    let h = u32::from_be_bytes(b[20..24].try_into().ok()?) as i32;
    (w > 0 && h > 0).then_some((w, h))
}

/// A BongoCat model folder -> `Resources/BongoCat/BongoCat_<name>.pack`.
fn import_bongocat(tree: &Tree, prefix: &str, stored_mode: Option<String>, src: &Path) -> Result<Imported> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (k, v) in tree {
        if let Some(rel) = k.strip_prefix(prefix) {
            // version-control and OS metadata are not part of the model
            let junk = rel.split('/').any(|s| s == ".git" || s == "__MACOSX" || s == ".DS_Store" || s == "Thumbs.db");
            if !rel.is_empty() && !rel.ends_with('/') && !junk {
                files.push((rel.to_string(), v.clone()));
            }
        }
    }
    let rel_names: Vec<String> = files.iter().map(|(n, _)| n.to_lowercase()).collect();
    if !rel_names.iter().any(|n| n.ends_with(".model3.json")) {
        bail!("BongoCat model has no .model3.json");
    }
    let folder = prefix.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    let mode = crate::bongocat::infer_mode(&rel_names, &folder, stored_mode.as_deref());
    // name: the innermost folder that is not a generic one ("cat_model", "img", a mode
    // name, "models"...), else the archive / folder name; built-in models (folders named
    // after their mode) also get the mode appended
    let generic = |s: &str| {
        let l = s.to_lowercase();
        l.is_empty()
            || crate::bongocat::Mode::parse(&l).is_some()
            || ["cat_model", "model", "models", "img", "resources", "assets", "custom-models"].contains(&l.as_str())
    };
    let named = prefix.trim_end_matches('/').rsplit('/').find(|s| !generic(s)).map(|s| s.to_string());
    let outer = named.or_else(|| src.file_stem().map(|s| s.to_string_lossy().into_owned())).unwrap_or_else(|| "BongoCat".into());
    let title = if crate::bongocat::Mode::parse(&folder).is_some() { format!("{outer} {}", mode.name()) } else { outer };
    let background = files.iter().find(|(n, _)| n.eq_ignore_ascii_case("resources/background.png")).map(|(_, b)| b.clone());
    let cover = files.iter().find(|(n, _)| n.eq_ignore_ascii_case("resources/cover.png")).map(|(_, b)| b.clone());
    let desc = json!({
        "ItemInfo": [
            {"Language": "schinese", "PackTitle": title, "PackDescription": "从 BongoCat 导入"},
            {"Language": "english", "PackTitle": title, "PackDescription": "Imported from BongoCat"}
        ],
        "ItemType": "BongoCat Model",
        "Mode": mode.name(),
        "ProviderID": "",
        "ProviderName": "",
        "Version": 2
    });
    let mut entries: Vec<(String, Vec<u8>)> = vec![("itemdesc".into(), serde_json::to_vec_pretty(&desc)?)];
    if let Some(c) = cover.clone().or(background.clone()) {
        entries.push(("Cover.png".into(), c));
    }
    let n = files.len();
    for (k, v) in files {
        entries.push((format!("model\\{}", k.replace('/', "\\")), v));
    }
    let dir = crate::config::resources_dir().join("BongoCat");
    let out = write_pack(&dir, &format!("BongoCat_{}", safe_name(&title)), &entries)?;
    let window_size = background.as_deref().or(cover.as_deref()).and_then(png_size);
    Ok(Imported { pack: out, title, kind: "BongoCat", module: "Internal/Draw/BongoCat", window_size, files: n })
}

fn import_root(tree: &Tree, prefix: &str, flavor: Flavor, src: &Path) -> Result<Imported> {
    if let Flavor::BongoCat(mode) = flavor {
        return import_bongocat(tree, prefix, mode, src);
    }
    let prefix = prefix.to_string();
    let cfg_bytes = tree.get(&format!("{prefix}config.json")).cloned().unwrap_or_default();
    let cfg = crate::json::parse_bytes(&cfg_bytes)?;

    // title: the setup's folder name, else the archive / folder name
    let folder_title = prefix.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).map(|s| s.to_string());
    let src_title = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.eq_ignore_ascii_case("config"))
        .or_else(|| src.parent().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().into_owned()));
    // a whole Bongo Cat install ("bongo_cat_mver_0.1.6_64", "Bongo Cat Mver", ...) says
    // nothing about the model; the archive / outer folder name does
    let generic = |s: &str| {
        let l = s.to_lowercase().replace(['_', '-', ' '], "");
        l.starts_with("bongocat") || l.contains("mver") || l == "bongo" || l.starts_with("bongocatosu")
    };
    let title = match (folder_title, src_title) {
        (Some(f), Some(s)) if generic(&f) && !generic(&s) => s,
        (Some(f), _) => f,
        (None, Some(s)) => s,
        (None, None) => "Bongo Cat".into(),
    };

    let (files, config, kind): (Tree, Value, &'static str) = match flavor {
        Flavor::Mver => {
            let mut f = Tree::new();
            for (k, v) in tree {
                if let Some(rel) = k.strip_prefix(&prefix) {
                    if rel.starts_with("img/") {
                        f.insert(rel.to_string(), v.clone());
                    }
                }
            }
            (f, cfg.clone(), "Bongo Cat Mver")
        }
        Flavor::Osu => {
            let (f, c) = convert_osu(tree, &prefix, &cfg)?;
            (f, c, "bongocat-osu")
        }
        Flavor::BongoCat(_) => unreachable!(),
    };
    if files.is_empty() {
        bail!("the setup has no images or models under img/");
    }

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let desc = json!({
        "ItemInfo": [
            {"Language": "schinese", "PackTitle": title, "PackDescription": format!("从 {kind} 导入")},
            {"Language": "english", "PackTitle": title, "PackDescription": format!("Imported from {kind}")}
        ],
        "ItemType": "Bongo Cat Mver0.1.6",
        "ProviderID": "",
        "ProviderName": "",
        "Version": 2
    });
    entries.push(("itemdesc".into(), serde_json::to_vec_pretty(&desc)?));
    entries.push(("config.json".into(), serde_json::to_vec_pretty(&config)?));
    // a cover for the pack picker: the first background / cat image found
    for c in ["img/standard/cat.png", "img/standard/mousebg.png", "img/keyboard/bg.png", "img/gamepad/bg.png"] {
        if let Some(b) = files.get(c) {
            entries.push(("Cover.png".into(), b.clone()));
            break;
        }
    }
    let n = files.len();
    for (k, v) in files {
        entries.push((k.replace('/', "\\"), v));
    }

    let dir = crate::config::resources_dir().join("BCM016");
    let out = write_pack(&dir, &format!("Imported_{}", safe_name(&title)), &entries)?;
    let ws = &config["decoration"]["window_size"];
    let window_size = match (ws[0].as_i64(), ws[1].as_i64()) {
        (Some(w), Some(h)) if w > 32 && h > 32 => Some((w as i32, h as i32)),
        _ => None,
    };
    Ok(Imported { pack: out, title, kind, module: "Internal/Draw/BCM016", window_size, files: n })
}

/// Add an imported pack to the scene: into a new window sized like the
/// original Bongo Cat window, so it does not cover the existing ones.
pub fn add_to_scene(doc: &mut Value, imp: &Imported, nth: usize) {
    let file = imp.pack.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let (w, h) = imp.window_size.unwrap_or((612, 354));
    let mut win = crate::preset::default_window(&imp.title);
    let g = gcd(w, h).max(1);
    win["AspectRatio"] = json!([w / g, h / g]);
    win["Size"] = json!([w, h]);
    win["Pos"] = json!([240 + 40 * nth as i32, 240 + 40 * nth as i32]);
    let obj = crate::preset::default_drawobj(imp.module, &imp.title, &file);
    if let Some(ws) = doc["Windows"].as_array_mut() {
        ws.push(json!({"DrawObjs": [obj], "Window": win}));
    }
}

fn gcd(a: i32, b: i32) -> i32 {
    if b == 0 {
        a.abs()
    } else {
        gcd(b, a % b)
    }
}
