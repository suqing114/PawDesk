//! PawDesk's own icon: a paw print drawn procedurally (no image files needed).

/// Straight-alpha RGBA, `size`×`size`.
pub fn rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut px = vec![0u8; (size * size * 4) as usize];
    // background: rounded square
    let bg = [255u8, 236, 214];
    let edge = [214u8, 126, 72];
    let pad = [222u8, 110, 80];
    // shapes in unit coordinates (0..1): ellipses (cx, cy, rx, ry)
    let pads: [(f32, f32, f32, f32); 5] = [
        (0.50, 0.66, 0.21, 0.17), // main pad
        (0.25, 0.43, 0.085, 0.11),
        (0.40, 0.29, 0.09, 0.12),
        (0.60, 0.29, 0.09, 0.12),
        (0.75, 0.43, 0.085, 0.11),
    ];
    let ss = 4; // supersampling
    for y in 0..size {
        for x in 0..size {
            let (mut a_bg, mut a_edge, mut a_pad) = (0.0f32, 0.0f32, 0.0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (x as f32 + (sx as f32 + 0.5) / ss as f32) / s;
                    let v = (y as f32 + (sy as f32 + 0.5) / ss as f32) / s;
                    // rounded square with radius 0.22, inset 0.04
                    let r = 0.22;
                    let (lo, hi) = (0.04 + r, 0.96 - r);
                    let dx = (u.clamp(lo, hi) - u).abs();
                    let dy = (v.clamp(lo, hi) - v).abs();
                    let d = (dx * dx + dy * dy).sqrt();
                    if d <= r {
                        if d >= r - 0.035 {
                            a_edge += 1.0;
                        } else {
                            a_bg += 1.0;
                        }
                    }
                    if pads.iter().any(|&(cx, cy, rx, ry)| ((u - cx) / rx).powi(2) + ((v - cy) / ry).powi(2) <= 1.0) {
                        a_pad += 1.0;
                    }
                }
            }
            let n = (ss * ss) as f32;
            let (a_bg, a_edge, a_pad) = (a_bg / n, a_edge / n, a_pad / n);
            let cover = (a_bg + a_edge).min(1.0);
            let mut c = [0f32; 3];
            for k in 0..3 {
                let base = if cover > 0.0 { (bg[k] as f32 * a_bg + edge[k] as f32 * a_edge) / cover } else { 0.0 };
                c[k] = base * (1.0 - a_pad) + pad[k] as f32 * a_pad;
            }
            let a = cover.max(a_pad);
            let i = ((y * size + x) * 4) as usize;
            px[i] = c[0] as u8;
            px[i + 1] = c[1] as u8;
            px[i + 2] = c[2] as u8;
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    px
}

pub fn png(size: u32) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(img) = image::RgbaImage::from_raw(size, size, rgba(size)) {
        let _ = img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png);
    }
    out
}

/// A Win32 icon for the tray / pet windows.
pub fn hicon(size: u32) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let data = png(size);
    unsafe {
        CreateIconFromResourceEx(&data, true, 0x0003_0000, size as i32, size as i32, LR_DEFAULTCOLOR)
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default())
    }
}
