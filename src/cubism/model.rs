//! A complete Live2D model instance loaded from a CatTuber pack (or a folder):
//! moc3 + textures + physics + motions + expressions + pose + blink/breath.

use super::core::{self, Model};
use super::motion::{Expression, Motion, MotionPlayer, Pose};
use super::physics::Physics;
use crate::pack::{norm, Pack};
use crate::render::{Gpu, ModelGpu, Surface};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;

pub trait Source {
    fn read(&self, path: &str) -> Result<Vec<u8>>;
}
impl Source for Pack {
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        Pack::read(self, path)
    }
}
pub struct DirSource(pub std::path::PathBuf);
impl Source for DirSource {
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        Ok(std::fs::read(self.0.join(path))?)
    }
}

fn join(dir: &str, f: &str) -> String {
    if dir.is_empty() {
        norm(f)
    } else {
        norm(&format!("{dir}/{f}"))
    }
}

pub struct Live2D {
    pub model: Model,
    pub gpu: ModelGpu,
    pub physics: Option<Physics>,
    pub pose: Option<Pose>,
    pub motions: HashMap<String, Vec<Motion>>,
    pub expressions: Vec<Expression>,
    pub players: Vec<MotionPlayer>,
    pub active_expr: Option<(usize, f32)>,
    eye_blink: Vec<usize>,
    lip_sync: Vec<usize>,
    blink_t: f32,
    blink_next: f32,
    pub auto_blink: bool,
    /// Idle sway (CubismBreath with CatTuber's constants).
    pub breath: bool,
    /// Turn head/eyes toward `look` (Cubism SDK "drag" behaviour; not in CatTuber).
    pub look_at: bool,
    face: TargetPoint,
    time: f32,
    rng: u32,
    /// Parameter ids present in this model, for fast bus lookup.
    pub param_lookup: HashMap<String, usize>,
    /// Values set from the global bus this frame are recorded so motions don't override them.
    pub driven: Vec<bool>,
    /// Owner id for sounds started by this model's motions.
    pub audio_group: u64,
}

impl Live2D {
    /// `model3` is the path of the .model3.json inside `src`.
    pub fn load(gpu: &Gpu, src: &dyn Source, model3: &str) -> Result<Self> {
        let api = core::init(crate::config::core_dll().as_deref())?;
        let m3n = norm(model3);
        let dir = m3n.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let m3: Value = crate::json::parse_bytes(&src.read(&m3n).context("model3.json")?)?;
        let fr = &m3["FileReferences"];
        let moc_name = fr["Moc"].as_str().context("model3 has no Moc")?;
        let moc = src.read(&join(&dir, moc_name)).with_context(|| format!("moc {moc_name}"))?;
        let model = Model::from_moc(api, &moc)?;
        let mut textures = Vec::new();
        for t in fr["Textures"].as_array().into_iter().flatten() {
            let tn = t.as_str().unwrap_or("");
            match src.read(&join(&dir, tn)).and_then(|b| gpu.texture_from_png(&b)) {
                Ok(tex) => textures.push(tex),
                Err(e) => {
                    eprintln!("[model] texture {tn}: {e:#}");
                    textures.push(gpu.texture_from_rgba(1, 1, &[0, 0, 0, 0])?);
                }
            }
        }
        let mgpu = ModelGpu::new(gpu, &model, textures)?;
        let physics = fr["Physics"].as_str().and_then(|p| {
            src.read(&join(&dir, p))
                .ok()
                .and_then(|b| crate::json::parse_bytes(&b).ok())
                .map(|j| Physics::load(&j, &model))
        });
        let pose = fr["Pose"].as_str().and_then(|p| {
            src.read(&join(&dir, p))
                .ok()
                .and_then(|b| crate::json::parse_bytes(&b).ok())
                .map(|j| Pose::parse(&j, &model))
        });
        let mut motions: HashMap<String, Vec<Motion>> = HashMap::new();
        if let Some(groups) = fr["Motions"].as_object() {
            for (g, list) in groups {
                for m in list.as_array().into_iter().flatten() {
                    let Some(f) = m["File"].as_str() else { continue };
                    if let Ok(j) = src.read(&join(&dir, f)).and_then(|b| crate::json::parse_bytes(&b)) {
                        let mut mo = Motion::parse(&j);
                        if let Some(v) = m["FadeInTime"].as_f64() {
                            mo.fade_in = v as f32;
                        }
                        if let Some(v) = m["FadeOutTime"].as_f64() {
                            mo.fade_out = v as f32;
                        }
                        if let Some(snd) = m["Sound"].as_str().filter(|s| !s.is_empty()) {
                            mo.sound = src.read(&join(&dir, snd)).ok().map(std::sync::Arc::new);
                        }
                        motions.entry(g.clone()).or_default().push(mo);
                    }
                }
            }
        }
        let mut expressions = Vec::new();
        for e in fr["Expressions"].as_array().into_iter().flatten() {
            let name = e["Name"].as_str().unwrap_or("");
            if let Some(f) = e["File"].as_str() {
                if let Ok(j) = src.read(&join(&dir, f)).and_then(|b| crate::json::parse_bytes(&b)) {
                    expressions.push(Expression::parse(name, &j));
                }
            }
        }
        let group = |name: &str| -> Vec<usize> {
            m3["Groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|g| g["Name"].as_str() == Some(name))
                .flat_map(|g| g["Ids"].as_array().cloned().unwrap_or_default())
                .filter_map(|id| model.param_index(id.as_str().unwrap_or("")))
                .collect()
        };
        let eye_blink = group("EyeBlink");
        let lip_sync = group("LipSync");
        let param_lookup =
            model.param_ids.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();
        let n = model.param_ids.len();
        let mut s = Self {
            model,
            gpu: mgpu,
            physics,
            pose,
            motions,
            expressions,
            players: Vec::new(),
            active_expr: None,
            eye_blink,
            lip_sync,
            blink_t: 0.0,
            blink_next: 3.0,
            auto_blink: true,
            breath: true,
            look_at: false,
            face: TargetPoint::default(),
            time: 0.0,
            rng: 0x1234567,
            param_lookup,
            driven: vec![false; n],
            audio_group: crate::audio::new_group(),
        };
        if let Some(p) = &s.pose {
            p.init(&mut s.model);
        }
        // reset parameters to defaults
        let defs = s.model.param_default.clone();
        s.model.param_values().copy_from_slice(&defs);
        s.start_idle();
        s.model.update();
        Ok(s)
    }

    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng % 10000) as f32 / 10000.0
    }

    pub fn start_idle(&mut self) {
        // an "Idle" group loops; otherwise the first group does, except Bongo Cat style
        // trigger groups ("CAT_motion", "CAT_motion_lock"), which only play when triggered
        let triggered = |k: &str| k.to_lowercase().starts_with("cat_motion");
        let idle = self
            .motions
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("idle"))
            .or_else(|| self.motions.iter().find(|(k, _)| !triggered(k)))
            .and_then(|(_, v)| v.first().cloned());
        if let Some(m) = idle {
            let mut p = MotionPlayer::new(m, &self.model);
            p.motion.looping = true;
            self.players = vec![p];
        }
    }

    pub fn start_motion(&mut self, group: &str, index: usize) {
        let m = self.motions.get(group).and_then(|v| v.get(index)).cloned();
        if let Some(m) = m {
            if let Some(s) = &m.sound {
                crate::audio::play(self.audio_group, s.clone(), true);
            }
            for p in &mut self.players {
                p.start_fade_out();
            }
            self.players.push(MotionPlayer::new(m, &self.model));
        }
    }

    pub fn set_expression(&mut self, idx: Option<usize>) {
        self.active_expr = idx.map(|i| (i, 0.0));
    }

    /// Look-at target in -1..1 (x right, y up).
    pub fn set_look_target(&mut self, x: f32, y: f32) {
        self.face.target = (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0));
    }

    /// param += value·weight, unless the bus drives it this frame; clamped to range.
    fn add_param(&mut self, id: &str, value: f32, weight: f32) {
        if let Some(&i) = self.param_lookup.get(id) {
            if self.driven[i] {
                return;
            }
            let (mn, mx) = (self.model.param_min[i], self.model.param_max[i]);
            let p = &mut self.model.param_values()[i];
            *p = (*p + value * weight).clamp(mn, mx);
        }
    }

    pub fn has_param(&self, id: &str) -> bool {
        self.param_lookup.contains_key(id)
    }

    /// Per-frame update. `bus` is the shared CatTuber parameter bus.
    pub fn update(&mut self, dt: f32, bus: &HashMap<String, f32>) {
        self.time += dt;
        let defs = self.model.param_default.clone();
        {
            let v = self.model.param_values();
            v.copy_from_slice(&defs);
        }
        // motions
        let (eb, ls) = (self.eye_blink.clone(), self.lip_sync.clone());
        for p in &mut self.players {
            p.update(&mut self.model, dt, &eb, &ls);
        }
        self.players.retain(|p| !p.finished);
        if self.players.is_empty() {
            self.start_idle();
        }
        // expression
        if let Some((i, w)) = self.active_expr {
            if let Some(e) = self.expressions.get(i).cloned() {
                let nw = if e.fade_in > 0.0 { (w + dt / e.fade_in).min(1.0) } else { 1.0 };
                e.apply(&mut self.model, nw);
                self.active_expr = Some((i, nw));
            }
        }
        // bus parameters (input-driven values override motion values)
        for d in self.driven.iter_mut() {
            *d = false;
        }
        for (k, val) in bus {
            if let Some(&i) = self.param_lookup.get(k) {
                let (mn, mx) = (self.model.param_min[i], self.model.param_max[i]);
                let v = if crate::behavior::is_normalized(k) { mn + (mx - mn) * val } else { *val };
                self.model.param_values()[i] = v.clamp(mn, mx);
                self.driven[i] = true;
            }
        }
        // eye blink (only when not driven by face tracking)
        if self.auto_blink && !self.eye_blink.iter().any(|&i| self.driven[i]) {
            self.blink_t += dt;
            let v = if self.blink_t >= self.blink_next {
                let t = self.blink_t - self.blink_next;
                const CLOSE: f32 = 0.1;
                const CLOSED: f32 = 0.05;
                const OPEN: f32 = 0.15;
                if t < CLOSE {
                    1.0 - t / CLOSE
                } else if t < CLOSE + CLOSED {
                    0.0
                } else if t < CLOSE + CLOSED + OPEN {
                    (t - CLOSE - CLOSED) / OPEN
                } else {
                    self.blink_t = 0.0;
                    self.blink_next = 2.0 + self.rand() * 4.0;
                    1.0
                }
            } else {
                1.0
            };
            for &i in &self.eye_blink.clone() {
                let p = &mut self.model.param_values()[i];
                *p *= v;
            }
        }
        // look at the target (additive, like the SDK's drag); face tracking wins
        self.face.update(dt);
        if self.look_at {
            let (x, y) = (self.face.x, self.face.y);
            let adds: [(&str, f32); 6] = [
                ("ParamAngleX", x * 30.0),
                ("ParamAngleY", y * 30.0),
                ("ParamAngleZ", x * y * -30.0),
                ("ParamBodyAngleX", x * 10.0),
                ("ParamEyeBallX", x),
                ("ParamEyeBallY", y),
            ];
            for (id, v) in adds {
                self.add_param(id, v, 1.0);
            }
        }
        // breath: CubismBreath, value = offset + peak·sin(2πt/cycle), added with weight
        // (constants read from CatTuber.exe; they match the Cubism SDK sample)
        if self.breath {
            let t = self.time * 2.0 * std::f32::consts::PI;
            let ids: [(&str, f32, f32, f32, f32); 5] = [
                ("ParamAngleX", 0.0, 15.0, 6.5345, 0.5),
                ("ParamAngleY", 0.0, 8.0, 3.5345, 0.5),
                ("ParamAngleZ", 0.0, 10.0, 5.5345, 0.5),
                ("ParamBodyAngleX", 0.0, 4.0, 15.5345, 0.5),
                ("ParamBreath", 0.5, 0.5, 3.2345, 0.5),
            ];
            for (id, off, peak, cycle, w) in ids {
                self.add_param(id, off + peak * (t / cycle).sin(), w);
            }
        }
        if let Some(ph) = &mut self.physics {
            ph.update(&mut self.model, dt);
        }
        if let Some(p) = &self.pose {
            p.update(&mut self.model, dt);
        }
        self.model.update();
    }

    /// Transform from model units to NDC fitting the canvas into a target rect
    /// (in pixels, within a surface of size sw x sh).
    pub fn fit_xform(&self, sw: f32, sh: f32, rect: [f32; 4], flip_x: bool) -> [f32; 4] {
        let m = &self.model;
        let cw = m.canvas_size.x / m.pixels_per_unit;
        let ch = m.canvas_size.y / m.pixels_per_unit;
        let [rx, ry, rw, rh] = rect;
        let s = (rw / cw).min(rh / ch); // pixels per unit
        // canvas center in model units
        let cx = (m.canvas_size.x * 0.5 - m.canvas_origin.x) / m.pixels_per_unit;
        let cy = (m.canvas_origin.y - m.canvas_size.y * 0.5) / m.pixels_per_unit;
        let px = rx + rw * 0.5;
        let py = ry + rh * 0.5;
        // ndc = (unit - c) * s * 2/sw + (px*2/sw - 1)
        let sx = s * 2.0 / sw * if flip_x { -1.0 } else { 1.0 };
        let sy = s * 2.0 / sh;
        let tx = px * 2.0 / sw - 1.0 - cx * sx;
        let ty = 1.0 - py * 2.0 / sh - cy * sy;
        [sx, sy, tx, ty]
    }

    pub fn draw(&mut self, gpu: &Gpu, surf: &Surface, xform: [f32; 4], opacity: f32, tint: Option<[f32; 3]>) {
        self.gpu.draw(gpu, surf, &self.model, xform, opacity, tint);
    }
}

/// Cubism SDK CubismTargetPoint: eases the face toward a target with limited
/// speed and acceleration (frame rate 30, 0.15 s to max speed).
#[derive(Clone, Copy, Debug, Default)]
struct TargetPoint {
    target: (f32, f32),
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
}

impl TargetPoint {
    fn update(&mut self, dt: f32) {
        const FRAME_RATE: f32 = 30.0;
        const EPS: f32 = 0.01;
        let max_v = 40.0 / 10.0 / FRAME_RATE;
        let w = dt * FRAME_RATE;
        let frames_to_max = 0.15 * FRAME_RATE;
        let max_a = w * max_v / frames_to_max;
        let (dx, dy) = (self.target.0 - self.x, self.target.1 - self.y);
        if dx.abs() <= EPS && dy.abs() <= EPS {
            return;
        }
        let d = (dx * dx + dy * dy).sqrt();
        let (tvx, tvy) = (max_v * dx / d, max_v * dy / d);
        let (mut ax, mut ay) = (tvx - self.vx, tvy - self.vy);
        let a = (ax * ax + ay * ay).sqrt();
        if a > max_a {
            ax *= max_a / a;
            ay *= max_a / a;
        }
        self.vx += ax;
        self.vy += ay;
        // slow down near the target so it does not overshoot
        let lim = 0.5 * ((max_a * max_a + 16.0 * max_a * d - 8.0 * max_a * d).max(0.0).sqrt() - max_a);
        let cur = (self.vx * self.vx + self.vy * self.vy).sqrt();
        if cur > lim && cur > 0.0 {
            self.vx *= lim / cur;
            self.vy *= lim / cur;
        }
        self.x += self.vx;
        self.y += self.vy;
    }
}
