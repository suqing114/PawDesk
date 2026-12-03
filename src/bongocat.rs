//! BongoCat model folders (the format used by vladelaina/BongoCat and the
//! BongoCat app it descends from): PawDesk's "BongoCat model" draw object.
//!
//! A model folder holds a Live2D model (`*.model3.json`) and
//! `resources/background.png` (canvas), `resources/cover.png` (thumbnail),
//! `resources/left-keys/<Key>.png`, `resources/right-keys/<Key>.png`.
//! Key names follow the BongoCat convention (`KeyA`, `Num1`, `ShiftLeft`,
//! `Return`, `UpArrow`, `F5`→`Fn`, gamepad `South`/`East`/`DPadUp`/`LeftTrigger2`…).
//! Pressing a key shows its image over the cat; the folder it lives in says
//! which paw goes down. Layers: background, Live2D, active key images.
//!
//! PawDesk stores an imported model as a pack: `itemdesc` (ItemType
//! "BongoCat Model", `Mode`) plus the model folder under `model/`.

use crate::behavior::{Behavior, Bus};
use crate::cubism::model::Live2D;
use crate::input::{Ev, Frame};
use crate::pack::{norm, Pack};
use crate::render::{draw_textured, Gpu, Surface, Texture, Vtx};
use anyhow::{anyhow, Result};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Standard,
    Keyboard,
    Gamepad,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Standard => "standard",
            Mode::Keyboard => "keyboard",
            Mode::Gamepad => "gamepad",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_lowercase().as_str() {
            "standard" => Some(Mode::Standard),
            "keyboard" => Some(Mode::Keyboard),
            "gamepad" => Some(Mode::Gamepad),
            _ => None,
        }
    }
}

struct Img {
    tex: Texture,
    w: f32,
    h: f32,
}

pub struct BongoCatModel {
    pub l2d: Live2D,
    pub mode: Mode,
    background: Option<Img>,
    /// key name -> (right paw?, image)
    keys: HashMap<String, (bool, Img)>,
    canvas: (f32, f32),
    left: Option<String>,
    right: Option<String>,
    prev_pad: [bool; 21],
    prev_trig: [bool; 2],
    /// Mver-rigged model (has ParamMouseX/Y): the paw holding the mouse follows the
    /// pointer and the head is not mirrored, as BongoCat does for Mver projection
    mver_rig: bool,
    /// smoothed pointer (0..1 in the mouse catch area)
    pointer: Option<(f32, f32)>,
}

/// PawDesk's DIK scan codes -> BongoCat key names (most specific first).
fn key_names(code: u8) -> &'static [&'static str] {
    match code {
        0x01 => &["Escape"],
        0x02 => &["Num1"],
        0x03 => &["Num2"],
        0x04 => &["Num3"],
        0x05 => &["Num4"],
        0x06 => &["Num5"],
        0x07 => &["Num6"],
        0x08 => &["Num7"],
        0x09 => &["Num8"],
        0x0A => &["Num9"],
        0x0B => &["Num0"],
        0x0C => &["Minus"],
        0x0D => &["Equal"],
        0x0E => &["Backspace"],
        0x0F => &["Tab"],
        0x10 => &["KeyQ"],
        0x11 => &["KeyW"],
        0x12 => &["KeyE"],
        0x13 => &["KeyR"],
        0x14 => &["KeyT"],
        0x15 => &["KeyY"],
        0x16 => &["KeyU"],
        0x17 => &["KeyI"],
        0x18 => &["KeyO"],
        0x19 => &["KeyP"],
        0x1A => &["LeftBracket"],
        0x1B => &["RightBracket"],
        0x1C => &["Return"],
        0x1D => &["ControlLeft", "Control"],
        0x1E => &["KeyA"],
        0x1F => &["KeyS"],
        0x20 => &["KeyD"],
        0x21 => &["KeyF"],
        0x22 => &["KeyG"],
        0x23 => &["KeyH"],
        0x24 => &["KeyJ"],
        0x25 => &["KeyK"],
        0x26 => &["KeyL"],
        0x27 => &["SemiColon"],
        0x28 => &["Quote"],
        0x29 => &["BackQuote"],
        0x2A => &["ShiftLeft", "Shift"],
        0x2B => &["BackSlash"],
        0x2C => &["KeyZ"],
        0x2D => &["KeyX"],
        0x2E => &["KeyC"],
        0x2F => &["KeyV"],
        0x30 => &["KeyB"],
        0x31 => &["KeyN"],
        0x32 => &["KeyM"],
        0x33 => &["Comma"],
        0x34 => &["Dot"],
        0x35 => &["Slash"],
        0x36 => &["ShiftRight", "Shift"],
        0x37 => &["KpMultiply"],
        0x38 => &["Alt"],
        0x39 => &["Space"],
        0x3A => &["CapsLock"],
        0x3B => &["F1", "Fn"],
        0x3C => &["F2", "Fn"],
        0x3D => &["F3", "Fn"],
        0x3E => &["F4", "Fn"],
        0x3F => &["F5", "Fn"],
        0x40 => &["F6", "Fn"],
        0x41 => &["F7", "Fn"],
        0x42 => &["F8", "Fn"],
        0x43 => &["F9", "Fn"],
        0x44 => &["F10", "Fn"],
        0x45 => &["Pause"],
        0x46 => &["ScrollLock"],
        0x47 => &["Kp7"],
        0x48 => &["Kp8"],
        0x49 => &["Kp9"],
        0x4A => &["KpMinus"],
        0x4B => &["Kp4"],
        0x4C => &["Kp5"],
        0x4D => &["Kp6"],
        0x4E => &["KpPlus"],
        0x4F => &["Kp1"],
        0x50 => &["Kp2"],
        0x51 => &["Kp3"],
        0x52 => &["Kp0"],
        0x53 => &["KpDelete"],
        0x56 => &["IntlBackslash"],
        0x57 => &["F11", "Fn"],
        0x58 => &["F12", "Fn"],
        0x9C => &["KpReturn", "Return"],
        0x9D => &["ControlRight", "Control"],
        0xB5 => &["KpDivide"],
        0xB7 => &["PrintScreen"],
        0xB8 => &["AltGr", "Alt"],
        0xC5 => &["NumLock"],
        0xC7 => &["Home"],
        0xC8 => &["UpArrow"],
        0xC9 => &["PageUp"],
        0xCB => &["LeftArrow"],
        0xCD => &["RightArrow"],
        0xCF => &["End"],
        0xD0 => &["DownArrow"],
        0xD1 => &["PageDown"],
        0xD2 => &["Insert"],
        0xD3 => &["Delete"],
        0xDB => &["MetaLeft", "Meta"],
        0xDC => &["MetaRight", "Meta"],
        _ => &[],
    }
}

/// Gamepad buttons (PawDesk's SDL order) -> BongoCat names.
const PAD_NAMES: [&str; 15] = [
    "South", "East", "West", "North", "Select", "Mode", "Start", "LeftThumb", "RightThumb", "LeftTrigger",
    "RightTrigger", "DPadUp", "DPadDown", "DPadLeft", "DPadRight",
];

fn load_img(gpu: &Gpu, bytes: &[u8]) -> Option<Img> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = (img.width(), img.height());
    gpu.texture_from_rgba(w, h, img.as_raw()).ok().map(|tex| Img { tex, w: w as f32, h: h as f32 })
}

/// Decide the mode of a model folder from its files (BongoCat's rules).
pub fn infer_mode(files: &[String], folder_name: &str, stored: Option<&str>) -> Mode {
    if let Some(m) = stored.and_then(Mode::parse) {
        return m;
    }
    if let Some(m) = Mode::parse(folder_name) {
        return m;
    }
    if files.iter().any(|f| f.ends_with("resources/right-keys/east.png")) {
        return Mode::Gamepad;
    }
    if files.iter().any(|f| f.contains("resources/right-keys/")) {
        return Mode::Keyboard;
    }
    Mode::Standard
}

impl BongoCatModel {
    pub fn load(gpu: &Gpu, pack: &Pack) -> Result<Self> {
        let names: Vec<String> = pack.names().map(norm).collect();
        let model3 = names
            .iter()
            .filter(|n| n.ends_with(".model3.json"))
            .min_by_key(|n| n.matches('/').count())
            .cloned()
            .ok_or_else(|| anyhow!("no .model3.json in BongoCat model"))?;
        let base = model3.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
        let l2d = Live2D::load(gpu, pack, &model3)?;
        let info = pack.read_json("itemdesc").unwrap_or_default();
        let folder = base.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let mode = infer_mode(&names, folder, info["Mode"].as_str());

        let res = format!("{base}resources/");
        // only background.png is drawn; cover.png is a showcase picture (often the
        // whole character), so it just tells the canvas size when there is no background
        let background = pack.read(&format!("{res}background.png")).ok().and_then(|b| load_img(gpu, &b));
        let cover_size = pack
            .read(&format!("{res}cover.png"))
            .ok()
            .and_then(|b| image::load_from_memory(&b).ok())
            .map(|i| (i.width() as f32, i.height() as f32));
        // the original file names keep their case; read them from the pack directory
        let original: HashMap<String, String> = pack.names().map(|n| (norm(n), n.replace('\\', "/"))).collect();
        let mut keys = HashMap::new();
        for (dir, right) in [("left-keys", false), ("right-keys", true)] {
            let prefix = format!("{res}{dir}/");
            for n in names.iter().filter(|n| n.starts_with(&prefix) && n.ends_with(".png")) {
                let shown = original.get(n).cloned().unwrap_or_else(|| n.clone());
                let stem = shown.rsplit('/').next().unwrap_or("").trim_end_matches(".png").trim_end_matches(".PNG").to_string();
                if let Some(img) = pack.read(n).ok().and_then(|b| load_img(gpu, &b)) {
                    // right-keys win when a name exists in both folders
                    if right || !keys.contains_key(&stem) {
                        keys.insert(stem, (right, img));
                    }
                }
            }
        }
        // key images are full-canvas overlays, so they decide the canvas when there is no background
        let key_size = keys.values().next().map(|(_, i)| (i.w, i.h));
        let canvas = match (&background, key_size, cover_size) {
            (Some(b), _, _) => (b.w, b.h),
            (None, Some(k), _) => k,
            (None, None, Some(c)) => c,
            _ => (l2d.model.canvas_size.x.max(1.0), l2d.model.canvas_size.y.max(1.0)),
        };
        let mut l2d = l2d;
        l2d.look_at = true;
        let mver_rig = l2d.has_param("ParamMouseX") || l2d.has_param("ParamMouseY");
        Ok(Self {
            l2d,
            mode,
            background,
            keys,
            canvas,
            left: None,
            right: None,
            prev_pad: [false; 21],
            prev_trig: [false; 2],
            mver_rig,
            pointer: None,
        })
    }

    pub fn describe(&self) -> String {
        format!("{} · {} key images · {} params", self.mode.name(), self.keys.len(), self.l2d.model.param_ids.len())
    }

    fn press(&mut self, candidates: &[&str], down: bool) {
        let Some((name, right)) = candidates.iter().find_map(|c| self.keys.get(*c).map(|(r, _)| (c.to_string(), *r))) else {
            return;
        };
        let slot = if right { &mut self.right } else { &mut self.left };
        if down {
            *slot = Some(name);
        } else if slot.as_deref() == Some(name.as_str()) {
            *slot = None;
        }
    }

    pub fn update(&mut self, dt: f32, f: &Frame, b: &Behavior, bus: &mut Bus) {
        for ev in &f.events {
            if let Ev::Key(code, down) = ev {
                self.press(key_names(*code), *down);
            }
        }
        // gamepad buttons and triggers (edges)
        for (i, name) in PAD_NAMES.iter().enumerate() {
            let now = f.pad.buttons[i];
            if now != self.prev_pad[i] {
                self.press(&[name], now);
                self.prev_pad[i] = now;
            }
        }
        for (k, name) in ["LeftTrigger2", "RightTrigger2"].iter().enumerate() {
            let now = f.pad.axes[4 + k] > 0.5;
            if now != self.prev_trig[k] {
                self.press(&[name], now);
                self.prev_trig[k] = now;
            }
        }
        let mut set = |k: &str, v: f32| {
            bus.insert(k.to_string(), v);
        };
        set("CatParamLeftHandDown", if self.left.is_some() { 1.0 } else { 0.0 });
        set("CatParamRightHandDown", if self.right.is_some() { 1.0 } else { 0.0 });
        set("ParamMouseLeftDown", if f.mouse[0] { 1.0 } else { 0.0 });
        set("ParamMouseRightDown", if f.mouse[1] { 1.0 } else { 0.0 });
        let pad = &f.pad;
        let lmove = pad.axes[0].abs() + pad.axes[1].abs() > 0.05;
        let rmove = pad.axes[2].abs() + pad.axes[3].abs() > 0.05;
        set("CatParamStickLX", pad.axes[0] * 30.0);
        set("CatParamStickLY", -pad.axes[1] * 30.0);
        set("CatParamStickRX", pad.axes[2] * 30.0);
        set("CatParamStickRY", -pad.axes[3] * 30.0);
        set("CatParamStickLeftDown", if pad.buttons[7] { 1.0 } else { 0.0 });
        set("CatParamStickRightDown", if pad.buttons[8] { 1.0 } else { 0.0 });
        set("CatParamStickShowLeftHand", if lmove || pad.buttons[7] { 1.0 } else { 0.0 });
        set("CatParamStickShowRightHand", if rmove || pad.buttons[8] { 1.0 } else { 0.0 });
        // pointer, eased like BongoCat (alpha = 1 - 0.75^(dt*60))
        let (tu, tv) = b.mouse_uv;
        let (u, v) = match self.pointer {
            None => (tu, tv),
            Some((pu, pv)) => {
                let a = (1.0 - 0.75f32.powf(dt * 60.0)).clamp(0.0, 1.0);
                (pu + (tu - pu) * a, pv + (tv - pv) * a)
            }
        };
        self.pointer = Some((u, v));
        if self.mver_rig {
            // the paw holding the mouse: X runs min..max left to right, Y max..min top to bottom
            let range = |id: &str| {
                self.l2d.param_lookup.get(id).map(|&i| (self.l2d.model.param_min[i], self.l2d.model.param_max[i]))
            };
            if let Some((mn, mx)) = range("ParamMouseX") {
                set("ParamMouseX", mn + u * (mx - mn));
            }
            if let Some((mn, mx)) = range("ParamMouseY") {
                set("ParamMouseY", mx - v * (mx - mn));
            }
        }
        // the cat looks toward the pointer; BongoCat mirrors the horizontal axis only for
        // its own (non-Mver) models
        let look_x = if self.mver_rig { 2.0 * u - 1.0 } else { 1.0 - 2.0 * u };
        self.l2d.set_look_target(look_x, 1.0 - 2.0 * v);
        self.l2d.update(dt, bus);
    }

    /// Pixel rect of the canvas inside the window, after object scale and offset.
    fn canvas_rect(&self, sw: f32, sh: f32, offset: [f32; 2], scale: [f32; 2]) -> [f32; 4] {
        let (cw, ch) = self.canvas;
        let fit = (sw / cw).min(sh / ch);
        let (w, h) = (cw * fit * scale[0], ch * fit * scale[1]);
        let x = (sw - w) * 0.5 + offset[0] * fit;
        let y = (sh - h) * 0.5 + offset[1] * fit;
        [x, y, w, h]
    }

    pub fn draw(&mut self, gpu: &Gpu, surf: &Surface, sw: f32, sh: f32, offset: [f32; 2], scale: [f32; 2], opacity: f32) {
        let r = self.canvas_rect(sw, sh, offset, scale);
        let quad = |img: &Img| {
            let ndc = |x: f32, y: f32| (x / sw * 2.0 - 1.0, 1.0 - y / sh * 2.0);
            let (x0, y0) = ndc(r[0], r[1]);
            let (x1, y1) = ndc(r[0] + r[2], r[1] + r[3]);
            let v = |x: f32, y: f32, u: f32, vv: f32| Vtx { x, y, u, v: vv };
            let verts = [
                v(x0, y0, 0.0, 0.0),
                v(x1, y0, 1.0, 0.0),
                v(x0, y1, 0.0, 1.0),
                v(x1, y0, 1.0, 0.0),
                v(x1, y1, 1.0, 1.0),
                v(x0, y1, 0.0, 1.0),
            ];
            let _ = img.w + img.h;
            draw_textured(gpu, &img.tex, &verts, opacity, [1.0; 3]);
        };
        if let Some(bg) = &self.background {
            quad(bg);
        }
        let x = self.l2d.fit_xform(sw, sh, r, false);
        self.l2d.draw(gpu, surf, x, opacity, None);
        for name in [self.left.clone(), self.right.clone()].into_iter().flatten() {
            if let Some((_, img)) = self.keys.get(&name) {
                quad(img);
            }
        }
    }
}
