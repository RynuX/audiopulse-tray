//! Fenêtre de détail (clic gauche) : le trajet du son en 3 étapes, la carte
//! des canaux, les niveaux par canal et les applis qui émettent du son.
//!
//! Win32 + GDI pur, double tampon, thème sombre. Se ferme en perdant le focus
//! sauf si elle est épinglée (touche P). Échap ferme, Ctrl+C copie le résumé.

use super::util::wide;
use crate::channels;
use crate::model::{Snapshot, Stage, TileKind, Tone, TrackRow};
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
    /// Sections dépliées (pistes, historique), gardées pour la session.
    open: Folds,
    /// Zones cliquables des en-têtes repliables, mesurées au dernier dessin.
    hits: Vec<(RECT, Fold)>,
}

/// Sections repliables de la fenêtre.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fold {
    Tracks,
    History,
}

#[derive(Clone, Copy, Default)]
struct Folds {
    tracks: bool,
    history: bool,
}

impl Folds {
    fn get(&self, f: Fold) -> bool {
        match f {
            Fold::Tracks => self.tracks,
            Fold::History => self.history,
        }
    }
    fn toggle(&mut self, f: Fold) {
        match f {
            Fold::Tracks => self.tracks = !self.tracks,
            Fold::History => self.history = !self.history,
        }
    }
}

/// Glyphes de la police Segoe MDL2 Assets (Windows 10 et 11).
mod glyph {
    pub const PLAY: char = '\u{E768}';
    pub const EQUALIZER: char = '\u{E9E9}';
    pub const SPEAKERS: char = '\u{E7F5}';
    pub const HEADPHONE: char = '\u{E7F6}';
    pub const AUDIO: char = '\u{E8D6}';
    pub const HOME: char = '\u{E80F}';
    pub const CHART: char = '\u{E9D2}';
    pub const APPS: char = '\u{ECAA}';
    pub const HISTORY: char = '\u{E81C}';
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    pub const CHEVRON_DOWN: char = '\u{E70D}';
}

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State { hwnd: None, owner: HWND(std::ptr::null_mut()), snap: None, badge: None, pinned: false, closed_at: None, pos: None, open: Folds { tracks: false, history: false }, hits: Vec::new() })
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
            p.open = s.open;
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
                let hits = {
                    let s = s.borrow();
                    let mut p = Painter::new(mem, scale, rc.right, false);
                    p.open = s.open;
                    p.fill(rc, C_BG);
                    p.paint(s.snap.as_ref(), s.badge, s.pinned);
                    std::mem::take(&mut p.hits)
                };
                s.borrow_mut().hits = hits;
            });
            let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let hit = STATE.with(|s| fold_at(&s.borrow().hits, pt));
            if let Some(f) = hit {
                STATE.with(|s| s.borrow_mut().open.toggle(f));
                relayout(hwnd, false);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            let over = STATE.with(|s| fold_at(&s.borrow().hits, pt).is_some());
            if over {
                if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(c));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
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

/// Pictogramme d'une étape : lecture, mixeur, enceintes ou casque.
fn stage_glyph(st: &Stage) -> char {
    if st.step.starts_with('1') {
        glyph::PLAY
    } else if st.step.starts_with('2') {
        glyph::EQUALIZER
    } else {
        // Type déclaré par le pilote (« Casque »), sinon le nom du périphérique.
        let t = format!("{} {}", st.via, st.title).to_lowercase();
        if [
            "casque",
            "headphone",
            "headset",
            "écouteur",
            "earbud",
            "buds",
        ]
        .iter()
        .any(|k| t.contains(k))
        {
            glyph::HEADPHONE
        } else {
            glyph::SPEAKERS
        }
    }
}

fn fold_at(hits: &[(RECT, Fold)], pt: POINT) -> Option<Fold> {
    hits.iter()
        .find(|(r, _)| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom)
        .map(|(_, f)| *f)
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

/// Hauteur du plan de la pièce, en px logiques.
const ROOM_H: f32 = 190.0;
/// Pseudo-bit pour placer l'auditeur.
const LISTENER: u32 = 0;

/// Place de chaque canal sur le plan (0..1, l'avant en haut).
fn room_pos(bit: u32) -> (f32, f32) {
    match bit {
        LISTENER => (0.5, 0.56),
        0x1 => (0.12, 0.06),     // FL
        0x2 => (0.88, 0.06),     // FR
        0x4 => (0.5, 0.0),       // C
        0x8 => (0.70, 0.22),     // LFE
        0x40 => (0.31, 0.02),    // FLC
        0x80 => (0.69, 0.02),    // FRC
        0x200 => (0.0, 0.56),    // SL
        0x400 => (1.0, 0.56),    // SR
        0x10 => (0.16, 1.0),     // BL
        0x20 => (0.84, 1.0),     // BR
        0x100 => (0.5, 1.0),     // BC
        0x1000 => (0.28, 0.38),  // TFL
        0x2000 => (0.5, 0.22),   // TFC
        0x4000 => (0.72, 0.38),  // TFR
        0x800 => (0.5, 0.38),    // TC
        0x8000 => (0.28, 0.80),  // TBL
        0x10000 => (0.5, 0.80),  // TBC
        0x20000 => (0.72, 0.80), // TBR
        _ => (0.5, 0.5),
    }
}

fn blend(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u8 {
        let x = ((a.0 >> shift) & 0xff) as f32;
        let y = ((b.0 >> shift) & 0xff) as f32;
        (x + (y - x) * t).round() as u8
    };
    rgb(ch(0), ch(8), ch(16))
}

struct Fonts {
    small: HFONT,
    body: HFONT,
    bold: HFONT,
    title: HFONT,
    caps: HFONT,
    /// Pictogrammes (Segoe MDL2 Assets).
    icons: HFONT,
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        let mk_face = |face: &str, px: f32, weight: i32| unsafe {
            let face = wide(face);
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
        let mk = |px: f32, weight: i32| mk_face("Segoe UI", px, weight);
        Fonts {
            icons: mk_face("Segoe MDL2 Assets", 13.0, 400),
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
            for f in [
                self.small, self.body, self.bold, self.title, self.caps, self.icons,
            ] {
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
    open: Folds,
    hits: Vec<(RECT, Fold)>,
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
            open: Folds::default(),
            hits: Vec::new(),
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

    /// Hauteur d'une ligne dans cette police.
    fn text_height(&self, font: HFONT) -> i32 {
        unsafe {
            let old = SelectObject(self.dc, font.into());
            let mut buf: Vec<u16> = "Ag".encode_utf16().collect();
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
            r.bottom
        }
    }

    /// Pictogramme suivi du texte ; renvoie l'abscisse où commence le texte.
    fn icon(&self, g: char, color: COLORREF, x: i32, y: i32) -> i32 {
        let t = g.to_string();
        self.text(
            &t,
            self.fonts.icons,
            color,
            x,
            x + self.px(20.0),
            y,
            DT_LEFT | DT_SINGLELINE,
        );
        x + self.text_width(&t, self.fonts.icons) + self.px(7.0)
    }

    /// En-tête repliable : chevron, pictogramme, titre ; résumé à droite.
    fn fold_header(&mut self, f: Fold, g: char, left: &str, right: &str, x0: i32, x1: i32) {
        let open = self.open.get(f);
        let top = self.y;
        let chev = if open {
            glyph::CHEVRON_DOWN
        } else {
            glyph::CHEVRON_RIGHT
        };
        let tx = self.icon(chev, C_MUTED, x0, self.y + self.px(1.0));
        let tx = self.icon(g, C_TEXT2, tx, self.y);
        let h = self
            .text(
                left,
                self.fonts.caps,
                C_MUTED,
                tx,
                x1,
                self.y + self.px(1.0),
                DT_LEFT | DT_SINGLELINE,
            )
            .max(self.text_height(self.fonts.icons));
        self.text(
            right,
            self.fonts.caps,
            C_MUTED,
            x0,
            x1,
            self.y + self.px(1.0),
            DT_RIGHT | DT_SINGLELINE,
        );
        self.hits.push((
            RECT {
                left: x0,
                top: top - self.px(4.0),
                right: x1,
                bottom: top + h + self.px(4.0),
            },
            f,
        ));
        self.y += h + self.px(if open { 6.0 } else { 0.0 });
    }

    fn caps_header_icon(&mut self, g: Option<char>, left: &str, right: &str, x0: i32, x1: i32) {
        let tx = match g {
            Some(g) => self.icon(g, C_TEXT2, x0, self.y - self.px(1.0)),
            None => x0,
        };
        let h = self.text(
            left,
            self.fonts.caps,
            C_MUTED,
            tx,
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

    /// Dessine les canaux à leur place autour de l'auditeur.
    fn room(&self, s: &Snapshot, left: i32, top: i32, w: i32, h: i32) {
        let tw = self.px(46.0);
        let th = self.px(24.0);
        let center = |bit: u32| -> (i32, i32) {
            let (fx, fy) = room_pos(bit);
            let x = left + tw / 2 + 4 + ((w - tw - 8) as f32 * fx) as i32;
            let y = top + th / 2 + 4 + ((h - th - 8) as f32 * fy) as i32;
            (x, y)
        };
        // Auditeur.
        let (lx, ly) = center(LISTENER);
        let r = self.px(7.0);
        self.round_rect(
            RECT {
                left: lx - r,
                top: ly - r,
                right: lx + r,
                bottom: ly + r,
            },
            C_CARD,
            Some(C_LINE),
            7.0,
        );
        // Flèches de fusion d'abord, sous les tuiles.
        let warn = tone_color(Tone::Warn);
        for t in &s.room {
            if let TileKind::Merged(targets) = &t.kind {
                let from = center(t.bit);
                for to_bit in targets {
                    let to = center(*to_bit);
                    self.arrow(from, to, tw, th, warn);
                }
            }
        }
        for t in &s.room {
            let (cx, cy) = center(t.bit);
            let rc = RECT {
                left: cx - tw / 2,
                top: cy - th / 2,
                right: cx + tw / 2,
                bottom: cy + th / 2,
            };
            let db = if t.level > 0.0 {
                20.0 * t.level.log10()
            } else {
                -60.0
            };
            let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
            let name = channels::short_name(t.bit);
            let (fill, border, text, label) = match &t.kind {
                TileKind::Active => (
                    blend(C_CARD, C_BAR, 0.35 + 0.65 * frac),
                    None,
                    C_TEXT,
                    name.to_string(),
                ),
                TileKind::Upmix => {
                    let c = tone_color(Tone::Info);
                    (
                        blend(C_CARD, c, 0.25 + 0.5 * frac),
                        Some(c),
                        C_TEXT,
                        name.to_string(),
                    )
                }
                TileKind::Void => {
                    let c = tone_color(Tone::Bad);
                    (tone_bg(Tone::Bad).0, Some(c), c, format!("✕ {name}"))
                }
                TileKind::Off => (C_BG, Some(C_LINE), C_MUTED, name.to_string()),
                TileKind::Merged(_) => (C_BG, None, warn, name.to_string()),
            };
            self.round_rect(rc, fill, border, 4.0);
            if matches!(t.kind, TileKind::Merged(_)) {
                self.dashed_rect(rc, warn);
            }
            self.text(
                &label,
                self.fonts.caps,
                text,
                rc.left,
                rc.right,
                cy - self.px(7.0),
                DT_CENTER | DT_SINGLELINE,
            );
        }
    }

    fn dashed_rect(&self, r: RECT, c: COLORREF) {
        if self.dry {
            return;
        }
        unsafe {
            let pen = CreatePen(PS_DOT, 1, c);
            let op = SelectObject(self.dc, pen.into());
            let ob = SelectObject(self.dc, GetStockObject(NULL_BRUSH));
            let _ = Rectangle(self.dc, r.left, r.top, r.right, r.bottom);
            SelectObject(self.dc, ob);
            SelectObject(self.dc, op);
            let _ = DeleteObject(pen.into());
        }
    }

    /// Flèche d'un bord de tuile à l'autre.
    fn arrow(&self, from: (i32, i32), to: (i32, i32), tw: i32, th: i32, c: COLORREF) {
        if self.dry {
            return;
        }
        let (dx, dy) = ((to.0 - from.0) as f32, (to.1 - from.1) as f32);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.0 {
            return;
        }
        let (ux, uy) = (dx / len, dy / len);
        // Distance du centre au bord d'une tuile dans cette direction.
        let edge = |hw: f32, hh: f32| -> f32 {
            let tx = if ux.abs() > 1e-3 {
                hw / ux.abs()
            } else {
                f32::MAX
            };
            let ty = if uy.abs() > 1e-3 {
                hh / uy.abs()
            } else {
                f32::MAX
            };
            tx.min(ty)
        };
        let e = edge(tw as f32 / 2.0, th as f32 / 2.0) + self.px(2.0) as f32;
        let a = (from.0 as f32 + ux * e, from.1 as f32 + uy * e);
        let b = (to.0 as f32 - ux * e, to.1 as f32 - uy * e);
        let head = self.px(7.0) as f32;
        let wing = self.px(4.0) as f32;
        let base = (b.0 - ux * head, b.1 - uy * head);
        let p1 = POINT {
            x: (base.0 - uy * wing) as i32,
            y: (base.1 + ux * wing) as i32,
        };
        let p2 = POINT {
            x: (base.0 + uy * wing) as i32,
            y: (base.1 - ux * wing) as i32,
        };
        unsafe {
            let pen = CreatePen(PS_SOLID, self.px(1.5).max(1), c);
            let brush = CreateSolidBrush(c);
            let op = SelectObject(self.dc, pen.into());
            let ob = SelectObject(self.dc, brush.into());
            let _ = MoveToEx(self.dc, a.0 as i32, a.1 as i32, None);
            let _ = LineTo(self.dc, base.0 as i32, base.1 as i32);
            let pts = [
                POINT {
                    x: b.0 as i32,
                    y: b.1 as i32,
                },
                p1,
                p2,
            ];
            let _ = Polygon(self.dc, &pts);
            SelectObject(self.dc, ob);
            SelectObject(self.dc, op);
            let _ = DeleteObject(pen.into());
            let _ = DeleteObject(brush.into());
        }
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
                let g = stage_glyph(st);
                let sx = p.icon(g, C_TEXT2, cx0, y - p.px(1.0));
                let h = p.text(
                    &st.step.to_uppercase(),
                    p.fonts.caps,
                    C_MUTED,
                    sx,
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
                // Mention courte à droite du titre, sur la même ligne.
                let mut tx1 = cx1;
                if !st.aside.is_empty() {
                    let aw = p.text_width(&st.aside, p.fonts.small);
                    let th = p.text_height(p.fonts.title);
                    let ah = p.text_height(p.fonts.small);
                    p.text(
                        &st.aside,
                        p.fonts.small,
                        C_MUTED,
                        cx1 - aw,
                        cx1,
                        y + (th - ah).max(0) * 2 / 3,
                        DT_RIGHT | DT_SINGLELINE,
                    );
                    tx1 = cx1 - aw - p.px(10.0);
                }
                y += p.text(
                    &st.title,
                    p.fonts.title,
                    C_TEXT,
                    cx0,
                    tx1,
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

        // Pistes audio du média : toutes, la jouée en évidence.
        if !s.tracks.is_empty() {
            let right = if s.tracks.iter().any(|t| t.active) {
                "▶ JOUÉE"
            } else {
                "▶ SUPPOSÉE (PISTE PAR DÉFAUT)"
            };
            let n = s.tracks.len();
            let summary = if self.open.tracks {
                right.to_string()
            } else if n > 1 {
                format!("{n} PISTES")
            } else {
                "1 PISTE".to_string()
            };
            self.fold_header(
                Fold::Tracks,
                glyph::AUDIO,
                "PISTES AUDIO DU MÉDIA",
                &summary,
                x0,
                x1,
            );
            let row_h = self.px(24.0);
            let split = x0 + (x1 - x0) * 52 / 100;
            let shown: &[TrackRow] = if self.open.tracks { &s.tracks } else { &[] };
            for t in shown {
                let on = t.active || t.assumed;
                if on {
                    let (bg, border) = tone_bg(Tone::Info);
                    self.round_rect(
                        RECT {
                            left: x0,
                            top: self.y,
                            right: x1,
                            bottom: self.y + row_h,
                        },
                        bg,
                        Some(border),
                        5.0,
                    );
                }
                let (font, color) = if on {
                    (self.fonts.bold, C_TEXT)
                } else {
                    (self.fonts.body, C_MUTED)
                };
                let mark = if on { "▶ " } else { "    " };
                self.text(
                    &format!("{mark}{}", t.label),
                    font,
                    color,
                    x0 + self.px(8.0),
                    split - self.px(6.0),
                    self.y + self.px(3.0),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                self.text(
                    &t.detail,
                    self.fonts.body,
                    if on { C_TEXT2 } else { C_MUTED },
                    split,
                    x1 - self.px(8.0),
                    self.y + self.px(3.0),
                    DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                self.y += row_h + self.px(2.0);
            }
            self.y += gap;
        }

        // Plan de la pièce : les canaux de l'appli suivie, à leur place.
        if !s.room.is_empty() {
            self.caps_header_icon(
                Some(glyph::HOME),
                &s.room_title.0.to_uppercase(),
                &s.room_title.1.to_uppercase(),
                x0,
                x1,
            );
            let h = self.px(ROOM_H);
            let top = self.y;
            self.round_rect(
                RECT {
                    left: x0,
                    top,
                    right: x1,
                    bottom: top + h,
                },
                C_BG,
                Some(C_LINE),
                8.0,
            );
            self.room(s, x0, top, x1 - x0, h);
            self.y = top + h + self.px(6.0);
            // Légende : seulement ce qui est à l'écran.
            let mut legend: Vec<&str> = Vec::new();
            let has = |f: &dyn Fn(&TileKind) -> bool| s.room.iter().any(|t| f(&t.kind));
            if has(&|k| matches!(k, TileKind::Active)) {
                legend.push("plein : actif");
            }
            if has(&|k| matches!(k, TileKind::Off)) {
                legend.push("vide : muet");
            }
            if has(&|k| matches!(k, TileKind::Merged(_))) {
                legend.push("pointillé → fusionné dans");
            }
            if has(&|k| matches!(k, TileKind::Upmix)) {
                legend.push("bleu : ajouté (upmix)");
            }
            if has(&|k| matches!(k, TileKind::Void)) {
                legend.push("rouge : sans enceinte");
            }
            let lh = self.text(
                &legend.join(" · "),
                self.fonts.small,
                C_MUTED,
                x0,
                x1,
                self.y,
                DT_LEFT | DT_WORDBREAK,
            );
            self.y += lh + gap;
        }

        // Niveaux par canal.
        if !s.meters.is_empty() {
            self.caps_header_icon(
                Some(glyph::CHART),
                "NIVEAU PAR CANAL (SORTIE WINDOWS)",
                "",
                x0,
                x1,
            );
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
            self.caps_header_icon(Some(glyph::APPS), "APPLIS QUI ÉMETTENT DU SON", "", x0, x1);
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
            let summary = if self.open.history {
                String::new()
            } else {
                // Replié : l'heure du dernier changement.
                s.history
                    .first()
                    .map(|(t, _)| format!("DERNIER : {t}"))
                    .unwrap_or_default()
            };
            self.fold_header(
                Fold::History,
                glyph::HISTORY,
                "HISTORIQUE",
                &summary,
                x0,
                x1,
            );
            let tw = self.text_width("00:00:00", self.fonts.small) + self.px(10.0);
            let n = if self.open.history { 5 } else { 0 };
            for (t, h) in s.history.iter().take(n) {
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
