//! PawDesk Camera: PawDesk's own virtual camera (Windows 11 virtual-camera API).
//!
//! * `pawdesk_cam.dll` (crate `cam/`, next to the exe) is a Media Foundation
//!   media source. It is registered once with `regsvr32` (admin, from the
//!   settings button) and loaded by the Windows camera frame server whenever an
//!   app opens "PawDesk Camera". It creates the shared frame buffer
//!   `Global\PawDeskCamera` (layout documented in cam/src/lib.rs).
//! * While enabled, PawDesk registers the camera for this session with
//!   `MFCreateVirtualCamera` and copies its first pet window into that buffer.

use crate::render::{Gpu, Surface};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Memory::*;

pub static ENABLED: AtomicBool = AtomicBool::new(false);

/// Must match cam/src/lib.rs.
pub const CLSID_PAWDESK_CAMERA: GUID = GUID::from_u128(0xb6f3a2c1_5d4e_4f7a_9c8b_1e2d3f4a5b6c);
const SHM_NAME: &str = "PawDeskCamera";
const SHM_HEADER: usize = 64;
const SHM_MAX_W: usize = 1920;
const SHM_MAX_H: usize = 1080;
const SHM_SIZE: usize = SHM_HEADER + SHM_MAX_W * SHM_MAX_H * 4;
const MAGIC: u32 = u32::from_le_bytes(*b"PDCM");

struct Writer {
    h: HANDLE,
    p: *mut u8,
    seq: u32,
    buf: Vec<u8>,
}
unsafe impl Send for Writer {}

struct State {
    writer: Option<Writer>,
    retry: u32,
    bg: Option<[u8; 3]>,
    status: String,
}

static STATE: Mutex<State> = Mutex::new(State { writer: None, retry: 0, bg: None, status: String::new() });

struct Cam(IMFVirtualCamera);
unsafe impl Send for Cam {}
static CAMERA: Mutex<Option<Cam>> = Mutex::new(None);

pub fn dll_path() -> PathBuf {
    crate::config::exe_dir().join("pawdesk_cam.dll")
}

fn clsid_string() -> String {
    format!("{{{:?}}}", CLSID_PAWDESK_CAMERA)
}

/// Whether the camera source DLL is registered for the frame server (HKLM).
pub fn installed() -> bool {
    use windows::Win32::System::Registry::*;
    let key = HSTRING::from(format!("Software\\Classes\\CLSID\\{}\\InprocServer32", clsid_string()));
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, PCWSTR::null(), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn status() -> String {
    STATE.lock().unwrap().status.clone()
}

fn set_status(s: impl Into<String>) {
    let s = s.into();
    crate::engine::log(format!("camera: {s}"));
    STATE.lock().unwrap().status = s;
}

/// Run regsvr32 elevated (Windows shows the UAC prompt) to (un)register the source.
pub fn install(uninstall: bool) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let dll = dll_path();
    if !dll.is_file() {
        set_status(format!("{} not found", dll.display()));
        return;
    }
    let args = format!("/s {}\"{}\"", if uninstall { "/u " } else { "" }, dll.display());
    unsafe {
        ShellExecuteW(None, &HSTRING::from("runas"), &HSTRING::from("regsvr32.exe"), &HSTRING::from(args), None, SW_HIDE);
    }
}

/// Register / remove the session virtual camera on a dedicated MTA thread.
fn camera_thread(on: bool) {
    let _ = std::thread::Builder::new()
        .name("vcam".into())
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
            let mut g = CAMERA.lock().unwrap();
            if let Some(c) = g.take() {
                let _ = c.0.Remove();
            }
            if !on {
                return;
            }
            if !installed() {
                set_status(if crate::config::zh() {
                    "摄像头组件未安装：请点“安装虚拟摄像头”"
                } else {
                    "camera component not installed: click \"Install camera\""
                });
                return;
            }
            let r = MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                &HSTRING::from("PawDesk Camera"),
                &HSTRING::from(clsid_string()),
                None,
            )
            .and_then(|c| c.Start(None::<&IMFAsyncCallback>).map(|_| c));
            match r {
                Ok(c) => {
                    *g = Some(Cam(c));
                    set_status(if crate::config::zh() { "运行中：PawDesk Camera" } else { "running: PawDesk Camera" });
                }
                Err(e) => set_status(format!("MFCreateVirtualCamera: {e}")),
            }
        });
}

pub fn set_enabled(on: bool) {
    let was = ENABLED.swap(on, Ordering::SeqCst);
    if was != on || on {
        camera_thread(on);
    }
    if !on {
        close_writer();
    }
}

/// Re-register after installing the component.
pub fn restart() {
    if ENABLED.load(Ordering::SeqCst) {
        camera_thread(true);
    }
}

pub fn set_background(bg: Option<[u8; 3]>) {
    STATE.lock().unwrap().bg = bg;
}

pub fn set_fps(_fps: u32) {}

pub fn retain(_count: usize) {}

fn close_writer() {
    if let Some(w) = STATE.lock().unwrap().writer.take() {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: w.p as *mut _ });
            let _ = CloseHandle(w.h);
        }
    }
}

pub fn shutdown() {
    ENABLED.store(false, Ordering::SeqCst);
    close_writer();
    if let Some(c) = CAMERA.lock().unwrap().take() {
        unsafe {
            let _ = c.0.Remove();
        }
    }
}

/// The camera source creates the buffer when an app opens the camera.
fn open_writer() -> Option<Writer> {
    for prefix in ["Global\\", "Local\\"] {
        unsafe {
            let name = HSTRING::from(format!("{prefix}{SHM_NAME}"));
            if let Ok(h) = OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &name) {
                let v = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, SHM_SIZE);
                if v.Value.is_null() {
                    let _ = CloseHandle(h);
                    continue;
                }
                return Some(Writer { h, p: v.Value as *mut u8, seq: 0, buf: Vec::new() });
            }
        }
    }
    None
}

unsafe fn w32(p: *mut u8, off: usize, v: u32) {
    std::ptr::write_volatile(p.add(off) as *mut u32, v);
}

fn now_100ns() -> u64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as u64
}

/// Feed window `index`'s back buffer (after drawing, before present); window 0 only.
pub fn capture(gpu: &Gpu, surf: &mut Surface, index: usize) {
    if index != 0 || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let mut st = STATE.lock().unwrap();
    if st.writer.is_none() {
        if st.retry > 0 {
            st.retry -= 1;
            return;
        }
        st.writer = open_writer();
        if st.writer.is_none() {
            st.retry = 60; // look again in about a second
            return;
        }
    }
    let bg = st.bg;
    let w = st.writer.as_mut().unwrap();
    let mut buf = std::mem::take(&mut w.buf);
    if surf.read_back(gpu, &mut buf).is_err() {
        w.buf = buf;
        return;
    }
    let (sw, sh) = (surf.width as usize, surf.height as usize);
    let mut step = 1;
    while sw / step > SHM_MAX_W || sh / step > SHM_MAX_H {
        step += 1;
    }
    let (fw, fh) = (sw / step, sh / step);
    unsafe {
        let p = w.p;
        w.seq = w.seq.wrapping_add(1) | 1; // odd: writing
        w32(p, 16, w.seq);
        std::sync::atomic::fence(Ordering::Release);
        w32(p, 0, MAGIC);
        w32(p, 4, 1);
        w32(p, 8, fw as u32);
        w32(p, 12, fh as u32);
        std::ptr::write_volatile(p.add(24) as *mut u64, now_100ns());
        let dst = std::slice::from_raw_parts_mut(p.add(SHM_HEADER), fw * fh * 4);
        for y in 0..fh {
            for x in 0..fw {
                let s = ((y * step) * sw + x * step) * 4;
                let d = (y * fw + x) * 4;
                let px = &buf[s..s + 4];
                match bg {
                    Some(c) => {
                        let ia = 255 - px[3] as u32;
                        dst[d] = (px[0] as u32 + c[2] as u32 * ia / 255).min(255) as u8;
                        dst[d + 1] = (px[1] as u32 + c[1] as u32 * ia / 255).min(255) as u8;
                        dst[d + 2] = (px[2] as u32 + c[0] as u32 * ia / 255).min(255) as u8;
                        dst[d + 3] = 255;
                    }
                    None => dst[d..d + 4].copy_from_slice(px),
                }
            }
        }
        std::sync::atomic::fence(Ordering::Release);
        w.seq = w.seq.wrapping_add(1); // even: complete
        w32(p, 16, w.seq);
    }
    w.buf = buf;
}

/// In-process test of `pawdesk_cam.dll` without installing it: load the DLL,
/// activate the media source, start it, pull one sample and save it as PNG.
/// Returns a description of the negotiated output.
pub fn probe(out: Option<&std::path::Path>, wait_frames: u32) -> anyhow::Result<String> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut core::ffi::c_void) -> windows::core::HRESULT;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let lib = LoadLibraryW(&HSTRING::from(dll_path().as_os_str()))?;
        let f = GetProcAddress(lib, windows::core::s!("DllGetClassObject")).ok_or_else(|| anyhow::anyhow!("no DllGetClassObject"))?;
        let get: GetClassObject = std::mem::transmute(f);
        let mut p = std::ptr::null_mut();
        get(&CLSID_PAWDESK_CAMERA, &IClassFactory::IID, &mut p).ok()?;
        let factory = IClassFactory::from_raw(p);
        let act: IMFActivate = factory.CreateInstance(None::<&windows::core::IUnknown>)?;
        let src: IMFMediaSource = act.ActivateObject()?;
        let pd = src.CreatePresentationDescriptor()?;
        src.Start(&pd, &GUID::zeroed(), &windows::core::PROPVARIANT::default())?;
        // the source announces its stream first
        let mut stream: Option<IMFMediaStream> = None;
        for _ in 0..4 {
            let ev = src.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
            if ev.GetType()? == MENewStream.0 as u32 {
                let v = ev.GetValue()?;
                stream = Some(windows::core::IUnknown::try_from(&v)?.cast()?);
            }
            if ev.GetType()? == MESourceStarted.0 as u32 {
                break;
            }
        }
        let stream = stream.ok_or_else(|| anyhow::anyhow!("no MENewStream event"))?;
        let mt = stream.GetStreamDescriptor()?.GetMediaTypeHandler()?.GetCurrentMediaType()?;
        let sub = mt.GetGUID(&MF_MT_SUBTYPE)?;
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
        let mut sample: Option<IMFSample> = None;
        for _ in 0..wait_frames.max(1) {
            stream.RequestSample(None::<&windows::core::IUnknown>)?;
            loop {
                let ev = stream.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                if ev.GetType()? == MEMediaSample.0 as u32 {
                    let v = ev.GetValue()?;
                    sample = Some(windows::core::IUnknown::try_from(&v)?.cast()?);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(33));
        }
        let sample = sample.ok_or_else(|| anyhow::anyhow!("no sample"))?;
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut data = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut data, None, Some(&mut len))?;
        let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
        buf.Unlock()?;
        let nv12 = sub == MFVideoFormat_NV12;
        if let Some(out) = out {
            let mut img = image::RgbImage::new(w as u32, h as u32);
            for y in 0..h {
                for x in 0..w {
                    let (r, g, b) = if nv12 {
                        let yy = bytes[y * w + x] as f32 - 16.0;
                        let i = w * h + (y / 2) * w + (x / 2) * 2;
                        let (u, v) = (bytes[i] as f32 - 128.0, bytes[i + 1] as f32 - 128.0);
                        (1.164 * yy + 1.596 * v, 1.164 * yy - 0.392 * u - 0.813 * v, 1.164 * yy + 2.017 * u)
                    } else {
                        let p = &bytes[(y * w + x) * 4..];
                        (p[2] as f32, p[1] as f32, p[0] as f32)
                    };
                    img.put_pixel(x as u32, y as u32, image::Rgb([r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8]));
                }
            }
            img.save(out)?;
        }
        let _ = src.Stop();
        let _ = src.Shutdown();
        Ok(format!("{}x{} {} sample, {} bytes", w, h, if nv12 { "NV12" } else { "RGB32" }, len))
    }
}
