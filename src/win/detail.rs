//! Fenêtre de détail (clic gauche) : le trajet du son en 3 étapes, la carte
//! des canaux, les niveaux par canal et les applis qui émettent du son.
//!
//! Win32 + GDI pur, double tampon, thème sombre. Se ferme en perdant le focus
//! sauf si elle est épinglée (touche P). Échap ferme, Ctrl+C copie le résumé.

use super::util::wide;
use crate::channels::{self, Route};
use crate::model::{Snapshot, Tone};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_DETAIL_CLOSED: u32 = WM_APP + 10;
pub const WM_DETAIL_COPY: u32 = WM_APP + 11;

const CLASS: PCWSTR = w!("AudioPulseTray.Detail");
const WIDTH: i32 = 440; // px logiques

struct State {
    hwnd: Option<HWND>,
    owner: HWND,
    snap: Option<Snapshot>,
    badge: Option<HICON>,
    pinned: bool,
    closed_at: Option<Instant>,
    /// Position choisie par l'utilisateur (glisser l'en-tête), gardée pour la session.
    pos: Option<POINT>,
}

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State { hwnd: None, owner: HWND(std::ptr::null_mut()), snap: None, badge: None, pinned: false, closed_at: None, pos: None })
    };
}

pub fn register_class(hinst: HINSTANCE) {
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        lpszClassName: CLASS,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }
}

pub struct Detail {
    hinst: HINSTANCE,
}

impl Detail {
    pub fn new(hinst: HINSTANCE) -> Detail {
        Detail { hinst }
    }

    pub fn is_open(&self) -> bool {
        STATE.with(|s| s.borrow().hwnd.is_some())
    }

    pub fn just_closed(&self) -> bool {
        STATE.with(|s| {
            s.borrow()
                .closed_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(350))
        })
    }

    pub fn open(&mut self, snap: Snapshot, badge: Option<HICON>) {
        let owner = unsafe { FindWindowW(w!("AudioPulseTray.Hidden"), None) }.unwrap_or_default();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.owner = owner;
            s.snap = Some(snap);
            replace_icon(&mut s.badge, badge);
        });
        unsafe {
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("AudioPulse"),
                WS_POPUP | WS_BORDER,
                0,
                0,
                WIDTH,
                400,
                None,
                None,
                Some(self.hinst),
                None,
            ) else {
                return;
            };
            let pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of_val(&pref) as u32,
            );
            STATE.with(|s| s.borrow_mut().hwnd = Some(hwnd));
            relayout(hwnd, true);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }

    pub fn update(&mut self, snap: Snapshot, badge: Option<HICON>) {
        let hwnd = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.snap = Some(snap);
            replace_icon(&mut s.badge, badge);
            s.hwnd
        });
        if let Some(h) = hwnd {
            relayout(h, false);
            unsafe {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
    }

    pub fn close(&mut self) {
        let hwnd = STATE.with(|s| s.borrow().hwnd);
        if let Some(h) = hwnd {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

fn replace_icon(slot: &mut Option<HICON>, new: Option<HICON>) {
    if let Some(old) = std::mem::replace(slot, new) {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
}

/// Hauteur de l'en-tête (zone de déplacement), en px logiques.
const HEADER_H: f32 = 48.0;

/// Mesure le contenu et dimensionne la fenêtre.
///
/// * À l'ouverture (`initial`) : à l'endroit où l'utilisateur l'a laissée
///   pendant la session, sinon au-dessus de la zone de notification.
/// * Lors d'une mise à jour : la fenêtre ne bouge pas, seule sa hauteur
///   change. Si elle touche le bas de l'écran, elle grandit vers le haut.
fn relayout(hwnd: HWND, initial: bool) {
    unsafe {
        let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        let w = (WIDTH as f32 * scale) as i32;
        let (h, saved) = STATE.with(|s| {
            let s = s.borrow();
            let dc = GetDC(Some(hwnd));
            let mut p = Painter::new(dc, scale, w, true);
            p.paint(s.snap.as_ref(), None, s.pinned);
            let h = p.y;
            ReleaseDC(Some(hwnd), dc);
            (h, s.pos)
        });
        let margin = (12.0 * scale) as i32;

        let mut cur = RECT::default();
        let _ = GetWindowRect(hwnd, &mut cur);
        let anchor = if initial {
            match saved {
                Some(p) => p,
                None => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    pt
                }
            }
        } else {
            POINT {
                x: cur.left,
                y: cur.top,
            }
        };
        let mon = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let work = mi.rcWork;
        let h = h.min(work.bottom - work.top - 2 * margin);

        let (x, y) = if initial && saved.is_none() {
            // Barre des tâches en bas (cas courant) : coin bas-droit ; sinon près de la souris.
            let x = anchor.x - w / 2;
            let y = if anchor.y > work.bottom - margin * 4 {
                work.bottom - h - margin
            } else {
                anchor.y + margin
            };
            (x, y)
        } else if initial {
            (anchor.x, anchor.y)
        } else {
            // Collée en bas : on garde le bas fixe, sinon le haut.
            let bottom_docked = cur.bottom >= work.bottom - margin * 2;
            if bottom_docked {
                (cur.left, cur.bottom - h)
            } else {
                (cur.left, cur.top)
            }
        };
        let x = x.clamp(work.left, (work.right - w).max(work.left));
        let y = y.clamp(work.top, (work.bottom - h).max(work.top));
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => {
            // L'en-tête sert de poignée : Windows gère le glisser-déposer.
            let hit = DefWindowProcW(hwnd, msg, wparam, lparam);
            if hit.0 as u32 == HTCLIENT {
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                if (pt.y as f32) < HEADER_H * scale {
                    return LRESULT(HTCAPTION as isize);
                }
            }
            hit
        }
        WM_EXITSIZEMOVE => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            STATE.with(|s| {
                s.borrow_mut().pos = Some(POINT {
                    x: r.left,
                    y: r.top,
                })
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            // Double tampon : aucun scintillement pendant les mises à jour.
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
            let old = SelectObject(mem, bmp.into());
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            STATE.with(|s| {
                let s = s.borrow();
                let mut p = Painter::new(mem, scale, rc.right, false);
                p.fill(rc, C_BG);
                p.paint(s.snap.as_ref(), s.badge, s.pinned);
            });
            let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let pinned = STATE.with(|s| s.borrow().pinned);
                if !pinned {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if vk == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if ctrl && vk == b'C' as u16 {
                let owner = STATE.with(|s| s.borrow().owner);
                let _ = PostMessageW(Some(owner), WM_DETAIL_COPY, WPARAM(0), LPARAM(0));
            } else if vk == b'P' as u16 {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.pinned = !s.pinned;
                });
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            relayout(hwnd, false);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            let owner = STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.hwnd = None;
                s.closed_at = Some(Instant::now());
                replace_icon(&mut s.badge, None);
                s.owner
            });
            let _ = PostMessageW(Some(owner), WM_DETAIL_CLOSED, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------------------
// Dessin
// ---------------------------------------------------------------------------

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const C_BG: COLORREF = rgb(0x20, 0x20, 0x20);
const C_CARD: COLORREF = rgb(0x2b, 0x2b, 0x2b);
const C_LINE: COLORREF = rgb(0x3a, 0x3a, 0x3a);
const C_TEXT: COLORREF = rgb(0xff, 0xff, 0xff);
const C_TEXT2: COLORREF = rgb(0xe0, 0xe0, 0xe0);
const C_MUTED: COLORREF = rgb(0xb8, 0xb8, 0xb8);
const C_BAR_BG: COLORREF = rgb(0x33, 0x33, 0x33);
const C_BAR: COLORREF = rgb(0x4c, 0xc2, 0xff);

fn tone_color(t: Tone) -> COLORREF {
    match t {
        Tone::Ok => rgb(0x9e, 0xe6, 0xa0),
        Tone::Warn => rgb(0xff, 0xb8, 0x70),
        Tone::Bad => rgb(0xff, 0x9a, 0xa4),
        Tone::Bitstream => rgb(0xc7, 0xa3, 0xff),
        Tone::Info => rgb(0xa8, 0xc4, 0xff),
    }
}

fn tone_bg(t: Tone) -> (COLORREF, COLORREF) {
    match t {
        Tone::Bad => (rgb(0x3d, 0x22, 0x26), rgb(0x7a, 0x33, 0x3c)),
        Tone::Warn => (rgb(0x3a, 0x2c, 0x1e), rgb(0x6b, 0x4a, 0x20)),
        Tone::Bitstream => (rgb(0x2c, 0x25, 0x3d), rgb(0x55, 0x40, 0x80)),
        _ => (rgb(0x23, 0x2c, 0x3d), rgb(0x34, 0x4a, 0x70)),
    }
}

struct Fonts {
    small: HFONT,
    body: HFONT,
    bold: HFONT,
    title: HFONT,
    caps: HFONT,
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        let mk = |px: f32, weight: i32| unsafe {
            let face = wide("Segoe UI");
            CreateFontW(
                -((px * scale).round() as i32),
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
                CLEARTYPE_QUALITY,
                0,
                PCWSTR(face.as_ptr()),
            )
        };
        Fonts {
            small: mk(11.5, 400),
            body: mk(13.0, 400),
            bold: mk(14.0, 600),
            title: mk(16.0, 600),
            caps: mk(11.0, 700),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.small, self.body, self.bold, self.title, self.caps] {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

struct Painter {
    dc: HDC,
    s: f32,
    w: i32,
    y: i32,
    dry: bool,
    fonts: Fonts,
}

impl Painter {
    fn new(dc: HDC, scale: f32, width: i32, dry: bool) -> Painter {
        unsafe {
            SetBkMode(dc, TRANSPARENT);
        }
        Painter {
            dc,
            s: scale,
            w: width,
            y: 0,
            dry,
            fonts: Fonts::new(scale),
        }
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    fn fill(&self, r: RECT, c: COLORREF) {
        if self.dry {
            return;
        }
        unsafe {
            let b = CreateSolidBrush(c);
            FillRect(self.dc, &r, b);
            let _ = DeleteObject(b.into());
        }
    }

    fn round_rect(&self, r: RECT, fill: COLORREF, border: Option<COLORREF>, radius: f32) {
        if self.dry {
            return;
        }
        unsafe {
            let b = CreateSolidBrush(fill);
            let pen = match border {
                Some(c) => CreatePen(PS_SOLID, self.px(1.0).max(1), c),
                None => CreatePen(PS_SOLID, 1, fill),
            };
            let ob = SelectObject(self.dc, b.into());
            let op = SelectObject(self.dc, pen.into());
            let d = self.px(radius * 2.0);
            let _ = RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d);
            SelectObject(self.dc, ob);
            SelectObject(self.dc, op);
            let _ = DeleteObject(b.into());
            let _ = DeleteObject(pen.into());
        }
    }

    /// Écrit `text` dans le rectangle (x0..x1, y), renvoie la hauteur utilisée.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &self,
        text: &str,
        font: HFONT,
        color: COLORREF,
        x0: i32,
        x1: i32,
        y: i32,
        flags: DRAW_TEXT_FORMAT,
    ) -> i32 {
        if text.is_empty() {
            return 0;
        }
        unsafe {
            let old = SelectObject(self.dc, font.into());
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: y + 10_000,
            };
            DrawTextW(self.dc, &mut buf, &mut r, flags | DT_CALCRECT | DT_NOPREFIX);
            let h = r.bottom - r.top;
            if !self.dry {
                SetTextColor(self.dc, color);
                let mut r2 = RECT {
                    left: x0,
                    top: y,
                    right: x1,
                    bottom: y + h,
                };
                DrawTextW(self.dc, &mut buf, &mut r2, flags | DT_NOPREFIX);
            }
            SelectObject(self.dc, old);
            h
        }
    }

    fn text_width(&self, text: &str, font: HFONT) -> i32 {
        unsafe {
            let old = SelectObject(self.dc, font.into());
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT {
                left: 0,
                top: 0,
                right: 10_000,
                bottom: 100,
            };
            DrawTextW(
                self.dc,
                &mut buf,
                &mut r,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
            r.right
        }
    }

    fn caps_header(&mut self, left: &str, right: &str, x0: i32, x1: i32) {
        let h = self.text(
            left,
            self.fonts.caps,
            C_MUTED,
            x0,
            x1,
            self.y,
            DT_LEFT | DT_SINGLELINE,
        );
        self.text(
            right,
            self.fonts.caps,
            C_MUTED,
            x0,
            x1,
            self.y,
            DT_RIGHT | DT_SINGLELINE,
        );
        self.y += h + self.px(4.0);
    }

    fn paint(&mut self, snap: Option<&Snapshot>, badge: Option<HICON>, pinned: bool) {
        let pad = self.px(16.0);
        let x0 = pad;
        let x1 = self.w - pad;
        let gap = self.px(12.0);
        self.y = self.px(14.0);

        let Some(s) = snap else {
            self.text(
                "Démarrage…",
                self.fonts.body,
                C_TEXT,
                x0,
                x1,
                self.y,
                DT_LEFT,
            );
            self.y += self.px(40.0);
            return;
        };

        // En-tête : icône, nom, statut.
        let icon_sz = self.px(22.0);
        if let (Some(ic), false) = (badge, self.dry) {
            unsafe {
                let _ = DrawIconEx(
                    self.dc, x0, self.y, ic, icon_sz, icon_sz, 0, None, DI_NORMAL,
                );
            }
        }
        let th = self.text(
            "AudioPulse",
            self.fonts.bold,
            C_TEXT,
            x0 + icon_sz + self.px(10.0),
            x1,
            self.y + self.px(1.0),
            DT_LEFT | DT_SINGLELINE,
        );
        let status = if pinned {
            format!("{} · épinglée", s.status_line)
        } else {
            s.status_line.clone()
        };
        self.text(
            &status,
            self.fonts.small,
            C_MUTED,
            x0,
            x1,
            self.y + self.px(3.0),
            DT_RIGHT | DT_SINGLELINE,
        );
        self.y += icon_sz.max(th) + gap;

        // Étapes.
        for st in &s.stages {
            if let Some((a, tone)) = &st.arrow {
                let h = self.text(
                    &format!("↓  {a}"),
                    self.fonts.small,
                    tone_color(*tone),
                    x0 + self.px(10.0),
                    x1,
                    self.y,
                    DT_LEFT | DT_WORDBREAK,
                );
                self.y += h + self.px(6.0);
            }
            let top = self.y;
            let ip = self.px(12.0);
            let (cx0, cx1) = (x0 + ip, x1 - ip);
            // Mesure à blanc puis dessin : le fond de carte doit précéder le texte.
            let inner = |p: &mut Painter, y0: i32| -> i32 {
                let mut y = y0;
                let h = p.text(
                    &st.step.to_uppercase(),
                    p.fonts.caps,
                    C_MUTED,
                    cx0,
                    cx1,
                    y,
                    DT_LEFT | DT_SINGLELINE,
                );
                p.text(
                    &st.via.to_uppercase(),
                    p.fonts.caps,
                    C_MUTED,
                    cx0,
                    cx1,
                    y,
                    DT_RIGHT | DT_SINGLELINE,
                );
                y += h + p.px(4.0);
                if let Some(b) = &st.codec_badge {
                    // Badge typographique neutre : le nom du format, pas son logo.
                    let tw = p.text_width(b, p.fonts.caps);
                    let bh = p.px(20.0);
                    let r = RECT {
                        left: cx0,
                        top: y,
                        right: (cx0 + tw + p.px(16.0)).min(cx1),
                        bottom: y + bh,
                    };
                    p.round_rect(r, C_CARD, Some(C_TEXT), 3.0);
                    p.text(
                        b,
                        p.fonts.caps,
                        C_TEXT,
                        r.left,
                        r.right,
                        y + p.px(3.0),
                        DT_CENTER | DT_SINGLELINE,
                    );
                    y += bh + p.px(5.0);
                }
                y += p.text(
                    &st.title,
                    p.fonts.title,
                    C_TEXT,
                    cx0,
                    cx1,
                    y,
                    DT_LEFT | DT_WORDBREAK,
                );
                y += p.text(
                    &st.line,
                    p.fonts.body,
                    C_TEXT2,
                    cx0,
                    cx1,
                    y + p.px(2.0),
                    DT_LEFT | DT_WORDBREAK,
                ) + p.px(2.0);
                y += p.text(
                    &st.sub,
                    p.fonts.small,
                    C_MUTED,
                    cx0,
                    cx1,
                    y + p.px(2.0),
                    DT_LEFT | DT_WORDBREAK,
                ) + p.px(2.0);
                y
            };
            let was_dry = self.dry;
            self.dry = true;
            let bottom = inner(self, top + ip) + ip;
            self.dry = was_dry;
            self.round_rect(
                RECT {
                    left: x0,
                    top,
                    right: x1,
                    bottom,
                },
                C_CARD,
                Some(C_LINE),
                8.0,
            );
            inner(self, top + ip);
            self.y = bottom + self.px(8.0);
        }
        self.y += gap - self.px(8.0);

        // Carte des canaux : utile dès qu'une source ou une installation est connue.
        let show_map = !s.map.is_empty()
            && (s.declared_label.is_some() || s.map.iter().any(|r| r.source.is_some()));
        if show_map {
            let right = s
                .declared_label
                .as_ref()
                .map(|d| format!("INSTALLATION : {d}"))
                .unwrap_or_default();
            self.caps_header("CARTE DES CANAUX", &right, x0, x1);
            let c1 = x0 + self.px(10.0);
            let c2 = x0 + self.px(70.0);
            let c3 = x0 + (x1 - x0) * 55 / 100;
            let row_h = self.px(22.0);
            let top = self.y;
            let rows = s.map.len() as i32 + 1;
            self.round_rect(
                RECT {
                    left: x0,
                    top,
                    right: x1,
                    bottom: top + rows * row_h + self.px(4.0),
                },
                C_BG,
                Some(C_LINE),
                8.0,
            );
            let mut y = top + self.px(3.0);
            for (txt, x) in [("Source", c1), ("Windows", c2), ("Enceinte", c3)] {
                self.text(
                    txt,
                    self.fonts.small,
                    C_MUTED,
                    x,
                    x1,
                    y + self.px(3.0),
                    DT_LEFT | DT_SINGLELINE,
                );
            }
            y += row_h;
            for r in &s.map {
                let src = r.source.map(channels::short_name).unwrap_or("—");
                let (win_txt, win_c, spk_txt, spk_c) = match &r.route {
                    Route::Merged(to) => (
                        format!("→ fusionné dans {to}"),
                        tone_color(Tone::Warn),
                        "—".to_string(),
                        C_MUTED,
                    ),
                    Route::Void => (
                        r.windows
                            .map(channels::short_name)
                            .unwrap_or("?")
                            .to_string(),
                        C_TEXT2,
                        "✕ aucune enceinte".to_string(),
                        tone_color(Tone::Bad),
                    ),
                    Route::Silent => (
                        format!(
                            "{} (muet)",
                            r.windows.map(channels::short_name).unwrap_or("?")
                        ),
                        C_MUTED,
                        r.speaker.clone().unwrap_or_else(|| "—".into()),
                        C_MUTED,
                    ),
                    Route::Ok => (
                        r.windows
                            .map(channels::short_name)
                            .unwrap_or("?")
                            .to_string(),
                        C_TEXT2,
                        r.speaker.clone().unwrap_or_else(|| "—".into()),
                        C_TEXT2,
                    ),
                };
                self.fill(
                    RECT {
                        left: x0 + self.px(1.0),
                        top: y,
                        right: x1 - self.px(1.0),
                        bottom: y + self.px(1.0),
                    },
                    C_LINE,
                );
                self.text(
                    src,
                    self.fonts.bold,
                    C_TEXT,
                    c1,
                    c2,
                    y + self.px(3.0),
                    DT_LEFT | DT_SINGLELINE,
                );
                self.text(
                    &win_txt,
                    self.fonts.body,
                    win_c,
                    c2,
                    c3,
                    y + self.px(3.0),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                self.text(
                    &spk_txt,
                    self.fonts.body,
                    spk_c,
                    c3,
                    x1 - self.px(6.0),
                    y + self.px(3.0),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                y += row_h;
            }
            self.y = y + self.px(4.0) + gap;
        }

        // Niveaux par canal.
        if !s.meters.is_empty() {
            self.caps_header("NIVEAU PAR CANAL (SORTIE WINDOWS)", "", x0, x1);
            let n = s.meters.len() as i32;
            let g = self.px(6.0);
            let bw = ((x1 - x0) - g * (n - 1)) / n.max(1);
            let bh = self.px(46.0);
            for (i, m) in s.meters.iter().enumerate() {
                let bx = x0 + i as i32 * (bw + g);
                self.round_rect(
                    RECT {
                        left: bx,
                        top: self.y,
                        right: bx + bw,
                        bottom: self.y + bh,
                    },
                    C_BAR_BG,
                    None,
                    3.0,
                );
                // Échelle en dB (−60..0) : plus parlante qu'une échelle linéaire.
                let db = if m.level > 0.0 {
                    20.0 * m.level.log10()
                } else {
                    -60.0
                };
                let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                let fh = (bh as f32 * frac) as i32;
                if fh > 0 {
                    self.round_rect(
                        RECT {
                            left: bx,
                            top: self.y + bh - fh,
                            right: bx + bw,
                            bottom: self.y + bh,
                        },
                        C_BAR,
                        None,
                        3.0,
                    );
                }
                self.text(
                    m.name,
                    self.fonts.small,
                    C_MUTED,
                    bx,
                    bx + bw,
                    self.y + bh + self.px(3.0),
                    DT_CENTER | DT_SINGLELINE,
                );
            }
            self.y += bh + self.px(20.0) + gap;
        }

        // Alertes.
        for (wtxt, tone) in &s.warnings {
            let (bg, border) = tone_bg(*tone);
            let ip = self.px(10.0);
            let was_dry = self.dry;
            self.dry = true;
            let h = self.text(
                wtxt,
                self.fonts.small,
                tone_color(*tone),
                x0 + ip,
                x1 - ip,
                0,
                DT_LEFT | DT_WORDBREAK,
            );
            self.dry = was_dry;
            self.round_rect(
                RECT {
                    left: x0,
                    top: self.y,
                    right: x1,
                    bottom: self.y + h + 2 * ip,
                },
                bg,
                Some(border),
                8.0,
            );
            self.text(
                wtxt,
                self.fonts.small,
                tone_color(*tone),
                x0 + ip,
                x1 - ip,
                self.y + ip,
                DT_LEFT | DT_WORDBREAK,
            );
            self.y += h + 2 * ip + self.px(8.0);
        }

        // Applis qui émettent du son.
        if !s.apps.is_empty() {
            self.y += self.px(4.0);
            self.caps_header("APPLIS QUI ÉMETTENT DU SON", "", x0, x1);
            let name_w = self.px(150.0);
            for a in &s.apps {
                let h = self.text(
                    &a.name,
                    self.fonts.body,
                    C_TEXT2,
                    x0,
                    x0 + name_w - self.px(8.0),
                    self.y,
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                let bar_y = self.y + h / 2 - self.px(3.0);
                let bx0 = x0 + name_w;
                self.round_rect(
                    RECT {
                        left: bx0,
                        top: bar_y,
                        right: x1,
                        bottom: bar_y + self.px(6.0),
                    },
                    C_BAR_BG,
                    None,
                    3.0,
                );
                let db = if a.peak > 0.0 {
                    20.0 * a.peak.log10()
                } else {
                    -60.0
                };
                let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                let fw = ((x1 - bx0) as f32 * frac) as i32;
                if fw > 0 {
                    self.round_rect(
                        RECT {
                            left: bx0,
                            top: bar_y,
                            right: bx0 + fw,
                            bottom: bar_y + self.px(6.0),
                        },
                        C_BAR,
                        None,
                        3.0,
                    );
                }
                self.y += h + self.px(4.0);
            }
            self.y += gap;
        }

        // Historique des changements de format (5 derniers).
        if !s.history.is_empty() {
            self.caps_header("HISTORIQUE", "", x0, x1);
            let tw = self.text_width("00:00:00", self.fonts.small) + self.px(10.0);
            for (t, h) in s.history.iter().take(5) {
                self.text(
                    t,
                    self.fonts.small,
                    C_MUTED,
                    x0,
                    x0 + tw,
                    self.y,
                    DT_LEFT | DT_SINGLELINE,
                );
                let hh = self.text(
                    h,
                    self.fonts.small,
                    C_TEXT2,
                    x0 + tw,
                    x1,
                    self.y,
                    DT_LEFT | DT_WORDBREAK,
                );
                self.y += hh + self.px(4.0);
            }
            self.y += gap;
        }

        // Pied : raccourcis.
        self.fill(
            RECT {
                left: x0,
                top: self.y,
                right: x1,
                bottom: self.y + self.px(1.0),
            },
            C_LINE,
        );
        self.y += self.px(8.0);
        let pin = if pinned {
            "P désépingler"
        } else {
            "P épingler"
        };
        let h = self.text(
            &format!("En-tête : déplacer · Ctrl+C copier · {pin} · Échap"),
            self.fonts.small,
            C_MUTED,
            x0,
            x1,
            self.y,
            DT_LEFT | DT_SINGLELINE,
        );
        self.y += h + self.px(14.0);
    }
}
