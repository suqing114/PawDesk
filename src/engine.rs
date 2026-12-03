//! The engine thread: owns the D3D device, the transparent pet windows, the
//! tray icon and the per-frame loop (input -> behaviour -> Live2D -> present).
//!
//! The UI thread talks to it through [`Shared`]: it edits the preset document
//! and bumps `gen`; the engine reconciles windows/objects against the document.

use crate::behavior::{Behavior, Bus, Mapping, MouseCfg};
use crate::cubism::model::Live2D;
use crate::pack::Pack;
use crate::preset;
use crate::render::{draw_solid, Gpu, Surface, Vtx};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ----------------------------------------------------------------- shared state

pub struct Shared {
    pub doc: Value,
    /// bumped by the UI whenever `doc` changes
    pub gen: u64,
    /// bumped by the engine when it writes into `doc` (window moved, ...)
    pub engine_gen: u64,
    pub log: Vec<String>,
    pub quit: bool,
    pub show_ui: bool,
    pub fps: f32,
    pub kps: f32,
    /// draw-object load status per window/object: Ok(param count) or Err(msg)
    pub status: Vec<Vec<Result<String, String>>>,
    pub bus: Vec<(String, f32)>,
    pub want_bus: bool,
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
static SIM: Mutex<Option<String>> = Mutex::new(None);
pub static UI_WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

pub fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED
        .get_or_init(|| {
            Mutex::new(Shared {
                doc: preset::initial(),
                gen: 1,
                engine_gen: 0,
                log: Vec::new(),
                quit: false,
                show_ui: false,
                fps: 0.0,
                kps: 0.0,
                status: Vec::new(),
                bus: Vec::new(),
                want_bus: false,
            })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn log(msg: impl Into<String>) {
    let m = msg.into();
    eprintln!("{m}");
    let mut s = shared();
    s.log.push(m);
    if s.log.len() > 200 {
        s.log.remove(0);
    }
}

fn wake_ui() {
    if let Some(f) = UI_WAKE.get() {
        f();
    }
}

/// Edit the document from any thread and let the engine pick it up.
pub fn edit(f: impl FnOnce(&mut Value)) {
    let mut s = shared();
    f(&mut s.doc);
    s.gen += 1;
}

// ----------------------------------------------------------------- window bookkeeping (engine thread)

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drag {
    None,
    Move,
    /// resize from an edge: (left, top, right, bottom) edges participating
    Size(bool, bool, bool, bool),
}

#[derive(Clone, Debug)]
struct WinFlags {
    index: usize,
    aspect: (i32, i32),
    locked: bool,
    border: bool,
    drag: Drag,
    drag_start: (POINT, RECT),
    moved: bool,
}

#[derive(Clone, Debug)]
enum Cmd {
    ShowUi,
    ToggleLock,
    ToggleBorder,
    ToggleTop,
    LoadPreset(String),
    Quit,
}

thread_local! {
    static FLAGS: RefCell<HashMap<isize, WinFlags>> = RefCell::new(HashMap::new());
    static CMDS: RefCell<Vec<Cmd>> = const { RefCell::new(Vec::new()) };
}

const TRAY_MSG: u32 = WM_APP + 1;
const EDGE: i32 = 8;

fn key(h: HWND) -> isize {
    h.0 as isize
}

fn lo(l: LPARAM) -> i32 {
    (l.0 & 0xffff) as u16 as i16 as i32
}
fn hi(l: LPARAM) -> i32 {
    ((l.0 >> 16) & 0xffff) as u16 as i16 as i32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn edge_at(h: HWND, x: i32, y: i32) -> Drag {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    let l = x < EDGE;
    let t = y < EDGE;
    let rr = x >= r.right - EDGE;
    let b = y >= r.bottom - EDGE;
    if l || t || rr || b {
        Drag::Size(l, t, rr, b)
    } else {
        Drag::Move
    }
}

fn context_menu(h: HWND) {
    let zh = crate::config::zh();
    let (locked, border, top) = {
        let s = shared();
        let w = &s.doc["AppSettings"]["Window"];
        (preset::b(&w["WindowLock"], false), preset::b(&w["WindowBorder"], true), preset::s(&w["WindowTop"], "No") != "No")
    };
    let presets: Vec<String> = preset::list().into_iter().map(|(n, _)| n).filter(|n| n != preset::LAST_EXIT).collect();
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let Ok(sub) = CreatePopupMenu() else { return };
        let t = |a: &str, b: &str| wide(if zh { a } else { b });
        let chk = |c: bool| if c { MF_CHECKED } else { MF_UNCHECKED };
        let s1 = t("打开设置", "Settings");
        let s2 = t("锁定窗口（鼠标穿透）", "Lock windows (click-through)");
        let s3 = t("显示窗口边框", "Show window border");
        let s4 = t("窗口置顶", "Always on top");
        let s5 = t("预设", "Presets");
        let s6 = t("退出", "Exit");
        let _ = AppendMenuW(m, MF_STRING, 1, PCWSTR(s1.as_ptr()));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING | chk(locked), 2, PCWSTR(s2.as_ptr()));
        let _ = AppendMenuW(m, MF_STRING | chk(border), 3, PCWSTR(s3.as_ptr()));
        let _ = AppendMenuW(m, MF_STRING | chk(top), 4, PCWSTR(s4.as_ptr()));
        let names: Vec<Vec<u16>> = presets.iter().map(|p| wide(p)).collect();
        for (i, n) in names.iter().enumerate() {
            let _ = AppendMenuW(sub, MF_STRING, 100 + i, PCWSTR(n.as_ptr()));
        }
        let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, PCWSTR(s5.as_ptr()));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, 9, PCWSTR(s6.as_ptr()));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(h);
        let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, 0, h, None);
        let _ = DestroyMenu(m);
        let cmd = match r.0 {
            1 => Some(Cmd::ShowUi),
            2 => Some(Cmd::ToggleLock),
            3 => Some(Cmd::ToggleBorder),
            4 => Some(Cmd::ToggleTop),
            9 => Some(Cmd::Quit),
            n if n >= 100 => presets.get((n - 100) as usize).map(|p| Cmd::LoadPreset(p.clone())),
            _ => None,
        };
        if let Some(c) = cmd {
            CMDS.with(|q| q.borrow_mut().push(c));
        }
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let locked = FLAGS.with(|f| f.borrow().get(&key(h)).map(|w| w.locked).unwrap_or(false));
            if locked {
                return LRESULT(-1); // HTTRANSPARENT
            }
            LRESULT(1) // HTCLIENT: we implement move/resize ourselves so rendering never stalls
        }
        WM_SETCURSOR => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(h, &mut p);
            let (border, drag) =
                FLAGS.with(|f| f.borrow().get(&key(h)).map(|w| (w.border, w.drag)).unwrap_or((false, Drag::None)));
            let d = if drag != Drag::None { drag } else if border { edge_at(h, p.x, p.y) } else { Drag::Move };
            let id = match d {
                Drag::Size(l, t, r, b) if (l && t) || (r && b) => IDC_SIZENWSE,
                Drag::Size(l, t, r, b) if (r && t) || (l && b) => IDC_SIZENESW,
                Drag::Size(l, _, r, _) if l || r => IDC_SIZEWE,
                Drag::Size(..) => IDC_SIZENS,
                _ => IDC_SIZEALL,
            };
            if let Ok(c) = LoadCursorW(None, id) {
                SetCursor(c);
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (lo(lp), hi(lp));
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            FLAGS.with(|f| {
                if let Some(w) = f.borrow_mut().get_mut(&key(h)) {
                    w.drag = if w.border { edge_at(h, x, y) } else { Drag::Move };
                    w.drag_start = (p, r);
                }
            });
            SetCapture(h);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            FLAGS.with(|f| {
                if let Some(w) = f.borrow_mut().get_mut(&key(h)) {
                    if w.drag != Drag::None {
                        w.moved = true;
                    }
                    w.drag = Drag::None;
                }
            });
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            CMDS.with(|q| q.borrow_mut().push(Cmd::ShowUi));
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            context_menu(h);
            LRESULT(0)
        }
        TRAY_MSG => {
            match (lp.0 & 0xffff) as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => context_menu(h),
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => CMDS.with(|q| q.borrow_mut().push(Cmd::ShowUi)),
                _ => {}
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => LRESULT(0),
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE: never steal focus from the game
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn register_class() -> Result<()> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("PawDeskPet"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(anyhow!("RegisterClassExW failed"));
        }
    }
    Ok(())
}

fn create_window(title: &str, x: i32, y: i32, w: i32, h: i32, taskbar: bool) -> Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let t = wide(title);
        let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_NOACTIVATE;
        if !taskbar {
            ex |= WS_EX_TOOLWINDOW;
        }
        let hwnd = CreateWindowExW(
            ex,
            w!("PawDeskPet"),
            PCWSTR(t.as_ptr()),
            WS_POPUP,
            x,
            y,
            w.max(16),
            h.max(16),
            HWND::default(),
            HMENU::default(),
            HINSTANCE::from(inst),
            None,
        )?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        Ok(hwnd)
    }
}

fn set_ex_flag(h: HWND, flag: WINDOW_EX_STYLE, on: bool) {
    unsafe {
        let cur = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let new = if on { cur | flag.0 as isize } else { cur & !(flag.0 as isize) };
        if new != cur {
            SetWindowLongPtrW(h, GWL_EXSTYLE, new);
        }
    }
}

// ----------------------------------------------------------------- tray

struct Tray {
    hwnd: HWND,
}

impl Tray {
    fn new() -> Result<Self> {
        let hwnd = create_window("PawDesk tray", -32000, -32000, 16, 16, false)?;
        unsafe {
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY_MSG,
                hIcon: app_icon(),
                ..Default::default()
            };
            let tip = wide("PawDesk");
            nid.szTip[..tip.len()].copy_from_slice(&tip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
        Ok(Self { hwnd })
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub fn app_icon() -> HICON {
    crate::icon::hicon(32)
}

// ----------------------------------------------------------------- draw objects

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Table,
    Character,
    Handheld,
    Kps,
    Bcm,
    BongoCat,
}

impl Kind {
    pub fn of(module: &str) -> Option<Kind> {
        Some(match module {
            "Internal/Draw/Table" => Kind::Table,
            "Internal/Input/Character" => Kind::Character,
            "Internal/Input/HandheldItem" => Kind::Handheld,
            "Internal/Input/KPS" => Kind::Kps,
            "Internal/Draw/BCM016" => Kind::Bcm,
            "Internal/Draw/BongoCat" => Kind::BongoCat,
            _ => return None,
        })
    }
}

struct DrawObj {
    key: String,
    kind: Kind,
    l2d: Option<Live2D>,
    mapping: Option<Mapping>,
    hand_list: Vec<[f32; 4]>,
    bcm: Option<crate::bcm::Bcm>,
    bongo: Option<crate::bongocat::BongoCatModel>,
    has_disappear: bool,
    theme: Option<([f32; 3], bool, f32)>,
    offset: [f32; 2],
    scale: [f32; 2],
    opacity: f32,
    visible: bool,
    status: Result<String, String>,
}

fn obj_key(o: &Value) -> String {
    let a = &o["AppRelated"];
    let s = &o["ObjSettings"];
    format!(
        "{}|{}|{}|{}|{}|{}",
        preset::s(&a["ModulePath"], ""),
        preset::s(&s["PackFile"], ""),
        preset::s(&s["modelFile"], ""),
        preset::b(&s["IsWorkshopItem"], false),
        s["BCMMode"],
        s["BCMUseL2D"]
    )
}

fn theme_of(settings: &Value, mapping: Option<&Mapping>) -> Option<([f32; 3], bool, f32)> {
    let c = &settings["color"];
    let obj = c.is_array().then(|| {
        (
            [
                preset::f(&c[0], 0.0) / 255.0,
                preset::f(&c[1], 255.0) / 255.0,
                preset::f(&c[2], 255.0) / 255.0,
            ],
            preset::b(&settings["colorEffect"], false),
            preset::f(&settings["colorEffectPeriod"], 30.0),
        )
    });
    match mapping {
        Some(m) if !m.theme_follow_plugin => Some((
            m.theme_color,
            m.theme_effect.as_ref().map(|e| e.0 == "rainbowGradient").unwrap_or(false),
            m.theme_effect.as_ref().map(|e| e.1).unwrap_or(30.0),
        )),
        _ => obj,
    }
}

fn find_group<'a>(l: &'a Live2D, name: &str) -> Option<&'a String> {
    l.motions.keys().find(|k| k.eq_ignore_ascii_case(name))
}

fn load_obj(gpu: &Gpu, o: &Value) -> DrawObj {
    let module = preset::s(&o["AppRelated"]["ModulePath"], "").to_string();
    let kind = Kind::of(&module).unwrap_or(Kind::Table);
    let settings = &o["ObjSettings"];
    let mut d = DrawObj {
        key: obj_key(o),
        kind,
        l2d: None,
        mapping: None,
        hand_list: Vec::new(),
        bcm: None,
        bongo: None,
        has_disappear: false,
        theme: None,
        offset: [0.0; 2],
        scale: [1.0; 2],
        opacity: 1.0,
        visible: true,
        status: Err("not loaded".into()),
    };
    let r = (|| -> Result<String> {
        let file = preset::s(&settings["PackFile"], "");
        let path: PathBuf =
            crate::config::find_pack(&module, file).ok_or_else(|| anyhow!("pack not found: {file}"))?;
        let pack = Pack::open(&path).with_context(|| format!("open {}", path.display()))?;
        let sidecar = crate::config::sidecar_json(&path).unwrap_or(json!({}));
        if kind == Kind::BongoCat {
            let b = crate::bongocat::BongoCatModel::load(gpu, &pack)?;
            let s = b.describe();
            d.bongo = Some(b);
            return Ok(s);
        }
        if kind == Kind::Bcm {
            let b = crate::bcm::Bcm::load(gpu, &pack, settings)?;
            let s = b.param_count();
            d.bcm = Some(b);
            return Ok(s);
        }
        let m3 = pack.find_suffix(".model3.json").ok_or_else(|| anyhow!("no .model3.json in pack"))?;
        let l2d = Live2D::load(gpu, &pack, &m3)?;
        let n = l2d.model.param_ids.len();
        match kind {
            Kind::Table | Kind::Handheld | Kind::Kps => {
                let mut src = sidecar.clone();
                // some packs carry the mapping inside the pack instead of next to it
                if src.get("OutputMap").is_none() && src.get("ButtonList").is_none() {
                    for name in pack.find_all_suffix(".json") {
                        if name.ends_with(".model3.json") || name.ends_with("3.json") {
                            continue;
                        }
                        if let Ok(j) = pack.read_json(&name) {
                            if j.get("OutputMap").is_some() || j.get("ButtonList").is_some() || j.get("effects").is_some() {
                                src = j;
                                break;
                            }
                        }
                    }
                }
                let m = Mapping::parse(&src, 0);
                d.theme = theme_of(settings, Some(&m));
                d.mapping = Some(m);
            }
            Kind::Character => {
                for h in sidecar["HandList"].as_array().into_iter().flatten() {
                    d.hand_list.push([
                        preset::f(&h[0], 0.0),
                        preset::f(&h[1], -30.0),
                        preset::f(&h[2], 0.0),
                        preset::f(&h[3], 0.8),
                    ]);
                }
            }
            Kind::Bcm | Kind::BongoCat => {}
        }
        if kind == Kind::Kps {
            d.has_disappear = find_group(&l2d, "Disappear").is_some();
        }
        d.l2d = Some(l2d);
        Ok(format!("{n} params"))
    })();
    d.status = r.map_err(|e| format!("{e:#}"));
    if let Err(e) = &d.status {
        log(format!("[{module}] {e}"));
    }
    d
}

fn apply_obj_props(d: &mut DrawObj, o: &Value) {
    let a = &o["AppRelated"];
    d.offset = [preset::f(&a["Offset"][0], 0.0), preset::f(&a["Offset"][1], 0.0)];
    d.scale = [preset::f(&a["Scale"][0], 1.0), preset::f(&a["Scale"][1], 1.0)];
    d.opacity = preset::f(&a["Opacity"], 1.0);
    d.visible = preset::s(&a["State"], "Normal") == "Normal";
    if d.kind == Kind::Handheld {
        d.theme = theme_of(&o["ObjSettings"], d.mapping.as_ref());
    }
    if d.kind == Kind::Character {
        if let Some(l) = &mut d.l2d {
            l.look_at = preset::b(&o["ObjSettings"]["LookAtMouse"], true);
        }
    }
}

/// Model-to-NDC transform: fit the model canvas into the window, then apply
/// the object's scale (about the window centre) and pixel offset.
fn place(l: &Live2D, sw: f32, sh: f32, offset: [f32; 2], scale: [f32; 2], flip: bool) -> [f32; 4] {
    let [mut sx, mut sy, mut tx, mut ty] = l.fit_xform(sw, sh, [0.0, 0.0, sw, sh], flip);
    // scale about the window centre (NDC origin)
    sx *= scale[0];
    sy *= scale[1];
    tx *= scale[0];
    ty *= scale[1];
    // offset is in model-canvas pixels (y down)
    let ppu = l.model.pixels_per_unit.max(1e-3);
    tx += offset[0] / ppu * sx.abs();
    ty -= offset[1] / ppu * sy.abs();
    [sx, sy, tx, ty]
}

// ----------------------------------------------------------------- windows

struct PetWindow {
    hwnd: HWND,
    surf: Surface,
    objs: Vec<DrawObj>,
    opacity: f32,
    visible: bool,
    pos: (i32, i32),
    size: (i32, i32),
    transparent: bool,
}

impl Drop for PetWindow {
    fn drop(&mut self) {
        FLAGS.with(|f| f.borrow_mut().remove(&key(self.hwnd)));
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Default, Clone)]
struct Inputs {
    keyboard: bool,
    pad: bool,
    deadband: f32,
    trig_deadband: f32,
    face: bool,
    face_port: u16,
    net: Option<crate::net::NetCfg>,
}

pub struct Engine {
    gpu: Gpu,
    wins: Vec<PetWindow>,
    behavior: Behavior,
    bus: Bus,
    inputs: Inputs,
    mouse: MouseCfg,
    locked: bool,
    border: bool,
    top: bool,
    taskbar: bool,
    gen: u64,
    map_sig: String,
    last_frame_ms: f32,
}

fn mouse_cfg(doc: &Value) -> MouseCfg {
    let m = &doc["AppSettings"]["Mouse"];
    let vs = crate::input::virtual_screen();
    let area = match &m["MouseCatchArea"] {
        Value::Array(a) if a.len() >= 4 => (
            preset::i(&a[0], 0),
            preset::i(&a[1], 0),
            preset::i(&a[2], 1920),
            preset::i(&a[3], 1080),
        ),
        Value::String(s) if s == "AllScreens" => vs,
        Value::String(s) if s.contains("Main") || s.contains("Primary") => unsafe {
            (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        },
        Value::String(s) if s.contains("Partial") => {
            let a = &m["MousePartialArea"];
            (preset::i(&a[0], 0), preset::i(&a[1], 0), preset::i(&a[2], vs.2), preset::i(&a[3], vs.3))
        }
        _ => vs,
    };
    MouseCfg {
        area,
        move_mode: preset::s(&m["MouseInput"], "Move") == "Move",
        invert_x: preset::b(&m["MouseInvertX"], false),
        speed: preset::f(&m["MouseSpeed"], 1.0),
    }
}

fn inputs_of(doc: &Value) -> Inputs {
    let mut i = Inputs { deadband: 0.12, trig_deadband: 0.12, face_port: crate::config::get().osf_port, ..Default::default() };
    for o in doc["InputObjs"].as_array().into_iter().flatten() {
        let a = &o["AppRelated"];
        if preset::s(&a["State"], "Normal") == "Disabled" {
            continue;
        }
        let s = &o["ObjSettings"];
        match preset::s(&a["ModulePath"], "") {
            "Internal/Input/Keyboard_Mouse" => i.keyboard = true,
            "Internal/Input/GameController" => {
                i.pad = true;
                i.deadband = preset::f(&s["Deadband_GP"], 0.12);
                i.trig_deadband = preset::f(&s["Deadband_GP_trigger"], 0.12);
            }
            "Internal/Input/FaceTracking" => {
                i.face = true;
                i.face_port = preset::i(&s["Port"], i.face_port as i32) as u16;
            }
            "Internal/Input/NetworkInput" => i.net = Some(crate::net::NetCfg::from_settings(s)),
            _ => {}
        }
    }
    i
}

impl Engine {
    pub fn new() -> Result<Self> {
        let gpu = Gpu::new()?;
        Ok(Self {
            gpu,
            wins: Vec::new(),
            behavior: Behavior::default(),
            bus: Bus::new(),
            inputs: Inputs::default(),
            mouse: mouse_cfg(&json!({})),
            locked: false,
            border: true,
            top: false,
            taskbar: crate::config::get().taskbar_icon,
            gen: 0,
            map_sig: String::new(),
            last_frame_ms: 0.0,
        })
    }

    fn reconcile(&mut self, doc: &Value) {
        let ws = &doc["AppSettings"]["Window"];
        self.locked = preset::b(&ws["WindowLock"], false);
        self.border = preset::b(&ws["WindowBorder"], true);
        self.top = preset::s(&ws["WindowTop"], "No") != "No";
        self.mouse = mouse_cfg(doc);
        crate::audio::set_volume(preset::f(&doc["AppSettings"]["Sound"]["Volume"], 50.0) / 100.0);
        self.inputs = inputs_of(doc);
        crate::osf::set_enabled(self.inputs.face, self.inputs.face_port);
        crate::net::configure(self.inputs.net.clone());

        let wdocs: Vec<Value> = doc["Windows"].as_array().cloned().unwrap_or_default();
        self.wins.truncate(wdocs.len());
        crate::vcam::retain(wdocs.len());
        crate::vcam::set_fps(crate::config::get().fps_limit);
        for (wi, wd) in wdocs.iter().enumerate() {
            let w = &wd["Window"];
            let pos = (preset::i(&w["Pos"][0], 200), preset::i(&w["Pos"][1], 200));
            let size = (preset::i(&w["Size"][0], 760).max(32), preset::i(&w["Size"][1], 570).max(32));
            let aspect = (preset::i(&w["AspectRatio"][0], 4).max(1), preset::i(&w["AspectRatio"][1], 3).max(1));
            let visible = preset::s(&w["State"], "Normal") == "Normal";
            if wi >= self.wins.len() {
                let name = preset::s(&w["Name"], "PawDesk");
                let hwnd = match create_window(name, pos.0, pos.1, size.0, size.1, self.taskbar) {
                    Ok(h) => h,
                    Err(e) => {
                        log(format!("create window: {e:#}"));
                        return;
                    }
                };
                let surf = match Surface::new(&self.gpu, hwnd, size.0 as u32, size.1 as u32) {
                    Ok(s) => s,
                    Err(e) => {
                        log(format!("create surface: {e:#}"));
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                        return;
                    }
                };
                self.wins.push(PetWindow {
                    hwnd,
                    surf,
                    objs: Vec::new(),
                    opacity: 1.0,
                    visible: false,
                    pos: (i32::MIN, 0),
                    size: (0, 0),
                    transparent: false,
                });
            }
            let pw = &mut self.wins[wi];
            FLAGS.with(|f| {
                let mut f = f.borrow_mut();
                let e = f.entry(key(pw.hwnd)).or_insert(WinFlags {
                    index: wi,
                    aspect,
                    locked: false,
                    border: true,
                    drag: Drag::None,
                    drag_start: (POINT::default(), RECT::default()),
                    moved: false,
                });
                e.index = wi;
                e.aspect = aspect;
                e.locked = self.locked;
                e.border = self.border && !self.locked;
            });
            set_ex_flag(pw.hwnd, WS_EX_TRANSPARENT, self.locked);
            pw.transparent = self.locked;
            unsafe {
                let after = if self.top { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let mut flags = SWP_NOACTIVATE;
                if pw.pos == pos && pw.size == size {
                    flags |= SWP_NOMOVE | SWP_NOSIZE;
                }
                let _ = SetWindowPos(pw.hwnd, after, pos.0, pos.1, size.0, size.1, flags);
                if visible != pw.visible {
                    let _ = ShowWindow(pw.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
                }
            }
            pw.pos = pos;
            pw.size = size;
            pw.visible = visible;
            pw.opacity = preset::f(&w["Opacity"], 1.0);
            if let Err(e) = pw.surf.resize(&self.gpu, size.0 as u32, size.1 as u32) {
                log(format!("resize: {e:#}"));
            }

            // draw objects: reuse loaded ones whose key is unchanged
            let odocs: Vec<Value> = wd["DrawObjs"].as_array().cloned().unwrap_or_default();
            let mut old: Vec<Option<DrawObj>> = std::mem::take(&mut pw.objs).into_iter().map(Some).collect();
            for od in &odocs {
                let k = obj_key(od);
                let reuse = old.iter_mut().find(|o| o.as_ref().map(|o| o.key == k).unwrap_or(false)).and_then(|o| o.take());
                let mut d = reuse.unwrap_or_else(|| load_obj(&self.gpu, od));
                apply_obj_props(&mut d, od);
                pw.objs.push(d);
            }
        }
        self.rebuild_behavior();
        self.publish_status();
    }

    fn rebuild_behavior(&mut self) {
        let mut sig = String::new();
        let mut hands: Vec<[f32; 4]> = Vec::new();
        for w in &self.wins {
            for o in &w.objs {
                sig += &o.key;
                sig.push(';');
                if o.kind == Kind::Character && hands.is_empty() {
                    hands = o.hand_list.clone();
                }
            }
        }
        if sig == self.map_sig {
            return;
        }
        self.map_sig = sig;
        let mut b = Behavior::default();
        b.set_hands(&hands);
        let mut idx = 0;
        for w in &self.wins {
            for o in &w.objs {
                if let Some(m) = &o.mapping {
                    b.maps.push((idx, m.clone()));
                }
                idx += 1;
            }
        }
        self.behavior = b;
        self.bus.clear();
    }

    fn publish_status(&self) {
        let st: Vec<Vec<Result<String, String>>> =
            self.wins.iter().map(|w| w.objs.iter().map(|o| o.status.clone()).collect()).collect();
        shared().status = st;
    }

    fn handle_cmds(&mut self) {
        let cmds: Vec<Cmd> = CMDS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        for c in cmds {
            match c {
                Cmd::ShowUi => {
                    shared().show_ui = true;
                    crate::ui::show_native();
                    wake_ui();
                }
                Cmd::ToggleLock => edit(|d| {
                    let v = preset::b(&d["AppSettings"]["Window"]["WindowLock"], false);
                    d["AppSettings"]["Window"]["WindowLock"] = json!(!v);
                }),
                Cmd::ToggleBorder => edit(|d| {
                    let v = preset::b(&d["AppSettings"]["Window"]["WindowBorder"], true);
                    d["AppSettings"]["Window"]["WindowBorder"] = json!(!v);
                }),
                Cmd::ToggleTop => edit(|d| {
                    let v = preset::s(&d["AppSettings"]["Window"]["WindowTop"], "No") != "No";
                    d["AppSettings"]["Window"]["WindowTop"] = json!(if v { "No" } else { "Yes" });
                }),
                Cmd::LoadPreset(n) => match preset::load(&preset::path_of(&n)) {
                    Ok(j) => {
                        edit(|d| *d = j);
                        wake_ui();
                    }
                    Err(e) => log(format!("preset {n}: {e:#}")),
                },
                Cmd::Quit => {
                    shared().quit = true;
                    crate::ui::show_native();
                    wake_ui();
                }
            }
        }
    }

    /// Follow in-progress drags and write finished moves back into the document.
    fn track_windows(&mut self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let mut moved: Vec<(usize, (i32, i32), (i32, i32))> = Vec::new();
        for pw in &mut self.wins {
            let fl = FLAGS.with(|f| f.borrow().get(&key(pw.hwnd)).cloned());
            let Some(fl) = fl else { continue };
            if fl.drag != Drag::None {
                let (sp, sr) = fl.drag_start;
                let (dx, dy) = (p.x - sp.x, p.y - sp.y);
                let mut r = sr;
                match fl.drag {
                    Drag::Move => {
                        r.left += dx;
                        r.right += dx;
                        r.top += dy;
                        r.bottom += dy;
                    }
                    Drag::Size(l, t, rr, b) => {
                        if l {
                            r.left = (sr.left + dx).min(sr.right - 64);
                        }
                        if rr {
                            r.right = (sr.right + dx).max(sr.left + 64);
                        }
                        if t {
                            r.top = (sr.top + dy).min(sr.bottom - 48);
                        }
                        if b {
                            r.bottom = (sr.bottom + dy).max(sr.top + 48);
                        }
                        // keep the aspect ratio
                        let (ax, ay) = fl.aspect;
                        let w = r.right - r.left;
                        let h = r.bottom - r.top;
                        let horizontal = l || rr;
                        if horizontal {
                            let nh = w * ay / ax;
                            if t {
                                r.top = r.bottom - nh;
                            } else {
                                r.bottom = r.top + nh;
                            }
                        } else {
                            let nw = h * ax / ay;
                            r.right = r.left + nw;
                        }
                    }
                    Drag::None => {}
                }
                let pos = (r.left, r.top);
                let size = (r.right - r.left, r.bottom - r.top);
                if pos != pw.pos || size != pw.size {
                    unsafe {
                        let _ = SetWindowPos(
                            pw.hwnd,
                            HWND::default(),
                            pos.0,
                            pos.1,
                            size.0,
                            size.1,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        );
                    }
                    pw.pos = pos;
                    if size != pw.size {
                        pw.size = size;
                        let _ = pw.surf.resize(&self.gpu, size.0 as u32, size.1 as u32);
                    }
                }
            } else if fl.moved {
                FLAGS.with(|f| {
                    if let Some(w) = f.borrow_mut().get_mut(&key(pw.hwnd)) {
                        w.moved = false;
                    }
                });
                moved.push((fl.index, pw.pos, pw.size));
            }
        }
        if !moved.is_empty() {
            let mut s = shared();
            for (i, pos, size) in moved {
                let w = &mut s.doc["Windows"][i]["Window"];
                if w.is_object() {
                    w["Pos"] = json!([pos.0, pos.1]);
                    w["Size"] = json!([size.0, size.1]);
                }
            }
            s.engine_gen += 1;
            drop(s);
            wake_ui();
        }
    }

    fn frame(&mut self, dt: f32) {
        let mut f = crate::input::take_frame(self.inputs.deadband, self.inputs.trig_deadband, self.inputs.pad);
        if !self.inputs.keyboard {
            f.keys = [false; 256];
            f.mouse = [false; 8];
            f.events.clear();
        }
        crate::net::exchange(&mut f);
        if let Some(sim) = SIM.lock().unwrap().as_ref() {
            // testing aid: held inputs for --snapshot (CTRS_SIM="dik,dik,...;mouse,...;u,v")
            let mut parts = sim.split(';');
            for k in parts.next().unwrap_or("").split(',').filter_map(|k| u8::from_str_radix(k.trim().trim_start_matches("0x"), 16).ok()) {
                if !f.keys[k as usize] {
                    f.events.push(crate::input::Ev::Key(k, true));
                }
                f.keys[k as usize] = true;
            }
            for b in parts.next().unwrap_or("").split(',').filter_map(|b| b.trim().parse::<usize>().ok()) {
                f.mouse[b & 7] = true;
            }
            let uv: Vec<f32> = parts.next().unwrap_or("").split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if uv.len() == 2 {
                let (ax, ay, aw, ah) = self.mouse.area;
                f.cursor = (ax + (uv[0] * aw as f32) as i32, ay + (uv[1] * ah as f32) as i32);
            }
        }
        let theme = self.wins.iter().flat_map(|w| w.objs.iter()).find_map(|o| o.theme);
        self.behavior.update(&f, dt, &self.mouse, theme, &mut self.bus);
        if self.inputs.face {
            crate::osf::write_bus(&mut self.bus);
        }
        let (appear, disappear, kps_alpha) =
            (self.behavior.kps_appear, self.behavior.kps_disappear, self.behavior.kps_alpha);

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        for (wi, pw) in self.wins.iter_mut().enumerate() {
            if !pw.visible {
                continue;
            }
            let (sw, sh) = (pw.surf.width as f32, pw.surf.height as f32);
            pw.surf.begin(&self.gpu, [0.0; 4]);
            for o in &mut pw.objs {
                if let Some(b) = &mut o.bongo {
                    b.update(dt, &f, &self.behavior, &mut self.bus);
                    if o.visible {
                        b.draw(&self.gpu, &pw.surf, sw, sh, o.offset, o.scale, o.opacity * pw.opacity);
                    }
                    continue;
                }
                if let Some(b) = &mut o.bcm {
                    b.update(dt, &f, &self.behavior, &mut self.bus);
                    if o.visible {
                        b.draw(&self.gpu, &pw.surf, sw, sh, o.offset, o.scale, o.opacity * pw.opacity);
                    }
                    continue;
                }
                let Some(l) = &mut o.l2d else { continue };
                let mut op = o.opacity * pw.opacity;
                if o.kind == Kind::Kps {
                    if appear {
                        if let Some(g) = find_group(l, "Appear").cloned() {
                            l.start_motion(&g, 0);
                        }
                    }
                    if disappear {
                        if let Some(g) = find_group(l, "Disappear").cloned() {
                            l.start_motion(&g, 0);
                        }
                    }
                    op *= if o.has_disappear { if kps_alpha > 0.0 { 1.0 } else { 0.0 } } else { kps_alpha };
                }
                if o.kind == Kind::Character && l.look_at {
                    // look toward the mouse: offset from the window's upper middle (where the
                    // head usually is), normalised by half the virtual screen
                    let (_, _, vw, vh) = crate::input::virtual_screen();
                    let hx = pw.pos.0 as f32 + pw.size.0 as f32 * 0.5;
                    let hy = pw.pos.1 as f32 + pw.size.1 as f32 * 0.35;
                    let tx = (f.cursor.0 as f32 - hx) / (vw.max(2) as f32 * 0.5);
                    let ty = (hy - f.cursor.1 as f32) / (vh.max(2) as f32 * 0.5);
                    l.set_look_target(tx, ty);
                }
                l.update(dt, &self.bus);
                if o.visible && op > 0.0 {
                    let x = place(l, sw, sh, o.offset, o.scale, false);
                    l.draw(&self.gpu, &pw.surf, x, op, None);
                }
            }
            let fl = FLAGS.with(|f| f.borrow().get(&key(pw.hwnd)).cloned());
            let dragging = fl.as_ref().map(|f| f.drag != Drag::None).unwrap_or(false);
            if self.border && !self.locked {
                draw_border(&self.gpu, sw, sh);
            }
            // per-pixel click-through: transparent where nothing is drawn
            if !self.locked && !dragging {
                let lx = cursor.x - pw.pos.0;
                let ly = cursor.y - pw.pos.1;
                let inside = lx >= 0 && ly >= 0 && lx < pw.size.0 && ly < pw.size.1;
                if inside {
                    let solid = self.border || pw.surf.alpha_at(&self.gpu, lx, ly) > 8;
                    if solid == pw.transparent {
                        set_ex_flag(pw.hwnd, WS_EX_TRANSPARENT, !solid);
                        pw.transparent = !solid;
                    }
                }
            }
            crate::vcam::capture(&self.gpu, &mut pw.surf, wi);
            pw.surf.present(false);
        }
        let mut s = shared();
        s.kps = self.behavior.kps_value();
        if s.want_bus {
            let mut v: Vec<(String, f32)> = self.bus.iter().map(|(k, v)| (k.clone(), *v)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            s.bus = v;
        }
    }
}

fn draw_border(gpu: &Gpu, sw: f32, sh: f32) {
    let t = 2.0;
    let px = |x: f32, y: f32| Vtx { x: x / sw * 2.0 - 1.0, y: 1.0 - y / sh * 2.0, u: 0.0, v: 0.0 };
    let rect = |v: &mut Vec<Vtx>, x0: f32, y0: f32, x1: f32, y1: f32| {
        v.extend_from_slice(&[px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y0), px(x1, y1), px(x0, y1)]);
    };
    let mut v = Vec::new();
    rect(&mut v, 0.0, 0.0, sw, t);
    rect(&mut v, 0.0, sh - t, sw, sh);
    rect(&mut v, 0.0, 0.0, t, sh);
    rect(&mut v, sw - t, 0.0, sw, sh);
    // resize grip
    rect(&mut v, sw - 14.0, sh - 4.0, sw - 2.0, sh - 2.0);
    rect(&mut v, sw - 4.0, sh - 14.0, sw - 2.0, sh - 2.0);
    draw_solid(gpu, &v, [0.35, 0.65, 1.0, 0.9]);
    // a nearly invisible fill keeps the whole window grabbable while the border is on
    let mut f = Vec::new();
    rect(&mut f, t, t, sw - t, sh - t);
    draw_solid(gpu, &f, [0.0, 0.0, 0.0, 0.004]);
}

// ----------------------------------------------------------------- thread entry

/// Input hooks live on their own thread so a slow frame never delays system input.
fn spawn_input_thread() {
    std::thread::Builder::new()
        .name("input-hooks".into())
        .spawn(|| unsafe {
            crate::input::install_hooks();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            crate::input::remove_hooks();
        })
        .expect("input thread");
}

pub fn run() {
    if let Err(e) = run_inner() {
        log(format!("engine failed: {e:#}"));
        let mut s = shared();
        s.show_ui = true;
        drop(s);
        wake_ui();
    }
}

fn run_inner() -> Result<()> {
    register_class()?;
    spawn_input_thread();
    let mut eng = Engine::new()?;
    let tray = Tray::new().ok();
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }
    let mut last = Instant::now();
    let mut fps_acc = (0u32, Instant::now());
    loop {
        // pump window messages
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        eng.handle_cmds();
        let (gen, quit, doc) = {
            let s = shared();
            let doc = if s.gen != eng.gen { Some(s.doc.clone()) } else { None };
            (s.gen, s.quit, doc)
        };
        if quit {
            break;
        }
        if let Some(d) = doc {
            eng.gen = gen;
            eng.reconcile(&d);
        }
        eng.track_windows();
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().min(0.1);
        last = now;
        let t0 = Instant::now();
        eng.frame(dt);
        eng.last_frame_ms = t0.elapsed().as_secs_f32() * 1000.0;

        fps_acc.0 += 1;
        if fps_acc.1.elapsed() >= Duration::from_secs(1) {
            let fps = fps_acc.0 as f32 / fps_acc.1.elapsed().as_secs_f32();
            shared().fps = fps;
            if std::env::var_os("CTRS_TRACE").is_some() {
                eprintln!("fps {fps:.1} frame {:.2}ms", eng.last_frame_ms);
            }
            fps_acc = (0, Instant::now());
        }
        // frame pacing (lower rate while idle)
        let cfg = crate::config::get();
        let idle = crate::input::RAW
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.last_activity.elapsed().as_secs_f32()))
            .unwrap_or(0.0);
        let fps = if idle > cfg.idle_after { cfg.fps_idle } else { cfg.fps_limit }.clamp(5, 240);
        let target = Duration::from_secs_f64(1.0 / fps as f64);
        let spent = now.elapsed();
        if spent < target {
            let ms = (target - spent).as_millis() as u32;
            unsafe {
                MsgWaitForMultipleObjects(None, false, ms, QS_ALLINPUT);
            }
        }
    }
    drop(tray);
    crate::vcam::shutdown();
    eng.wins.clear();
    unsafe {
        windows::Win32::Media::timeEndPeriod(1);
    }
    Ok(())
}

// ----------------------------------------------------------------- snapshot (testing aid)

/// Render a preset offscreen-ish (a hidden window) for `frames` frames and
/// write window 0 to a PNG. Used to verify rendering without the UI.
pub fn snapshot(preset_path: &std::path::Path, out: &std::path::Path, frames: u32) -> Result<()> {
    register_class()?;
    *SIM.lock().unwrap() = std::env::var("CTRS_SIM").ok();
    let doc = preset::load(preset_path)?;
    let mut eng = Engine::new()?;
    eng.reconcile(&doc);
    if eng.wins.is_empty() {
        return Err(anyhow!("preset has no windows"));
    }
    for w in &eng.wins {
        for o in &w.objs {
            eprintln!("{:?} {} -> {:?}", o.kind, o.key, o.status);
        }
    }
    for _ in 0..frames {
        eng.frame(1.0 / 60.0);
    }
    if std::env::var_os("CTRS_TRACE").is_some() {
        for w in &mut eng.wins {
            for o in &mut w.objs {
                let l = match (o.kind, o.l2d.as_mut(), o.bongo.as_mut()) {
                    (Kind::Character, Some(l), _) => Some(l),
                    (_, _, Some(b)) => Some(&mut b.l2d),
                    _ => None,
                };
                if let Some(l) = l {
                    for id in ["ParamAngleX", "ParamAngleY", "ParamAngleZ", "ParamEyeBallX", "ParamEyeBallY", "ParamMouseX", "ParamMouseY"] {
                        if let Some(&i) = l.param_lookup.get(id) {
                            eprintln!("  model {id} = {:.2}", l.model.param_values()[i]);
                        }
                    }
                    eprintln!("  motions playing: {}", l.players.len());
                }
            }
        }
        let mut v: Vec<_> = eng.bus.iter().filter(|(k, _)| k.contains("Hand") || k.starts_with("CAT_Position")).collect();
        v.sort_by(|a, b| a.0.cmp(b.0));
        for (k, x) in v {
            eprintln!("  {k} = {x:.2}");
        }
    }
    // re-render without presenting so the back buffer is valid for readback
    let pw = &mut eng.wins[0];
    let (sw, sh) = (pw.surf.width as f32, pw.surf.height as f32);
    pw.surf.begin(&eng.gpu, [0.0; 4]);
    for o in &mut pw.objs {
        if let Some(b) = &mut o.bcm {
            b.draw(&eng.gpu, &pw.surf, sw, sh, o.offset, o.scale, o.opacity);
            continue;
        }
        if let Some(b) = &mut o.bongo {
            b.draw(&eng.gpu, &pw.surf, sw, sh, o.offset, o.scale, o.opacity);
            continue;
        }
        if let (Some(l), true) = (&mut o.l2d, o.visible) {
            let x = place(l, sw, sh, o.offset, o.scale, false);
            let op = if o.kind == Kind::Kps { 1.0 } else { o.opacity };
            l.draw(&eng.gpu, &pw.surf, x, op, None);
        }
    }
    let mut buf = Vec::new();
    pw.surf.read_back(&eng.gpu, &mut buf)?;
    // BGRA premultiplied -> RGBA straight, composited over a checkerboard for visibility
    let (w, h) = (pw.surf.width, pw.surf.height);
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let a = buf[i + 3] as f32 / 255.0;
            let bg = if ((x / 16) + (y / 16)) % 2 == 0 { 200.0 } else { 235.0 };
            let c = |v: u8| (v as f32 + bg * (1.0 - a)).min(255.0) as u8;
            img.put_pixel(x, y, image::Rgba([c(buf[i + 2]), c(buf[i + 1]), c(buf[i]), 255]));
        }
    }
    img.save(out)?;
    Ok(())
}
