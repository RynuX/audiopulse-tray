//! Icône dynamique : tuile arrondie + nombre de canaux, couleur réservée aux
//! situations à signaler, pastille-symbole pour rester lisible sans couleur.
//!
//! Rendu dans un tampon ARGB (anticrénelage maison), le texte passe par GDI
//! dans un masque séparé, puis `CreateIconIndirect`.

use super::util::wide;
use crate::model::Situation;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

#[derive(Debug, Clone, PartialEq)]
pub struct IconSpec {
    pub badge: String,
    pub situation: Situation,
    pub partial: bool,
    pub heights: bool,
    pub light: bool,
}

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

struct Style {
    fill: Option<Rgb>,
    outline: Option<(Rgb, bool)>, // (couleur, pointillés)
    text: Rgb,
    chip: Option<(Rgb, &'static str)>,
}

fn style(spec: &IconSpec) -> Style {
    let white = Rgb(255, 255, 255);
    let (n_fill, n_outline, n_text) = if spec.light {
        (
            Rgb(0xf3, 0xf3, 0xf3),
            Rgb(0x8a, 0x8a, 0x8a),
            Rgb(0x1a, 0x1a, 0x1a),
        )
    } else {
        (Rgb(0x3a, 0x3a, 0x3a), Rgb(0x8a, 0x8a, 0x8a), white)
    };
    match spec.situation {
        Situation::Normal => Style {
            fill: Some(n_fill),
            outline: Some((n_outline, false)),
            text: n_text,
            chip: None,
        },
        Situation::Upmix => Style {
            fill: Some(Rgb(0x2f, 0x62, 0xd0)),
            outline: None,
            text: white,
            chip: Some((Rgb(0xbc, 0xd0, 0xff), "↑")),
        },
        Situation::Merged => Style {
            fill: Some(Rgb(0xb8, 0x54, 0x00)),
            outline: None,
            text: white,
            chip: Some((Rgb(0xff, 0xd2, 0xa8), "↓")),
        },
        Situation::Void => Style {
            fill: Some(Rgb(0xc4, 0x2b, 0x3a)),
            outline: None,
            text: white,
            chip: Some((Rgb(0xff, 0xc4, 0xca), "✕")),
        },
        Situation::Bitstream => Style {
            fill: Some(Rgb(0x6a, 0x3f, 0xc8)),
            outline: None,
            text: white,
            chip: None,
        },
        Situation::Silence => {
            let g = if spec.light {
                Rgb(0x70, 0x70, 0x70)
            } else {
                Rgb(0x9a, 0x9a, 0x9a)
            };
            Style {
                fill: None,
                outline: Some((g, true)),
                text: g,
                chip: None,
            }
        }
    }
}

/// Tampon RGBA non prémultiplié, en flottants pour mélanger proprement.
struct Canvas {
    size: i32,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(size: i32) -> Canvas {
        Canvas {
            size,
            px: vec![[0.0; 4]; (size * size) as usize],
        }
    }

    /// Dessine `c` avec une couverture 0..1 (opérateur « over »).
    fn blend(&mut self, x: i32, y: i32, c: Rgb, cov: f32) {
        if cov <= 0.0 || x < 0 || y < 0 || x >= self.size || y >= self.size {
            return;
        }
        let p = &mut self.px[(y * self.size + x) as usize];
        let a_src = cov.min(1.0);
        let a_dst = p[3];
        let a_out = a_src + a_dst * (1.0 - a_src);
        if a_out <= 0.0 {
            return;
        }
        let src = [c.0 as f32, c.1 as f32, c.2 as f32];
        for i in 0..3 {
            p[i] = (src[i] * a_src + p[i] * a_dst * (1.0 - a_src)) / a_out;
        }
        p[3] = a_out;
    }

    /// Remplit une forme définie par `inside(x, y)` avec suréchantillonnage 4×4.
    fn fill_shape(&mut self, c: Rgb, inside: impl Fn(f32, f32) -> bool) {
        const S: i32 = 4;
        for y in 0..self.size {
            for x in 0..self.size {
                let mut n = 0;
                for sy in 0..S {
                    for sx in 0..S {
                        let fx = x as f32 + (sx as f32 + 0.5) / S as f32;
                        let fy = y as f32 + (sy as f32 + 0.5) / S as f32;
                        if inside(fx, fy) {
                            n += 1;
                        }
                    }
                }
                self.blend(x, y, c, n as f32 / (S * S) as f32);
            }
        }
    }
}

fn in_round_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// Rend `text` en blanc sur noir avec GDI et renvoie la couverture par pixel.
fn text_mask(text: &str, size: i32, font_px: i32, weight: i32, box_: RECT) -> Vec<f32> {
    let mut out = vec![0.0f32; (size * size) as usize];
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return out;
        };
        let old_bmp = SelectObject(dc, bmp.into());
        let face = wide("Segoe UI");
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let mut w: Vec<u16> = text.encode_utf16().collect();
        let mut r = box_;
        DrawTextW(
            dc,
            &mut w,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        let _ = GdiFlush();
        let data = std::slice::from_raw_parts(bits as *const u8, (size * size * 4) as usize);
        for (i, o) in out.iter_mut().enumerate() {
            *o = data[i * 4 + 1] as f32 / 255.0; // canal vert
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
    }
    out
}

pub fn render(spec: &IconSpec, size: i32) -> Option<HICON> {
    let size = size.clamp(16, 256);
    let s = size as f32;
    let st = style(spec);
    let mut cv = Canvas::new(size);

    // Tuile : légère marge pour que la pastille déborde sans être coupée.
    let m = (s * 0.04).max(0.5);
    let (x0, y0, x1, y1) = (m, m, s - m, s - m);
    let r = s * 0.2;
    if let Some(f) = st.fill {
        cv.fill_shape(f, |x, y| in_round_rect(x, y, x0, y0, x1, y1, r));
    }
    if let Some((c, dashed)) = st.outline {
        let w = (s / 16.0).max(1.0);
        let dash = (s / 5.0).max(3.0);
        cv.fill_shape(c, |x, y| {
            let ring = in_round_rect(x, y, x0, y0, x1, y1, r)
                && !in_round_rect(x, y, x0 + w, y0 + w, x1 - w, y1 - w, (r - w).max(0.0));
            if !ring {
                return false;
            }
            if !dashed {
                return true;
            }
            // Pointillés le long du périmètre (approximation par la position).
            (((x + y) / dash) as i32) % 2 == 0
        });
    }

    // Texte : « 5.1 ». On réduit la police tant qu'il dépasse.
    let text_top = if spec.heights { (s * 0.12) as i32 } else { 0 };
    let font_px = if spec.badge.chars().count() >= 3 {
        (s * 0.52) as i32
    } else {
        (s * 0.62) as i32
    };
    let mask = text_mask(
        &spec.badge,
        size,
        font_px.max(7),
        700,
        RECT {
            left: 0,
            top: text_top,
            right: size,
            bottom: size,
        },
    );
    for y in 0..size {
        for x in 0..size {
            let cov = mask[(y * size + x) as usize];
            cv.blend(x, y, st.text, cov);
        }
    }

    // Canaux de hauteur : deux points en haut.
    if spec.heights {
        let dr = (s * 0.055).max(0.9);
        let cy = y0 + s * 0.13;
        for cx in [s * 0.38, s * 0.62] {
            cv.fill_shape(st.text, |x, y| {
                (x - cx).powi(2) + (y - cy).powi(2) <= dr * dr
            });
        }
    }

    // Pastille de situation (bas droite) avec symbole dès 24 px.
    if let Some((c, sym)) = st.chip {
        let cr = s * 0.24;
        let (cx, cy) = (s - cr - 0.2, s - cr - 0.2);
        let ring = (s / 16.0).max(1.0);
        let back = if spec.light {
            Rgb(0xff, 0xff, 0xff)
        } else {
            Rgb(0x1c, 0x1c, 0x1c)
        };
        cv.fill_shape(back, |x, y| {
            (x - cx).powi(2) + (y - cy).powi(2) <= (cr + ring).powi(2)
        });
        cv.fill_shape(c, |x, y| (x - cx).powi(2) + (y - cy).powi(2) <= cr * cr);
        if size >= 24 {
            let b = RECT {
                left: (cx - cr) as i32,
                top: (cy - cr) as i32 - 1,
                right: (cx + cr) as i32 + 1,
                bottom: (cy + cr) as i32 + 1,
            };
            let sm = text_mask(sym, size, (cr * 1.6) as i32, 800, b);
            for y in 0..size {
                for x in 0..size {
                    cv.blend(x, y, Rgb(0x11, 0x11, 0x11), sm[(y * size + x) as usize]);
                }
            }
        }
    }

    // Source partielle : point jaune en haut à droite.
    if spec.partial {
        let pr = s * 0.17;
        let (cx, cy) = (s - pr - 0.2, pr + 0.2);
        let back = if spec.light {
            Rgb(0xff, 0xff, 0xff)
        } else {
            Rgb(0x1c, 0x1c, 0x1c)
        };
        cv.fill_shape(back, |x, y| {
            (x - cx).powi(2) + (y - cy).powi(2) <= (pr + 1.0).powi(2)
        });
        cv.fill_shape(Rgb(0xf7, 0xc9, 0x48), |x, y| {
            (x - cx).powi(2) + (y - cy).powi(2) <= pr * pr
        });
    }

    to_hicon(&cv)
}

fn to_hicon(cv: &Canvas) -> Option<HICON> {
    let size = cv.size;
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let data = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        for (i, p) in cv.px.iter().enumerate() {
            data[i * 4] = p[2].round().clamp(0.0, 255.0) as u8;
            data[i * 4 + 1] = p[1].round().clamp(0.0, 255.0) as u8;
            data[i * 4 + 2] = p[0].round().clamp(0.0, 255.0) as u8;
            data[i * 4 + 3] = (p[3] * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        let mask_bits = vec![0u8; ((size + 15) / 16 * 2 * size) as usize];
        let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}
