//! D3D11 + DirectComposition renderer for per-pixel transparent windows,
//! drawing Live2D models produced by `cubism::core::Model`.

use crate::cubism::core::{self as cc, Model};
use anyhow::{Context, Result};
use std::ffi::c_void;
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

const SHADER: &str = r#"
cbuffer CB : register(b0) {
    float4 xform;   // sx, sy, tx, ty  (model units -> NDC)
    float4 mulc;    // multiply color
    float4 scrc;    // screen color
    float4 prm;     // opacity, maskMode(0 none / 1 mask / 2 inverted), unused, unused
};
Texture2D tex0 : register(t0);
Texture2D maskTex : register(t1);
SamplerState smp : register(s0);
struct VSI { float2 pos : POSITION; float2 uv : TEXCOORD0; };
struct PSI { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
PSI vs_main(VSI i) {
    PSI o;
    o.pos = float4(i.pos * xform.xy + xform.zw, 0.0, 1.0);
    o.uv = float2(i.uv.x, 1.0 - i.uv.y);
    return o;
}
float4 ps_main(PSI i) : SV_TARGET {
    float4 c = tex0.Sample(smp, i.uv);           // premultiplied
    c.rgb = c.rgb * mulc.rgb;
    c.rgb = c.rgb + scrc.rgb * c.a - c.rgb * scrc.rgb;
    c *= prm.x;
    if (prm.y > 0.5) {
        float m = maskTex.Load(int3(i.pos.xy, 0)).r;
        if (prm.y > 1.5) m = 1.0 - m;
        c *= m;
    }
    return c;
}
float4 ps_mask(PSI i) : SV_TARGET {
    float a = tex0.Sample(smp, i.uv).a;
    return float4(a, a, a, a);
}
float4 ps_solid(PSI i) : SV_TARGET {
    return mulc * prm.x;
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Cb {
    xform: [f32; 4],
    mulc: [f32; 4],
    scrc: [f32; 4],
    prm: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Vtx {
    pub x: f32,
    pub y: f32,
    pub u: f32,
    pub v: f32,
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    dxgi_factory: IDXGIFactory2,
    dcomp: IDCompositionDevice,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    ps_mask: ID3D11PixelShader,
    ps_solid: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    blend_normal: ID3D11BlendState,
    blend_add: ID3D11BlendState,
    blend_mul: ID3D11BlendState,
    white: Texture,
}

fn compile(src: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        let r = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            s!("pawdesk"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut err),
        );
        if let Err(e) = r {
            let msg = err
                .map(|b| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer() as *const u8,
                        b.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            anyhow::bail!("shader compile failed: {e} {msg}");
        }
        let b = code.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

#[derive(Clone)]
pub struct Texture {
    pub srv: ID3D11ShaderResourceView,
    pub width: u32,
    pub height: u32,
}

fn blend_desc(src: D3D11_BLEND, dst: D3D11_BLEND, srca: D3D11_BLEND, dsta: D3D11_BLEND) -> D3D11_BLEND_DESC {
    let mut d = D3D11_BLEND_DESC::default();
    d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: TRUE,
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: srca,
        DestBlendAlpha: dsta,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    d
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let mut r = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            );
            if r.is_err() {
                r = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                );
            }
            r.context("D3D11CreateDevice")?;
            let device: ID3D11Device = device.unwrap();
            let ctx: ID3D11DeviceContext = ctx.unwrap();
            let dxgi_dev: IDXGIDevice = device.cast()?;
            let dxgi_factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)?;

            let vsb = compile(SHADER, s!("vs_main"), s!("vs_4_0"))?;
            let psb = compile(SHADER, s!("ps_main"), s!("ps_4_0"))?;
            let pmb = compile(SHADER, s!("ps_mask"), s!("ps_4_0"))?;
            let psb2 = compile(SHADER, s!("ps_solid"), s!("ps_4_0"))?;
            let mut vs = None;
            device.CreateVertexShader(&vsb, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&psb, None, Some(&mut ps))?;
            let mut ps_mask = None;
            device.CreatePixelShader(&pmb, None, Some(&mut ps_mask))?;
            let mut ps_solid = None;
            device.CreatePixelShader(&psb2, None, Some(&mut ps_solid))?;
            let elems = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("POSITION"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut layout = None;
            device.CreateInputLayout(&elems, &vsb, Some(&mut layout))?;
            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<Cb>() as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut cb),
            )?;
            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            let mut raster = None;
            device.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC {
                    FillMode: D3D11_FILL_SOLID,
                    CullMode: D3D11_CULL_NONE,
                    DepthClipEnable: TRUE,
                    ScissorEnable: FALSE,
                    ..Default::default()
                },
                Some(&mut raster),
            )?;
            let mk = |d: D3D11_BLEND_DESC| -> Result<ID3D11BlendState> {
                let mut b = None;
                device.CreateBlendState(&d, Some(&mut b))?;
                Ok(b.unwrap())
            };
            let blend_normal = mk(blend_desc(
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_ONE,
                D3D11_BLEND_INV_SRC_ALPHA,
            ))?;
            let blend_add = mk(blend_desc(
                D3D11_BLEND_ONE,
                D3D11_BLEND_ONE,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_ONE,
            ))?;
            let blend_mul = mk(blend_desc(
                D3D11_BLEND_DEST_COLOR,
                D3D11_BLEND_INV_SRC_ALPHA,
                D3D11_BLEND_ZERO,
                D3D11_BLEND_ONE,
            ))?;
            let white = upload_rgba(&device, &ctx, 1, 1, &[255, 255, 255, 255])?;
            let g = Self {
                device,
                ctx,
                dxgi_factory,
                dcomp,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                ps_mask: ps_mask.unwrap(),
                ps_solid: ps_solid.unwrap(),
                layout: layout.unwrap(),
                cb: cb.unwrap(),
                sampler: sampler.unwrap(),
                raster: raster.unwrap(),
                blend_normal,
                blend_add,
                blend_mul,
                white,
            };
            Ok(g)
        }
    }

    /// Upload straight-alpha RGBA8; converted to premultiplied with mipmaps.
    pub fn texture_from_rgba(&self, w: u32, h: u32, rgba: &[u8]) -> Result<Texture> {
        upload_rgba(&self.device, &self.ctx, w, h, rgba)
    }

    pub fn texture_from_png(&self, bytes: &[u8]) -> Result<Texture> {
        let img = image::load_from_memory(bytes)?.to_rgba8();
        self.texture_from_rgba(img.width(), img.height(), img.as_raw())
    }
}

fn upload_rgba(device: &ID3D11Device, ctx: &ID3D11DeviceContext, w: u32, h: u32, rgba: &[u8]) -> Result<Texture> {
    {
        let mut px = rgba.to_vec();
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 0,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            ctx.UpdateSubresource(&tex, 0, None, px.as_ptr() as _, w * 4, 0);
            let mut srv = None;
            device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            let srv: ID3D11ShaderResourceView = srv.unwrap();
            ctx.GenerateMips(&srv);
            Ok(Texture { srv, width: w, height: h })
        }
    }
}

impl Gpu {

    fn set_cb(&self, cb: &Cb) {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self.ctx.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).is_ok() {
                std::ptr::copy_nonoverlapping(cb as *const Cb, m.pData as *mut Cb, 1);
                self.ctx.Unmap(&self.cb, 0);
            }
        }
    }
}

/// A transparent composition surface bound to one HWND.
pub struct Surface {
    swap: IDXGISwapChain1,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    rtv: Option<ID3D11RenderTargetView>,
    mask_tex: Option<ID3D11Texture2D>,
    mask_rtv: Option<ID3D11RenderTargetView>,
    mask_srv: Option<ID3D11ShaderResourceView>,
    staging: Option<ID3D11Texture2D>,
    px: Option<ID3D11Texture2D>,
    pub width: u32,
    pub height: u32,
}

impl Surface {
    pub fn new(gpu: &Gpu, hwnd: HWND, w: u32, h: u32) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: FALSE,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap = gpu.dxgi_factory.CreateSwapChainForComposition(&gpu.device, &desc, None)?;
            let target = gpu.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gpu.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            gpu.dcomp.Commit()?;
            let mut s = Self {
                swap,
                _target: target,
                _visual: visual,
                rtv: None,
                mask_tex: None,
                mask_rtv: None,
                mask_srv: None,
                staging: None,
                px: None,
                width: w.max(1),
                height: h.max(1),
            };
            s.create_views(gpu)?;
            Ok(s)
        }
    }

    fn create_views(&mut self, gpu: &Gpu) -> Result<()> {
        unsafe {
            let bb: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut rtv = None;
            gpu.device.CreateRenderTargetView(&bb, None, Some(&mut rtv))?;
            self.rtv = rtv;
            let md = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut mt = None;
            gpu.device.CreateTexture2D(&md, None, Some(&mut mt))?;
            let mt: ID3D11Texture2D = mt.unwrap();
            let mut mr = None;
            gpu.device.CreateRenderTargetView(&mt, None, Some(&mut mr))?;
            let mut ms = None;
            gpu.device.CreateShaderResourceView(&mt, None, Some(&mut ms))?;
            self.mask_tex = Some(mt);
            self.mask_rtv = mr;
            self.mask_srv = ms;
            self.staging = None;
        }
        Ok(())
    }

    pub fn resize(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<()> {
        let (w, h) = (w.max(1), h.max(1));
        if w == self.width && h == self.height {
            return Ok(());
        }
        unsafe {
            gpu.ctx.OMSetRenderTargets(None, None);
            self.rtv = None;
            gpu.ctx.Flush();
            self.swap.ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        self.width = w;
        self.height = h;
        self.create_views(gpu)
    }

    pub fn begin(&self, gpu: &Gpu, clear: [f32; 4]) {
        unsafe {
            let rtv = self.rtv.as_ref().unwrap();
            gpu.ctx.ClearRenderTargetView(rtv, &clear);
            gpu.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            gpu.ctx.RSSetState(&gpu.raster);
            gpu.ctx.IASetInputLayout(&gpu.layout);
            gpu.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            gpu.ctx.VSSetShader(&gpu.vs, None);
            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb.clone())]));
            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb.clone())]));
            gpu.ctx.PSSetSamplers(0, Some(&[Some(gpu.sampler.clone())]));
            gpu.ctx.OMSetRenderTargets(Some(&[self.rtv.clone()]), None);
        }
    }

    pub fn present(&self, vsync: bool) {
        unsafe {
            let _ = self.swap.Present(if vsync { 1 } else { 0 }, DXGI_PRESENT(0));
        }
    }

    /// Alpha (0-255) of one back-buffer pixel; call after drawing, before present.
    pub fn alpha_at(&mut self, gpu: &Gpu, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return 0;
        }
        unsafe {
            let Ok(bb) = self.swap.GetBuffer::<ID3D11Texture2D>(0) else { return 255 };
            if self.px.is_none() {
                let d = D3D11_TEXTURE2D_DESC {
                    Width: 1,
                    Height: 1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut t = None;
                if gpu.device.CreateTexture2D(&d, None, Some(&mut t)).is_err() {
                    return 255;
                }
                self.px = t;
            }
            let px = self.px.as_ref().unwrap();
            let b = D3D11_BOX { left: x as u32, top: y as u32, front: 0, right: x as u32 + 1, bottom: y as u32 + 1, back: 1 };
            gpu.ctx.CopySubresourceRegion(px, 0, 0, 0, 0, &bb, 0, Some(&b));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if gpu.ctx.Map(px, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_err() {
                return 255;
            }
            let a = *(m.pData as *const u8).add(3);
            gpu.ctx.Unmap(px, 0);
            a
        }
    }

    /// Copy the current back buffer to CPU memory as BGRA (premultiplied). Used for
    /// alpha hit-testing and the virtual camera.
    pub fn read_back(&mut self, gpu: &Gpu, out: &mut Vec<u8>) -> Result<()> {
        unsafe {
            let bb: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            if self.staging.is_none() {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                bb.GetDesc(&mut d);
                d.Usage = D3D11_USAGE_STAGING;
                d.BindFlags = 0;
                d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                d.MiscFlags = 0;
                let mut st = None;
                gpu.device.CreateTexture2D(&d, None, Some(&mut st))?;
                self.staging = st;
            }
            let st = self.staging.as_ref().unwrap();
            gpu.ctx.CopyResource(st, &bb);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let w = self.width as usize;
            let h = self.height as usize;
            out.resize(w * h * 4, 0);
            for y in 0..h {
                let src = std::slice::from_raw_parts(
                    (m.pData as *const u8).add(y * m.RowPitch as usize),
                    w * 4,
                );
                out[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
            }
            gpu.ctx.Unmap(st, 0);
        }
        Ok(())
    }
}

/// GPU-side state for one Live2D model instance.
pub struct ModelGpu {
    vb: ID3D11Buffer,
    ib: ID3D11Buffer,
    base_vertex: Vec<u32>,
    base_index: Vec<u32>,
    pub textures: Vec<Texture>,
    verts: Vec<Vtx>,
    order: Vec<usize>,
}

impl ModelGpu {
    pub fn new(gpu: &Gpu, model: &Model, textures: Vec<Texture>) -> Result<Self> {
        let mut base_vertex = Vec::new();
        let mut base_index = Vec::new();
        let mut indices: Vec<u16> = Vec::new();
        let mut nv = 0u32;
        for d in &model.drawables {
            base_vertex.push(nv);
            base_index.push(indices.len() as u32);
            indices.extend_from_slice(&d.indices);
            nv += d.vertex_count as u32;
        }
        if indices.len() % 2 == 1 {
            indices.push(0);
        }
        unsafe {
            let mut vb = None;
            gpu.device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: (nv.max(1) as usize * std::mem::size_of::<Vtx>()) as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut vb),
            )?;
            let mut ib = None;
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: indices.as_ptr() as _,
                ..Default::default()
            };
            gpu.device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: (indices.len().max(2) * 2) as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&init),
                Some(&mut ib),
            )?;
            Ok(Self {
                vb: vb.unwrap(),
                ib: ib.unwrap(),
                base_vertex,
                base_index,
                textures,
                verts: vec![Vtx::default(); nv as usize],
                order: Vec::new(),
            })
        }
    }

    /// Draw `model` (already updated) with an affine transform from model units
    /// to NDC, a global opacity and a per-drawable color override hook.
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        surf: &Surface,
        model: &Model,
        xform: [f32; 4],
        opacity: f32,
        tint: Option<[f32; 3]>,
    ) {
        let n = model.drawables.len();
        // upload vertices
        for i in 0..n {
            let pos = model.vertex_positions(i);
            let uv = model.vertex_uvs(i);
            let b = self.base_vertex[i] as usize;
            for k in 0..pos.len() {
                self.verts[b + k] = Vtx { x: pos[k].x, y: pos[k].y, u: uv[k].x, v: uv[k].y };
            }
        }
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if gpu.ctx.Map(&self.vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).is_ok() {
                std::ptr::copy_nonoverlapping(self.verts.as_ptr(), m.pData as *mut Vtx, self.verts.len());
                gpu.ctx.Unmap(&self.vb, 0);
            }
            let stride = std::mem::size_of::<Vtx>() as u32;
            let offset = 0u32;
            gpu.ctx.IASetVertexBuffers(0, 1, Some(&Some(self.vb.clone())), Some(&stride), Some(&offset));
            gpu.ctx.IASetIndexBuffer(&self.ib, DXGI_FORMAT_R16_UINT, 0);
        }
        let ro = model.render_orders();
        self.order.clear();
        self.order.extend(0..n);
        if ro.len() == n {
            self.order.sort_by_key(|&i| ro[i]);
        }
        let dynf = model.dynamic_flags();
        // Core 6 offscreen groups are flattened: fold their opacity into the drawables
        let off = model.offscreen_opacity_factors();
        let ops_raw = model.opacities();
        let ops_owned: Vec<f32>;
        let ops: &[f32] = match &off {
            Some(f) => {
                ops_owned = ops_raw.iter().zip(f).map(|(a, b)| a * b).collect();
                &ops_owned
            }
            None => ops_raw,
        };
        let mul = model.multiply_colors();
        let scr = model.screen_colors();
        let mut cur_mask: Option<&[usize]> = None;
        let order = std::mem::take(&mut self.order);
        for &i in &order {
            let d = &model.drawables[i];
            if dynf[i] & cc::DYN_IS_VISIBLE == 0 || d.indices.is_empty() || ops[i] <= 0.0 {
                continue;
            }
            let has_mask = !d.masks.is_empty();
            if has_mask && cur_mask != Some(&d.masks[..]) {
                self.render_mask(gpu, surf, model, &d.masks, xform);
                cur_mask = Some(&d.masks[..]);
            }
            let mut mc = mul.map(|m| [m[i].x, m[i].y, m[i].z, 1.0]).unwrap_or([1.0; 4]);
            if let Some(t) = tint {
                mc[0] *= t[0];
                mc[1] *= t[1];
                mc[2] *= t[2];
            }
            let sc = scr.map(|s| [s[i].x, s[i].y, s[i].z, 1.0]).unwrap_or([0.0; 4]);
            let mode = if !has_mask {
                0.0
            } else if d.constant_flags & cc::IS_INVERTED_MASK != 0 {
                2.0
            } else {
                1.0
            };
            gpu.set_cb(&Cb { xform, mulc: mc, scrc: sc, prm: [ops[i] * opacity, mode, 0.0, 0.0] });
            unsafe {
                let blend = if d.constant_flags & cc::BLEND_ADDITIVE != 0 {
                    &gpu.blend_add
                } else if d.constant_flags & cc::BLEND_MULTIPLICATIVE != 0 {
                    &gpu.blend_mul
                } else {
                    &gpu.blend_normal
                };
                gpu.ctx.OMSetBlendState(blend, None, 0xffffffff);
                gpu.ctx.PSSetShader(&gpu.ps, None);
                let t = self.textures.get(d.texture).unwrap_or(&gpu.white);
                gpu.ctx.PSSetShaderResources(
                    0,
                    Some(&[Some(t.srv.clone()), if has_mask { surf.mask_srv.clone() } else { None }]),
                );
                gpu.ctx.DrawIndexed(
                    d.indices.len() as u32,
                    self.base_index[i],
                    self.base_vertex[i] as i32,
                );
            }
        }
        self.order = order;
        unsafe {
            gpu.ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
    }

    fn render_mask(&self, gpu: &Gpu, surf: &Surface, model: &Model, masks: &[usize], xform: [f32; 4]) {
        unsafe {
            gpu.ctx.PSSetShaderResources(0, Some(&[None, None]));
            let mrtv = surf.mask_rtv.as_ref().unwrap();
            gpu.ctx.OMSetRenderTargets(Some(&[Some(mrtv.clone())]), None);
            gpu.ctx.ClearRenderTargetView(mrtv, &[0.0; 4]);
            gpu.ctx.OMSetBlendState(&gpu.blend_normal, None, 0xffffffff);
            gpu.ctx.PSSetShader(&gpu.ps_mask, None);
            let ops = model.opacities();
            let _ = ops;
            for &m in masks {
                let d = &model.drawables[m];
                if d.indices.is_empty() {
                    continue;
                }
                gpu.set_cb(&Cb { xform, mulc: [1.0; 4], scrc: [0.0; 4], prm: [1.0, 0.0, 0.0, 0.0] });
                let t = self.textures.get(d.texture).unwrap_or(&gpu.white);
                gpu.ctx.PSSetShaderResources(0, Some(&[Some(t.srv.clone())]));
                gpu.ctx.DrawIndexed(d.indices.len() as u32, self.base_index[m], self.base_vertex[m] as i32);
            }
            gpu.ctx.PSSetShaderResources(0, Some(&[None]));
            gpu.ctx.OMSetRenderTargets(Some(&[surf.rtv.clone()]), None);
        }
    }
}

/// Draw a solid (premultiplied) colored triangle strip list in NDC space —
/// used for the selection border and pen traces.
pub fn draw_solid(gpu: &Gpu, verts: &[Vtx], color: [f32; 4]) {
    if verts.len() < 3 {
        return;
    }
    unsafe {
        let mut vb = None;
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: verts.as_ptr() as _, ..Default::default() };
        if gpu
            .device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: (verts.len() * std::mem::size_of::<Vtx>()) as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&init),
                Some(&mut vb),
            )
            .is_err()
        {
            return;
        }
        let pm = [color[0] * color[3], color[1] * color[3], color[2] * color[3], color[3]];
        gpu.set_cb(&Cb { xform: [1.0, 1.0, 0.0, 0.0], mulc: pm, scrc: [0.0; 4], prm: [1.0, 0.0, 0.0, 0.0] });
        let stride = std::mem::size_of::<Vtx>() as u32;
        let offset = 0u32;
        gpu.ctx.IASetVertexBuffers(0, 1, Some(&vb), Some(&stride), Some(&offset));
        gpu.ctx.OMSetBlendState(&gpu.blend_normal, None, 0xffffffff);
        gpu.ctx.PSSetShader(&gpu.ps_solid, None);
        gpu.ctx.Draw(verts.len() as u32, 0);
    }
}

/// Draw a textured triangle list in NDC space (uv in texture space, v down).
pub fn draw_textured(gpu: &Gpu, tex: &Texture, verts: &[Vtx], opacity: f32, tint: [f32; 3]) {
    if verts.len() < 3 {
        return;
    }
    // the vertex shader flips v (Live2D convention), so pre-flip here
    let v: Vec<Vtx> = verts.iter().map(|p| Vtx { v: 1.0 - p.v, ..*p }).collect();
    unsafe {
        let mut vb = None;
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: v.as_ptr() as _, ..Default::default() };
        if gpu
            .device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: (v.len() * std::mem::size_of::<Vtx>()) as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&init),
                Some(&mut vb),
            )
            .is_err()
        {
            return;
        }
        gpu.set_cb(&Cb {
            xform: [1.0, 1.0, 0.0, 0.0],
            mulc: [tint[0], tint[1], tint[2], 1.0],
            scrc: [0.0; 4],
            prm: [opacity, 0.0, 0.0, 0.0],
        });
        let stride = std::mem::size_of::<Vtx>() as u32;
        let offset = 0u32;
        gpu.ctx.IASetVertexBuffers(0, 1, Some(&vb), Some(&stride), Some(&offset));
        gpu.ctx.OMSetBlendState(&gpu.blend_normal, None, 0xffffffff);
        gpu.ctx.PSSetShader(&gpu.ps, None);
        gpu.ctx.PSSetShaderResources(0, Some(&[Some(tex.srv.clone()), None]));
        gpu.ctx.Draw(v.len() as u32, 0);
        gpu.ctx.PSSetShaderResources(0, Some(&[None, None]));
    }
}
