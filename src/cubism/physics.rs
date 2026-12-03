//! physics3.json pendulum simulation, written for this project.

use super::core::Model;
use serde_json::Value;

#[derive(Clone, Copy, Default, Debug)]
struct V2 {
    x: f32,
    y: f32,
}
impl V2 {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    fn add(self, o: V2) -> V2 {
        V2::new(self.x + o.x, self.y + o.y)
    }
    fn sub(self, o: V2) -> V2 {
        V2::new(self.x - o.x, self.y - o.y)
    }
    fn mul(self, s: f32) -> V2 {
        V2::new(self.x * s, self.y * s)
    }
    fn len(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
    fn norm(self) -> V2 {
        let l = self.len();
        if l > 0.0 {
            self.mul(1.0 / l)
        } else {
            self
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    X,
    Y,
    Angle,
}

struct Input {
    param: Option<usize>,
    weight: f32,
    kind: Kind,
    reflect: bool,
}
struct Output {
    param: Option<usize>,
    vertex: usize,
    scale: f32,
    weight: f32,
    kind: Kind,
    reflect: bool,
}
#[derive(Clone, Copy, Default)]
struct Particle {
    initial: V2,
    mobility: f32,
    delay: f32,
    acceleration: f32,
    radius: f32,
    position: V2,
    last_position: V2,
    last_gravity: V2,
    velocity: V2,
}
#[derive(Clone, Copy, Default)]
struct Norm {
    min: f32,
    max: f32,
    def: f32,
}
struct Setting {
    inputs: Vec<Input>,
    outputs: Vec<Output>,
    particles: Vec<Particle>,
    norm_pos: Norm,
    norm_angle: Norm,
}

pub struct Physics {
    settings: Vec<Setting>,
    wind: V2,
    gravity: V2,
    fps: f32,
    accum: f32,
    prev_out: Vec<f32>,
    cur_out: Vec<f32>,
    out_params: Vec<usize>,
    pub enabled: bool,
}

const AIR_RESISTANCE: f32 = 5.0;
const MAX_WEIGHT: f32 = 100.0;
const MOVEMENT_THRESHOLD: f32 = 0.001;
const MAX_DELTA: f32 = 5.0;

fn f(v: &Value, k: &str) -> f32 {
    v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32
}
fn kind(v: &Value) -> Kind {
    match v.get("Type").and_then(|t| t.as_str()).unwrap_or("X") {
        "Y" => Kind::Y,
        "Angle" => Kind::Angle,
        _ => Kind::X,
    }
}
fn dir_to_rad(from: V2, to: V2) -> f32 {
    let mut r = to.y.atan2(to.x) - from.y.atan2(from.x);
    while r < -std::f32::consts::PI {
        r += 2.0 * std::f32::consts::PI;
    }
    while r > std::f32::consts::PI {
        r -= 2.0 * std::f32::consts::PI;
    }
    r
}

fn normalize(value: f32, pmin: f32, pmax: f32, n: Norm, inverted: bool) -> f32 {
    let maxv = pmax.max(pmin);
    let minv = pmax.min(pmin);
    let value = value.clamp(minv, maxv);
    let nmin = n.min.min(n.max);
    let nmax = n.min.max(n.max);
    let nmid = n.def;
    let mid = minv + (maxv - minv).abs() / 2.0;
    let pv = value - mid;
    let r = if pv > 0.0 {
        let pl = maxv - mid;
        (if pl != 0.0 { pv * ((nmax - nmid) / pl) } else { 0.0 }) + nmid
    } else if pv < 0.0 {
        let pl = minv - mid;
        (if pl != 0.0 { pv * ((nmin - nmid) / pl) } else { 0.0 }) + nmid
    } else {
        nmid
    };
    if inverted {
        r
    } else {
        -r
    }
}

impl Physics {
    pub fn load(json: &Value, model: &Model) -> Self {
        let meta = &json["Meta"];
        let ef = &meta["EffectiveForces"];
        let gravity = V2::new(f(&ef["Gravity"], "X"), f(&ef["Gravity"], "Y"));
        let wind = V2::new(f(&ef["Wind"], "X"), f(&ef["Wind"], "Y"));
        let fps = f(meta, "Fps");
        let mut settings = Vec::new();
        let mut out_params = Vec::new();
        for s in json["PhysicsSettings"].as_array().into_iter().flatten() {
            let inputs = s["Input"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| Input {
                    param: model.param_index(i["Source"]["Id"].as_str().unwrap_or("")),
                    weight: f(i, "Weight"),
                    kind: kind(i),
                    reflect: i["Reflect"].as_bool().unwrap_or(false),
                })
                .collect();
            let outputs: Vec<Output> = s["Output"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| Output {
                    param: model.param_index(o["Destination"]["Id"].as_str().unwrap_or("")),
                    vertex: o["VertexIndex"].as_u64().unwrap_or(0) as usize,
                    scale: f(o, "Scale"),
                    weight: f(o, "Weight"),
                    kind: kind(o),
                    reflect: o["Reflect"].as_bool().unwrap_or(false),
                })
                .collect();
            for o in &outputs {
                out_params.push(o.param.unwrap_or(usize::MAX));
            }
            let mut particles: Vec<Particle> = s["Vertices"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| Particle {
                    mobility: f(v, "Mobility"),
                    delay: f(v, "Delay"),
                    acceleration: f(v, "Acceleration"),
                    radius: f(v, "Radius"),
                    ..Default::default()
                })
                .collect();
            for i in 0..particles.len() {
                let init = if i == 0 {
                    V2::default()
                } else {
                    particles[i - 1].initial.add(V2::new(0.0, particles[i].radius))
                };
                let p = &mut particles[i];
                p.initial = init;
                p.position = init;
                p.last_position = init;
                p.last_gravity = V2::new(0.0, 1.0);
            }
            let nrm = |k: &str| {
                let n = &s["Normalization"][k];
                Norm {
                    min: f(n, "Minimum"),
                    max: f(n, "Maximum"),
                    def: f(n, "Default"),
                }
            };
            settings.push(Setting {
                inputs,
                outputs,
                particles,
                norm_pos: nrm("Position"),
                norm_angle: nrm("Angle"),
            });
        }
        let n = out_params.len();
        Self {
            settings,
            wind,
            gravity: if gravity.len() == 0.0 { V2::new(0.0, -1.0) } else { gravity },
            fps,
            accum: 0.0,
            prev_out: vec![0.0; n],
            cur_out: vec![0.0; n],
            out_params,
            enabled: true,
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.settings {
            for p in &mut s.particles {
                p.position = p.initial;
                p.last_position = p.initial;
                p.velocity = V2::default();
                p.last_gravity = V2::new(0.0, 1.0);
            }
        }
    }

    fn step(&mut self, params: &[f32], model: &Model, dt: f32) {
        let mut oi = 0;
        let wind = self.wind;
        let gravity = self.gravity;
        for s in &mut self.settings {
            let mut trans = V2::default();
            let mut angle = 0.0f32;
            for inp in &s.inputs {
                let Some(pi) = inp.param else { continue };
                let w = inp.weight / MAX_WEIGHT;
                let (mn, mx) = (model.param_min[pi], model.param_max[pi]);
                match inp.kind {
                    Kind::X => trans.x += normalize(params[pi], mn, mx, s.norm_pos, inp.reflect) * w,
                    Kind::Y => trans.y += normalize(params[pi], mn, mx, s.norm_pos, inp.reflect) * w,
                    Kind::Angle => {
                        angle += normalize(params[pi], mn, mx, s.norm_angle, inp.reflect) * w
                    }
                }
            }
            let rad = (-angle).to_radians();
            trans = V2::new(
                rad.cos() * trans.x - rad.sin() * trans.y,
                rad.sin() * trans.x + rad.cos() * trans.y,
            );
            // particles
            let threshold = MOVEMENT_THRESHOLD * s.norm_pos.max;
            let ps = &mut s.particles;
            if !ps.is_empty() {
                ps[0].position = trans;
                let tr = angle.to_radians();
                let cur_g = V2::new(tr.sin(), tr.cos()).norm();
                for i in 1..ps.len() {
                    let prev = ps[i - 1].position;
                    let p = &mut ps[i];
                    let force = cur_g.mul(p.acceleration).add(wind);
                    p.last_position = p.position;
                    let delay = p.delay * dt * 30.0;
                    let mut d = p.position.sub(prev);
                    let r = dir_to_rad(p.last_gravity, cur_g) / AIR_RESISTANCE;
                    let dx = r.cos() * d.x - d.y * r.sin();
                    let dy = r.sin() * dx + d.y * r.cos();
                    d = V2::new(dx, dy);
                    p.position = prev.add(d);
                    let vel = p.velocity.mul(delay);
                    let frc = force.mul(delay * delay);
                    p.position = p.position.add(vel).add(frc);
                    let nd = p.position.sub(prev).norm();
                    p.position = prev.add(nd.mul(p.radius));
                    if p.position.x.abs() < threshold {
                        p.position.x = 0.0;
                    }
                    if delay != 0.0 {
                        p.velocity = p.position.sub(p.last_position).mul(1.0 / delay * p.mobility);
                    }
                    p.last_gravity = cur_g;
                }
            }
            // outputs
            for o in &s.outputs {
                let vi = o.vertex;
                if vi < 1 || vi >= ps.len() {
                    oi += 1;
                    continue;
                }
                let t = ps[vi].position.sub(ps[vi - 1].position);
                let mut v = match o.kind {
                    Kind::X => t.x,
                    Kind::Y => t.y,
                    Kind::Angle => {
                        let parent = if vi >= 2 {
                            ps[vi - 1].position.sub(ps[vi - 2].position)
                        } else {
                            gravity.mul(-1.0)
                        };
                        dir_to_rad(parent, t)
                    }
                };
                if o.reflect {
                    v = -v;
                }
                self.cur_out[oi] = v;
                oi += 1;
            }
        }
    }

    fn apply_outputs(&self, model: &mut Model, alpha: f32) {
        let mut oi = 0;
        for s in &self.settings {
            for o in &s.outputs {
                if let Some(pi) = o.param {
                    let raw = self.prev_out[oi] * (1.0 - alpha) + self.cur_out[oi] * alpha;
                    let (mn, mx) = (model.param_min[pi], model.param_max[pi]);
                    let val = (raw * o.scale).clamp(mn, mx);
                    let w = o.weight / MAX_WEIGHT;
                    let pv = &mut model.param_values()[pi];
                    *pv = if w >= 1.0 { val } else { *pv * (1.0 - w) + val * w };
                }
                oi += 1;
            }
        }
    }

    pub fn update(&mut self, model: &mut Model, dt: f32) {
        if !self.enabled || self.settings.is_empty() || dt <= 0.0 {
            return;
        }
        let dt = if dt > MAX_DELTA { 0.0 } else { dt };
        let params: Vec<f32> = model.param_values().to_vec();
        if self.fps > 0.0 {
            let step = 1.0 / self.fps;
            self.accum += dt;
            let mut n = 0;
            while self.accum >= step && n < 8 {
                self.prev_out.copy_from_slice(&self.cur_out);
                self.step(&params, model, step);
                self.accum -= step;
                n += 1;
            }
            if self.accum >= step {
                self.accum = 0.0;
            }
            let alpha = self.accum / step;
            self.apply_outputs(model, alpha);
        } else {
            self.step(&params, model, dt);
            self.prev_out.copy_from_slice(&self.cur_out);
            self.apply_outputs(model, 1.0);
        }
        let _ = &self.out_params;
    }
}
