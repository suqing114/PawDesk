//! CatTuber behaviour: turns input into values on the shared parameter bus.
//!
//! All draw objects share one bus (e.g. a key pressed on the table sets
//! `CAT_KEY_A` and moves `CAT_RightHandX/Y/Up`, which the character, the table
//! and the handheld item all read).
//!
//! Observed in CatTuber.exe and reproduced here:
//!  * hand coordinates in tables are in 1/30 units of the hand parameters;
//!  * hand 0 = `CAT_RightHand*`, hand 1 = `CAT_LeftHand*`, more = `CAT_Hand<n>*`;
//!    OutputMap group i drives hand i;
//!  * default rest poses: right (19.3, −30), left (−21.1, −22.9), lift 0.8;
//!    character packs may override them with `HandList`;
//!  * key moves use a 0.09 s quadratic tween, returning to rest a 0.5 s cubic tween;
//!  * KPS: +1 per key press, decays with v −= 2v·dt·(v+1)/(2v+1), shows above 3.5,
//!    hides below 0.005, re-shows above 2.2, alpha fades 0.3/s without a
//!    Disappear motion.
//! Remaining details (exact fade curves) are approximations.

use crate::input::{Ev, Frame};
use serde_json::Value;
use std::collections::HashMap;

pub type Bus = HashMap<String, f32>;

/// Hand positions are kept normalised internally (CatTuber multiplies every
/// coordinate by 1/30 when it builds a hand) and written back in parameter
/// units: tables, HandList and the CAT_* hand/position/trace parameters all use ±30.
const UNIT: f32 = 1.0 / 30.0;
const PARAM: f32 = 30.0;

// ----------------------------------------------------------------- hands

#[derive(Clone, Copy, Debug, Default)]
struct V3 {
    x: f32,
    y: f32,
    up: f32,
}
fn lerp3(a: V3, b: V3, t: f32) -> V3 {
    V3 { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, up: a.up + (b.up - a.up) * t }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ease {
    Quad,
    Cubic,
    None,
}

#[derive(Clone, Debug)]
pub struct Hand {
    pub names: [String; 3],
    rest: V3,
    lift: f32,
    from: V3,
    to: V3,
    cur: V3,
    t: f32,
    dur: f32,
    ease: Ease,
    /// most recently pressed key positions (stack), keyed by mapping id
    held: Vec<(usize, V3)>,
    last_key: Option<V3>,
    since_release: f32,
    area: Option<V3>,
    area_active: f32,
}

impl Hand {
    pub fn new(idx: usize, rest_x: f32, rest_y: f32, rest_up: f32, lift: f32) -> Self {
        let names = match idx {
            0 => ["CAT_RightHandX".into(), "CAT_RightHandY".into(), "CAT_RightHandUp".into()],
            1 => ["CAT_LeftHandX".into(), "CAT_LeftHandY".into(), "CAT_LeftHandUp".into()],
            n => [format!("CAT_Hand{n}X"), format!("CAT_Hand{n}Y"), format!("CAT_Hand{n}Up")],
        };
        let rest = V3 { x: rest_x * UNIT, y: rest_y * UNIT, up: rest_up };
        Self {
            names,
            rest,
            lift,
            from: rest,
            to: rest,
            cur: rest,
            t: 1.0,
            dur: 0.0,
            ease: Ease::None,
            held: Vec::new(),
            last_key: None,
            since_release: 999.0,
            area: None,
            area_active: 999.0,
        }
    }

    fn go(&mut self, to: V3, dur: f32, ease: Ease) {
        if (to.x - self.to.x).abs() < 1e-5 && (to.y - self.to.y).abs() < 1e-5 && (to.up - self.to.up).abs() < 1e-5 {
            return;
        }
        self.from = self.cur;
        self.to = to;
        self.t = 0.0;
        self.dur = dur;
        self.ease = ease;
    }

    fn step(&mut self, dt: f32) {
        // decide target
        if let Some(&(_, p)) = self.held.last() {
            self.go(p, 0.09, Ease::Quad);
            self.since_release = 0.0;
        } else {
            self.since_release += dt;
            let area_recent = self.area.is_some() && self.area_active < 0.6;
            if let (Some(a), true) = (self.area, area_recent || self.last_key.is_none()) {
                if self.since_release > 0.12 || self.last_key.is_none() {
                    if self.t >= 1.0 && self.ease != Ease::Cubic || self.to.x != a.x || self.to.y != a.y {
                        // follow the area target directly once we are there
                        if (self.cur.x - a.x).abs() < 0.02 && (self.cur.y - a.y).abs() < 0.02 {
                            self.from = a;
                            self.to = a;
                            self.cur = a;
                            self.t = 1.0;
                        } else {
                            self.go(a, 0.09, Ease::Quad);
                        }
                    }
                }
            } else if let Some(k) = self.last_key {
                if self.since_release < 0.25 {
                    self.go(V3 { up: self.lift, ..k }, 0.09, Ease::Quad);
                } else {
                    let rest = self.area.unwrap_or(self.rest);
                    self.go(rest, 0.5, Ease::Cubic);
                    if self.t >= 1.0 {
                        self.last_key = None;
                    }
                }
            }
        }
        if self.t < 1.0 {
            self.t = if self.dur > 0.0 { (self.t + dt / self.dur).min(1.0) } else { 1.0 };
            let u = 1.0 - self.t;
            let e = match self.ease {
                Ease::Quad => 1.0 - u * u,
                Ease::Cubic => 1.0 - u * u * u,
                Ease::None => self.t,
            };
            self.cur = lerp3(self.from, self.to, e);
        } else {
            self.cur = self.to;
        }
    }

    fn write(&self, bus: &mut Bus) {
        bus.insert(self.names[0].clone(), self.cur.x * PARAM);
        bus.insert(self.names[1].clone(), self.cur.y * PARAM);
        bus.insert(self.names[2].clone(), self.cur.up);
    }
}

// ----------------------------------------------------------------- effects

#[derive(Clone, Debug)]
pub struct Effect {
    param: String,
    kind: String,
    period: f32,
    peak: f32,
    on_down: bool,
    value: f32,
}

impl Effect {
    fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            param: v["paramID"].as_str()?.to_string(),
            kind: v["effectType"].as_str().unwrap_or("sawtooth").to_string(),
            period: v["period"].as_f64().unwrap_or(0.2) as f32,
            peak: v["peak"].as_f64().unwrap_or(1.0) as f32,
            on_down: v["trigger"].as_str().unwrap_or("down") == "down",
            value: 0.0,
        })
    }
    fn trigger(&mut self) {
        if self.kind == "sawtooth_add" {
            self.value += self.peak;
        } else {
            self.value = self.peak;
        }
    }
    fn step(&mut self, dt: f32) {
        if self.period > 0.0 {
            self.value = (self.value - self.peak.max(1e-3) * dt / self.period).max(0.0);
        } else {
            self.value = 0.0;
        }
    }
}

// ----------------------------------------------------------------- mappings

#[derive(Clone, Debug)]
enum Src {
    Key(u8),
    MouseButton(u8),
    PadButton(u8),
    PadAxis(u8),
    Unknown,
}

fn src_of(input: &str, idx: i64) -> Src {
    match input {
        "KeyboardInput" => Src::Key(idx as u8),
        "MouseButtons" => Src::MouseButton(idx as u8),
        "GameController_Buttons" | "JoyStick_Buttons" => Src::PadButton(idx as u8),
        "GameController_Axes" | "JoyStick_Axes" => Src::PadAxis(idx as u8),
        _ => Src::Unknown,
    }
}

#[derive(Clone, Debug)]
struct Point {
    id: usize,
    src: Src,
    pos: V3,
    param: String,
    auto_fade: bool,
    effects: Vec<Effect>,
    pressed: bool,
    fade: f32,
}

#[derive(Clone, Debug)]
struct Area {
    input: String,
    idx: [u8; 2],
    quad: [[f32; 2]; 4],
    params: [String; 2],
    weight: f32,
    mode: i64,
    stick_buttons: Vec<(u8, String)>,
}

#[derive(Clone, Debug)]
struct Group {
    hand: usize,
    points: Vec<Point>,
    areas: Vec<Area>,
}

#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub mode: String,
    pub thickness: f32,
    pub tracking_time: f32,
    pub pts: Vec<(f32, f32, f32)>, // x, y (hand units), age
}

/// Parsed Table / HandheldItem / KPS description (the plain JSON next to the pack).
#[derive(Clone, Debug, Default)]
pub struct Mapping {
    groups: Vec<Group>,
    buttons: Vec<Point>,
    fade_period: f32,
    fade_opacity: f32,
    kps_effects: Vec<Effect>,
    pub trace: Option<Trace>,
    pub theme_follow_plugin: bool,
    pub theme_color: [f32; 3],
    pub theme_effect: Option<(String, f32)>,
    wheel_up: f32,
    wheel_down: f32,
}

fn pt2(v: &Value) -> [f32; 2] {
    [v[0].as_f64().unwrap_or(0.0) as f32, v[1].as_f64().unwrap_or(0.0) as f32]
}

impl Mapping {
    pub fn parse(j: &Value, hand_offset: usize) -> Self {
        let mut m = Mapping {
            fade_period: j["AutoFade"]["period"].as_f64().unwrap_or(0.3) as f32,
            fade_opacity: j["AutoFade"]["opacity"].as_f64().unwrap_or(0.38) as f32,
            ..Default::default()
        };
        let mut id = 0usize;
        for (gi, g) in j["OutputMap"].as_array().into_iter().flatten().enumerate() {
            let mut grp = Group { hand: hand_offset + gi, points: Vec::new(), areas: Vec::new() };
            for e in g.as_array().into_iter().flatten() {
                let input = e["input"].as_str().unwrap_or("");
                match e["type"].as_str().unwrap_or("point") {
                    "area" => {
                        let idx = [
                            e["index"][0].as_i64().unwrap_or(0) as u8,
                            e["index"][1].as_i64().unwrap_or(1) as u8,
                        ];
                        let o = &e["output"];
                        grp.areas.push(Area {
                            input: input.to_string(),
                            idx,
                            quad: [pt2(&o[0]), pt2(&o[1]), pt2(&o[2]), pt2(&o[3])],
                            params: [
                                e["paramID"][0].as_str().unwrap_or("").to_string(),
                                e["paramID"][1].as_str().unwrap_or("").to_string(),
                            ],
                            weight: e["weight"].as_f64().unwrap_or(1.0) as f32,
                            mode: e["mode"].as_i64().unwrap_or(1),
                            stick_buttons: e["stickButtons"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|b| {
                                    (
                                        b["index"].as_i64().unwrap_or(0) as u8,
                                        b["paramID"].as_str().unwrap_or("").to_string(),
                                    )
                                })
                                .collect(),
                        });
                    }
                    _ => {
                        let p = pt2(&e["output"]);
                        grp.points.push(Point {
                            id,
                            src: src_of(input, e["index"].as_i64().unwrap_or(0)),
                            pos: V3 { x: p[0] * UNIT, y: p[1] * UNIT, up: 0.0 },
                            param: e["paramID"].as_str().unwrap_or("").to_string(),
                            auto_fade: e["tag"].as_str() == Some("autoFade"),
                            effects: e["effects"].as_array().into_iter().flatten().filter_map(Effect::parse).collect(),
                            pressed: false,
                            fade: 0.0,
                        });
                        id += 1;
                    }
                }
            }
            m.groups.push(grp);
        }
        for b in j["ButtonList"].as_array().into_iter().flatten() {
            m.buttons.push(Point {
                id: 10_000 + m.buttons.len(),
                src: src_of(b["input"].as_str().unwrap_or(""), b["index"].as_i64().unwrap_or(0)),
                pos: V3::default(),
                param: b["paramID"].as_str().unwrap_or("").to_string(),
                auto_fade: true,
                effects: b["effects"].as_array().into_iter().flatten().filter_map(Effect::parse).collect(),
                pressed: false,
                fade: 0.0,
            });
            if b["tag"].as_str() == Some("trace") && m.trace.is_none() {
                m.trace = Some(Trace { mode: "active".into(), thickness: 3.0, tracking_time: 0.7, pts: vec![] });
            }
        }
        m.kps_effects = j["effects"].as_array().into_iter().flatten().filter_map(Effect::parse).collect();
        if let Some(t) = j["Trace"].as_array().and_then(|a| a.first()) {
            m.trace = Some(Trace {
                mode: t["mode"].as_str().unwrap_or("active").to_string(),
                thickness: t["thickness"].as_f64().unwrap_or(3.0) as f32,
                tracking_time: t["trackingTime"].as_f64().unwrap_or(0.7) as f32,
                pts: vec![],
            });
        }
        let tc = &j["ThemeColor"];
        if tc.is_object() {
            m.theme_follow_plugin = tc["FollowPluginSettings"].as_bool().unwrap_or(true);
            let c = &tc["ColorValue"];
            m.theme_color = [
                c[0].as_f64().unwrap_or(0.0) as f32 / 255.0,
                c[1].as_f64().unwrap_or(255.0) as f32 / 255.0,
                c[2].as_f64().unwrap_or(255.0) as f32 / 255.0,
            ];
            if let Some(t) = tc["ColorEffect"]["type"].as_str() {
                m.theme_effect = Some((t.to_string(), tc["ColorEffect"]["period"].as_f64().unwrap_or(30.0) as f32));
            }
        }
        m
    }

    pub fn hand_count(&self) -> usize {
        self.groups.len()
    }
}

fn pressed(src: &Src, f: &Frame) -> bool {
    match *src {
        Src::Key(k) => f.keys[k as usize],
        Src::MouseButton(b) => f.mouse[(b & 7) as usize],
        Src::PadButton(b) => f.pad.buttons.get(b as usize).copied().unwrap_or(false),
        Src::PadAxis(a) => f.pad.axes.get(a as usize).map(|v| v.abs() > 0.5).unwrap_or(false),
        Src::Unknown => false,
    }
}

fn edge(src: &Src, ev: &Ev) -> Option<bool> {
    match (src, ev) {
        (Src::Key(k), Ev::Key(c, d)) if k == c => Some(*d),
        (Src::MouseButton(b), Ev::MouseButton(c, d)) if b == c => Some(*d),
        _ => None,
    }
}

fn bilinear(q: &[[f32; 2]; 4], u: f32, v: f32) -> (f32, f32) {
    // q = [top-left, top-right, bottom-left, bottom-right]
    let tx = q[0][0] + (q[1][0] - q[0][0]) * u;
    let ty = q[0][1] + (q[1][1] - q[0][1]) * u;
    let bx = q[2][0] + (q[3][0] - q[2][0]) * u;
    let by = q[2][1] + (q[3][1] - q[2][1]) * u;
    (tx + (bx - tx) * v, ty + (by - ty) * v)
}

/// Mouse settings from the preset's AppSettings.Mouse.
#[derive(Clone, Debug)]
pub struct MouseCfg {
    /// x, y, w, h in screen pixels
    pub area: (i32, i32, i32, i32),
    pub move_mode: bool,
    pub invert_x: bool,
    pub speed: f32,
}

// ----------------------------------------------------------------- engine

#[derive(Default)]
pub struct Behavior {
    pub hands: Vec<Hand>,
    pub maps: Vec<(usize, Mapping)>, // (draw object index, mapping)
    kps: f32,
    pub kps_alpha: f32,
    kps_state: u8,
    pub kps_appear: bool,
    pub kps_disappear: bool,
    time: f32,
    pub mouse_uv: (f32, f32),
    /// mouse point of the last mouse-driven area, in parameter units
    pointer: Option<(f32, f32)>,
    rel_cursor: Option<(i32, i32)>,
    rel_uv: (f32, f32),
}

impl Behavior {
    pub fn set_hands(&mut self, list: &[[f32; 4]]) {
        let mut hands = Vec::new();
        let defaults = [[19.3, -30.0, 0.0, 0.8], [-21.1, -22.9, 0.0, 0.8]];
        let n = list.len().max(2);
        for i in 0..n {
            let h = list.get(i).copied().unwrap_or(defaults[i.min(1)]);
            hands.push(Hand::new(i, h[0], h[1], h[2], h[3]));
        }
        self.hands = hands;
    }

    pub fn kps_value(&self) -> f32 {
        self.kps
    }

    pub fn update(&mut self, f: &Frame, dt: f32, mouse: &MouseCfg, theme: Option<([f32; 3], bool, f32)>, bus: &mut Bus) {
        self.time += dt;
        if self.hands.is_empty() {
            self.set_hands(&[]);
        }
        // mouse position -> uv in catch area
        let (ax, ay, aw, ah) = mouse.area;
        let uv = if mouse.move_mode {
            let u = ((f.cursor.0 - ax) as f32 / aw.max(1) as f32).clamp(0.0, 1.0);
            let v = ((f.cursor.1 - ay) as f32 / ah.max(1) as f32).clamp(0.0, 1.0);
            (u, v)
        } else {
            // relative ("Drag") mode: integrate deltas
            if let Some(prev) = self.rel_cursor {
                let dx = (f.cursor.0 - prev.0) as f32 * mouse.speed / aw.max(1) as f32;
                let dy = (f.cursor.1 - prev.1) as f32 * mouse.speed / ah.max(1) as f32;
                self.rel_uv.0 = (self.rel_uv.0 + dx).clamp(0.0, 1.0);
                self.rel_uv.1 = (self.rel_uv.1 + dy).clamp(0.0, 1.0);
            }
            self.rel_cursor = Some(f.cursor);
            self.rel_uv
        };
        let uv = if mouse.invert_x { (1.0 - uv.0, uv.1) } else { uv };
        let mouse_moved = (uv.0 - self.mouse_uv.0).abs() > 1e-4 || (uv.1 - self.mouse_uv.1).abs() > 1e-4;
        self.mouse_uv = uv;

        let mut key_downs = 0;
        for e in &f.events {
            if let Ev::Key(_, true) = e {
                key_downs += 1;
            }
        }

        let n_hands = self.hands.len();
        let mut pointer: Option<(f32, f32)> = self.pointer;
        for (_, m) in &mut self.maps {
            for g in &mut m.groups {
                while g.hand >= self.hands.len() {
                    let i = self.hands.len();
                    self.hands.push(Hand::new(i, 0.0, -30.0, 0.0, 0.8));
                }
                let hand = &mut self.hands[g.hand];
                // points
                for p in &mut g.points {
                    let mut down_now = pressed(&p.src, f);
                    for ev in &f.events {
                        if let Some(d) = edge(&p.src, ev) {
                            for e in &mut p.effects {
                                if e.on_down == d {
                                    e.trigger();
                                }
                            }
                            if d {
                                // a tap shorter than a frame still registers
                                down_now = down_now || !p.pressed;
                                hand.held.retain(|(id, _)| *id != p.id);
                                hand.held.push((p.id, p.pos));
                                hand.last_key = Some(p.pos);
                            }
                        }
                    }
                    if matches!(p.src, Src::PadButton(_) | Src::PadAxis(_)) && down_now && !p.pressed {
                        hand.held.retain(|(id, _)| *id != p.id);
                        hand.held.push((p.id, p.pos));
                        hand.last_key = Some(p.pos);
                        for e in &mut p.effects {
                            if e.on_down {
                                e.trigger();
                            }
                        }
                    }
                    if !down_now && p.pressed {
                        if matches!(p.src, Src::PadButton(_) | Src::PadAxis(_)) {
                            for e in &mut p.effects {
                                if !e.on_down {
                                    e.trigger();
                                }
                            }
                        }
                        hand.held.retain(|(id, _)| *id != p.id);
                        p.fade = 1.0;
                    }
                    if !f.keys.iter().any(|&k| k) && matches!(p.src, Src::Key(_)) {
                        // safety: drop stale holds if hooks missed a key-up
                        if !down_now {
                            hand.held.retain(|(id, _)| *id != p.id);
                        }
                    }
                    p.pressed = down_now;
                    if !down_now && p.fade > 0.0 {
                        p.fade = (p.fade - dt / m.fade_period.max(1e-3)).max(0.0);
                    }
                    let v = if down_now {
                        1.0
                    } else if p.auto_fade {
                        p.fade * m.fade_opacity
                    } else {
                        0.0
                    };
                    if !p.param.is_empty() {
                        bus.insert(p.param.clone(), v);
                        bus.insert(format!("{}_FADE", p.param), if down_now { 1.0 } else { p.fade });
                    }
                    for e in &mut p.effects {
                        e.step(dt);
                        bus.insert(e.param.clone(), e.value);
                    }
                }
                // areas
                let mut best: Option<(f32, V3)> = None;
                for a in &g.areas {
                    let (u, v, active, raw) = match a.input.as_str() {
                        "MousePos_AppRelated" | "MousePos" => {
                            (uv.0, uv.1, mouse_moved, (uv.0 * 2.0 - 1.0, uv.1 * 2.0 - 1.0))
                        }
                        _ => {
                            let x = f.pad.axes.get(a.idx[0] as usize).copied().unwrap_or(0.0);
                            let y = f.pad.axes.get(a.idx[1] as usize).copied().unwrap_or(0.0);
                            let any_btn = a.stick_buttons.iter().any(|(b, _)| f.pad.buttons.get(*b as usize).copied().unwrap_or(false));
                            ((x + 1.0) * 0.5, (y + 1.0) * 0.5, x != 0.0 || y != 0.0 || any_btn, (x, y))
                        }
                    };
                    let (px, py) = bilinear(&a.quad, u, v);
                    let pos = V3 { x: px * UNIT, y: py * UNIT, up: 0.0 };
                    if !a.params[0].is_empty() {
                        bus.insert(a.params[0].clone(), raw.0);
                        bus.insert(a.params[1].clone(), raw.1);
                    }
                    for (b, pid) in &a.stick_buttons {
                        bus.insert(pid.clone(), if f.pad.buttons.get(*b as usize).copied().unwrap_or(false) { 1.0 } else { 0.0 });
                    }
                    let is_stick = a.mode == 2;
                    let counts = if is_stick { active } else { true };
                    if counts {
                        let w = a.weight;
                        if best.map(|(bw, _)| w > bw).unwrap_or(true) {
                            best = Some((w, pos));
                        }
                    }
                    if a.mode == 1 {
                        // the handheld item follows the mouse point (parameter units)
                        bus.insert("CAT_PositionX".into(), px);
                        bus.insert("CAT_PositionY".into(), py);
                        pointer = Some((px, py));
                    }
                    if active {
                        hand.area_active = 0.0;
                    }
                }
                match best {
                    Some((_, p)) => {
                        hand.area = Some(p);
                    }
                    None => {
                        if g.areas.iter().any(|a| a.mode == 2) {
                            hand.area = None;
                        }
                    }
                }
            }
            // handheld item buttons
            for b in &mut m.buttons {
                let down = pressed(&b.src, f);
                for ev in &f.events {
                    if let Some(d) = edge(&b.src, ev) {
                        for e in &mut b.effects {
                            if e.on_down == d {
                                e.trigger();
                            }
                        }
                    }
                }
                if b.pressed && !down {
                    b.fade = 1.0;
                }
                b.pressed = down;
                if !down {
                    b.fade = (b.fade - dt / m.fade_period.max(1e-3)).max(0.0);
                }
                bus.insert(b.param.clone(), if down { 1.0 } else { b.fade * m.fade_opacity });
                for e in &mut b.effects {
                    e.step(dt);
                    bus.insert(e.param.clone(), e.value);
                }
            }
            if !m.buttons.is_empty() {
                for e in &f.events {
                    if let Ev::Wheel(d) = e {
                        if *d > 0 {
                            m.wheel_up = 1.0;
                        } else {
                            m.wheel_down = 1.0;
                        }
                    }
                }
                m.wheel_up = (m.wheel_up - dt / m.fade_period.max(1e-3)).max(0.0);
                m.wheel_down = (m.wheel_down - dt / m.fade_period.max(1e-3)).max(0.0);
                bus.insert("CAT_Wheel_Up".into(), m.wheel_up);
                bus.insert("CAT_Wheel_Down".into(), m.wheel_down);
                bus.insert("CAT_Pen_Pressure".into(), if f.mouse[0] { 1.0 } else { 0.0 });
            }
            // KPS effects (trigger on any key)
            for e in &mut m.kps_effects {
                for ev in &f.events {
                    if let Ev::Key(_, d) = ev {
                        if *d == e.on_down {
                            e.trigger();
                        }
                    }
                }
                e.step(dt);
                bus.insert(e.param.clone(), e.value);
            }
            // pen trace
            if let Some(t) = &mut m.trace {
                for p in &mut t.pts {
                    p.2 += dt;
                }
                t.pts.retain(|p| p.2 < t.tracking_time);
                let active = t.mode == "always" || f.mouse[0];
                let tip = pointer.unwrap_or((uv.0 * 2.0 * PARAM - PARAM, PARAM - uv.1 * 2.0 * PARAM));
                if active {
                    let (x, y) = tip;
                    if t.pts.last().map(|p| (p.0 - x).abs() + (p.1 - y).abs() > 0.06).unwrap_or(true) {
                        t.pts.push((x, y, 0.0));
                    }
                }
                // 8 trace points sampled evenly over the tracked history
                let n = t.pts.len();
                for k in 0..8 {
                    let (x, y) = if n == 0 {
                        tip
                    } else {
                        let i = ((k as f32 / 7.0) * (n - 1) as f32).round() as usize;
                        let p = t.pts[n - 1 - i.min(n - 1)];
                        (p.0, p.1)
                    };
                    bus.insert(format!("ParamTrace{}X", k + 1), x);
                    bus.insert(format!("ParamTrace{}Y", k + 1), y);
                }
            }
        }
        let _ = n_hands;
        self.pointer = pointer;
        for h in &mut self.hands {
            h.area_active += dt;
            h.step(dt);
            h.write(bus);
        }
        // KPS
        self.kps += key_downs as f32;
        let v = self.kps;
        self.kps = (v - (2.0 * v * dt * (v + 1.0)) / (2.0 * v + 1.0)).max(0.0);
        self.kps_appear = false;
        self.kps_disappear = false;
        match self.kps_state {
            0 => {
                if self.kps > 3.5 {
                    self.kps_state = 3;
                    self.kps_appear = true;
                }
            }
            3 => {
                self.kps_alpha += dt;
                if self.kps_alpha > 1.0 {
                    self.kps_alpha = 1.0;
                    self.kps_state = 1;
                }
            }
            1 => {
                if self.kps < 0.005 {
                    self.kps_state = 5;
                    self.kps_disappear = true;
                }
            }
            _ => {
                self.kps_alpha -= dt * 0.3;
                if self.kps > 2.2 {
                    self.kps_state = 3;
                    self.kps_appear = true;
                } else if self.kps_alpha <= 0.0 {
                    self.kps_alpha = 0.0;
                    self.kps_state = 0;
                }
            }
        }
        let k = self.kps.round() as i64;
        bus.insert("CAT_KPS".into(), self.kps);
        bus.insert("CAT_KPS_NUM1".into(), (k % 10) as f32);
        bus.insert("CAT_KPS_NUM2".into(), ((k / 10) % 10) as f32);
        bus.insert("CAT_KPS_NUM3".into(), ((k / 100) % 10) as f32);
        bus.insert("CAT_KPS_NUM4".into(), ((k / 1000) % 10) as f32);
        // theme colour
        if let Some((rgb, effect, period)) = theme {
            let c = if effect {
                let h = (self.time / period.max(0.1)).fract();
                hsv(h, 1.0, 1.0)
            } else {
                rgb
            };
            bus.insert("CAT_Theme_R".into(), c[0]);
            bus.insert("CAT_Theme_G".into(), c[1]);
            bus.insert("CAT_Theme_B".into(), c[2]);
        }
    }
}

pub fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match (i as i32).rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Parameters whose bus value is normalized 0..1 and must be mapped onto each
/// model's own parameter range (colour channels, KPS digits use raw values).
pub fn is_normalized(id: &str) -> bool {
    id.starts_with("CAT_Theme_")
}
