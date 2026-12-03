//! "Bongo Cat Mver 0.1.6" packs (CatTuber's BCM016 draw object).
//!
//! A pack carries a Bongo-Cat-Mver `config.json` and, per mode
//! (`img/standard`, `img/keyboard`, `img/gamepad`), either a Live2D model
//! (`cat_model/`) or image layers. CatTuber picks the mode from
//! `config.mode` (1 standard, 2 keyboard, 3 gamepad) and that mode's `l2d`
//! flag; the preset's ObjSettings may override both (`BCMMode`, `BCMUseL2D`).
//!
//! Image mode follows Bongo Cat Mver / bongocat-osu:
//!  * standard: background (mouse or tablet), cat, key highlights
//!    (`keyboard/N`), left paw (`hand/N` or `up`), emoticon (`face/N`), the
//!    pointing device at the paw, and the right arm drawn as a filled Bézier
//!    shape with an outline (`armLineColor`), textured with `arm.png`;
//!  * keyboard: bg, cat, key highlights, `lefthand/N` | `leftup`,
//!    `righthand/N` | `rightup`, emoticon;
//!  * gamepad: like keyboard, plus the two sticks following the analog axes.
//! Key combos in the config are Windows virtual-key codes (gamepad mode uses
//! SFML joystick button numbers); sounds play from `sounds/N.*`.

use crate::behavior::{Behavior, Bus};
use crate::cubism::model::Live2D;
use crate::input::Frame;
use crate::pack::{norm, Pack};
use crate::render::{draw_solid, draw_textured, Gpu, Surface, Texture, Vtx};
use anyhow::{anyhow, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

// ----------------------------------------------------------------- key combos

#[derive(Clone, Debug)]
enum Key {
    /// keyboard: any of these DIK codes (generic Shift/Ctrl/Alt match both sides)
    Dik(Vec<u8>),
    Mouse(u8),
    /// gamepad button in SFML numbering
    Pad(u8),
}

#[derive(Clone, Debug, Default)]
struct Combo {
    keys: Vec<Key>,
    prev: bool,
}

/// VK -> DIK scan code(s).
fn vk_to_dik(vk: i64) -> Vec<u8> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC_EX};
    match vk {
        0x10 => return vec![0x2A, 0x36], // Shift
        0x11 => return vec![0x1D, 0x9D], // Ctrl
        0x12 => return vec![0x38, 0xB8], // Alt
        _ => {}
    }
    let sc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
    let mut d = (sc & 0x7f) as u8;
    if sc & 0xff00 == 0xe000 {
        d |= 0x80;
    }
    // navigation keys map to their non-numpad (extended) codes
    if matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x6F | 0xA3 | 0xA5) {
        d |= 0x80;
    }
    vec![d]
}

fn key_of(code: i64, gamepad: bool) -> Option<Key> {
    if gamepad {
        return Some(Key::Pad(code as u8));
    }
    Some(match code {
        1 => Key::Mouse(0),
        2 => Key::Mouse(1),
        4 => Key::Mouse(2),
        5 => Key::Mouse(3),
        6 => Key::Mouse(4),
        c if c > 0 && c < 256 => Key::Dik(vk_to_dik(c)),
        _ => return None,
    })
}

fn combo(v: &Value, gamepad: bool) -> Option<Combo> {
    let keys: Vec<Key> = match v {
        Value::Array(a) => a.iter().filter_map(|k| k.as_i64()).filter_map(|k| key_of(k, gamepad)).collect(),
        Value::Number(n) => n.as_i64().and_then(|k| key_of(k, gamepad)).into_iter().collect(),
        _ => vec![],
    };
    (!keys.is_empty()).then_some(Combo { keys, prev: false })
}

/// A list of combos; empty entries stay as placeholders so indices match image numbers.
fn combos(v: &Value, gamepad: bool) -> Vec<Combo> {
    v.as_array().into_iter().flatten().map(|c| combo(c, gamepad).unwrap_or_default()).collect()
}

/// SFML joystick button -> our SDL-ordered pad index.
fn pad_button(f: &Frame, b: u8) -> bool {
    const MAP: [usize; 14] = [0, 1, 2, 3, 9, 10, 4, 6, 7, 8, 11, 12, 13, 14];
    MAP.get(b as usize).map(|&i| f.pad.buttons[i]).unwrap_or(false)
}

fn key_held(k: &Key, f: &Frame) -> bool {
    match k {
        Key::Dik(codes) => codes.iter().any(|&c| f.keys[c as usize]),
        Key::Mouse(b) => f.mouse[*b as usize],
        Key::Pad(b) => pad_button(f, *b),
    }
}

impl Combo {
    fn held(&self, f: &Frame) -> bool {
        !self.keys.is_empty() && self.keys.iter().all(|k| key_held(k, f))
    }
    /// true on the frame the combo becomes held
    fn rising(&mut self, f: &Frame) -> bool {
        let h = self.held(f);
        let r = h && !self.prev;
        self.prev = h;
        r
    }
}

/// Tracks which entries of a combo list are held, most recent last.
#[derive(Default)]
struct Stack {
    combos: Vec<Combo>,
    order: Vec<usize>,
}

impl Stack {
    fn new(c: Vec<Combo>) -> Self {
        Self { combos: c, order: vec![] }
    }
    fn update(&mut self, f: &Frame) {
        for (i, c) in self.combos.iter_mut().enumerate() {
            let was = c.prev;
            let now = c.held(f);
            c.prev = now;
            if now && !was {
                self.order.retain(|&j| j != i);
                self.order.push(i);
            } else if !now {
                self.order.retain(|&j| j != i);
            }
        }
    }
    fn top(&self) -> Option<usize> {
        self.order.last().copied()
    }
    fn held(&self) -> impl Iterator<Item = usize> + '_ {
        self.combos.iter().enumerate().filter(|(_, c)| c.prev).map(|(i, _)| i)
    }
}

// ----------------------------------------------------------------- images

struct Img {
    tex: Texture,
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Standard,
    Keyboard,
    Gamepad,
}

impl Mode {
    fn dir(self) -> &'static str {
        match self {
            Mode::Standard => "standard",
            Mode::Keyboard => "keyboard",
            Mode::Gamepad => "gamepad",
        }
    }
    fn from_num(n: i64) -> Mode {
        match n {
            2 => Mode::Keyboard,
            3 => Mode::Gamepad,
            _ => Mode::Standard,
        }
    }
}

pub struct Bcm {
    pub l2d: Option<Live2D>,
    pub mode: Mode,
    pub use_l2d: bool,
    imgs: HashMap<String, Img>,
    canvas: (f32, f32),
    // input mapping
    hand: Stack,
    keys: Stack,
    left: Stack,
    right: Stack,
    face: Vec<Combo>,
    sounds: Vec<Combo>,
    expr: Vec<Combo>,
    motion: Vec<Combo>,
    motion_lock: Vec<Combo>,
    emoticon_clear: Combo,
    sound_clear: Combo,
    mouse_left: Vec<Key>,
    mouse_right: Vec<Key>,
    mouse_side: Vec<Key>,
    l3: Vec<Key>,
    r3: Vec<Key>,
    // decoration
    is_mouse: bool,
    dev_offset: [f32; 2],
    dev_scale: f32,
    hand_offset: [f32; 2],
    arm_line: [f32; 3],
    stick_l: [f32; 3],
    stick_r: [f32; 3],
    flip: bool,
    correct: f32,
    l2d_offset: [f32; 2],
    emoticon_keep: bool,
    sound_keep: bool,
    // state
    face_on: Option<usize>,
    face_held: Option<usize>,
    sound_data: Vec<Option<Arc<Vec<u8>>>>,
    audio_group: u64,
    left_down: f32,
    right_down: f32,
    mouse_uv: (f32, f32),
    pad_axes: [f32; 6],
    /// L3 / R3 held, device buttons (left, right, side) held
    stick_click: [bool; 2],
    dev_buttons: [bool; 3],
}

fn arr2(v: &Value, i: usize, d: f32) -> f32 {
    v.get(i).and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(d)
}

fn keys_of(v: &Value, gamepad: bool) -> Vec<Key> {
    v.as_array().into_iter().flatten().filter_map(|k| k.as_i64()).filter_map(|k| key_of(k, gamepad)).collect()
}

impl Bcm {
    pub fn load(gpu: &Gpu, pack: &Pack, settings: &Value) -> Result<Self> {
        let cfg = pack.read_json("config.json").unwrap_or(Value::Null);
        let dec = &cfg["decoration"];
        let mut mode = Mode::from_num(settings["BCMMode"].as_i64().or(cfg["mode"].as_i64()).unwrap_or(1));
        let has_dir = |m: Mode| pack.names().any(|n| norm(n).starts_with(&format!("img/{}/", m.dir())));
        if !has_dir(mode) {
            mode = [Mode::Standard, Mode::Keyboard, Mode::Gamepad].into_iter().find(|m| has_dir(*m)).unwrap_or(Mode::Standard);
        }
        let mc = &cfg[mode.dir()];
        let base = format!("img/{}/", mode.dir());
        let model_path = format!("{base}cat_model/cat.model3.json");
        let want_l2d = settings["BCMUseL2D"].as_bool().or(mc["l2d"].as_bool()).unwrap_or(true);

        // images of this mode (not the Live2D textures)
        let mut imgs = HashMap::new();
        for name in pack.names().map(norm).collect::<Vec<_>>() {
            if !name.starts_with(&base) || !name.ends_with(".png") || name.contains("/cat_model/") {
                continue;
            }
            let rel = name[base.len()..].to_string();
            if let Ok(b) = pack.read(&name) {
                if let Ok(img) = image::load_from_memory(&b) {
                    let img = img.to_rgba8();
                    let (w, h) = (img.width(), img.height());
                    if let Ok(tex) = gpu.texture_from_rgba(w, h, img.as_raw()) {
                        imgs.insert(rel, Img { tex, w: w as f32, h: h as f32 });
                    }
                }
            }
        }
        let l2d = if pack.has(&model_path) && (want_l2d || imgs.is_empty()) {
            Some(Live2D::load(gpu, pack, &model_path)?)
        } else {
            None
        };
        if l2d.is_none() && imgs.is_empty() {
            return Err(anyhow!("BCM pack has neither a model nor images for mode {}", mode.dir()));
        }
        let use_l2d = l2d.is_some();

        // sounds/N.(flac|wav|ogg|mp3)
        let mut sound_data = Vec::new();
        for i in 0..32 {
            let found = ["flac", "wav", "ogg", "mp3"]
                .iter()
                .map(|e| format!("{base}sounds/{i}.{e}"))
                .find(|p| pack.has(p))
                .and_then(|p| pack.read(&p).ok())
                .map(Arc::new);
            sound_data.push(found);
        }
        while matches!(sound_data.last(), Some(None)) {
            sound_data.pop();
        }

        // canvas: window_size, else the background / cat image, else 612x354
        let ws = &dec["window_size"];
        let canvas = if ws.as_array().map(|a| a.len() >= 2).unwrap_or(false) {
            (arr2(ws, 0, 612.0), arr2(ws, 1, 354.0))
        } else {
            ["mousebg.png", "bg.png", "cat.png", "tabletbg.png"]
                .iter()
                .find_map(|n| imgs.get(*n).map(|i| (i.w, i.h)))
                .unwrap_or((612.0, 354.0))
        };
        let gp = mode == Mode::Gamepad;
        let is_mouse = mc["mouse"].as_bool().unwrap_or(true);
        let di = if is_mouse { 0 } else { 1 };
        let c = &dec["armLineColor"];
        let st = |k: &str| -> [f32; 3] {
            let v = &mc[k];
            [arr2(v, 0, 0.0), arr2(v, 1, 0.0), arr2(v, 2, 15.0)]
        };
        let (hand, keys, left, right) = match mode {
            Mode::Standard => (
                Stack::new(combos(&mc["hand"], false)),
                Stack::new(combos(&mc["keyboard"], false)),
                Stack::default(),
                Stack::default(),
            ),
            _ => (
                Stack::default(),
                Stack::new(combos(&mc["keyboard"], gp)),
                Stack::new(combos(&mc["lefthand"], gp)),
                Stack::new(combos(&mc["righthand"], gp)),
            ),
        };
        Ok(Self {
            l2d,
            mode,
            use_l2d,
            imgs,
            canvas,
            hand,
            keys,
            left,
            right,
            // emoticon / sound / expression combos are keyboard shortcuts in every mode
            face: combos(&mc["face"], false),
            sounds: combos(&mc["sounds"], false),
            expr: combos(&mc["l2d_expression"], false),
            motion: combos(&mc["l2d_motion"], false),
            motion_lock: combos(&mc["l2d_motion_lockhand"], false),
            emoticon_clear: combo(&dec["emoticonClear"], false).unwrap_or_default(),
            sound_clear: combo(&dec["soundClear"], false).unwrap_or_default(),
            mouse_left: keys_of(&mc["mouse_left"], false),
            mouse_right: keys_of(&mc["mouse_right"], false),
            mouse_side: keys_of(&mc["mouse_side"], false),
            l3: keys_of(&mc["L3"], true),
            r3: keys_of(&mc["R3"], true),
            is_mouse,
            dev_offset: [arr2(&dec["offsetX"], di, 0.0), arr2(&dec["offsetY"], di, 0.0)],
            dev_scale: arr2(&dec["scalar"], di, 1.0),
            hand_offset: [arr2(&dec["hand_offset"], 0, 0.0), arr2(&dec["hand_offset"], 1, 0.0)],
            arm_line: [arr2(c, 0, 0.0) / 255.0, arr2(c, 1, 0.0) / 255.0, arr2(c, 2, 0.0) / 255.0],
            stick_l: st("stick_offset_L"),
            stick_r: st("stick_offset_R"),
            flip: dec["l2d_horizontal_flip"].as_bool().unwrap_or(false),
            correct: dec["l2d_correct"].as_f64().unwrap_or(1.0) as f32,
            l2d_offset: [arr2(&dec["l2d_offset"], 0, 0.0), arr2(&dec["l2d_offset"], 1, 0.0)],
            emoticon_keep: dec["emoticonKeep"].as_bool().unwrap_or(true),
            sound_keep: dec["soundKeep"].as_bool().unwrap_or(true),
            face_on: None,
            face_held: None,
            sound_data,
            audio_group: crate::audio::new_group(),
            left_down: 0.0,
            right_down: 0.0,
            mouse_uv: (0.5, 0.5),
            pad_axes: [0.0; 6],
            stick_click: [false; 2],
            dev_buttons: [false; 3],
        })
    }

    pub fn param_count(&self) -> String {
        match &self.l2d {
            Some(l) if self.use_l2d => format!("{} Live2D, {} params", self.mode.dir(), l.model.param_ids.len()),
            _ => format!("{} images, {} layers, {} sounds", self.mode.dir(), self.imgs.len(), self.sound_data.iter().flatten().count()),
        }
    }

    pub fn update(&mut self, dt: f32, f: &Frame, b: &Behavior, bus: &mut Bus) {
        self.mouse_uv = b.mouse_uv;
        self.pad_axes = f.pad.axes;
        let any = |ks: &Vec<Key>, fallback: bool| if ks.is_empty() { fallback } else { ks.iter().any(|k| key_held(k, f)) };
        self.stick_click = [any(&self.l3, f.pad.buttons[7]), any(&self.r3, f.pad.buttons[8])];
        self.dev_buttons = [any(&self.mouse_left, f.mouse[0]), any(&self.mouse_right, f.mouse[1]), any(&self.mouse_side, f.mouse[3] || f.mouse[4])];
        self.hand.update(f);
        self.keys.update(f);
        self.left.update(f);
        self.right.update(f);

        // emoticons
        if self.emoticon_clear.rising(f) {
            self.face_on = None;
            if let Some(l) = &mut self.l2d {
                l.set_expression(None);
            }
        }
        self.face_held = None;
        for (i, c) in self.face.iter_mut().enumerate() {
            let held = c.held(f);
            if c.rising(f) && self.emoticon_keep {
                self.face_on = if self.face_on == Some(i) { None } else { Some(i) };
            }
            if held {
                self.face_held = Some(i);
            }
        }
        // sounds
        if self.sound_clear.rising(f) {
            crate::audio::stop_group(self.audio_group);
        }
        for (i, c) in self.sounds.iter_mut().enumerate() {
            if c.rising(f) {
                if let Some(Some(d)) = self.sound_data.get(i) {
                    crate::audio::play(self.audio_group, d.clone(), !self.sound_keep);
                }
            }
        }

        let Some(l2d) = self.l2d.as_mut().filter(|_| self.use_l2d) else { return };
        // Live2D: expressions and motions on combos
        for (i, c) in self.expr.iter_mut().enumerate() {
            if c.rising(f) {
                let cur = l2d.active_expr.map(|e| e.0);
                l2d.set_expression(if cur == Some(i) && !self.emoticon_keep { None } else { Some(i) });
            }
        }
        let groups: Vec<String> = l2d.motions.keys().cloned().collect();
        let plain = groups.iter().find(|g| !g.to_lowercase().contains("lock") && !g.eq_ignore_ascii_case("idle")).cloned();
        let lock = groups.iter().find(|g| g.to_lowercase().contains("lock")).cloned();
        for (list, group) in [(&mut self.motion, plain), (&mut self.motion_lock, lock)] {
            for (i, c) in list.iter_mut().enumerate() {
                if c.rising(f) {
                    if let Some(g) = &group {
                        l2d.start_motion(g, i);
                    }
                }
            }
        }

        let any_key = f.keys.iter().any(|&k| k);
        let left = any_key || self.left.top().is_some() || self.hand.top().is_some();
        let right = f.mouse[0] || f.mouse[1] || self.right.top().is_some();
        let step = |v: &mut f32, on: bool| {
            let t = if on { 1.0 } else { 0.0 };
            *v += (t - *v) * (dt * 30.0).min(1.0);
        };
        step(&mut self.left_down, left);
        step(&mut self.right_down, right);

        let (u, v) = b.mouse_uv;
        let mx = if self.flip { 1.0 - u } else { u };
        let mut set = |k: &str, x: f32| {
            bus.insert(k.to_string(), x);
        };
        set("ParamMouseX", mx * 60.0 - 30.0);
        set("ParamMouseY", v * 60.0 - 30.0);
        set("ParamAngleX", mx * 60.0 - 30.0);
        set("ParamAngleY", 30.0 - v * 60.0);
        set("ParamMouseLeftDown", if f.mouse[0] { 1.0 } else { 0.0 });
        set("ParamMouseRightDown", if f.mouse[1] { 1.0 } else { 0.0 });
        set("CatParamLeftHandDown", self.left_down);
        set("CatParamRightHandDown", self.right_down);
        // gamepad sticks (gamepad-mode models)
        let pad = &f.pad;
        let lmag = (pad.axes[0].abs() + pad.axes[1].abs()) > 0.05;
        let rmag = (pad.axes[2].abs() + pad.axes[3].abs()) > 0.05;
        set("CatParamStickLX", pad.axes[0] * 30.0);
        set("CatParamStickLY", -pad.axes[1] * 30.0);
        set("CatParamStickRX", pad.axes[2] * 30.0);
        set("CatParamStickRY", -pad.axes[3] * 30.0);
        set("CatParamStickLeftDown", if pad.buttons[7] { 1.0 } else { 0.0 });
        set("CatParamStickRightDown", if pad.buttons[8] { 1.0 } else { 0.0 });
        set("CatParamStickShowLeftHand", if lmag || pad.buttons[7] { 1.0 } else { 0.0 });
        set("CatParamStickShowRightHand", if rmag || pad.buttons[8] { 1.0 } else { 0.0 });
        l2d.update(dt, bus);
    }

    pub fn draw(&mut self, gpu: &Gpu, surf: &Surface, sw: f32, sh: f32, offset: [f32; 2], scale: [f32; 2], opacity: f32) {
        if self.use_l2d {
            if let Some(l2d) = &mut self.l2d {
                let s = self.correct.max(0.1);
                let [mut sx, mut sy, mut tx, mut ty] = l2d.fit_xform(sw, sh, [0.0, 0.0, sw, sh], self.flip);
                sx *= scale[0] * s;
                sy *= scale[1] * s;
                tx = tx * scale[0] * s + self.l2d_offset[0] * 2.0;
                ty = ty * scale[1] * s + self.l2d_offset[1] * 2.0;
                let ppu = l2d.model.pixels_per_unit.max(1e-3);
                tx += offset[0] / ppu * sx.abs();
                ty -= offset[1] / ppu * sy.abs();
                l2d.draw(gpu, surf, [sx, sy, tx, ty], opacity, None);
                return;
            }
        }
        self.draw_images(gpu, sw, sh, offset, scale, opacity);
    }

    fn draw_images(&self, gpu: &Gpu, sw: f32, sh: f32, offset: [f32; 2], scale: [f32; 2], opacity: f32) {
        // canvas px -> NDC: fit canvas in the window, then object scale / offset (canvas px)
        let (cw, ch) = self.canvas;
        let fit = (sw / cw).min(sh / ch);
        let (kx, ky) = (fit * scale[0], fit * scale[1]);
        let ox = sw * 0.5 - cw * 0.5 * kx + offset[0] * kx;
        let oy = sh * 0.5 - ch * 0.5 * ky + offset[1] * ky;
        let ndc = |x: f32, y: f32| ((ox + x * kx) / sw * 2.0 - 1.0, 1.0 - (oy + y * ky) / sh * 2.0);
        let quad = |img: &Img, x: f32, y: f32, s: f32| {
            let (x0, y0) = ndc(x, y);
            let (x1, y1) = ndc(x + img.w * s, y + img.h * s);
            let v = |x: f32, y: f32, u: f32, vv: f32| Vtx { x, y, u, v: vv };
            let verts = [
                v(x0, y0, 0.0, 0.0),
                v(x1, y0, 1.0, 0.0),
                v(x0, y1, 0.0, 1.0),
                v(x1, y0, 1.0, 0.0),
                v(x1, y1, 1.0, 1.0),
                v(x0, y1, 0.0, 1.0),
            ];
            draw_textured(gpu, &img.tex, &verts, opacity, [1.0; 3]);
        };
        let layer = |name: &str| {
            if let Some(i) = self.imgs.get(name) {
                quad(i, 0.0, 0.0, 1.0);
            }
        };
        let face = self.face_on.or(self.face_held);

        match self.mode {
            Mode::Standard => {
                layer(if self.is_mouse { "mousebg.png" } else { "tabletbg.png" });
                layer("cat.png");
                for i in self.keys.held() {
                    layer(&format!("keyboard/{i}.png"));
                }
                match self.hand.top() {
                    Some(i) if self.imgs.contains_key(&format!("hand/{i}.png")) => layer(&format!("hand/{i}.png")),
                    _ => layer("up.png"),
                }
                if let Some(i) = face {
                    layer(&format!("face/{i}.png"));
                }
                self.draw_arm(gpu, &ndc, &quad, opacity);
            }
            Mode::Keyboard | Mode::Gamepad => {
                layer("bg.png");
                layer("cat.png");
                for i in self.keys.held() {
                    layer(&format!("keyboard/{i}.png"));
                }
                if self.mode == Mode::Gamepad {
                    for (name, st, ax, ay, down) in [
                        ("left_stick", self.stick_l, self.pad_axes[0], self.pad_axes[1], self.stick_click[0]),
                        ("right_stick", self.stick_r, self.pad_axes[2], self.pad_axes[3], self.stick_click[1]),
                    ] {
                        let n = if down { format!("{name}_down.png") } else { format!("{name}.png") };
                        if let Some(img) = self.imgs.get(&n).or_else(|| self.imgs.get(&format!("{name}.png"))) {
                            // the cat faces the viewer: stick right = image left
                            quad(img, st[0] - ax * st[2], st[1] + ay * st[2], 1.0);
                        }
                    }
                }
                match self.left.top() {
                    Some(i) if self.imgs.contains_key(&format!("lefthand/{i}.png")) => layer(&format!("lefthand/{i}.png")),
                    _ => layer("lefthand/leftup.png"),
                }
                match self.right.top() {
                    Some(i) if self.imgs.contains_key(&format!("righthand/{i}.png")) => layer(&format!("righthand/{i}.png")),
                    _ => layer("righthand/rightup.png"),
                }
                if let Some(i) = face {
                    layer(&format!("face/{i}.png"));
                }
            }
        }
    }

    /// Right arm + pointing device (bongocat-osu geometry, canvas pixels).
    fn draw_arm(&self, gpu: &Gpu, ndc: &dyn Fn(f32, f32) -> (f32, f32), quad: &dyn Fn(&Img, f32, f32, f32), opacity: f32) {
        let (fx, fy) = (self.mouse_uv.0 as f64, self.mouse_uv.1 as f64);
        let (hx, hy) = (self.hand_offset[0] as f64, self.hand_offset[1] as f64);
        // paw position from the mouse position inside the catch area
        let x = -97.0 * fx + 44.0 * fy + 184.0 + hx;
        let y = -76.0 * fx - 40.0 * fy + 324.0 + hy;
        let (s0, s1) = (211.0 + hx, 159.0 + hy); // shoulder (upper edge)
        let (a1, a2) = (258.0 + hx, 228.0 + hy); // shoulder (lower edge)
        let steps = 14;
        let mut pts: Vec<(f64, f64)> = vec![(s0, s1)];
        let dist = ((s0 - x).powi(2) + (s1 - y).powi(2)).sqrt();
        let cl0 = s0 - 0.7237 * dist / 2.0;
        let cl1 = s1 + 0.69 * dist / 2.0;
        for i in 1..steps {
            pts.push(bezier(i as f64 / steps as f64, &[(s0, s1), (cl0, cl1), (x, y)]));
        }
        pts.push((x, y));
        let mut a = y - cl1;
        let mut b = cl0 - x;
        let le = (a * a + b * b).sqrt().max(1e-6);
        a = x + a / le * 60.0;
        b = y + b / le * 60.0;
        let dist = ((a1 - a).powi(2) + (a2 - b).powi(2)).sqrt();
        let cr0 = a1 - 0.6 * dist / 2.0;
        let cr1 = a2 + 0.8 * dist / 2.0;
        let push = 20.0;
        let (mut s, mut t) = (x - cl0, y - cl1);
        let le = (s * s + t * t).sqrt().max(1e-6);
        s *= push / le;
        t *= push / le;
        let (mut s2, mut t2) = (a - cr0, b - cr1);
        let le = (s2 * s2 + t2 * t2).sqrt().max(1e-6);
        s2 *= push / le;
        t2 *= push / le;
        for i in 1..steps {
            pts.push(bezier(i as f64 / steps as f64, &[(x, y), (x + s, y + t), (a + s2, b + t2), (a, b)]));
        }
        pts.push((a, b));
        for i in (1..steps).rev() {
            pts.push(bezier(i as f64 / steps as f64, &[(a1, a2), (cr0, cr1), (a, b)]));
        }
        pts.push((a1, a2));

        // pointing device under the paw
        let mx = (a + x) / 2.0 - 52.0 - 15.0 + self.dev_offset[0] as f64;
        let my = (b + y) / 2.0 - 34.0 + 5.0 + self.dev_offset[1] as f64;
        let (dev, l, r, side) = if self.is_mouse {
            ("mouse.png", "mouse_left.png", "mouse_right.png", "mouse_side.png")
        } else {
            ("tablet.png", "tablet_left.png", "tablet_right.png", "tablet_side.png")
        };
        if let Some(img) = self.imgs.get(dev) {
            quad(img, mx as f32, my as f32, self.dev_scale);
            for (k, name) in [l, r, side].into_iter().enumerate() {
                if self.dev_buttons[k] {
                    if let Some(o) = self.imgs.get(name) {
                        quad(o, mx as f32, my as f32, self.dev_scale);
                    }
                }
            }
        }

        // arm fill (triangle fan from the first point), textured with arm.png
        let tex = self.imgs.get("arm.png");
        let mut fill = Vec::new();
        for w in 1..pts.len() - 1 {
            for p in [pts[0], pts[w], pts[w + 1]] {
                let (nx, ny) = ndc(p.0 as f32, p.1 as f32);
                let (tw, th) = tex.map(|t| (t.w, t.h)).unwrap_or((1.0, 1.0));
                fill.push(Vtx { x: nx, y: ny, u: (p.0 as f32 / tw).clamp(0.0, 1.0), v: (p.1 as f32 / th).clamp(0.0, 1.0) });
            }
        }
        match tex {
            Some(t) => draw_textured(gpu, &t.tex, &fill, opacity, [1.0; 3]),
            None => draw_solid(gpu, &fill, [1.0, 1.0, 1.0, opacity]),
        }
        // outline
        let mut edge = Vec::new();
        let half = 3.0f64;
        for w in pts.windows(2) {
            let (p, q) = (w[0], w[1]);
            let (dx, dy) = (q.0 - p.0, q.1 - p.1);
            let l = (dx * dx + dy * dy).sqrt().max(1e-6);
            let (nx, ny) = (-dy / l * half, dx / l * half);
            let c = [
                (p.0 + nx - dx / l * half * 0.5, p.1 + ny - dy / l * half * 0.5),
                (q.0 + nx + dx / l * half * 0.5, q.1 + ny + dy / l * half * 0.5),
                (q.0 - nx + dx / l * half * 0.5, q.1 - ny + dy / l * half * 0.5),
                (p.0 - nx - dx / l * half * 0.5, p.1 - ny - dy / l * half * 0.5),
            ];
            for k in [0, 1, 2, 0, 2, 3] {
                let (ex, ey) = ndc(c[k].0 as f32, c[k].1 as f32);
                edge.push(Vtx { x: ex, y: ey, u: 0.0, v: 0.0 });
            }
        }
        draw_solid(gpu, &edge, [self.arm_line[0], self.arm_line[1], self.arm_line[2], opacity]);
    }
}

fn bezier(t: f64, p: &[(f64, f64)]) -> (f64, f64) {
    let mut v: Vec<(f64, f64)> = p.to_vec();
    while v.len() > 1 {
        v = v.windows(2).map(|w| (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t)).collect();
    }
    v[0]
}
