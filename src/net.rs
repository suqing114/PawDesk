//! Network input (CatTuber "NetworkInput"): share keyboard / mouse / gamepad
//! state between two machines over UDP, so the cat on a streaming PC follows
//! the gaming PC's input.
//!
//! Packet (little endian, 64 bytes + header):
//!   "CTRS" magic, u8 version=1, keys bitmap [32], mouse bitmap u8,
//!   cursor u, v as f32 (0..1 of the sender's catch area),
//!   pad axes [6] f32, pad buttons u32 bitmap, wheel i16.

use crate::input::{Ev, Frame};
use serde_json::Value;
use std::net::UdpSocket;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct NetCfg {
    pub send: bool,
    pub ip: String,
    pub port: u16,
}

impl NetCfg {
    pub fn from_settings(s: &Value) -> Self {
        let c = crate::config::get();
        let mode = s["Mode"].as_str().unwrap_or("Receive");
        let send = mode.eq_ignore_ascii_case("send");
        let port = s["Port"]
            .as_i64()
            .map(|p| p as u16)
            .or(if send { (c.target_port > 0).then_some(c.target_port as u16) } else { (c.receive_port > 0).then_some(c.receive_port as u16) })
            .unwrap_or(11451);
        let ip = s["IP"].as_str().map(|x| x.to_string()).or(c.target_ip.clone()).unwrap_or_else(|| "127.0.0.1".into());
        Self { send, ip, port }
    }
}

struct State {
    cfg: Option<NetCfg>,
    sock: Option<UdpSocket>,
    remote: Option<(Instant, Remote)>,
    prev_keys: [bool; 256],
    prev_mouse: [bool; 8],
}

#[derive(Clone)]
struct Remote {
    keys: [bool; 256],
    mouse: [bool; 8],
    axes: [f32; 6],
    buttons: u32,
    wheel: i16,
}

static STATE: Mutex<State> = Mutex::new(State {
    cfg: None,
    sock: None,
    remote: None,
    prev_keys: [false; 256],
    prev_mouse: [false; 8],
});

pub fn configure(cfg: Option<NetCfg>) {
    let mut s = STATE.lock().unwrap();
    if s.cfg == cfg {
        return;
    }
    s.sock = None;
    s.remote = None;
    if let Some(c) = &cfg {
        let bind = if c.send { ("0.0.0.0", 0) } else { ("0.0.0.0", c.port) };
        match UdpSocket::bind(bind) {
            Ok(sock) => {
                let _ = sock.set_nonblocking(true);
                s.sock = Some(sock);
            }
            Err(e) => crate::engine::log(format!("NetworkInput: bind failed: {e}")),
        }
    }
    s.cfg = cfg;
}

pub fn connected() -> bool {
    STATE.lock().unwrap().remote.as_ref().map(|r| r.0.elapsed() < Duration::from_secs(2)).unwrap_or(false)
}

/// Send our input (sender) or merge the peer's input into `f` (receiver).
pub fn exchange(f: &mut Frame) {
    let mut s = STATE.lock().unwrap();
    let Some(cfg) = s.cfg.clone() else { return };
    let Some(sock) = s.sock.as_ref().and_then(|x| x.try_clone().ok()) else { return };
    if cfg.send {
        let mut p = Vec::with_capacity(96);
        p.extend_from_slice(b"CTRS\x01");
        let mut kb = [0u8; 32];
        for (i, &k) in f.keys.iter().enumerate() {
            if k {
                kb[i / 8] |= 1 << (i % 8);
            }
        }
        p.extend_from_slice(&kb);
        let mut mb = 0u8;
        for (i, &m) in f.mouse.iter().enumerate() {
            if m {
                mb |= 1 << i;
            }
        }
        p.push(mb);
        for a in f.pad.axes {
            p.extend_from_slice(&a.to_le_bytes());
        }
        let mut bb = 0u32;
        for (i, &b) in f.pad.buttons.iter().enumerate() {
            if b {
                bb |= 1 << i;
            }
        }
        p.extend_from_slice(&bb.to_le_bytes());
        let wheel: i32 = f.events.iter().map(|e| if let Ev::Wheel(d) = e { *d } else { 0 }).sum();
        p.extend_from_slice(&(wheel.clamp(-32768, 32767) as i16).to_le_bytes());
        let _ = sock.send_to(&p, (cfg.ip.as_str(), cfg.port));
        return;
    }
    let mut buf = [0u8; 256];
    while let Ok(n) = sock.recv(&mut buf) {
        if n < 5 + 32 + 1 + 24 + 4 + 2 || &buf[..5] != b"CTRS\x01" {
            continue;
        }
        let mut r = Remote { keys: [false; 256], mouse: [false; 8], axes: [0.0; 6], buttons: 0, wheel: 0 };
        for i in 0..256 {
            r.keys[i] = buf[5 + i / 8] & (1 << (i % 8)) != 0;
        }
        for i in 0..8 {
            r.mouse[i] = buf[37] & (1 << i) != 0;
        }
        for i in 0..6 {
            let o = 38 + i * 4;
            r.axes[i] = f32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        }
        r.buttons = u32::from_le_bytes([buf[62], buf[63], buf[64], buf[65]]);
        r.wheel = i16::from_le_bytes([buf[66], buf[67]]);
        s.remote = Some((Instant::now(), r));
    }
    let Some((t, r)) = s.remote.clone() else { return };
    if t.elapsed() > Duration::from_secs(2) {
        return;
    }
    // merge remote state and synthesise edges
    for i in 0..256 {
        if r.keys[i] != s.prev_keys[i] {
            f.events.push(Ev::Key(i as u8, r.keys[i]));
        }
        f.keys[i] |= r.keys[i];
    }
    for i in 0..8 {
        if r.mouse[i] != s.prev_mouse[i] {
            f.events.push(Ev::MouseButton(i as u8, r.mouse[i]));
        }
        f.mouse[i] |= r.mouse[i];
    }
    if r.wheel != 0 {
        f.events.push(Ev::Wheel(r.wheel as i32));
    }
    s.prev_keys = r.keys;
    s.prev_mouse = r.mouse;
    f.pad.connected = true;
    for i in 0..6 {
        if r.axes[i].abs() > f.pad.axes[i].abs() {
            f.pad.axes[i] = r.axes[i];
        }
    }
    for i in 0..21 {
        f.pad.buttons[i] |= r.buttons & (1 << i) != 0;
    }
    f.idle_secs = 0.0;
    // consume the wheel so it is not repeated
    if let Some((_, rr)) = s.remote.as_mut() {
        rr.wheel = 0;
    }
}
