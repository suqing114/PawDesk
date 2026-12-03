//! CatTuber-rs: a Rust reimplementation of CatTuber (Steam app 1337970).
//! Reads CatTuber's encrypted .pack resources and presets, renders the Live2D
//! models in per-pixel transparent desktop windows and drives them from
//! keyboard / mouse / gamepad / face-tracking / network input.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod bcm;
mod bongocat;
mod behavior;
mod config;
mod cubism;
mod engine;
mod icon;
mod import;
mod migrate;
mod input;
mod json;
mod net;
mod osf;
mod pack;
mod preset;
mod render;
mod steam;
mod ui;
mod vcam;

use std::path::PathBuf;

fn last_exit_path() -> PathBuf {
    config::last_exit_path()
}

fn startup_preset() -> (serde_json::Value, bool) {
    // our own last-exit state first, then the original app's, then its default preset
    let cands = [
        last_exit_path(),
        preset::path_of(preset::LAST_EXIT),
        preset::path_of("Initial preset"),
    ];
    for (i, p) in cands.iter().enumerate() {
        if let Ok(j) = preset::load(p) {
            if j["Windows"].as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                return (j, i == 0);
            }
        }
    }
    (preset::initial(), false)
}

/// Prints to stderr: the Cubism Core DLL breaks redirected stdout once loaded.
fn dump(path: &str) -> anyhow::Result<()> {
    let p = pack::Pack::open(std::path::Path::new(path))?;
    let info = p.info();
    eprintln!("type: {}  provider: {}  titles: {:?}", info.item_type, info.provider, info.titles);
    for n in p.names() {
        eprintln!("  {n}");
    }
    let api = cubism::core::init(config::core_dll().as_deref())?;
    let models = p.find_all_suffix(".model3.json");
    eprintln!("models: {models:?}");
    for m3 in models {
        let j = p.read_json(&m3)?;
        let dir = m3.rsplit_once('/').map(|d| d.0).unwrap_or("");
        let Some(moc) = j["FileReferences"]["Moc"].as_str() else {
            eprintln!("== {m3}: no Moc reference: {}", j.to_string().chars().take(300).collect::<String>());
            continue;
        };
        let mp = if dir.is_empty() { moc.to_string() } else { format!("{dir}/{moc}") };
        let bytes = p.read(&pack::norm(&mp))?;
        let m = cubism::core::Model::from_moc(api, &bytes)?;
        eprintln!("== {m3}: {} params, {} parts, {} drawables", m.param_ids.len(), m.part_ids.len(), m.drawables.len());
        for i in 0..m.param_ids.len() {
            eprintln!("  {:<32} {:>8.2} .. {:>8.2}  (def {:.2})", m.param_ids[i], m.param_min[i], m.param_max[i], m.param_default[i]);
        }
        if let Some(mo) = j["FileReferences"]["Motions"].as_object() {
            for (g, v) in mo {
                eprintln!("  motion group {g}: {}", v.as_array().map(|a| a.len()).unwrap_or(0));
            }
        }
    }
    Ok(())
}

fn main() {
    unsafe {
        use windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("--dump") if args.len() > 2 => {
            if let Err(e) = dump(&args[2]) {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
            return;
        }
        Some("--snapshot") if args.len() > 3 => {
            let frames = args.get(4).and_then(|f| f.parse().ok()).unwrap_or(30);
            if let Err(e) = engine::snapshot(std::path::Path::new(&args[2]), std::path::Path::new(&args[3]), frames) {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
            return;
        }
        Some("--pack") if args.len() > 3 => {
            // pack a folder verbatim (paths relative to it) into a CTBP_v3 file
            let src = std::path::PathBuf::from(&args[2]);
            let mut files = Vec::new();
            fn walk(base: &std::path::Path, d: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
                for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        walk(base, &p, out);
                    } else if let (Ok(rel), Ok(b)) = (p.strip_prefix(base), std::fs::read(&p)) {
                        out.push((rel.to_string_lossy().replace('/', "\\"), b));
                    }
                }
            }
            walk(&src, &src, &mut files);
            match pack::write_auto(std::path::Path::new(&args[3]), &files) {
                Ok(()) => eprintln!("packed {} files", files.len()),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("--decode") if args.len() > 3 => {
            // decode a sound inside a pack without playing it
            let r = pack::Pack::open(std::path::Path::new(&args[2])).and_then(|p| p.read(&args[3])).and_then(|b| {
                use rodio::Source;
                let d = rodio::Decoder::new(std::io::Cursor::new(b))?;
                let (rate, ch) = (d.sample_rate(), d.channels());
                let n = d.count();
                Ok((rate, ch, n))
            });
            match r {
                Ok((rate, ch, n)) => eprintln!("ok: {rate} Hz, {ch} ch, {:.2} s", n as f64 / rate as f64 / ch as f64),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("--import") if args.len() > 2 => {
            // import a customised Bongo Cat (folder or zip) as a BCM016 pack
            match import::import_all(std::path::Path::new(&args[2])) {
                Ok(list) => {
                    for r in list {
                        match r {
                            Ok(i) => eprintln!("imported {} \"{}\" ({} files) -> {}", i.kind, i.title, i.files, i.pack.display()),
                            Err(e) => eprintln!("failed: {e:#}"),
                        }
                    }
                }
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("--vcam-probe") if args.len() > 2 => {
            // run pawdesk_cam.dll in-process (no install needed) and save one camera frame
            let frames = args.get(3).and_then(|f| f.parse().ok()).unwrap_or(30);
            match vcam::probe(Some(std::path::Path::new(&args[2])), frames) {
                Ok(desc) => eprintln!("camera source ok: {desc} -> {}", args[2]),
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Some("--help") | Some("-h") => {
            eprintln!("pawdesk [--show] [--preset <preset.json>] [--import <folder|zip>] [--dump <file.pack>] [--snapshot <preset.json> <out.png> [frames]] [--vcam-probe <out.png> [frames]]");
            return;
        }
        _ => {}
    }

    // first start: copy models/presets from an installed CatTuber once, then never read it again
    if let Some(msg) = migrate::run_if_needed() {
        engine::log(msg);
    }
    let (doc, had_own_state) = match args.iter().position(|a| a == "--preset").and_then(|i| args.get(i + 1)) {
        Some(p) => match preset::load(std::path::Path::new(p)) {
            Ok(j) => (j, true),
            Err(e) => {
                eprintln!("preset {p}: {e:#}");
                startup_preset()
            }
        },
        None => startup_preset(),
    };
    engine::edit(|d| *d = doc);
    vcam::set_background(config::get().vcam_bg);
    vcam::set_enabled(config::get().vcam || std::env::var_os("CTRS_VCAM").is_some());
    let eng = std::thread::Builder::new().name("engine".into()).spawn(engine::run).expect("engine thread");

    let show = !had_own_state || args.iter().any(|a| a == "--show");
    if let Err(e) = ui::run(show) {
        eprintln!("ui: {e}");
    }

    // remember the scene for next start (our own file; the original's presets are untouched)
    let doc = {
        let mut s = engine::shared();
        s.quit = true;
        let mut d = s.doc.clone();
        d["PresetInfo"]["Name"] = serde_json::json!(preset::LAST_EXIT);
        d["PresetInfo"]["GenerateTime"] = serde_json::json!(preset::now_stamp());
        d
    };
    let p = last_exit_path();
    if p.exists() {
        let _ = std::fs::copy(&p, p.with_extension("bak.json"));
    }
    let _ = std::fs::write(&p, serde_json::to_string_pretty(&doc).unwrap_or_default());
    let _ = eng.join();
}
