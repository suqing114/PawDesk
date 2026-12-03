//! Face tracking input (CatTuber "FaceTracking"): receives OpenSeeFace UDP
//! packets and turns them into Live2D face parameters on the bus.
//!
//! Packet layout (OpenSeeFace facetracker.py, one face):
//!   f64 time, i32 id, f32 w, f32 h, f32 blink_r, f32 blink_l, u8 success,
//!   f32 pnp_error, f32 quat[4], f32 euler[3], f32 trans[3],
//!   f32 lms_conf[68], f32 lms[68][2], f32 pts3d[70][3], f32 features[14]

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct State {
    port: u16,
    running: bool,
    values: HashMap<&'static str, f32>,
    last: Option<Instant>,
    /// neutral pose captured from the first packets (calibration)
    neutral: Option<[f32; 3]>,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(|| {
    Mutex::new(State { port: 0, running: false, values: HashMap::new(), last: None, neutral: None })
});

const PACKET: usize = 8 + 4 + 4 * 4 + 1 + 4 + 16 + 12 + 12 + 68 * 4 + 68 * 8 + 70 * 12 + 14 * 4;

pub fn set_enabled(on: bool, port: u16) {
    let mut s = STATE.lock().unwrap();
    if !on {
        s.port = 0;
        return;
    }
    if s.port == port && s.running {
        return;
    }
    s.port = port;
    if !s.running {
        s.running = true;
        std::thread::Builder::new().name("osf".into()).spawn(listen).ok();
    }
}

pub fn recalibrate() {
    STATE.lock().unwrap().neutral = None;
}

pub fn connected() -> bool {
    STATE.lock().unwrap().last.map(|t| t.elapsed() < Duration::from_secs(1)).unwrap_or(false)
}

fn wrap(a: f32) -> f32 {
    let mut a = (a + 180.0).rem_euclid(360.0) - 180.0;
    // OpenSeeFace reports pitch around ±180 for a frontal face
    if a > 90.0 {
        a -= 180.0;
    } else if a < -90.0 {
        a += 180.0;
    }
    a
}

fn listen() {
    let mut sock: Option<(u16, UdpSocket)> = None;
    let mut buf = vec![0u8; 65536];
    loop {
        let port = STATE.lock().unwrap().port;
        if port == 0 {
            STATE.lock().unwrap().running = false;
            return;
        }
        if sock.as_ref().map(|s| s.0) != Some(port) {
            match UdpSocket::bind(("127.0.0.1", port)) {
                Ok(s) => {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                    sock = Some((port, s));
                }
                Err(e) => {
                    crate::engine::log(format!("OpenSeeFace: cannot bind UDP {port}: {e}"));
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
        }
        let Ok(n) = sock.as_ref().unwrap().1.recv(&mut buf) else { continue };
        if n < PACKET {
            continue;
        }
        let p = &buf[..PACKET];
        let f = |o: usize| f32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
        let mut o = 8 + 4 + 8; // time, id, w, h
        let blink_r = f(o);
        let blink_l = f(o + 4);
        o += 8;
        let success = p[o] != 0;
        o += 1 + 4 + 16; // success, pnp_error, quaternion
        let euler = [f(o), f(o + 4), f(o + 8)];
        o += 12 + 12 + 68 * 4 + 68 * 8 + 70 * 12;
        let feat: Vec<f32> = (0..14).map(|k| f(o + k * 4)).collect();
        if !success {
            continue;
        }
        let pitch = wrap(euler[0]);
        let yaw = wrap(euler[1]);
        let roll = wrap(euler[2] - 90.0);
        let mut s = STATE.lock().unwrap();
        let n = *s.neutral.get_or_insert([pitch, yaw, roll]);
        let (pitch, yaw, roll) = (pitch - n[0], yaw - n[1], roll - n[2]);
        let v = &mut s.values;
        let smooth = |v: &mut HashMap<&'static str, f32>, k: &'static str, x: f32| {
            let e = v.entry(k).or_insert(x);
            *e += (x - *e) * 0.5;
        };
        smooth(v, "ParamAngleX", (-yaw).clamp(-30.0, 30.0));
        smooth(v, "ParamAngleY", pitch.clamp(-30.0, 30.0));
        smooth(v, "ParamAngleZ", (-roll).clamp(-30.0, 30.0));
        smooth(v, "ParamBodyAngleX", (-yaw / 3.0).clamp(-10.0, 10.0));
        let eye = |b: f32| ((b - 0.15) / 0.6).clamp(0.0, 1.0);
        smooth(v, "ParamEyeLOpen", eye(blink_l));
        smooth(v, "ParamEyeROpen", eye(blink_r));
        // features: eye_l eye_r brow_steep_l brow_ud_l brow_quirk_l brow_steep_r brow_ud_r
        //           brow_quirk_r mouth_corner_ud_l mouth_corner_io_l mouth_corner_ud_r
        //           mouth_corner_io_r mouth_open mouth_wide
        smooth(v, "ParamBrowLY", feat[3].clamp(-1.0, 1.0));
        smooth(v, "ParamBrowRY", feat[6].clamp(-1.0, 1.0));
        let open = (feat[12] * 1.5).clamp(0.0, 1.0);
        let wide = ((feat[13] + (feat[8] + feat[10]) * 0.5) * 2.0).clamp(-1.0, 1.0);
        smooth(v, "ParamMouthOpenY", open);
        smooth(v, "ParamMouthForm", wide);
        smooth(v, "CTB_MouthY", open);
        smooth(v, "CTB_MouthX", wide);
        s.last = Some(Instant::now());
    }
}

pub fn write_bus(bus: &mut crate::behavior::Bus) {
    let s = STATE.lock().unwrap();
    if s.last.map(|t| t.elapsed() > Duration::from_secs(1)).unwrap_or(true) {
        return;
    }
    for (k, v) in &s.values {
        bus.insert((*k).to_string(), *v);
    }
}

/// Start the OpenSeeFace tracker bundled with the original CatTuber (if present).
pub fn launch_tracker(camera: i32, fps: i32, port: u16) -> anyhow::Result<std::process::Child> {
    if let Some(p) = crate::config::get().facetracker.filter(|p| p.is_file()) {
        return Ok(std::process::Command::new(&p)
            .current_dir(p.parent().unwrap())
            .args(["-c", &camera.to_string(), "-F", &fps.to_string(), "-p", &port.to_string(), "-i", "127.0.0.1", "--silent", "1"])
            .spawn()?);
    }
    let dir = crate::config::data_dir();
    let cands = [
        dir.join("OpenSeeFace").join("facetracker.exe"),
        dir.join("Binary").join("facetracker.exe"),
        dir.join("facetracker.exe"),
    ];
    let exe = cands
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .or_else(|| find_file(&dir, "facetracker.exe", 3))
        .ok_or_else(|| anyhow::anyhow!("facetracker.exe not found under {}", dir.display()))?;
    Ok(std::process::Command::new(&exe)
        .current_dir(exe.parent().unwrap())
        .args([
            "-c",
            &camera.to_string(),
            "-F",
            &fps.to_string(),
            "-p",
            &port.to_string(),
            "-i",
            "127.0.0.1",
            "--silent",
            "1",
        ])
        .spawn()?)
}

fn find_file(dir: &std::path::Path, name: &str, depth: u32) -> Option<std::path::PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && p.file_name().map(|n| n.eq_ignore_ascii_case(name)).unwrap_or(false) {
            return Some(p);
        }
        if p.is_dir() && depth > 0 {
            if let Some(r) = find_file(&p, name, depth - 1) {
                return Some(r);
            }
        }
    }
    None
}
