//! Fenêtre d'options (menu › Options…) : tout `config.toml` sans l'ouvrir.
//!
//! Même dessin GDI que la fenêtre de détail. Chaque réglage est enregistré
//! aussitôt : il n'y a ni « OK » ni « Annuler ». Le contenu des pages est dans
//! `crate::options`. Clavier : Tab ou flèches, Espace, Échap ferme.

use super::detail::{
    blend, Fonts, Painter, C_BAR, C_BAR_BG, C_BG, C_CARD, C_EDGE, C_LINE, C_MUTED, C_NEUTRAL,
    C_ORANGE, C_TEXT, C_TEXT2, C_VIOLET,
};
use super::upmix_engine::SharedStatus;
use super::util;
use super::{app, appinfo, rules};
use crate::config::{self, Config};
use crate::options::{self, Action, Control, Env, Field, Page, Row, Toggle};
use crate::rules::KnownApp;
use crate::vlc_module;
use std::cell::RefCell;
use std::path::PathBuf;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Un réglage a changé : le propriétaire relit la configuration.
pub const WM_OPTIONS_CHANGED: u32 = WM_APP + 20;

const CLASS: PCWSTR = w!("AudioPulseTray.Options");
/// Zone client, en px logiques.
const WIDTH: f32 = 640.0;
const HEIGHT: f32 = 452.0;
/// Colonne des pages.
const SIDE: f32 = 148.0;
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
/// Sélection dans un EDIT (rangé dans `Win32_UI_Controls`, inutile sinon).
const EM_SETSEL: u32 = 0x00B1;
/// Relit ce qui peut changer ailleurs (fichier, menu, sortie audio).
const TIMER: usize = 1;

#[derive(Clone, PartialEq)]
enum Target {
    Act(Action),
    Edit(Field),
}

struct Hit {
    rect: RECT,
    target: Target,
}

struct State {
    hwnd: HWND,
    owner: HWND,
    path: PathBuf,
    upmix: SharedStatus,
    icon: Option<HICON>,
    cfg: Config,
    cfg_error: Option<String>,
    env: Env,
    /// Chemins des applis connues, pour leurs icônes.
    apps: Vec<KnownApp>,
    page: Page,
    hits: Vec<Hit>,
    /// Élément visé au clavier (indice dans `hits`), entouré à l'écran.
    focus: Option<usize>,
    /// Élément sur lequel le bouton de la souris a été enfoncé.
    pressed: Option<Target>,
    edits: Vec<(Field, HWND)>,
    fonts: Fonts,
    brush: HBRUSH,
    /// Défilement de la page, en px.
    scroll: i32,
    /// Défilement maximal, calculé en dessinant.
    scroll_max: i32,
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.brush.into());
            if let Some(i) = self.icon.take() {
                let _ = DestroyIcon(i);
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Les contrôles de Windows renvoient des messages pendant nos appels : ne
/// jamais appeler l'API des fenêtres à l'intérieur de `f`.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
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

fn read_env(upmix: &SharedStatus) -> (Env, Vec<KnownApp>) {
    let up = upmix.lock().map(|u| u.clone()).unwrap_or_default();
    let r = rules::info();
    let titles = r
        .apps
        .iter()
        .filter_map(|a| Some((a.name.clone(), appinfo::title(&a.path)?)))
        .collect();
    let env = Env {
        autostart: util::autostart_enabled(),
        vlc_module: vlc_module::installed(),
        cable: up.cable,
        can_x2: up.can_x2,
        can_x3: up.can_x3,
        upmix_error: up.error,
        outputs: up.outputs,
        heard: rules::recent(&r.apps),
        titles,
        running: r.running,
        screens: r.screens,
        hdr_failed: r.hdr_failed,
        profile_failed: r.profile_failed,
        rule_upmix: r.upmix,
        open_rule: None,
    };
    (env, r.apps)
}

/// Ouvre la fenêtre, ou la ramène devant si elle est déjà ouverte.
pub fn open(owner: HWND, path: PathBuf, upmix: SharedStatus, icon: Option<HICON>) {
    if let Some(h) = with(|s| s.hwnd) {
        unsafe {
            if let Some(i) = icon {
                let _ = DestroyIcon(i);
            }
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    unsafe {
        let hinst = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as *mut _);
        // Créée sur l'écran de la souris pour prendre la bonne échelle.
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            w!("Options d'AudioPulse"),
            STYLE,
            pt.x,
            pt.y,
            100,
            100,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            if let Some(i) = icon {
                let _ = DestroyIcon(i);
            }
            return;
        };
        let dark = 1i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of_val(&dark) as u32,
        );
        let caption = C_BG;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const _ as *const _,
            std::mem::size_of_val(&caption) as u32,
        );
        if let Some(i) = icon {
            for size in [ICON_SMALL, ICON_BIG] {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(size as usize)),
                    Some(LPARAM(i.0 as isize)),
                );
            }
        }
        let edits = Field::ALL
            .iter()
            .filter_map(|f| Some((*f, create_edit(hwnd, hinst, *f)?)))
            .collect();
        let (cfg, cfg_error) = config::load_or_create(&path);
        let (env, apps) = read_env(&upmix);
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                owner,
                path,
                upmix,
                icon,
                cfg,
                cfg_error,
                env,
                apps,
                page: Page::default(),
                hits: Vec::new(),
                focus: None,
                pressed: None,
                edits,
                fonts: Fonts::new(scale_of(hwnd)),
                brush: CreateSolidBrush(C_BAR_BG),
                scroll: 0,
                scroll_max: 0,
            })
        });
        place(hwnd, pt);
        apply_font();
        sync_edits(None);
        layout(hwnd);
        SetTimer(Some(hwnd), TIMER, 1000, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// Affiche une page de la fenêtre déjà ouverte.
pub fn show_page(page: Page) {
    if let Some(h) = with(|s| s.hwnd) {
        activate(h, Target::Act(Action::Page(page)));
    }
}

fn scale_of(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
}

/// Taille de fenêtre pour cette échelle, bordures comprises.
fn outer_size(dpi: u32) -> (i32, i32) {
    let k = dpi as f32 / 96.0;
    let mut r = RECT {
        left: 0,
        top: 0,
        right: (WIDTH * k).round() as i32,
        bottom: (HEIGHT * k).round() as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_APPWINDOW, dpi);
    }
    (r.right - r.left, r.bottom - r.top)
}

/// Centre la fenêtre sur l'écran où se trouve la souris.
fn place(hwnd: HWND, pt: POINT) {
    unsafe {
        let (w, h) = outer_size(GetDpiForWindow(hwnd).max(96));
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
        let a = mi.rcWork;
        let x = a.left + ((a.right - a.left - w) / 2).max(0);
        let y = a.top + ((a.bottom - a.top - h) / 2).max(0);
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

// ---------------------------------------------------------------------------
// Champs de texte
// ---------------------------------------------------------------------------

fn create_edit(parent: HWND, hinst: HINSTANCE, f: Field) -> Option<HWND> {
    let mut style = WS_CHILD.0 | ES_AUTOHSCROLL as u32;
    if f == Field::VlcPassword {
        style |= ES_PASSWORD as u32;
    }
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            None,
            WINDOW_STYLE(style),
            0,
            0,
            10,
            10,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .ok()?;
        // Tab, Entrée et Échap passent à la fenêtre ; l'original est gardé
        // dans les données de l'EDIT. (Pas `SetWindowSubclass` : sans
        // manifeste, comctl32 ne l'exporte pas toujours par son nom.)
        let old = SetWindowLongPtrW(h, GWLP_WNDPROC, edit_proc as *const () as isize);
        SetWindowLongPtrW(h, GWLP_USERDATA, old);
        Some(h)
    }
}

unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let vk = VIRTUAL_KEY(wp.0 as u16);
    if matches!(vk, VK_TAB | VK_RETURN | VK_ESCAPE) {
        match msg {
            WM_KEYDOWN => {
                if let Ok(p) = GetParent(h) {
                    // Rendre le focus enregistre le champ (EN_KILLFOCUS).
                    let _ = SetFocus(Some(p));
                    if vk == VK_TAB {
                        SendMessageW(p, WM_KEYDOWN, Some(wp), Some(lp));
                    }
                }
                return LRESULT(0);
            }
            // Sinon l'EDIT fait sonner Windows.
            WM_CHAR => return LRESULT(0),
            _ => {}
        }
    }
    // Ctrl+A (arrive en WM_CHAR 1) : l'EDIT sans manifeste ne le connaît pas.
    if msg == WM_CHAR && wp.0 == 1 {
        SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        return LRESULT(0);
    }
    let old = GetWindowLongPtrW(h, GWLP_USERDATA);
    let old: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    CallWindowProcW(old, h, msg, wp, lp)
}

fn edit_text(h: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(h).max(0) as usize + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// Recopie la configuration dans les champs, sauf celui en cours de saisie.
fn sync_edits(skip: Option<HWND>) {
    let list = with(|s| {
        s.edits
            .iter()
            .map(|(f, h)| (*h, f.get(&s.cfg).to_string()))
            .collect::<Vec<_>>()
    });
    for (h, text) in list.unwrap_or_default() {
        if Some(h) != skip && edit_text(h) != text {
            unsafe {
                let _ = SetWindowTextW(h, &HSTRING::from(text));
            }
        }
    }
}

fn apply_font() {
    let v = with(|s| {
        let font = s.fonts.body.0 as usize;
        s.edits.iter().map(|(_, h)| (*h, font)).collect::<Vec<_>>()
    });
    for (h, font) in v.unwrap_or_default() {
        unsafe {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(font)), Some(LPARAM(1)));
        }
    }
}

fn commit_edit(h: HWND) {
    let Some(f) = with(|s| s.edits.iter().find(|(_, e)| *e == h).map(|(f, _)| *f)).flatten() else {
        return;
    };
    let text = edit_text(h);
    if with(|s| f.get(&s.cfg) != text).unwrap_or(false) {
        edit_config(|c| f.set(c, &text));
    }
    // L'adresse a pu être complétée (« http:// ») ou remise par défaut.
    sync_edits(None);
}

// ---------------------------------------------------------------------------
// Réglages
// ---------------------------------------------------------------------------

/// Modifie `config.toml` à partir de sa version sur disque : le menu et
/// l'upmix l'écrivent aussi.
fn edit_config(f: impl FnOnce(&mut Config)) {
    let owner = with(|s| {
        match config::edit(&s.path, f) {
            Ok(c) => {
                s.cfg = c;
                s.cfg_error = None;
            }
            Err(e) => s.cfg_error = Some(format!("Enregistrement impossible : {e}")),
        }
        s.owner
    });
    if let Some(o) = owner {
        unsafe {
            let _ = PostMessageW(Some(o), WM_OPTIONS_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

/// Relit le fichier et l'état du système.
fn reload(hwnd: HWND) {
    let changed = with(|s| {
        let (mut env, apps) = read_env(&s.upmix);
        env.open_rule = s.env.open_rule.clone();
        let (cfg, err) = config::load_or_create(&s.path);
        let changed = env != s.env || apps != s.apps || cfg != s.cfg || err != s.cfg_error;
        s.env = env;
        s.apps = apps;
        s.cfg = cfg;
        s.cfg_error = err;
        changed
    });
    if changed == Some(true) {
        sync_edits(Some(unsafe { GetFocus() }));
        layout(hwnd);
    }
}

fn open_with(file: PCWSTR, arg: PCWSTR) {
    unsafe {
        ShellExecuteW(None, w!("open"), file, arg, PCWSTR::null(), SW_SHOWNORMAL);
    }
}

/// Ouvre une règle, ou la liste, en haut de page.
fn show_rule(app: Option<String>) {
    with(|s| {
        s.env.open_rule = app;
        s.scroll = 0;
        s.focus = None;
    });
}

fn add_rule(app: &str) {
    edit_config(|c| {
        options::apply(&Action::AddRule(app.to_string()), c);
    });
    show_rule(Some(app.to_string()));
}

/// Boîte « Ouvrir » de Windows. Seul le nom est gardé : le dossier change à
/// chaque version pour beaucoup d'applis.
fn pick_exe(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut o = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: w!("Applications (*.exe)\0*.exe\0"),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("Choisir une application"),
        Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut o) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let path = String::from_utf16_lossy(&buf[..len]);
    rules::note_app(&path, true);
    Some(crate::rules::file_name(&path).to_string()).filter(|n| !n.is_empty())
}

fn activate(hwnd: HWND, t: Target) {
    let a = match t {
        Target::Edit(f) => {
            let h = with(|s| s.edits.iter().find(|(e, _)| *e == f).map(|(_, h)| *h)).flatten();
            if let Some(h) = h {
                unsafe {
                    let _ = SetFocus(Some(h));
                    SendMessageW(h, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
            }
            return;
        }
        Target::Act(a) => a,
    };
    let Some((path, env, mode)) =
        with(|s| (s.path.clone(), s.env.clone(), rules::upmix_mode(&s.cfg)))
    else {
        return;
    };
    match &a {
        Action::Page(p) => {
            with(|s| {
                s.page = *p;
                s.env.open_rule = None;
                s.scroll = 0;
            });
        }
        Action::OpenRule(app) => show_rule(app.clone()),
        Action::AddRule(app) => add_rule(app),
        Action::OpenApp(app) => {
            with(|s| s.page = Page::Rules);
            add_rule(app);
        }
        Action::BrowseRule => {
            if let Some(app) = pick_exe(hwnd) {
                add_rule(&app);
            }
        }
        Action::ScreenHdr(screen, on) => rules::set_hdr(screen, *on),
        Action::BrowseHdr => {
            if let Some(app) = pick_exe(hwnd) {
                edit_config(|c| {
                    options::apply(&Action::AppHdr(app, Some(true)), c);
                });
            }
        }
        Action::DisplaySettings => open_with(w!("ms-settings:display"), PCWSTR::null()),
        Action::DeleteRule(_) => {
            edit_config(|c| {
                options::apply(&a, c);
            });
            show_rule(None);
        }
        Action::Toggle(Toggle::Autostart) => {
            util::set_autostart(!env.autostart);
        }
        // Boîtes modales d'explication, les mêmes que dans le menu.
        Action::Upmix(m) => app::upmix_dialog(hwnd, &path, mode, *m),
        Action::VlcModule => app::vlc_module_dialog(hwnd, env.vlc_module),
        Action::GetCable => open_with(w!("https://vb-audio.com/Cable/"), PCWSTR::null()),
        Action::OpenFile => {
            // Entre guillemets : le nom de session peut contenir une espace.
            let arg = HSTRING::from(format!("\"{}\"", path.display()));
            open_with(w!("notepad.exe"), PCWSTR(arg.as_ptr()));
        }
        _ => {
            edit_config(|c| {
                options::apply(&a, c);
            });
            if a == Action::Toggle(Toggle::KeepAwake) {
                rules::user_chose_awake();
            }
        }
    }
    reload(hwnd);
    layout(hwnd);
}

// ---------------------------------------------------------------------------
// Dessin
// ---------------------------------------------------------------------------

/// Recalcule les zones cliquables, replace les champs et redessine.
fn layout(hwnd: HWND) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let dc = GetDC(Some(hwnd));
        let mut p = Painter::new(dc, scale_of(hwnd), rc.right, true);
        let moves = with(|s| {
            let (hits, max) = draw(&mut p, s, rc);
            (s.hits, s.scroll_max) = (hits, max);
            // Page raccourcie : on ne reste pas en dessous de la fin.
            if s.scroll > max {
                s.scroll = max;
                s.hits = draw(&mut p, s, rc).0;
            }
            if s.focus.is_some_and(|f| f >= s.hits.len()) {
                s.focus = None;
            }
            s.edits
                .iter()
                .map(|(f, h)| {
                    let r = s
                        .hits
                        .iter()
                        .find(|x| x.target == Target::Edit(*f))
                        .map(|x| x.rect);
                    (*h, r)
                })
                .collect::<Vec<_>>()
        });
        let line = p.text_height(p.fonts.body);
        let padx = p.px(8.0);
        drop(p);
        ReleaseDC(Some(hwnd), dc);
        for (h, r) in moves.unwrap_or_default() {
            match r {
                Some(r) => {
                    let _ = MoveWindow(
                        h,
                        r.left + padx,
                        r.top + (r.bottom - r.top - line) / 2,
                        r.right - r.left - 2 * padx,
                        line,
                        true,
                    );
                    let _ = ShowWindow(h, SW_SHOWNA);
                }
                None => {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Dessine la fenêtre (ou la mesure, si `p` est « à blanc ») et renvoie les
/// zones cliquables, dans l'ordre du clavier, et le défilement maximal.
fn draw(p: &mut Painter, s: &State, rc: RECT) -> (Vec<Hit>, i32) {
    let mut hits = Vec::new();
    p.fill(rc, C_BG);
    let side = p.px(SIDE);
    p.fill(rect(0, 0, side, rc.bottom), C_CARD);
    p.fill(rect(side, 0, p.px(1.0).max(1), rc.bottom), C_LINE);

    // Pages.
    let item_h = p.px(34.0);
    let lh = p.text_height(p.fonts.body);
    let mut y = p.px(24.0);
    for page in Page::ALL {
        let on = page == s.page;
        let r = rect(p.px(8.0), y, side - p.px(16.0), item_h);
        if on {
            p.round_rect(r, C_NEUTRAL, None, 4.0);
            // La marque : dégradé violet → orange, jamais en aplat.
            p.gradient(
                rect(r.left, y + p.px(8.0), p.px(3.0), item_h - p.px(16.0)),
                C_VIOLET,
                C_ORANGE,
                GRADIENT_FILL_RECT_V,
            );
        }
        p.text(
            page.title(),
            p.fonts.body,
            if on { C_TEXT } else { C_MUTED },
            r.left + p.px(14.0),
            r.right,
            y + (item_h - lh) / 2,
            DT_LEFT | DT_SINGLELINE,
        );
        hits.push(Hit {
            rect: r,
            target: Target::Act(Action::Page(page)),
        });
        y += item_h + p.px(4.0);
    }
    let vh = p.text_height(p.fonts.small);
    p.text(
        concat!("v", env!("CARGO_PKG_VERSION")),
        p.fonts.small,
        C_MUTED,
        p.px(22.0),
        side,
        rc.bottom - vh - p.px(14.0),
        DT_LEFT | DT_SINGLELINE,
    );

    // Réglages.
    let x0 = side + p.px(24.0);
    let x1 = rc.right - p.px(24.0);
    let pad = p.px(24.0);
    p.y = pad - s.scroll;
    if let Some(e) = &s.cfg_error {
        // Une seule ligne : le détail du parseur TOML est long.
        let first = e.lines().next().unwrap_or_default();
        p.y += p.text(
            first,
            p.fonts.small,
            C_ORANGE,
            x0,
            x1,
            p.y,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        ) + p.px(8.0);
    }
    let list = options::rows(s.page, &s.cfg, &s.env);
    for (i, r) in list.iter().enumerate() {
        if i > 0 {
            p.fill(rect(x0, p.y, x1 - x0, p.px(1.0).max(1)), C_LINE);
        }
        let icon = r.icon.as_deref().map(|a| {
            // Une règle peut porter le chemin complet.
            let name = crate::rules::file_name(a);
            let known = s.apps.iter().find(|k| k.name.eq_ignore_ascii_case(name));
            let path = if a.contains('\\') { Some(a) } else { None };
            path.or(known.map(|k| k.path.as_str())).unwrap_or(a)
        });
        draw_row(p, r, icon, x0, x1, &mut hits);
    }
    let max = (p.y + s.scroll + p.px(8.0) - rc.bottom).max(0);
    if max > 0 {
        // Repère de défilement, à la molette ou au clavier.
        let track = rc.bottom - 2 * pad;
        let h = (track * rc.bottom / (rc.bottom + max)).max(pad);
        let top = pad + (track - h) * s.scroll.min(max) / max;
        let w = p.px(4.0);
        p.round_rect(
            rect(rc.right - w - p.px(6.0), top, w, h),
            C_NEUTRAL,
            None,
            2.0,
        );
    }
    // Par-dessus une page qui a défilé.
    p.brand_strip();

    if let Some(h) = s.focus.and_then(|f| hits.get(f)) {
        if matches!(h.target, Target::Act(_)) {
            focus_ring(p, h.rect);
        }
    }
    (hits, max)
}

/// Largeur d'une étiquette de choix.
fn chip_width(p: &Painter, t: &str) -> i32 {
    (p.text_width(t, p.fonts.body) + p.px(20.0)).max(p.px(40.0))
}

/// Icône de l'exécutable, ou son initiale s'il n'en a pas.
fn draw_app_icon(p: &Painter, path: &str, title: &str, r: RECT) {
    if p.dry {
        return;
    }
    if let Some(i) = appinfo::icon(path) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        unsafe {
            let _ = DrawIconEx(p.dc, r.left, r.top, i, w, h, 0, None, DI_NORMAL);
        }
        return;
    }
    p.round_rect(r, C_NEUTRAL, None, 5.0);
    let first: String = title.chars().take(1).flat_map(char::to_uppercase).collect();
    let h = p.text_height(p.fonts.body);
    p.text(
        &first,
        p.fonts.body,
        C_TEXT2,
        r.left,
        r.right,
        r.top + (r.bottom - r.top - h) / 2,
        DT_CENTER | DT_SINGLELINE,
    );
}

fn draw_row(p: &mut Painter, r: &Row, icon: Option<&str>, left: i32, x1: i32, hits: &mut Vec<Hit>) {
    let icon_sz = p.px(28.0);
    let x0 = if icon.is_some() {
        left + icon_sz + p.px(10.0)
    } else {
        left
    };
    let pad = p.px(10.0);
    let ctl_h = p.px(26.0);
    let top = p.y;
    let stacked = matches!(r.control, Control::Choice(_));
    // Place gardée à droite pour le contrôle.
    let ctl_w = match &r.control {
        Control::Switch(..) | Control::Flag(..) => p.px(40.0),
        Control::Stepper(..) => p.px(132.0),
        Control::Text(_) => p.px(220.0),
        Control::Button(t, _) => p.text_width(t, p.fonts.body) + p.px(28.0),
        Control::Segment(v, _) => {
            v.iter().map(|(t, ..)| chip_width(p, t)).sum::<i32>()
                + p.px(4.0) * v.len() as i32
                + p.px(30.0)
        }
        Control::Choice(_) | Control::None => 0,
    };
    let tx1 = if ctl_w > 0 {
        x1 - ctl_w - p.px(16.0)
    } else {
        x1
    };
    let label_h = p.text_height(p.fonts.body);
    let help_h = if r.help.is_empty() {
        0
    } else {
        p.px(2.0) + p.text_extent(&r.help, p.fonts.small, tx1 - x0, DT_LEFT | DT_WORDBREAK)
    };
    let text_h = label_h + help_h;
    let mut inner = if stacked { text_h } else { text_h.max(ctl_h) };
    if icon.is_some() {
        inner = inner.max(icon_sz);
    }
    let ty = top + pad + (inner - text_h) / 2;
    p.text(
        &r.label,
        p.fonts.body,
        C_TEXT,
        x0,
        tx1,
        ty,
        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    p.text(
        &r.help,
        p.fonts.small,
        C_MUTED,
        x0,
        tx1,
        ty + label_h + p.px(2.0),
        DT_LEFT | DT_WORDBREAK,
    );

    if let Some(path) = icon {
        let y = top + pad + (inner - icon_sz) / 2;
        draw_app_icon(p, path, &r.label, rect(left, y, icon_sz, icon_sz));
    }

    let cx = x1 - ctl_w;
    let cy = top + pad + (inner - ctl_h) / 2;
    let mut bottom = top + pad + inner;
    match &r.control {
        Control::Switch(..) | Control::Flag(..) => {
            let (on, action) = match &r.control {
                Control::Switch(t, on) => (*on, Action::Toggle(*t)),
                Control::Flag(on, a) => (*on, a.clone()),
                _ => return,
            };
            let h = p.px(20.0);
            let sw = rect(cx, top + pad + (inner - h) / 2, ctl_w, h);
            draw_switch(p, sw, on);
            // Toute la ligne bascule le réglage, pas seulement le bouton.
            hits.push(Hit {
                rect: rect(
                    x0 - p.px(6.0),
                    top + p.px(3.0),
                    x1 - x0 + p.px(12.0),
                    inner + 2 * pad - p.px(6.0),
                ),
                target: Target::Act(action),
            });
        }
        Control::Stepper(st, value) => {
            let bw = p.px(28.0);
            for (sign, dir, x) in [("−", -1, cx), ("+", 1, x1 - bw)] {
                let b = rect(x, cy, bw, ctl_h);
                draw_chip(p, b, sign, false);
                hits.push(Hit {
                    rect: b,
                    target: Target::Act(Action::Step(*st, dir)),
                });
            }
            p.text(
                value,
                p.fonts.body,
                C_TEXT2,
                cx + bw,
                x1 - bw,
                cy + (ctl_h - label_h) / 2,
                DT_CENTER | DT_SINGLELINE,
            );
        }
        Control::Text(f) => {
            let b = rect(cx, cy, ctl_w, ctl_h);
            p.round_rect(b, C_BAR_BG, Some(C_EDGE), 4.0);
            hits.push(Hit {
                rect: b,
                target: Target::Edit(*f),
            });
        }
        Control::Button(t, a) => {
            let b = rect(cx, cy, ctl_w, ctl_h);
            draw_chip(p, b, t, false);
            hits.push(Hit {
                rect: b,
                target: Target::Act(a.clone()),
            });
        }
        Control::Segment(v, more) => {
            let mut x = cx;
            let last = ("…".to_string(), false, more.clone());
            for (t, on, a) in v.iter().chain([&last]) {
                let w = if t == "…" {
                    p.px(30.0)
                } else {
                    chip_width(p, t)
                };
                let b = rect(x, cy, w, ctl_h);
                draw_chip(p, b, t, *on);
                hits.push(Hit {
                    rect: b,
                    target: Target::Act(a.clone()),
                });
                x += w + p.px(4.0);
            }
        }
        Control::Choice(v) => {
            let gap = p.px(6.0);
            let (mut x, mut y) = (x0, bottom + p.px(8.0));
            for (t, on, a) in v {
                let w = (p.text_width(t, p.fonts.body) + p.px(24.0))
                    .max(p.px(48.0))
                    .min(x1 - x0);
                if x > x0 && x + w > x1 {
                    x = x0;
                    y += ctl_h + gap;
                }
                let b = rect(x, y, w, ctl_h);
                draw_chip(p, b, t, *on);
                hits.push(Hit {
                    rect: b,
                    target: Target::Act(a.clone()),
                });
                x += w + gap;
            }
            bottom = y + ctl_h;
        }
        Control::None => {}
    }
    p.y = bottom + pad;
}

fn draw_chip(p: &Painter, r: RECT, text: &str, on: bool) {
    let (bg, edge, fg) = if on {
        (blend(C_BG, C_BAR, 0.22), C_BAR, C_TEXT)
    } else {
        (C_CARD, C_NEUTRAL, C_TEXT2)
    };
    p.round_rect(r, bg, Some(edge), 4.0);
    let h = p.text_height(p.fonts.body);
    p.text(
        text,
        p.fonts.body,
        fg,
        r.left,
        r.right,
        r.top + (r.bottom - r.top - h) / 2,
        DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
}

/// Interrupteur : dessiné quatre fois plus grand puis réduit, car GDI ne
/// lisse pas les arrondis.
fn draw_switch(p: &Painter, r: RECT, on: bool) {
    if p.dry {
        return;
    }
    const K: i32 = 4;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let (bw, bh) = (w * K, h * K);
    unsafe {
        let mem = CreateCompatibleDC(Some(p.dc));
        let bmp = CreateCompatibleBitmap(p.dc, bw, bh);
        let old_bmp = SelectObject(mem, bmp.into());
        let shape = |c: COLORREF, f: &dyn Fn()| {
            let b = CreateSolidBrush(c);
            let ob = SelectObject(mem, b.into());
            let op = SelectObject(mem, GetStockObject(NULL_PEN));
            f();
            SelectObject(mem, ob);
            SelectObject(mem, op);
            let _ = DeleteObject(b.into());
        };
        shape(C_BG, &|| {
            let _ = Rectangle(mem, 0, 0, bw + 1, bh + 1);
        });
        shape(if on { C_BAR } else { C_NEUTRAL }, &|| {
            let _ = RoundRect(mem, 0, 0, bw + 1, bh + 1, bh, bh);
        });
        let m = bh * 3 / 20;
        let d = bh - 2 * m;
        let x = if on { bw - m - d } else { m };
        shape(if on { C_BG } else { C_MUTED }, &|| {
            let _ = Ellipse(mem, x, m, x + d + 1, m + d + 1);
        });
        SetStretchBltMode(p.dc, HALFTONE);
        let _ = SetBrushOrgEx(p.dc, 0, 0, None);
        let _ = StretchBlt(p.dc, r.left, r.top, w, h, Some(mem), 0, 0, bw, bh, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

fn focus_ring(p: &Painter, r: RECT) {
    if p.dry {
        return;
    }
    let g = p.px(2.0);
    unsafe {
        let pen = CreatePen(PS_SOLID, p.px(1.5).max(1), C_TEXT);
        let op = SelectObject(p.dc, pen.into());
        let ob = SelectObject(p.dc, GetStockObject(NULL_BRUSH));
        let d = p.px(10.0);
        let _ = RoundRect(p.dc, r.left - g, r.top - g, r.right + g, r.bottom + g, d, d);
        SelectObject(p.dc, ob);
        SelectObject(p.dc, op);
        let _ = DeleteObject(pen.into());
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

fn target_at(lparam: LPARAM) -> Option<Target> {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    with(|s| {
        s.hits
            .iter()
            .find(|h| x >= h.rect.left && x < h.rect.right && y >= h.rect.top && y < h.rect.bottom)
            .map(|h| h.target.clone())
    })
    .flatten()
}

fn scroll_by(hwnd: HWND, dy: i32) {
    let moved = with(|s| {
        let to = (s.scroll + dy).clamp(0, s.scroll_max);
        std::mem::replace(&mut s.scroll, to) != to
    });
    if moved == Some(true) {
        layout(hwnd);
    }
}

fn move_focus(hwnd: HWND, back: bool) {
    let field = with(|s| {
        let n = s.hits.len();
        if n == 0 {
            return None;
        }
        let i = match (s.focus, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        s.focus = Some(i);
        matches!(s.hits[i].target, Target::Edit(_)).then(|| s.hits[i].target.clone())
    })
    .flatten();
    if let Some(t) = field {
        activate(hwnd, t);
    }
    // L'élément visé peut être hors de vue.
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let by = with(|s| {
        let r = s.focus.and_then(|f| s.hits.get(f))?.rect;
        let m = 16;
        // Colonne des pages : ne défile pas.
        if r.left < (SIDE * scale_of(hwnd)) as i32 {
            None
        } else if r.top < m {
            Some(r.top - m)
        } else {
            Some((r.bottom + m - rc.bottom).max(0))
        }
    })
    .flatten()
    .unwrap_or(0);
    scroll_by(hwnd, by);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let mem = CreateCompatibleDC(Some(dc));
            let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
            let old = SelectObject(mem, bmp.into());
            {
                let mut p = Painter::new(mem, scale_of(hwnd), rc.right, false);
                with(|s| draw(&mut p, s, rc));
            }
            let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // Quitter un champ de texte l'enregistre.
            let _ = SetFocus(Some(hwnd));
            let t = target_at(lparam);
            with(|s| {
                s.pressed = t;
                s.focus = None;
            });
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let down = with(|s| s.pressed.take()).flatten();
            if let Some(t) = down {
                if target_at(lparam).as_ref() == Some(&t) {
                    activate(hwnd, t);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let notches = (wparam.0 >> 16) as u16 as i16 as f32 / WHEEL_DELTA as f32;
            scroll_by(hwnd, (-notches * 60.0 * scale_of(hwnd)) as i32);
            LRESULT(0)
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = ScreenToClient(hwnd, &mut pt);
            let l = LPARAM(((pt.y as u16 as isize) << 16) | pt.x as u16 as isize);
            let id = match target_at(l) {
                // Le curseur de l'EDIT lui-même est géré par Windows.
                Some(Target::Edit(_)) => IDC_IBEAM,
                Some(_) => IDC_HAND,
                None => return DefWindowProcW(hwnd, msg, wparam, lparam),
            };
            if HWND(wparam.0 as *mut _) != hwnd {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            if let Ok(c) = LoadCursorW(None, id) {
                SetCursor(Some(c));
            }
            LRESULT(1)
        }
        WM_KEYDOWN => {
            match VIRTUAL_KEY(wparam.0 as u16) {
                VK_ESCAPE => {
                    let _ = DestroyWindow(hwnd);
                }
                VK_TAB => move_focus(hwnd, GetKeyState(VK_SHIFT.0 as i32) < 0),
                VK_DOWN | VK_RIGHT => move_focus(hwnd, false),
                VK_UP | VK_LEFT => move_focus(hwnd, true),
                VK_SPACE | VK_RETURN => {
                    let t = with(|s| {
                        s.focus
                            .and_then(|f| s.hits.get(f))
                            .map(|h| h.target.clone())
                    });
                    if let Some(t) = t.flatten() {
                        activate(hwnd, t);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let h = HWND(lparam.0 as *mut _);
            match ((wparam.0 >> 16) & 0xFFFF) as u32 {
                EN_KILLFOCUS => {
                    commit_edit(h);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                // Le clavier repartira de ce champ.
                EN_SETFOCUS => {
                    with(|s| {
                        let f = s.edits.iter().find(|(_, e)| *e == h).map(|(f, _)| *f);
                        s.focus =
                            f.and_then(|f| s.hits.iter().position(|x| x.target == Target::Edit(f)));
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            SetTextColor(dc, C_TEXT);
            SetBkColor(dc, C_BAR_BG);
            LRESULT(with(|s| s.brush.0 as isize).unwrap_or(0))
        }
        WM_TIMER => {
            reload(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let r = &*(lparam.0 as *const RECT);
            let (w, h) = outer_size((wparam.0 & 0xFFFF) as u32);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // Les anciennes polices vivent jusqu'à ce que les champs aient
            // reçu les nouvelles.
            let scale = scale_of(hwnd);
            let old = with(|s| std::mem::replace(&mut s.fonts, Fonts::new(scale)));
            apply_font();
            drop(old);
            layout(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            // Quitter un champ de texte l'enregistre.
            let _ = SetFocus(Some(hwnd));
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // Un champ en cours de saisie est enregistré avant de fermer.
            let focused = GetFocus();
            commit_edit(focused);
            let _ = KillTimer(Some(hwnd), TIMER);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // Après la destruction des champs, qui utilisent polices et pinceau.
            let s = STATE.with(|s| s.borrow_mut().take());
            drop(s);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
