//! motion3.json / exp3.json / pose3.json playback, written for this project.

use super::core::Model;
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
struct Pt {
    t: f32,
    v: f32,
}

#[derive(Clone, Debug)]
enum Seg {
    Linear(Pt, Pt),
    Bezier(Pt, Pt, Pt, Pt),
    Stepped(Pt, Pt),
    InverseStepped(Pt, Pt),
}
impl Seg {
    fn start(&self) -> Pt {
        match self {
            Seg::Linear(a, _) | Seg::Stepped(a, _) | Seg::InverseStepped(a, _) => *a,
            Seg::Bezier(a, ..) => *a,
        }
    }
    fn end(&self) -> Pt {
        match self {
            Seg::Linear(_, b) | Seg::Stepped(_, b) | Seg::InverseStepped(_, b) => *b,
            Seg::Bezier(.., d) => *d,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Model,
    Parameter,
    PartOpacity,
}

#[derive(Clone, Debug)]
pub struct Curve {
    pub target: Target,
    pub id: String,
    segs: Vec<Seg>,
    fade_in: Option<f32>,
    fade_out: Option<f32>,
}

fn lerp(a: Pt, b: Pt, t: f32) -> Pt {
    Pt {
        t: a.t + (b.t - a.t) * t,
        v: a.v + (b.v - a.v) * t,
    }
}

fn cardano_root(a: f32, b: f32, c: f32, d: f32) -> f32 {
    // solve a t^3 + b t^2 + c t + d = 0 for t in [0,1]
    let eps = 1e-5f32;
    let in01 = |x: f32| (-eps..=1.0 + eps).contains(&x);
    if a.abs() < eps {
        if b.abs() < eps {
            return if c.abs() < eps { 0.0 } else { (-d / c).clamp(0.0, 1.0) };
        }
        let disc = c * c - 4.0 * b * d;
        let sq = disc.max(0.0).sqrt();
        let r1 = (-c + sq) / (2.0 * b);
        if in01(r1) {
            return r1.clamp(0.0, 1.0);
        }
        return ((-c - sq) / (2.0 * b)).clamp(0.0, 1.0);
    }
    let (b, c, d) = (b / a, c / a, d / a);
    let p = (3.0 * c - b * b) / 3.0;
    let p3 = p / 3.0;
    let q = (2.0 * b * b * b - 9.0 * b * c + 27.0 * d) / 27.0;
    let q2 = q / 2.0;
    let disc = q2 * q2 + p3 * p3 * p3;
    let center = b / 3.0;
    if disc < 0.0 {
        let mp3 = -p / 3.0;
        let r = (mp3 * mp3 * mp3).sqrt();
        let cosphi = (-q / (2.0 * r)).clamp(-1.0, 1.0);
        let phi = cosphi.acos();
        let crtr = r.cbrt();
        let t1 = 2.0 * crtr;
        for k in 0..3 {
            let root = t1 * ((phi + 2.0 * std::f32::consts::PI * k as f32) / 3.0).cos() - center;
            if in01(root) {
                return root.clamp(0.0, 1.0);
            }
        }
        return 0.0;
    }
    if disc == 0.0 {
        let u1 = if q2 < 0.0 { (-q2).cbrt() } else { -(q2.cbrt()) };
        let r1 = 2.0 * u1 - center;
        if in01(r1) {
            return r1.clamp(0.0, 1.0);
        }
        return (-u1 - center).clamp(0.0, 1.0);
    }
    let sd = disc.sqrt();
    let u1 = (sd - q2).cbrt();
    let v1 = (sd + q2).cbrt();
    (u1 - v1 - center).clamp(0.0, 1.0)
}

impl Seg {
    fn eval(&self, time: f32, restricted: bool) -> f32 {
        match *self {
            Seg::Linear(a, b) => {
                let t = if b.t > a.t { ((time - a.t) / (b.t - a.t)).max(0.0) } else { 0.0 };
                a.v + (b.v - a.v) * t
            }
            Seg::Stepped(a, _) => a.v,
            Seg::InverseStepped(_, b) => b.v,
            Seg::Bezier(p0, p1, p2, p3) => {
                let t = if restricted {
                    if p3.t > p0.t {
                        ((time - p0.t) / (p3.t - p0.t)).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                } else {
                    let a = p3.t - 3.0 * p2.t + 3.0 * p1.t - p0.t;
                    let b = 3.0 * p2.t - 6.0 * p1.t + 3.0 * p0.t;
                    let c = 3.0 * p1.t - 3.0 * p0.t;
                    let d = p0.t - time;
                    cardano_root(a, b, c, d)
                };
                let p01 = lerp(p0, p1, t);
                let p12 = lerp(p1, p2, t);
                let p23 = lerp(p2, p3, t);
                let p012 = lerp(p01, p12, t);
                let p123 = lerp(p12, p23, t);
                lerp(p012, p123, t).v
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Motion {
    pub duration: f32,
    pub looping: bool,
    restricted: bool,
    pub fade_in: f32,
    pub fade_out: f32,
    pub curves: Vec<Curve>,
    /// Sound file referenced by model3.json ("Sound"), played when the motion starts.
    pub sound: Option<std::sync::Arc<Vec<u8>>>,
}

fn fnum(v: &Value) -> f32 {
    v.as_f64().unwrap_or(0.0) as f32
}

impl Motion {
    pub fn parse(json: &Value) -> Self {
        let meta = &json["Meta"];
        let mut curves = Vec::new();
        for c in json["Curves"].as_array().into_iter().flatten() {
            let target = match c["Target"].as_str().unwrap_or("") {
                "Model" => Target::Model,
                "PartOpacity" => Target::PartOpacity,
                _ => Target::Parameter,
            };
            let s: Vec<f32> = c["Segments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(fnum)
                .collect();
            let mut segs = Vec::new();
            if s.len() >= 2 {
                let mut last = Pt { t: s[0], v: s[1] };
                let mut i = 2;
                while i < s.len() {
                    let ty = s[i] as i32;
                    match ty {
                        1 if i + 6 < s.len() => {
                            let p1 = Pt { t: s[i + 1], v: s[i + 2] };
                            let p2 = Pt { t: s[i + 3], v: s[i + 4] };
                            let p3 = Pt { t: s[i + 5], v: s[i + 6] };
                            segs.push(Seg::Bezier(last, p1, p2, p3));
                            last = p3;
                            i += 7;
                        }
                        0 | 2 | 3 if i + 2 < s.len() => {
                            let p = Pt { t: s[i + 1], v: s[i + 2] };
                            segs.push(match ty {
                                0 => Seg::Linear(last, p),
                                2 => Seg::Stepped(last, p),
                                _ => Seg::InverseStepped(last, p),
                            });
                            last = p;
                            i += 3;
                        }
                        _ => break,
                    }
                }
                if segs.is_empty() {
                    segs.push(Seg::Stepped(last, last));
                }
            }
            curves.push(Curve {
                target,
                id: c["Id"].as_str().unwrap_or("").to_string(),
                segs,
                fade_in: c.get("FadeInTime").and_then(|v| v.as_f64()).map(|v| v as f32),
                fade_out: c.get("FadeOutTime").and_then(|v| v.as_f64()).map(|v| v as f32),
            });
        }
        Self {
            duration: fnum(&meta["Duration"]),
            looping: meta["Loop"].as_bool().unwrap_or(false),
            restricted: meta["AreBeziersRestricted"].as_bool().unwrap_or(false),
            fade_in: meta.get("FadeInTime").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
            fade_out: meta.get("FadeOutTime").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
            curves,
            sound: None,
        }
    }

    fn eval_curve(&self, c: &Curve, time: f32) -> f32 {
        let segs = &c.segs;
        if segs.is_empty() {
            return 0.0;
        }
        if time <= segs[0].start().t {
            return segs[0].start().v;
        }
        for s in segs {
            if time <= s.end().t {
                return s.eval(time, self.restricted);
            }
        }
        segs.last().unwrap().end().v
    }
}

fn easing_sine(v: f32) -> f32 {
    if v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        0.5 - 0.5 * (v * std::f32::consts::PI).cos()
    }
}

/// One playing motion instance.
pub struct MotionPlayer {
    pub motion: Motion,
    pub time: f32,
    pub weight: f32,
    fade_out_start: Option<f32>,
    pub finished: bool,
    param_idx: Vec<Option<usize>>,
}

impl MotionPlayer {
    pub fn new(motion: Motion, model: &Model) -> Self {
        let param_idx = motion
            .curves
            .iter()
            .map(|c| match c.target {
                Target::Parameter => model.param_index(&c.id),
                Target::PartOpacity => model.part_index(&c.id),
                Target::Model => None,
            })
            .collect();
        Self {
            motion,
            time: 0.0,
            weight: 1.0,
            fade_out_start: None,
            finished: false,
            param_idx,
        }
    }
    pub fn start_fade_out(&mut self) {
        if self.fade_out_start.is_none() {
            self.fade_out_start = Some(self.time);
        }
    }
    /// Advances and applies. `eye_blink`/`lip_sync` are the model's group ids.
    pub fn update(&mut self, model: &mut Model, dt: f32, eye_blink: &[usize], lip_sync: &[usize]) {
        if self.finished {
            return;
        }
        self.time += dt;
        let mut t = self.time;
        if self.motion.looping && self.motion.duration > 0.0 {
            t %= self.motion.duration;
        } else if self.motion.duration > 0.0 && self.time >= self.motion.duration {
            self.start_fade_out();
        }
        let m = &self.motion;
        let fin = if m.fade_in > 0.0 { easing_sine(self.time / m.fade_in) } else { 1.0 };
        let fout = match self.fade_out_start {
            Some(s) if m.fade_out > 0.0 => easing_sine(1.0 - (self.time - s) / m.fade_out),
            Some(_) => 0.0,
            None => 1.0,
        };
        let w = self.weight * fin * fout;
        if fout <= 0.0 {
            self.finished = true;
        }
        let mut eye = None;
        let mut lip = None;
        let mut values: Vec<(usize, Target, f32, f32)> = Vec::new();
        for (ci, c) in m.curves.iter().enumerate() {
            let v = m.eval_curve(c, t);
            match c.target {
                Target::Model => match c.id.as_str() {
                    "EyeBlink" => eye = Some(v),
                    "LipSync" => lip = Some(v),
                    _ => {}
                },
                _ => {
                    if let Some(pi) = self.param_idx[ci] {
                        let cw = match (c.fade_in, c.fade_out) {
                            (None, None) => w,
                            (fi, fo) => {
                                let fi = fi.map(|f| if f > 0.0 { easing_sine(self.time / f) } else { 1.0 }).unwrap_or(fin);
                                let fo = match (fo, self.fade_out_start) {
                                    (Some(f), Some(s)) if f > 0.0 => easing_sine(1.0 - (self.time - s) / f),
                                    (Some(_), Some(_)) => 0.0,
                                    _ => fout,
                                };
                                self.weight * fi * fo
                            }
                        };
                        values.push((pi, c.target, v, cw));
                    }
                }
            }
        }
        for (pi, tgt, v, cw) in values {
            match tgt {
                Target::Parameter => {
                    let mut v = v;
                    if let Some(e) = eye {
                        if eye_blink.contains(&pi) {
                            v *= e;
                        }
                    }
                    if let Some(l) = lip {
                        if lip_sync.contains(&pi) {
                            v += l;
                        }
                    }
                    let p = &mut model.param_values()[pi];
                    *p += (v - *p) * cw;
                }
                Target::PartOpacity => {
                    model.part_opacities()[pi] = v;
                }
                Target::Model => {}
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Blend {
    Add,
    Multiply,
    Overwrite,
}

#[derive(Clone, Debug)]
pub struct Expression {
    pub name: String,
    pub fade_in: f32,
    pub fade_out: f32,
    pub params: Vec<(String, f32, Blend)>,
}

impl Expression {
    pub fn parse(name: &str, json: &Value) -> Self {
        Self {
            name: name.to_string(),
            fade_in: json.get("FadeInTime").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
            fade_out: json.get("FadeOutTime").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32,
            params: json["Parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    (
                        p["Id"].as_str().unwrap_or("").to_string(),
                        fnum(&p["Value"]),
                        match p["Blend"].as_str().unwrap_or("Add") {
                            "Multiply" => Blend::Multiply,
                            "Overwrite" => Blend::Overwrite,
                            _ => Blend::Add,
                        },
                    )
                })
                .collect(),
        }
    }
    pub fn apply(&self, model: &mut Model, weight: f32) {
        for (id, v, b) in &self.params {
            if let Some(i) = model.param_index(id) {
                let p = &mut model.param_values()[i];
                match b {
                    Blend::Add => *p += v * weight,
                    Blend::Multiply => *p *= 1.0 + (v - 1.0) * weight,
                    Blend::Overwrite => *p = *p * (1.0 - weight) + v * weight,
                }
            }
        }
    }
}

/// pose3.json: mutually exclusive part groups.
pub struct Pose {
    fade: f32,
    groups: Vec<Vec<(Option<usize>, Option<usize>, Vec<usize>)>>, // (part idx, param idx, links)
}

impl Pose {
    pub fn parse(json: &Value, model: &Model) -> Self {
        let fade = json.get("FadeInTime").and_then(|v| v.as_f64()).unwrap_or(0.5) as f32;
        let groups = json["Groups"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| {
                g.as_array()
                    .into_iter()
                    .flatten()
                    .map(|e| {
                        let id = e["Id"].as_str().unwrap_or("");
                        let links = e["Link"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|l| model.part_index(l.as_str().unwrap_or("")))
                            .collect();
                        (model.part_index(id), model.param_index(id), links)
                    })
                    .collect()
            })
            .collect();
        Self { fade, groups }
    }

    pub fn init(&self, model: &mut Model) {
        for g in &self.groups {
            for (k, (part, param, _)) in g.iter().enumerate() {
                if let Some(pi) = part {
                    model.part_opacities()[*pi] = if k == 0 { 1.0 } else { 0.0 };
                }
                if let Some(pa) = param {
                    model.param_values()[*pa] = if k == 0 { 1.0 } else { 0.0 };
                }
            }
        }
    }

    pub fn update(&self, model: &mut Model, dt: f32) {
        let dt = dt.max(0.0);
        for g in &self.groups {
            let mut visible = None;
            let mut new_op = 1.0f32;
            for (k, (part, param, _)) in g.iter().enumerate() {
                if let (Some(pa), Some(pi)) = (param, part) {
                    if model.param_values()[*pa] > 0.001 {
                        if visible.is_some() {
                            break;
                        }
                        visible = Some(k);
                        let cur = model.part_opacities()[*pi];
                        new_op = if self.fade > 0.0 { (cur + dt / self.fade).min(1.0) } else { 1.0 };
                    }
                }
            }
            let visible = visible.unwrap_or(0);
            if let Some(pi) = g[visible].0 {
                if g[visible].1.is_none() {
                    new_op = 1.0;
                }
                model.part_opacities()[pi] = new_op;
            }
            // hide others, keeping the background visible enough while fading
            const PHI: f32 = 0.5;
            const BACK: f32 = 0.15;
            for (k, (part, _, _)) in g.iter().enumerate() {
                if k == visible {
                    continue;
                }
                if let Some(pi) = part {
                    let mut op = model.part_opacities()[*pi];
                    let a1 = if new_op < PHI { new_op * (PHI - 1.0) / PHI + 1.0 } else { (1.0 - new_op) * PHI / (1.0 - PHI) };
                    let back = (1.0 - a1) * (1.0 - new_op);
                    if back > BACK {
                        op = 1.0 - BACK / (1.0 - new_op);
                    }
                    if op > a1 {
                        op = a1;
                    }
                    model.part_opacities()[*pi] = op;
                }
            }
            // links follow their owner
            for (part, _, links) in g {
                if let Some(pi) = part {
                    let o = model.part_opacities()[*pi];
                    for l in links {
                        model.part_opacities()[*l] = o;
                    }
                }
            }
        }
    }
}
