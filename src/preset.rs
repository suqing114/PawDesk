//! CatTuber preset files (Presets/*.json). Kept as a JSON tree so every field
//! the original writes survives a round trip; typed helpers read/write the
//! parts this program uses.

use anyhow::Result;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const LAST_EXIT: &str = "_lastexit";

pub fn path_of(name: &str) -> PathBuf {
    crate::config::presets_dir().join(format!("{name}.json"))
}

pub fn list() -> Vec<(String, Value)> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(crate::config::presets_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
            if p.extension().map(|x| x != "json").unwrap_or(true) || stem.contains(".bak") {
                continue;
            }
            if let Ok(j) = load(&p) {
                v.push((stem.to_string(), j));
            }
        }
    }
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

pub fn load(p: &Path) -> Result<Value> {
    let b = std::fs::read(p)?;
    let mut j = crate::json::parse_bytes(&b)?;
    normalize(&mut j);
    Ok(j)
}

pub fn save(name: &str, j: &Value) -> Result<()> {
    let p = path_of(name);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // jsoncpp-style indentation (tabs, " : ")
    let s = to_jsoncpp(j, 0);
    std::fs::write(&p, s)?;
    Ok(())
}

fn to_jsoncpp(v: &Value, ind: usize) -> String {
    let tab = |n: usize| "\t".repeat(n);
    match v {
        Value::Object(m) => {
            if m.is_empty() {
                return "{}".into();
            }
            let mut s = String::from("\n");
            s += &tab(ind);
            s += "{\n";
            let n = m.len();
            for (i, (k, x)) in m.iter().enumerate() {
                s += &tab(ind + 1);
                s += &serde_json::to_string(k).unwrap();
                s += " : ";
                let inner = to_jsoncpp(x, ind + 1);
                s += &inner;
                if i + 1 < n {
                    s += ",";
                }
                s += "\n";
            }
            s += &tab(ind);
            s += "}";
            s
        }
        Value::Array(a) => {
            if a.is_empty() {
                return "[]".into();
            }
            let mut s = String::from("\n");
            s += &tab(ind);
            s += "[\n";
            let n = a.len();
            for (i, x) in a.iter().enumerate() {
                s += &tab(ind + 1);
                s += to_jsoncpp(x, ind + 1).trim_start_matches('\n').trim_start_matches('\t');
                if i + 1 < n {
                    s += ",";
                }
                s += "\n";
            }
            s += &tab(ind);
            s += "]";
            s
        }
        other => serde_json::to_string(other).unwrap(),
    }
    .replace("\n\t\n", "\n")
}

/// Fill defaults so the rest of the code can index freely.
pub fn normalize(j: &mut Value) {
    if !j.is_object() {
        *j = json!({});
    }
    let o = j.as_object_mut().unwrap();
    o.entry("AppSettings").or_insert(json!({
        "Mouse": {"MouseCatchArea": "AllScreens", "MouseInput": "Move", "MouseInvertX": false, "MouseSpeed": 1.0},
        "Sound": {"Volume": 50.0},
        "Window": {"WindowBorder": true, "WindowLock": false, "WindowTop": "No"}
    }));
    o.entry("InputObjs").or_insert(json!([]));
    o.entry("PresetInfo").or_insert(json!({"Favorite": false, "GenerateTime": now_stamp(), "Name": "preset"}));
    o.entry("Windows").or_insert(json!([]));
    for w in o.get_mut("Windows").unwrap().as_array_mut().unwrap() {
        let wo = w.as_object_mut().unwrap();
        wo.entry("DrawObjs").or_insert(json!([]));
        wo.entry("Window").or_insert(default_window("主窗口"));
    }
}

pub fn now_stamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn default_window(name: &str) -> Value {
    json!({
        "AspectRatio": [4, 3],
        "Name": name,
        "Opacity": 1.0,
        "Pos": [297, 179],
        "Size": [760, 570],
        "State": "Normal"
    })
}

pub fn default_drawobj(module: &str, name: &str, pack: &str) -> Value {
    let mut settings = json!({"PackFile": pack, "IsWorkshopItem": false});
    if module == "Internal/Input/HandheldItem" {
        settings["color"] = json!([0, 255, 255]);
        settings["colorEffect"] = json!(false);
        settings["colorEffectPeriod"] = json!(30.0);
        settings["modelFile"] = json!(pack);
    }
    json!({
        "AppRelated": {
            "ModulePath": module,
            "ObjName": name,
            "Offset": [0, 0],
            "Opacity": 1.0,
            "Scale": [1.0, 1.0],
            "State": "Normal"
        },
        "ObjSettings": settings
    })
}

pub fn default_inputobj(module: &str, name: &str) -> Value {
    let settings = match module {
        "Internal/Input/GameController" => json!({
            "Deadband_GP": 0.12, "Deadband_GP_trigger": 0.12, "Deadband_JS": 0.0,
            "Devide_GP": false, "Devide_JS": false
        }),
        "Internal/Input/FaceTracking" => json!({"Camera": 0, "Fps": 30, "Port": 11573, "Mirror": true}),
        "Internal/Input/NetworkInput" => json!({"Mode": "Receive", "IP": "127.0.0.1", "Port": 11451}),
        _ => json!({}),
    };
    json!({"AppRelated": {"ModulePath": module, "ObjName": name, "State": "Normal"}, "ObjSettings": settings})
}

pub fn initial() -> Value {
    let mut j = json!({
        "AppSettings": {
            "Mouse": {"MouseCatchArea": "AllScreens", "MouseInput": "Move", "MouseInvertX": false, "MouseSpeed": 1.0},
            "Sound": {"Volume": 50.0},
            "Window": {"WindowBorder": true, "WindowLock": false, "WindowTop": "No"}
        },
        "InputObjs": [default_inputobj("Internal/Input/Keyboard_Mouse", "键鼠输入")],
        "PresetInfo": {"Favorite": false, "GenerateTime": now_stamp(), "Name": "初始设置"},
        "Windows": [{
            "DrawObjs": [
                default_drawobj("Internal/Draw/Table", "桌子", "28kGameKeyboard.pack"),
                default_drawobj("Internal/Input/HandheldItem", "鼠标", "blackRGBmouse.pack"),
                default_drawobj("Internal/Input/Character", "角色", "defaultCharacter.pack")
            ],
            "Window": default_window("主窗口")
        }]
    });
    normalize(&mut j);
    j
}

pub fn f(v: &Value, d: f32) -> f32 {
    v.as_f64().map(|x| x as f32).unwrap_or(d)
}
pub fn i(v: &Value, d: i32) -> i32 {
    v.as_f64().map(|x| x as i32).unwrap_or(d)
}
pub fn b(v: &Value, d: bool) -> bool {
    v.as_bool().unwrap_or(d)
}
pub fn s<'a>(v: &'a Value, d: &'a str) -> &'a str {
    v.as_str().unwrap_or(d)
}
