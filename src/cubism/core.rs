//! Runtime binding to a Live2D Cubism Core library (Live2DCubismCore.dll).
//!
//! The Core is not shipped with this program. It is loaded at runtime from a
//! copy already on the machine (VTube Studio, a Cubism SDK download, or a path
//! given in the config), so the user's own licensed copy is used.

use anyhow::{anyhow, bail, Context, Result};
use libloading::Library;
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const MOC_ALIGN: usize = 64;
pub const MODEL_ALIGN: usize = 16;

// csmFlags
pub const BLEND_ADDITIVE: u8 = 1 << 0;
pub const BLEND_MULTIPLICATIVE: u8 = 1 << 1;
pub const IS_DOUBLE_SIDED: u8 = 1 << 2;
pub const IS_INVERTED_MASK: u8 = 1 << 3;
// dynamic flags
pub const DYN_IS_VISIBLE: u8 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Vec4 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

type PMoc = *mut c_void;
type PModel = *mut c_void;

#[allow(non_snake_case)]
pub struct CoreApi {
    _lib: Library,
    pub csmGetVersion: unsafe extern "C" fn() -> u32,
    pub csmGetLatestMocVersion: unsafe extern "C" fn() -> u32,
    pub csmGetMocVersion: unsafe extern "C" fn(*const c_void, u32) -> u32,
    pub csmHasMocConsistency: Option<unsafe extern "C" fn(*mut c_void, u32) -> i32>,
    pub csmReviveMocInPlace: unsafe extern "C" fn(*mut c_void, u32) -> PMoc,
    pub csmGetSizeofModel: unsafe extern "C" fn(PMoc) -> u32,
    pub csmInitializeModelInPlace: unsafe extern "C" fn(PMoc, *mut c_void, u32) -> PModel,
    pub csmUpdateModel: unsafe extern "C" fn(PModel),
    pub csmReadCanvasInfo: unsafe extern "C" fn(PModel, *mut Vec2, *mut Vec2, *mut f32),
    pub csmGetParameterCount: unsafe extern "C" fn(PModel) -> i32,
    pub csmGetParameterIds: unsafe extern "C" fn(PModel) -> *const *const c_char,
    pub csmGetParameterMinimumValues: unsafe extern "C" fn(PModel) -> *const f32,
    pub csmGetParameterMaximumValues: unsafe extern "C" fn(PModel) -> *const f32,
    pub csmGetParameterDefaultValues: unsafe extern "C" fn(PModel) -> *const f32,
    pub csmGetParameterValues: unsafe extern "C" fn(PModel) -> *mut f32,
    pub csmGetPartCount: unsafe extern "C" fn(PModel) -> i32,
    pub csmGetPartIds: unsafe extern "C" fn(PModel) -> *const *const c_char,
    pub csmGetPartOpacities: unsafe extern "C" fn(PModel) -> *mut f32,
    pub csmGetPartParentPartIndices: unsafe extern "C" fn(PModel) -> *const i32,
    pub csmGetDrawableCount: unsafe extern "C" fn(PModel) -> i32,
    pub csmGetDrawableIds: unsafe extern "C" fn(PModel) -> *const *const c_char,
    pub csmGetDrawableConstantFlags: unsafe extern "C" fn(PModel) -> *const u8,
    pub csmGetDrawableDynamicFlags: unsafe extern "C" fn(PModel) -> *const u8,
    pub csmGetDrawableTextureIndices: unsafe extern "C" fn(PModel) -> *const i32,
    pub csmGetDrawableDrawOrders: unsafe extern "C" fn(PModel) -> *const i32,
    /// Core ≤ 5: drawable render orders. Core 6 replaced it with csmGetRenderOrders
    /// (drawables first, then offscreens, one combined order).
    pub csmGetDrawableRenderOrders: Option<unsafe extern "C" fn(PModel) -> *const i32>,
    pub csmGetRenderOrders: Option<unsafe extern "C" fn(PModel) -> *const i32>,
    /// Core 6 (Cubism 5.3): color blend in the low byte, alpha blend in the next byte.
    pub csmGetDrawableBlendModes: Option<unsafe extern "C" fn(PModel) -> *const i32>,
    pub csmGetDrawableParentPartIndices: Option<unsafe extern "C" fn(PModel) -> *const i32>,
    pub csmGetOffscreenCount: Option<unsafe extern "C" fn(PModel) -> i32>,
    pub csmGetOffscreenOpacities: Option<unsafe extern "C" fn(PModel) -> *const f32>,
    pub csmGetPartOffscreenIndices: Option<unsafe extern "C" fn(PModel) -> *const i32>,
    pub csmGetDrawableOpacities: unsafe extern "C" fn(PModel) -> *const f32,
    pub csmGetDrawableMaskCounts: unsafe extern "C" fn(PModel) -> *const i32,
    pub csmGetDrawableMasks: unsafe extern "C" fn(PModel) -> *const *const i32,
    pub csmGetDrawableVertexCounts: unsafe extern "C" fn(PModel) -> *const i32,
    pub csmGetDrawableVertexPositions: unsafe extern "C" fn(PModel) -> *const *const Vec2,
    pub csmGetDrawableVertexUvs: unsafe extern "C" fn(PModel) -> *const *const Vec2,
    pub csmGetDrawableIndexCounts: unsafe extern "C" fn(PModel) -> *const i32,
    pub csmGetDrawableIndices: unsafe extern "C" fn(PModel) -> *const *const u16,
    pub csmGetDrawableMultiplyColors: Option<unsafe extern "C" fn(PModel) -> *const Vec4>,
    pub csmGetDrawableScreenColors: Option<unsafe extern "C" fn(PModel) -> *const Vec4>,
    pub csmResetDrawableDynamicFlags: unsafe extern "C" fn(PModel),
}

static CORE: OnceLock<Result<CoreApi, String>> = OnceLock::new();
static CORE_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn loaded_from() -> Option<PathBuf> {
    CORE_PATH.get().cloned()
}

/// Candidate locations for an existing Cubism Core on this machine.
pub fn candidate_paths(extra: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = extra {
        v.push(p.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.join("Live2DCubismCore.dll"));
            v.push(d.join("live2dcubismcore.dll"));
        }
    }
    if let Ok(p) = std::env::var("CUBISM_CORE_DLL") {
        v.push(PathBuf::from(p));
    }
    // PawDesk's data folder (a place users can drop a newer Core without admin rights)
    v.push(crate::config::data_dir().join("Live2DCubismCore.dll"));
    // Steam libraries: VTube Studio ships an x86_64 Core.
    for lib in crate::steam::library_folders() {
        v.push(lib.join(
            "steamapps/common/VTube Studio/VTube Studio_Data/Plugins/x86_64/Live2DCubismCore.dll",
        ));
    }
    v
}

pub fn init(extra: Option<&Path>) -> Result<&'static CoreApi> {
    let r = CORE.get_or_init(|| {
        let mut errs = Vec::new();
        // load every candidate and keep the one that reads the newest moc3 files
        // (an explicitly configured DLL wins ties because it comes first)
        let mut best: Option<(u32, u32, CoreApi, PathBuf)> = None;
        for p in candidate_paths(extra) {
            if !p.is_file() || best.as_ref().map(|b| b.3 == p).unwrap_or(false) {
                continue;
            }
            match unsafe { CoreApi::load(&p) } {
                Ok(api) => {
                    let (v, moc) = unsafe { ((api.csmGetVersion)(), (api.csmGetLatestMocVersion)()) };
                    if best.as_ref().map(|b| moc > b.1 || (moc == b.1 && v > b.0)).unwrap_or(true) {
                        best = Some((v, moc, api, p.clone()));
                    }
                }
                Err(e) => {
                    eprintln!("[core] skipped {}: {e:#}", p.display());
                    errs.push(format!("{}: {e:#}", p.display()))
                }
            }
        }
        if let Some((v, moc, api, p)) = best {
            eprintln!(
                "[core] Live2D Cubism Core {}.{}.{} (moc3 up to v{moc}) from {}",
                v >> 24,
                (v >> 16) & 0xff,
                v & 0xffff,
                p.display()
            );
            let _ = CORE_PATH.set(p);
            return Ok(api);
        }
        Err(format!(
            "no usable Live2DCubismCore.dll (x64) found. Put one next to the exe or set \
             core_dll in pawdesk.json. Tried: {:?}",
            errs
        ))
    });
    r.as_ref().map_err(|e| anyhow!("{e}"))
}

impl CoreApi {
    unsafe fn load(p: &Path) -> Result<Self> {
        let lib = Library::new(p).with_context(|| format!("load {}", p.display()))?;
        macro_rules! req {
            ($n:literal) => {
                *lib.get(concat!($n, "\0").as_bytes())
                    .with_context(|| format!("missing export {}", $n))?
            };
        }
        macro_rules! opt {
            ($n:literal) => {
                lib.get(concat!($n, "\0").as_bytes()).ok().map(|s| *s)
            };
        }
        if lib.get::<unsafe extern "C" fn()>(b"csmGetDrawableRenderOrders\0").is_err()
            && lib.get::<unsafe extern "C" fn()>(b"csmGetRenderOrders\0").is_err()
        {
            anyhow::bail!("neither csmGetDrawableRenderOrders nor csmGetRenderOrders is exported");
        }
        Ok(Self {
            csmGetVersion: req!("csmGetVersion"),
            csmGetLatestMocVersion: req!("csmGetLatestMocVersion"),
            csmGetMocVersion: req!("csmGetMocVersion"),
            csmHasMocConsistency: opt!("csmHasMocConsistency"),
            csmReviveMocInPlace: req!("csmReviveMocInPlace"),
            csmGetSizeofModel: req!("csmGetSizeofModel"),
            csmInitializeModelInPlace: req!("csmInitializeModelInPlace"),
            csmUpdateModel: req!("csmUpdateModel"),
            csmReadCanvasInfo: req!("csmReadCanvasInfo"),
            csmGetParameterCount: req!("csmGetParameterCount"),
            csmGetParameterIds: req!("csmGetParameterIds"),
            csmGetParameterMinimumValues: req!("csmGetParameterMinimumValues"),
            csmGetParameterMaximumValues: req!("csmGetParameterMaximumValues"),
            csmGetParameterDefaultValues: req!("csmGetParameterDefaultValues"),
            csmGetParameterValues: req!("csmGetParameterValues"),
            csmGetPartCount: req!("csmGetPartCount"),
            csmGetPartIds: req!("csmGetPartIds"),
            csmGetPartOpacities: req!("csmGetPartOpacities"),
            csmGetPartParentPartIndices: req!("csmGetPartParentPartIndices"),
            csmGetDrawableCount: req!("csmGetDrawableCount"),
            csmGetDrawableIds: req!("csmGetDrawableIds"),
            csmGetDrawableConstantFlags: req!("csmGetDrawableConstantFlags"),
            csmGetDrawableDynamicFlags: req!("csmGetDrawableDynamicFlags"),
            csmGetDrawableTextureIndices: req!("csmGetDrawableTextureIndices"),
            csmGetDrawableDrawOrders: req!("csmGetDrawableDrawOrders"),
            csmGetDrawableRenderOrders: opt!("csmGetDrawableRenderOrders"),
            csmGetRenderOrders: opt!("csmGetRenderOrders"),
            csmGetDrawableBlendModes: opt!("csmGetDrawableBlendModes"),
            csmGetDrawableParentPartIndices: opt!("csmGetDrawableParentPartIndices"),
            csmGetOffscreenCount: opt!("csmGetOffscreenCount"),
            csmGetOffscreenOpacities: opt!("csmGetOffscreenOpacities"),
            csmGetPartOffscreenIndices: opt!("csmGetPartOffscreenIndices"),
            csmGetDrawableOpacities: req!("csmGetDrawableOpacities"),
            csmGetDrawableMaskCounts: req!("csmGetDrawableMaskCounts"),
            csmGetDrawableMasks: req!("csmGetDrawableMasks"),
            csmGetDrawableVertexCounts: req!("csmGetDrawableVertexCounts"),
            csmGetDrawableVertexPositions: req!("csmGetDrawableVertexPositions"),
            csmGetDrawableVertexUvs: req!("csmGetDrawableVertexUvs"),
            csmGetDrawableIndexCounts: req!("csmGetDrawableIndexCounts"),
            csmGetDrawableIndices: req!("csmGetDrawableIndices"),
            csmGetDrawableMultiplyColors: opt!("csmGetDrawableMultiplyColors"),
            csmGetDrawableScreenColors: opt!("csmGetDrawableScreenColors"),
            csmResetDrawableDynamicFlags: req!("csmResetDrawableDynamicFlags"),
            _lib: lib,
        })
    }
}

/// Over-aligned owned byte buffer (Core requires 64-byte moc / 16-byte model alignment).
struct AlignedBuf {
    ptr: *mut u8,
    layout: std::alloc::Layout,
}
impl AlignedBuf {
    fn new(size: usize, align: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(size.max(1), align).unwrap();
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!ptr.is_null());
        Self { ptr, layout }
    }
}
impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

pub struct Drawable {
    pub id: String,
    /// Core constant flags; with Core 6 the blend bits are derived from the blend mode
    pub constant_flags: u8,
    pub parent_part: i32,
    pub texture: usize,
    pub masks: Vec<usize>,
    pub indices: Vec<u16>,
    pub vertex_count: usize,
}

/// A revived moc + an instantiated model with cached static data.
pub struct Model {
    api: &'static CoreApi,
    _moc_buf: AlignedBuf,
    _model_buf: AlignedBuf,
    model: PModel,
    pub param_ids: Vec<String>,
    pub param_min: Vec<f32>,
    pub param_max: Vec<f32>,
    pub param_default: Vec<f32>,
    pub part_ids: Vec<String>,
    pub part_parents: Vec<i32>,
    pub drawables: Vec<Drawable>,
    pub canvas_size: Vec2,
    pub canvas_origin: Vec2,
    pub pixels_per_unit: f32,
}

unsafe impl Send for Model {}

unsafe fn ids(p: *const *const c_char, n: usize) -> Vec<String> {
    (0..n)
        .map(|i| CStr::from_ptr(*p.add(i)).to_string_lossy().into_owned())
        .collect()
}

impl Model {
    pub fn from_moc(api: &'static CoreApi, moc: &[u8]) -> Result<Self> {
        unsafe {
            let moc_buf = AlignedBuf::new(moc.len(), MOC_ALIGN);
            std::ptr::copy_nonoverlapping(moc.as_ptr(), moc_buf.ptr, moc.len());
            let ver = (api.csmGetMocVersion)(moc_buf.ptr as _, moc.len() as u32);
            let latest = (api.csmGetLatestMocVersion)();
            if ver == 0 || ver > latest {
                // the file header carries the version even when this Core cannot parse it
                let file_ver = if moc.len() > 4 && &moc[..4] == b"MOC3" { moc[4] as u32 } else { ver };
                let editor = match file_ver {
                    1 => "3.0",
                    2 => "3.3",
                    3 => "4.0",
                    4 => "4.2",
                    5 => "5.0",
                    6 => "5.3",
                    _ => "a newer version",
                };
                let path = loaded_from().map(|p| p.display().to_string()).unwrap_or_default();
                bail!(
                    "this model was made with Live2D Cubism {editor} (moc3 v{file_ver}); the Live2D Cubism Core in use \
                     ({path}) reads up to moc3 v{latest}. Put a newer x64 Live2DCubismCore.dll (Cubism SDK for Native, \
                     Core/dll/windows/x86_64/release) next to pawdesk.exe or into %APPDATA%\\PawDesk, or set it in Settings"
                );
            }
            if let Some(f) = api.csmHasMocConsistency {
                if f(moc_buf.ptr as _, moc.len() as u32) == 0 {
                    bail!("moc3 failed consistency check");
                }
            }
            let moc_p = (api.csmReviveMocInPlace)(moc_buf.ptr as _, moc.len() as u32);
            if moc_p.is_null() {
                bail!("csmReviveMocInPlace failed");
            }
            let msize = (api.csmGetSizeofModel)(moc_p) as usize;
            let model_buf = AlignedBuf::new(msize, MODEL_ALIGN);
            let model = (api.csmInitializeModelInPlace)(moc_p, model_buf.ptr as _, msize as u32);
            if model.is_null() {
                bail!("csmInitializeModelInPlace failed");
            }
            let pc = (api.csmGetParameterCount)(model) as usize;
            let slice = |p: *const f32| std::slice::from_raw_parts(p, pc).to_vec();
            let param_ids = ids((api.csmGetParameterIds)(model), pc);
            let param_min = slice((api.csmGetParameterMinimumValues)(model));
            let param_max = slice((api.csmGetParameterMaximumValues)(model));
            let param_default = slice((api.csmGetParameterDefaultValues)(model));
            let partc = (api.csmGetPartCount)(model) as usize;
            let part_ids = ids((api.csmGetPartIds)(model), partc);
            let part_parents =
                std::slice::from_raw_parts((api.csmGetPartParentPartIndices)(model), partc).to_vec();
            let dc = (api.csmGetDrawableCount)(model) as usize;
            let dids = ids((api.csmGetDrawableIds)(model), dc);
            let cflags = (api.csmGetDrawableConstantFlags)(model);
            let tex = (api.csmGetDrawableTextureIndices)(model);
            let mcounts = (api.csmGetDrawableMaskCounts)(model);
            let masks = (api.csmGetDrawableMasks)(model);
            let icounts = (api.csmGetDrawableIndexCounts)(model);
            let inds = (api.csmGetDrawableIndices)(model);
            let vcounts = (api.csmGetDrawableVertexCounts)(model);
            let blend_modes = api.csmGetDrawableBlendModes.map(|f| f(model)).filter(|p| !p.is_null());
            let parents = api.csmGetDrawableParentPartIndices.map(|f| f(model)).filter(|p| !p.is_null());
            let mut drawables = Vec::with_capacity(dc);
            for i in 0..dc {
                let mc = *mcounts.add(i) as usize;
                let ic = *icounts.add(i) as usize;
                let mut flags = *cflags.add(i);
                if let Some(bm) = blend_modes {
                    // Cubism 5.3 blend modes: map the colour blend onto the pipelines PawDesk has
                    // (Add / AddGlow -> additive, Multiply -> multiplicative, others -> normal)
                    let color = *bm.add(i) & 0xff;
                    flags &= !(BLEND_ADDITIVE | BLEND_MULTIPLICATIVE);
                    match color {
                        3 | 4 => flags |= BLEND_ADDITIVE,
                        6 => flags |= BLEND_MULTIPLICATIVE,
                        _ => {}
                    }
                }
                drawables.push(Drawable {
                    id: dids[i].clone(),
                    constant_flags: flags,
                    parent_part: parents.map(|p| *p.add(i)).unwrap_or(-1),
                    texture: *tex.add(i) as usize,
                    masks: (0..mc).map(|k| *(*masks.add(i)).add(k) as usize).collect(),
                    indices: if ic > 0 {
                        std::slice::from_raw_parts(*inds.add(i), ic).to_vec()
                    } else {
                        Vec::new()
                    },
                    vertex_count: *vcounts.add(i) as usize,
                });
            }
            let mut size = Vec2::default();
            let mut origin = Vec2::default();
            let mut ppu = 0.0f32;
            (api.csmReadCanvasInfo)(model, &mut size, &mut origin, &mut ppu);
            Ok(Self {
                api,
                _moc_buf: moc_buf,
                _model_buf: model_buf,
                model,
                param_ids,
                param_min,
                param_max,
                param_default,
                part_ids,
                part_parents,
                drawables,
                canvas_size: size,
                canvas_origin: origin,
                pixels_per_unit: ppu,
            })
        }
    }

    pub fn param_values(&mut self) -> &mut [f32] {
        unsafe {
            std::slice::from_raw_parts_mut(
                (self.api.csmGetParameterValues)(self.model),
                self.param_ids.len(),
            )
        }
    }
    pub fn part_opacities(&mut self) -> &mut [f32] {
        unsafe {
            std::slice::from_raw_parts_mut(
                (self.api.csmGetPartOpacities)(self.model),
                self.part_ids.len(),
            )
        }
    }
    pub fn update(&mut self) {
        unsafe {
            (self.api.csmResetDrawableDynamicFlags)(self.model);
            (self.api.csmUpdateModel)(self.model);
        }
    }
    pub fn dynamic_flags(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                (self.api.csmGetDrawableDynamicFlags)(self.model),
                self.drawables.len(),
            )
        }
    }
    /// Render order of each drawable. With Core 6 the values are positions in the combined
    /// drawable+offscreen order, which still sorts the drawables correctly.
    pub fn render_orders(&self) -> &[i32] {
        unsafe {
            let p = match (self.api.csmGetDrawableRenderOrders, self.api.csmGetRenderOrders) {
                (Some(f), _) => f(self.model),
                (None, Some(f)) => f(self.model),
                (None, None) => std::ptr::null(),
            };
            if p.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(p, self.drawables.len())
        }
    }

    /// Core 6 offscreens (part groups rendered as a layer) are drawn flattened: their opacity
    /// is applied to the drawables inside them. None when the model has no offscreens.
    pub fn offscreen_opacity_factors(&self) -> Option<Vec<f32>> {
        let count = self.api.csmGetOffscreenCount.map(|f| unsafe { f(self.model) }).unwrap_or(0);
        if count <= 0 {
            return None;
        }
        let ops = self.api.csmGetOffscreenOpacities.map(|f| unsafe { f(self.model) }).filter(|p| !p.is_null())?;
        let part_off = self.api.csmGetPartOffscreenIndices.map(|f| unsafe { f(self.model) }).filter(|p| !p.is_null())?;
        let nparts = self.part_ids.len();
        let mut out = vec![1.0f32; self.drawables.len()];
        for (i, d) in self.drawables.iter().enumerate() {
            let mut part = d.parent_part;
            let mut guard = 0;
            while part >= 0 && (part as usize) < nparts && guard < 256 {
                let off = unsafe { *part_off.add(part as usize) };
                if off >= 0 && off < count {
                    out[i] *= unsafe { *ops.add(off as usize) };
                }
                part = self.part_parents[part as usize];
                guard += 1;
            }
        }
        Some(out)
    }
    pub fn opacities(&self) -> &[f32] {
        unsafe {
            std::slice::from_raw_parts(
                (self.api.csmGetDrawableOpacities)(self.model),
                self.drawables.len(),
            )
        }
    }
    pub fn vertex_positions(&self, i: usize) -> &[Vec2] {
        unsafe {
            let p = *(self.api.csmGetDrawableVertexPositions)(self.model).add(i);
            std::slice::from_raw_parts(p, self.drawables[i].vertex_count)
        }
    }
    pub fn vertex_uvs(&self, i: usize) -> &[Vec2] {
        unsafe {
            let p = *(self.api.csmGetDrawableVertexUvs)(self.model).add(i);
            std::slice::from_raw_parts(p, self.drawables[i].vertex_count)
        }
    }
    pub fn multiply_colors(&self) -> Option<&[Vec4]> {
        self.api.csmGetDrawableMultiplyColors.map(|f| unsafe {
            std::slice::from_raw_parts(f(self.model), self.drawables.len())
        })
    }
    pub fn screen_colors(&self) -> Option<&[Vec4]> {
        self.api.csmGetDrawableScreenColors.map(|f| unsafe {
            std::slice::from_raw_parts(f(self.model), self.drawables.len())
        })
    }
    pub fn param_index(&self, id: &str) -> Option<usize> {
        self.param_ids.iter().position(|p| p == id)
    }
    pub fn part_index(&self, id: &str) -> Option<usize> {
        self.part_ids.iter().position(|p| p == id)
    }
}
