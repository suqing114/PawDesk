//! PawDesk Camera — a Media Foundation media source for the Windows 11
//! virtual-camera framework (`MFCreateVirtualCamera`).
//!
//! The Windows camera frame server loads this DLL (registered by
//! `regsvr32`, HKLM) whenever an application opens "PawDesk Camera". It
//! creates the shared frame buffer `Global\PawDeskCamera` (falling back to
//! `Local\` when loaded in-process for testing); PawDesk writes its first
//! pet window into it, and every requested sample is scaled (letterboxed) to
//! 1280×720 and delivered as NV12 or RGB32.
//!
//! Shared buffer layout (little endian):
//! `+0 u32 magic 'PDCM'`, `+4 u32 version (1)`, `+8 u32 width`, `+12 u32 height`,
//! `+16 u32 seq` (odd while the writer copies), `+24 u64 write time (100 ns, QPC)`,
//! `+64` BGRA premultiplied pixels, at most 1920×1080.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Registry::*;
use windows_core::PROPVARIANT;

/// {B6F3A2C1-5D4E-4F7A-9C8B-1E2D3F4A5B6C}
pub const CLSID_PAWDESK_CAMERA: GUID = GUID::from_u128(0xb6f3a2c1_5d4e_4f7a_9c8b_1e2d3f4a5b6c);
pub const FRIENDLY_NAME: &str = "PawDesk Camera";

const OUT_W: u32 = 1280;
const OUT_H: u32 = 720;
const FPS: u32 = 30;
const FRAME_100NS: i64 = 10_000_000 / FPS as i64;

pub const SHM_NAME: &str = "PawDeskCamera";
pub const SHM_HEADER: usize = 64;
pub const SHM_MAX_W: usize = 1920;
pub const SHM_MAX_H: usize = 1080;
pub const SHM_SIZE: usize = SHM_HEADER + SHM_MAX_W * SHM_MAX_H * 4;
const MAGIC: u32 = u32::from_le_bytes(*b"PDCM");

static MODULE: AtomicIsize = AtomicIsize::new(0);

fn hr_win32(code: u32) -> HRESULT {
    HRESULT((code & 0xFFFF) as i32 | 0x8007_0000u32 as i32)
}

// ----------------------------------------------------------------- shared frame buffer

struct Shm {
    h: HANDLE,
    p: *mut u8,
}
unsafe impl Send for Shm {}

static SHM: Mutex<Option<Shm>> = Mutex::new(None);

fn open_shm() -> Option<*mut u8> {
    let mut g = SHM.lock().ok()?;
    if let Some(s) = g.as_ref() {
        return Some(s.p);
    }
    unsafe {
        // SYSTEM, LocalService (frame server), Administrators and interactive users (PawDesk)
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let sddl = w!("D:(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)(A;;GA;;;IU)");
        let have_sd = ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut sd, None).is_ok();
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: FALSE,
        };
        let mut handle = None;
        for prefix in ["Global\\", "Local\\"] {
            let name = HSTRING::from(format!("{prefix}{SHM_NAME}"));
            if let Ok(h) = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                if have_sd { Some(&sa) } else { None },
                PAGE_READWRITE,
                0,
                SHM_SIZE as u32,
                &name,
            ) {
                handle = Some(h);
                break;
            }
        }
        if have_sd {
            let _ = LocalFree(HLOCAL(sd.0));
        }
        let h = handle?;
        let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, SHM_SIZE);
        if v.Value.is_null() {
            let _ = CloseHandle(h);
            return None;
        }
        let p = v.Value as *mut u8;
        *g = Some(Shm { h, p });
        Some(p)
    }
}

unsafe fn rd32(p: *const u8, off: usize) -> u32 {
    std::ptr::read_volatile(p.add(off) as *const u32)
}

/// Copy the latest PawDesk frame (consistent snapshot); None when nobody is writing.
fn latest_frame(buf: &mut Vec<u8>) -> Option<(usize, usize)> {
    let p = open_shm()?;
    unsafe {
        if rd32(p, 0) != MAGIC {
            return None;
        }
        for _ in 0..3 {
            let s1 = rd32(p, 16);
            if s1 & 1 == 1 {
                std::thread::yield_now();
                continue;
            }
            let w = rd32(p, 8) as usize;
            let h = rd32(p, 12) as usize;
            if w == 0 || h == 0 || w > SHM_MAX_W || h > SHM_MAX_H {
                return None;
            }
            buf.resize(w * h * 4, 0);
            std::ptr::copy_nonoverlapping(p.add(SHM_HEADER), buf.as_mut_ptr(), w * h * 4);
            std::sync::atomic::fence(Ordering::Acquire);
            if rd32(p, 16) == s1 {
                return Some((w, h));
            }
        }
        None
    }
}

/// Letterbox `src` (BGRA, premultiplied) into an OUT_W×OUT_H BGRA canvas.
fn compose(src: Option<(&[u8], usize, usize)>, out: &mut Vec<u8>) {
    let (ow, oh) = (OUT_W as usize, OUT_H as usize);
    out.resize(ow * oh * 4, 0);
    // background: black; with no input a dark grey placeholder
    let bg = if src.is_some() { [0u8, 0, 0, 255] } else { [40u8, 36, 34, 255] };
    for px in out.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }
    let Some((s, sw, sh)) = src else { return };
    let scale = (ow as f32 / sw as f32).min(oh as f32 / sh as f32);
    let (dw, dh) = (((sw as f32 * scale) as usize).max(1), ((sh as f32 * scale) as usize).max(1));
    let (ox, oy) = ((ow - dw.min(ow)) / 2, (oh - dh.min(oh)) / 2);
    for y in 0..dh.min(oh) {
        let sy = (y * sh / dh).min(sh - 1);
        let srow = &s[sy * sw * 4..(sy + 1) * sw * 4];
        let drow = &mut out[((oy + y) * ow + ox) * 4..((oy + y) * ow + ox + dw.min(ow)) * 4];
        for x in 0..dw.min(ow) {
            let sx = (x * sw / dw).min(sw - 1);
            let sp = &srow[sx * 4..sx * 4 + 4];
            // premultiplied over black = the colour channels as they are
            drow[x * 4] = sp[0];
            drow[x * 4 + 1] = sp[1];
            drow[x * 4 + 2] = sp[2];
            drow[x * 4 + 3] = 255;
        }
    }
}

/// BGRA → NV12 (BT.601, limited range).
fn to_nv12(bgra: &[u8], w: usize, h: usize, out: &mut [u8]) {
    let (yplane, uv) = out.split_at_mut(w * h);
    for y in 0..h {
        for x in 0..w {
            let p = &bgra[(y * w + x) * 4..];
            let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
            yplane[y * w + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
        }
    }
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = &bgra[((y + dy).min(h - 1) * w + (x + dx).min(w - 1)) * 4..];
                b += p[0] as i32;
                g += p[1] as i32;
                r += p[2] as i32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let i = (y / 2) * w + x;
            uv[i] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[i + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

// ----------------------------------------------------------------- media types

unsafe fn video_type(subtype: &GUID) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((OUT_W as u64) << 32) | OUT_H as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    let stride = if *subtype == MFVideoFormat_NV12 { OUT_W } else { OUT_W * 4 };
    t.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)?;
    let size = if *subtype == MFVideoFormat_NV12 { OUT_W * OUT_H * 3 / 2 } else { OUT_W * OUT_H * 4 };
    t.SetUINT32(&MF_MT_SAMPLE_SIZE, size)?;
    Ok(t)
}

unsafe fn stream_attributes(a: &IMFAttributes) -> Result<()> {
    a.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
    a.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
    a.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
    a.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
    Ok(())
}

fn new_attributes(n: u32) -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n)? };
    a.ok_or_else(|| Error::from(E_FAIL))
}

// ----------------------------------------------------------------- event generator helper

macro_rules! event_generator {
    ($t:ident) => {
        impl IMFMediaEventGenerator_Impl for $t {
            fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
                unsafe { self.queue.GetEvent(flags.0 as u32) }
            }
            fn BeginGetEvent(&self, cb: Option<&IMFAsyncCallback>, state: Option<&IUnknown>) -> Result<()> {
                unsafe { self.queue.BeginGetEvent(cb, state) }
            }
            fn EndGetEvent(&self, result: Option<&IMFAsyncResult>) -> Result<IMFMediaEvent> {
                unsafe { self.queue.EndGetEvent(result) }
            }
            fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, value: *const PROPVARIANT) -> Result<()> {
                unsafe { self.queue.QueueEventParamVar(met, ext, hr, value) }
            }
        }
    };
}

macro_rules! no_ks_control {
    ($t:ident) => {
        impl IKsControl_Impl for $t {
            fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                Err(hr_win32(ERROR_SET_NOT_FOUND.0).into())
            }
            fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                Err(hr_win32(ERROR_SET_NOT_FOUND.0).into())
            }
            fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                Err(hr_win32(ERROR_SET_NOT_FOUND.0).into())
            }
        }
    };
}

// ----------------------------------------------------------------- stream

#[implement(IMFMediaStream2, IKsControl)]
struct Stream {
    queue: IMFMediaEventQueue,
    sd: IMFStreamDescriptor,
    source: Mutex<Option<IMFMediaSource>>,
    state: Mutex<MF_STREAM_STATE>,
    running: AtomicBool,
    scratch: Mutex<(Vec<u8>, Vec<u8>)>,
}

event_generator!(Stream_Impl);
no_ks_control!(Stream_Impl);

impl Stream {
    fn start(&self, time: i64) -> Result<()> {
        self.running.store(true, Ordering::SeqCst);
        *self.state.lock().unwrap() = MF_STREAM_STATE_RUNNING;
        let pv = PROPVARIANT::from(time);
        unsafe { self.queue.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, &pv) }
    }
    fn stop(&self) -> Result<()> {
        self.running.store(false, Ordering::SeqCst);
        *self.state.lock().unwrap() = MF_STREAM_STATE_STOPPED;
        unsafe { self.queue.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null()) }
    }
    fn shutdown(&self) {
        self.running.store(false, Ordering::SeqCst);
        unsafe {
            let _ = self.queue.Shutdown();
        }
        *self.source.lock().unwrap() = None;
    }

    unsafe fn make_sample(&self) -> Result<IMFSample> {
        let mt = self.sd.GetMediaTypeHandler()?.GetCurrentMediaType()?;
        let sub = mt.GetGUID(&MF_MT_SUBTYPE)?;
        let nv12 = sub == MFVideoFormat_NV12;
        let (w, h) = (OUT_W as usize, OUT_H as usize);
        let size = if nv12 { w * h * 3 / 2 } else { w * h * 4 };
        let mut sc = self.scratch.lock().unwrap();
        let (src, canvas) = &mut *sc;
        let got = latest_frame(src);
        compose(got.map(|(sw, sh)| (&src[..], sw, sh)), canvas);
        let buf = MFCreateMemoryBuffer(size as u32)?;
        let mut p: *mut u8 = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        let dst = std::slice::from_raw_parts_mut(p, size);
        if nv12 {
            to_nv12(canvas, w, h, dst);
        } else {
            dst.copy_from_slice(&canvas[..size]);
        }
        buf.Unlock()?;
        buf.SetCurrentLength(size as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(MFGetSystemTime())?;
        s.SetSampleDuration(FRAME_100NS)?;
        Ok(s)
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.source.lock().unwrap().clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.sd.clone())
    }
    fn RequestSample(&self, token: Option<&IUnknown>) -> Result<()> {
        if !self.running.load(Ordering::SeqCst) {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        unsafe {
            let s = self.make_sample()?;
            if let Some(t) = token {
                s.SetUnknown(&MFSampleExtension_Token, t)?;
            }
            self.queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &s)
        }
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        match value {
            MF_STREAM_STATE_RUNNING => self.start(unsafe { MFGetSystemTime() }),
            MF_STREAM_STATE_STOPPED | MF_STREAM_STATE_PAUSED => self.stop(),
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        Ok(*self.state.lock().unwrap())
    }
}

// ----------------------------------------------------------------- source

struct SourceState {
    shutdown: bool,
    announced: bool,
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct Source {
    queue: IMFMediaEventQueue,
    attrs: IMFAttributes,
    stream_attrs: IMFAttributes,
    pd: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
    st: Mutex<SourceState>,
}

event_generator!(Source_Impl);
no_ks_control!(Source_Impl);

fn new_source() -> Result<IMFMediaSource> {
    unsafe {
        let types: Vec<Option<IMFMediaType>> =
            vec![Some(video_type(&MFVideoFormat_NV12)?), Some(video_type(&MFVideoFormat_RGB32)?)];
        let sd = MFCreateStreamDescriptor(0, &types)?;
        stream_attributes(&sd.cast::<IMFAttributes>()?)?;
        sd.GetMediaTypeHandler()?.SetCurrentMediaType(types[0].as_ref().unwrap())?;
        let pd = MFCreatePresentationDescriptor(Some(&[Some(sd.clone())]))?;
        pd.SelectStream(0)?;
        let stream_attrs = new_attributes(4)?;
        stream_attributes(&stream_attrs)?;
        let stream = ComObject::new(Stream {
            queue: MFCreateEventQueue()?,
            sd,
            source: Mutex::new(None),
            state: Mutex::new(MF_STREAM_STATE_STOPPED),
            running: AtomicBool::new(false),
            scratch: Mutex::new((Vec::new(), Vec::new())),
        });
        let src = ComObject::new(Source {
            queue: MFCreateEventQueue()?,
            attrs: new_attributes(2)?,
            stream_attrs,
            pd,
            stream: stream.clone(),
            st: Mutex::new(SourceState { shutdown: false, announced: false }),
        });
        let iface: IMFMediaSource = src.to_interface::<IMFMediaSourceEx>().cast()?;
        *stream.source.lock().unwrap() = Some(iface.clone());
        Ok(iface)
    }
}

impl Source_Impl {
    fn check(&self) -> Result<()> {
        if self.st.lock().unwrap().shutdown {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.check()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }
    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        self.check()?;
        unsafe { self.pd.Clone() }
    }
    fn Start(&self, pd: Option<&IMFPresentationDescriptor>, _fmt: *const GUID, _start: *const PROPVARIANT) -> Result<()> {
        self.check()?;
        // adopt the media type the client selected
        if let Some(pd) = pd {
            unsafe {
                let mut sel = BOOL(0);
                let mut sd = None;
                if pd.GetStreamDescriptorByIndex(0, &mut sel, &mut sd).is_ok() {
                    if let Some(sd) = sd {
                        if let Ok(mt) = sd.GetMediaTypeHandler().and_then(|h| h.GetCurrentMediaType()) {
                            let _ = self.stream.sd.GetMediaTypeHandler().and_then(|h| h.SetCurrentMediaType(&mt));
                        }
                    }
                }
            }
        }
        let time = unsafe { MFGetSystemTime() };
        let stream_if: IMFMediaStream = self.stream.to_interface::<IMFMediaStream2>().cast()?;
        let announced = std::mem::replace(&mut self.st.lock().unwrap().announced, true);
        unsafe {
            let met = if announced { MEUpdatedStream } else { MENewStream };
            self.queue.QueueEventParamUnk(met.0 as u32, &GUID::zeroed(), S_OK, &stream_if)?;
            let pv = PROPVARIANT::from(time);
            self.queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, &pv)?;
        }
        self.stream.start(time)
    }
    fn Stop(&self) -> Result<()> {
        self.check()?;
        self.stream.stop()?;
        unsafe { self.queue.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null()) }
    }
    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }
    fn Shutdown(&self) -> Result<()> {
        let mut st = self.st.lock().unwrap();
        if st.shutdown {
            return Ok(());
        }
        st.shutdown = true;
        drop(st);
        self.stream.shutdown();
        unsafe { self.queue.Shutdown() }
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.check()?;
        Ok(self.attrs.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        self.check()?;
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(self.stream_attrs.clone())
    }
    fn SetD3DManager(&self, _: Option<&IUnknown>) -> Result<()> {
        Ok(()) // samples are system-memory buffers
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _: *const GUID, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

// ----------------------------------------------------------------- activator

#[implement(IMFActivate)]
struct Activator {
    attrs: IMFAttributes,
    source: Mutex<Option<IMFMediaSource>>,
}

impl IMFActivate_Impl for Activator_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        let mut g = self.source.lock().unwrap();
        if g.is_none() {
            *g = Some(new_source()?);
        }
        unsafe { g.as_ref().unwrap().query(riid, ppv).ok() }
    }
    fn ShutdownObject(&self) -> Result<()> {
        if let Some(s) = self.source.lock().unwrap().take() {
            unsafe {
                let _ = s.Shutdown();
            }
        }
        Ok(())
    }
    fn DetachObject(&self) -> Result<()> {
        *self.source.lock().unwrap() = None;
        Ok(())
    }
}

/// IMFAttributes of the activator: forwarded to a real attribute store.
impl IMFAttributes_Impl for Activator_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.GetItem(k, if v.is_null() { None } else { Some(v) }) }
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.attrs.GetItemType(k) }
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.attrs.CompareItem(k, v) }
    }
    fn Compare(&self, theirs: Option<&IMFAttributes>, m: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        unsafe { self.attrs.Compare(theirs, m) }
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetUINT32(k) }
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        unsafe { self.attrs.GetUINT64(k) }
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        unsafe { self.attrs.GetDouble(k) }
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        unsafe { self.attrs.GetGUID(k) }
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetStringLength(k) }
    }
    fn GetString(&self, k: *const GUID, buf: PWSTR, cch: u32, len: *mut u32) -> Result<()> {
        unsafe {
            let s = std::slice::from_raw_parts_mut(buf.0, cch as usize);
            self.attrs.GetString(k, s, if len.is_null() { None } else { Some(len) })
        }
    }
    fn GetAllocatedString(&self, k: *const GUID, pp: *mut PWSTR, len: *mut u32) -> Result<()> {
        unsafe { self.attrs.GetAllocatedString(k, pp, len) }
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetBlobSize(k) }
    }
    fn GetBlob(&self, k: *const GUID, buf: *mut u8, cb: u32, size: *mut u32) -> Result<()> {
        unsafe {
            let s = std::slice::from_raw_parts_mut(buf, cb as usize);
            self.attrs.GetBlob(k, s, if size.is_null() { None } else { Some(size) })
        }
    }
    fn GetAllocatedBlob(&self, k: *const GUID, pp: *mut *mut u8, size: *mut u32) -> Result<()> {
        unsafe { self.attrs.GetAllocatedBlob(k, pp, size) }
    }
    fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        unsafe { (Interface::vtable(&self.attrs).GetUnknown)(Interface::as_raw(&self.attrs), k, riid, ppv).ok() }
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.SetItem(k, v) }
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        unsafe { self.attrs.DeleteItem(k) }
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.attrs.DeleteAllItems() }
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        unsafe { self.attrs.SetUINT32(k, v) }
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        unsafe { self.attrs.SetUINT64(k, v) }
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        unsafe { self.attrs.SetDouble(k, v) }
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        unsafe { self.attrs.SetGUID(k, v) }
    }
    fn SetString(&self, k: *const GUID, v: &PCWSTR) -> Result<()> {
        unsafe { self.attrs.SetString(k, *v) }
    }
    fn SetBlob(&self, k: *const GUID, buf: *const u8, cb: u32) -> Result<()> {
        unsafe { self.attrs.SetBlob(k, std::slice::from_raw_parts(buf, cb as usize)) }
    }
    fn SetUnknown(&self, k: *const GUID, u: Option<&IUnknown>) -> Result<()> {
        unsafe { self.attrs.SetUnknown(k, u) }
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { self.attrs.LockStore() }
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.attrs.UnlockStore() }
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.attrs.GetCount() }
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.GetItemByIndex(i, k, if v.is_null() { None } else { Some(v) }) }
    }
    fn CopyAllItems(&self, dest: Option<&IMFAttributes>) -> Result<()> {
        unsafe { self.attrs.CopyAllItems(dest) }
    }
}

// ----------------------------------------------------------------- class factory + exports

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Option<&IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let a: IMFActivate = Activator { attrs: new_attributes(2)?, source: Mutex::new(None) }.into();
        unsafe { a.query(riid, ppv).ok() }
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

#[no_mangle]
extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _: *mut c_void) -> BOOL {
    if reason == 1 {
        MODULE.store(hinst.0 as isize, Ordering::SeqCst);
    }
    TRUE
}

#[no_mangle]
unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if *clsid != CLSID_PAWDESK_CAMERA {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let f: IClassFactory = Factory.into();
    f.query(riid, ppv)
}

#[no_mangle]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

fn module_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(HMODULE(MODULE.load(Ordering::SeqCst) as *mut c_void), &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

fn clsid_key() -> String {
    format!("Software\\Classes\\CLSID\\{{{:?}}}", CLSID_PAWDESK_CAMERA)
}

unsafe fn set_sz(root: HKEY, key: &str, name: Option<&str>, value: &str) -> Result<()> {
    let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let name_h = name.map(HSTRING::from);
    RegSetKeyValueW(
        root,
        &HSTRING::from(key),
        name_h.as_ref().map(|h| PCWSTR(h.as_ptr())).unwrap_or(PCWSTR::null()),
        REG_SZ.0,
        Some(v.as_ptr() as *const c_void),
        (v.len() * 2) as u32,
    )
    .ok()
}

/// regsvr32: register for all users (HKLM) so the camera frame server can load it.
#[no_mangle]
unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    let key = clsid_key();
    let r = (|| -> Result<()> {
        set_sz(HKEY_LOCAL_MACHINE, &key, None, FRIENDLY_NAME)?;
        set_sz(HKEY_LOCAL_MACHINE, &format!("{key}\\InprocServer32"), None, &module_path())?;
        set_sz(HKEY_LOCAL_MACHINE, &format!("{key}\\InprocServer32"), Some("ThreadingModel"), "Both")?;
        Ok(())
    })();
    match r {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[no_mangle]
unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    let r = RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(clsid_key()));
    if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
        S_OK
    } else {
        r.to_hresult()
    }
}
