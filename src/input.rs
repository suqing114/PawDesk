//! Global input capture: low-level keyboard/mouse hooks (installed on the engine
//! thread, which pumps messages) and XInput gamepads.
//!
//! Keyboard indices follow CatTuber's tables: DirectInput scan codes
//! (extended keys = scan | 0x80, e.g. DIK_RCONTROL 0x9D).
//! Gamepad indices follow the SDL GameController layout used by the tables.

use std::sync::Mutex;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::XboxController::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ev {
    Key(u8, bool),
    MouseButton(u8, bool),
    Wheel(i32),
}

pub struct Raw {
    pub keys: [bool; 256],
    pub mouse: [bool; 8],
    pub events: Vec<(Ev, Instant)>,
    pub last_activity: Instant,
}

pub static RAW: Mutex<Option<Raw>> = Mutex::new(None);
static HOOKS: Mutex<(isize, isize)> = Mutex::new((0, 0));
/// When set, hooks also swallow nothing; we never block input.
fn push(ev: Ev) {
    if let Ok(mut g) = RAW.lock() {
        if let Some(r) = g.as_mut() {
            match ev {
                Ev::Key(c, d) => r.keys[c as usize] = d,
                Ev::MouseButton(b, d) => r.mouse[b as usize & 7] = d,
                Ev::Wheel(_) => {}
            }
            let now = Instant::now();
            r.last_activity = now;
            if r.events.len() < 4096 {
                r.events.push((ev, now));
            }
        }
    }
}

unsafe extern "system" fn kb_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let mut sc = (k.scanCode & 0x7f) as u8;
        if k.flags.0 & LLKHF_EXTENDED.0 != 0 {
            sc |= 0x80;
        }
        // Pause / NumLock oddities
        if k.vkCode == VK_NUMLOCK.0 as u32 {
            sc = 0xC5;
        } else if k.vkCode == VK_PAUSE.0 as u32 {
            sc = 0x45;
        }
        if sc == 0 {
            sc = (MapVirtualKeyW(k.vkCode, MAPVK_VK_TO_VSC) & 0x7f) as u8;
        }
        let was = RAW.lock().ok().and_then(|g| g.as_ref().map(|r| r.keys[sc as usize])).unwrap_or(false);
        if was != down {
            push(Ev::Key(sc, down));
        }
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = &*(l.0 as *const MSLLHOOKSTRUCT);
        let hi = (m.mouseData >> 16) as u16;
        match w.0 as u32 {
            WM_LBUTTONDOWN => push(Ev::MouseButton(0, true)),
            WM_LBUTTONUP => push(Ev::MouseButton(0, false)),
            WM_RBUTTONDOWN => push(Ev::MouseButton(1, true)),
            WM_RBUTTONUP => push(Ev::MouseButton(1, false)),
            WM_MBUTTONDOWN => push(Ev::MouseButton(2, true)),
            WM_MBUTTONUP => push(Ev::MouseButton(2, false)),
            WM_XBUTTONDOWN => push(Ev::MouseButton(if hi == 1 { 3 } else { 4 }, true)),
            WM_XBUTTONUP => push(Ev::MouseButton(if hi == 1 { 3 } else { 4 }, false)),
            WM_MOUSEWHEEL => push(Ev::Wheel(hi as i16 as i32)),
            WM_MOUSEMOVE => {
                if let Ok(mut g) = RAW.lock() {
                    if let Some(r) = g.as_mut() {
                        r.last_activity = Instant::now();
                    }
                }
            }
            _ => {}
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// Must be called on a thread that pumps messages.
pub fn install_hooks() {
    *RAW.lock().unwrap() = Some(Raw {
        keys: [false; 256],
        mouse: [false; 8],
        events: Vec::new(),
        last_activity: Instant::now(),
    });
    unsafe {
        let hk = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), None, 0).map(|h| h.0 as isize).unwrap_or(0);
        let hm = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0).map(|h| h.0 as isize).unwrap_or(0);
        *HOOKS.lock().unwrap() = (hk, hm);
    }
}

pub fn remove_hooks() {
    let (hk, hm) = *HOOKS.lock().unwrap();
    unsafe {
        if hk != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(hk as _));
        }
        if hm != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(hm as _));
        }
    }
}

/// Gamepad state in SDL GameController order.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pad {
    pub connected: bool,
    /// LX, LY, RX, RY (−1..1, Y down positive like SDL), LT, RT (0..1)
    pub axes: [f32; 6],
    pub buttons: [bool; 21],
}

pub fn poll_pad(deadband: f32, trigger_deadband: f32) -> Pad {
    let mut p = Pad::default();
    for i in 0..4u32 {
        let mut st = XINPUT_STATE::default();
        if unsafe { XInputGetState(i, &mut st) } == 0 {
            let g = st.Gamepad;
            let n = |v: i16| (v as f32 / if v < 0 { 32768.0 } else { 32767.0 }).clamp(-1.0, 1.0);
            let dz = |x: f32, y: f32| -> (f32, f32) {
                let m = (x * x + y * y).sqrt();
                if m < deadband || m == 0.0 {
                    (0.0, 0.0)
                } else {
                    let s = ((m - deadband) / (1.0 - deadband)).min(1.0) / m;
                    (x * s, y * s)
                }
            };
            let (lx, ly) = dz(n(g.sThumbLX), n(g.sThumbLY));
            let (rx, ry) = dz(n(g.sThumbRX), n(g.sThumbRY));
            let t = |v: u8| {
                let f = v as f32 / 255.0;
                if f < trigger_deadband {
                    0.0
                } else {
                    (f - trigger_deadband) / (1.0 - trigger_deadband)
                }
            };
            p.axes = [lx, -ly, rx, -ry, t(g.bLeftTrigger), t(g.bRightTrigger)];
            let b = g.wButtons;
            let has = |m: XINPUT_GAMEPAD_BUTTON_FLAGS| b.0 & m.0 != 0;
            p.buttons[0] = has(XINPUT_GAMEPAD_A);
            p.buttons[1] = has(XINPUT_GAMEPAD_B);
            p.buttons[2] = has(XINPUT_GAMEPAD_X);
            p.buttons[3] = has(XINPUT_GAMEPAD_Y);
            p.buttons[4] = has(XINPUT_GAMEPAD_BACK);
            p.buttons[5] = false; // guide is not exposed by XInput
            p.buttons[6] = has(XINPUT_GAMEPAD_START);
            p.buttons[7] = has(XINPUT_GAMEPAD_LEFT_THUMB);
            p.buttons[8] = has(XINPUT_GAMEPAD_RIGHT_THUMB);
            p.buttons[9] = has(XINPUT_GAMEPAD_LEFT_SHOULDER);
            p.buttons[10] = has(XINPUT_GAMEPAD_RIGHT_SHOULDER);
            p.buttons[11] = has(XINPUT_GAMEPAD_DPAD_UP);
            p.buttons[12] = has(XINPUT_GAMEPAD_DPAD_DOWN);
            p.buttons[13] = has(XINPUT_GAMEPAD_DPAD_LEFT);
            p.buttons[14] = has(XINPUT_GAMEPAD_DPAD_RIGHT);
            p.connected = true;
            break;
        }
    }
    p
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// Virtual screen rect (all monitors): x, y, w, h.
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Snapshot of everything the mapping layer needs for one frame.
#[derive(Clone)]
pub struct Frame {
    pub keys: [bool; 256],
    pub mouse: [bool; 8],
    pub events: Vec<Ev>,
    pub cursor: (i32, i32),
    pub pad: Pad,
    pub idle_secs: f32,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            keys: [false; 256],
            mouse: [false; 8],
            events: Vec::new(),
            cursor: (0, 0),
            pad: Pad::default(),
            idle_secs: 0.0,
        }
    }
}

pub fn take_frame(pad_deadband: f32, trig_deadband: f32, use_pad: bool) -> Frame {
    let mut f = Frame::default();
    if let Ok(mut g) = RAW.lock() {
        if let Some(r) = g.as_mut() {
            f.keys = r.keys;
            f.mouse = r.mouse;
            f.events = r.events.drain(..).map(|(e, _)| e).collect();
            f.idle_secs = r.last_activity.elapsed().as_secs_f32();
        }
    }
    f.cursor = cursor_pos();
    if use_pad {
        f.pad = poll_pad(pad_deadband, trig_deadband);
        if f.pad.connected && (f.pad.buttons.iter().any(|&b| b) || f.pad.axes.iter().any(|a| a.abs() > 0.05)) {
            f.idle_secs = 0.0;
        }
    }
    f
}

/// Human-readable key names for DIK codes (used in the UI).
pub fn dik_name(code: u8) -> String {
    let mut buf = [0u16; 64];
    let ext = code & 0x80 != 0;
    let lparam = (((code & 0x7f) as i32) << 16) | if ext { 1 << 24 } else { 0 };
    let n = unsafe { GetKeyNameTextW(lparam, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        format!("0x{code:02X}")
    }
}
