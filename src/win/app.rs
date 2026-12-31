//! Boucle principale : icône de notification, menu, thread de collecte.
//!
//! Deux threads :
//! * le thread UI (celui-ci) possède toutes les fenêtres et ne fait jamais
//!   d'appel bloquant ;
//! * le thread de collecte (MTA COM) interroge WASAPI et VLC, calcule un
//!   `Snapshot`, le dépose dans un `Mutex` et prévient l'UI par `PostMessage`.

use super::detail::{self, Detail};
use super::icon::{self, IconSpec};
use super::options;
use super::upmix_engine;
use super::util::{self, copy_wide, wide};
use super::{openfiles, process, rules, wasapi::Wasapi};
use crate::analysis::{self, Inputs, PlayerProbe};
use crate::config::{self, Config, SourcePriority};
use crate::history::Tracker;
use crate::model::{PlayState, PlayerStatus};
use crate::model::{Snapshot, WindowsAudio};
use crate::update::{self, Release};
use crate::upmix::Mode;
use crate::vlc;
use crate::vlc_module;
use crate::{media, mpc, openfile};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SNAPSHOT: u32 = WM_APP + 2;
/// Le thread de mise à jour a fini : WPARAM = `UpdMsg`.
const WM_UPDATE: u32 = WM_APP + 3;
const TRAY_ID: u32 = 1;

const ID_DETAILS: usize = 100;
const ID_COPY: usize = 101;
const ID_REFRESH: usize = 102;
const ID_PRIO_AUTO: usize = 110;
const ID_PRIO_VLC: usize = 111;
const ID_PRIO_WIN: usize = 112;
const ID_PRIO_MPC: usize = 113;
const ID_SETTINGS: usize = 120;
const ID_SOUND: usize = 121;
const ID_AUTOSTART: usize = 122;
const ID_ABOUT: usize = 123;
const ID_VLC_MODULE: usize = 124;
const ID_KEEP_AWAKE: usize = 125;
const ID_UPMIX_OFF: usize = 140;
const ID_UPMIX_X2: usize = 141;
const ID_UPMIX_X3: usize = 142;
const ID_UPMIX_HELP: usize = 143;
const ID_UPDATE_INSTALL: usize = 130;
const ID_UPDATE_CHECK: usize = 131;
const ID_QUIT: usize = 199;
const ID_HDR_OPTIONS: usize = 150;
/// Un numéro par écran compatible HDR, à partir de celui-ci.
const ID_HDR_SCREEN: usize = 200;

enum Cmd {
    Refresh,
    Quit,
}

struct Shared {
    snapshot: Mutex<Snapshot>,
    detail_open: AtomicBool,
    priority: Mutex<SourcePriority>,
    /// Nouvelle version disponible (vérification GitHub).
    update: Mutex<Option<Release>>,
    /// Dernier message du thread de mise à jour, affiché en notification.
    update_msg: Mutex<Option<(String, String)>>,
    updating: AtomicBool,
    /// État de l'upmix Stéréo X2 / X3 (thread `upmix`).
    upmix: upmix_engine::SharedStatus,
}

/// Ce que signale le thread de mise à jour.
#[repr(usize)]
enum UpdMsg {
    /// Vérification automatique : une version est disponible.
    Found = 1,
    /// Vérification demandée : le résultat est dans `update_msg`.
    Checked = 2,
    /// Nouvel exe en place : relancer.
    Installed = 3,
    /// Échec : le message est dans `update_msg`.
    Failed = 4,
}

struct App {
    hwnd: HWND,
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    worker: Option<std::thread::JoinHandle<()>>,
    icon: Option<HICON>,
    icon_spec: Option<IconSpec>,
    taskbar_created: u32,
    config_path: PathBuf,
    detail: Detail,
    last_notify_id: u64,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

pub fn run() {
    unsafe {
        // Une seule instance : sinon deux icônes identiques.
        let mutex = CreateMutexW(None, true, w!("Local\\AudioPulseTray.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Une instance tourne déjà (souvent une version précédente) : on
            // lui demande de se fermer et on prend sa place.
            if let Ok(old) = FindWindowW(w!("AudioPulseTray.Hidden"), None) {
                let _ = PostMessageW(Some(old), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            let acquired = match &mutex {
                Ok(m) => {
                    let r = WaitForSingleObject(*m, 8000);
                    r == WAIT_OBJECT_0 || r == WAIT_ABANDONED
                }
                Err(_) => false,
            };
            if !acquired {
                return;
            }
        }
        let _mutex = mutex;
        std::thread::spawn(update::cleanup_old);
        std::thread::spawn(vlc_module::refresh_script);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let config_path = config::default_path();
        let (cfg, cfg_err) = config::load_or_create(&config_path);

        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        let class = w!("AudioPulseTray.Hidden");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        detail::register_class(hinst);
        options::register_class(hinst);

        // Fenêtre cachée « normale » (pas HWND_MESSAGE) : elle seule reçoit
        // le message TaskbarCreated quand l'Explorateur redémarre.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("AudioPulse Tray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };

        let shared = Arc::new(Shared {
            snapshot: Mutex::new(Snapshot::empty(cfg_err.as_deref().unwrap_or("Démarrage…"))),
            detail_open: AtomicBool::new(false),
            priority: Mutex::new(cfg.ui.source_priority),
            update: Mutex::new(None),
            update_msg: Mutex::new(None),
            updating: AtomicBool::new(false),
            upmix: Default::default(),
        });
        let (tx, rx) = mpsc::channel();
        let worker = {
            let shared = shared.clone();
            let path = config_path.clone();
            let hwnd_raw = hwnd.0 as isize;
            std::thread::Builder::new()
                .name("collecte".into())
                .spawn(move || collector(hwnd_raw, shared, rx, path, cfg))
                .ok()
        };

        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                hwnd,
                shared,
                tx,
                worker,
                icon: None,
                icon_spec: None,
                taskbar_created,
                config_path,
                detail: Detail::new(hinst),
                last_notify_id: 0,
            })
        });
        with_app(|app| app.add_tray_icon());
        if std::env::args().any(|a| a == "--options") {
            with_app(|app| app.open_options());
        }
        {
            let shared = shared_of_app();
            let path = with_app(|a| a.config_path.clone()).unwrap_or_default();
            let hwnd_raw = hwnd.0 as isize;
            if let Some(shared) = shared {
                let _ = std::thread::Builder::new()
                    .name("maj".into())
                    .spawn(move || update_checker(hwnd_raw, shared, path));
            }
            let path = with_app(|a| a.config_path.clone()).unwrap_or_default();
            let _ = std::thread::Builder::new()
                .name("eveil".into())
                .spawn(move || super::keepalive::run(path));
            let path = with_app(|a| a.config_path.clone()).unwrap_or_default();
            if let Some(shared) = shared_of_app() {
                let status = shared.upmix.clone();
                let rules_path = path.clone();
                let _ = std::thread::Builder::new()
                    .name("regles".into())
                    .spawn(move || rules::run(rules_path, status));
                let status = shared.upmix.clone();
                let _ = std::thread::Builder::new()
                    .name("upmix".into())
                    .spawn(move || upmix_engine::run(path, status));
            }
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            // Touches (Échap, Ctrl+C) de la fenêtre de détail.
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(mut app) = APP.with(|a| a.borrow_mut().take()) {
            app.remove_tray_icon();
            rules::stop();
            // L'upmix tournait : la vraie sortie redevient celle par défaut.
            upmix_engine::shutdown(&app.shared.upmix);
            rules::shutdown(&app.config_path, &app.shared.upmix);
            let _ = app.tx.send(Cmd::Quit);
            if let Some(h) = app.worker.take() {
                let _ = h.join();
            }
            if let Some(i) = app.icon.take() {
                let _ = DestroyIcon(i);
            }
        }
    }
}

fn shared_of_app() -> Option<Arc<Shared>> {
    with_app(|a| a.shared.clone())
}

/// Vérifie les mises à jour 20 s après le démarrage puis une fois par jour.
fn update_checker(hwnd_raw: isize, shared: Arc<Shared>, path: PathBuf) {
    let hwnd = HWND(hwnd_raw as *mut _);
    std::thread::sleep(Duration::from_secs(20));
    let mut announced: Option<(u32, u32, u32)> = None;
    loop {
        let (cfg, _) = config::load_or_create(&path);
        if cfg.update.check {
            if let Ok(Some(rel)) = update::check() {
                let fresh = announced != Some(rel.version);
                announced = Some(rel.version);
                if let Ok(mut u) = shared.update.lock() {
                    *u = Some(rel);
                }
                if fresh {
                    unsafe {
                        let _ = PostMessageW(
                            Some(hwnd),
                            WM_UPDATE,
                            WPARAM(UpdMsg::Found as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(24 * 3600));
    }
}

fn post_update(hwnd_raw: isize, shared: &Shared, kind: UpdMsg, msg: Option<(String, String)>) {
    if let Ok(mut m) = shared.update_msg.lock() {
        *m = msg;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut _)),
            WM_UPDATE,
            WPARAM(kind as usize),
            LPARAM(0),
        );
    }
}

impl App {
    fn toast(&self, title: &str, text: &str) {
        let mut n = self.nid();
        n.uFlags = NIF_INFO;
        n.dwInfoFlags = NIIF_INFO;
        copy_wide(&mut n.szInfoTitle, title);
        copy_wide(&mut n.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
        }
    }

    /// Vérification demandée depuis le menu.
    fn check_update_now(&self) {
        let shared = self.shared.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("maj".into())
            .spawn(move || match update::check() {
                Ok(Some(rel)) => {
                    let label = rel.label();
                    if let Ok(mut u) = shared.update.lock() {
                        *u = Some(rel);
                    }
                    post_update(
                        hwnd_raw,
                        &shared,
                        UpdMsg::Checked,
                        Some((
                            format!("AudioPulse {label} disponible"),
                            "Clic droit sur l'icône › Mettre à jour.".into(),
                        )),
                    );
                }
                Ok(None) => post_update(
                    hwnd_raw,
                    &shared,
                    UpdMsg::Checked,
                    Some((
                        "AudioPulse est à jour".into(),
                        format!("Version {} : c'est la dernière.", env!("CARGO_PKG_VERSION")),
                    )),
                ),
                Err(e) => post_update(
                    hwnd_raw,
                    &shared,
                    UpdMsg::Failed,
                    Some(("Vérification impossible".into(), e)),
                ),
            });
    }

    fn install_update(&self) {
        let Some(rel) = self.shared.update.lock().ok().and_then(|u| u.clone()) else {
            return;
        };
        if self.shared.updating.swap(true, Ordering::SeqCst) {
            return;
        }
        self.toast(
            &format!("Mise à jour vers {}", rel.label()),
            "Téléchargement en cours…",
        );
        let shared = self.shared.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ =
            std::thread::Builder::new()
                .name("maj".into())
                .spawn(move || match update::install(&rel) {
                    Ok(_) => post_update(hwnd_raw, &shared, UpdMsg::Installed, None),
                    Err(e) => {
                        shared.updating.store(false, Ordering::SeqCst);
                        post_update(
                            hwnd_raw,
                            &shared,
                            UpdMsg::Failed,
                            Some(("Mise à jour impossible".into(), e)),
                        )
                    }
                });
    }

    fn on_update_msg(&mut self, kind: usize) {
        let msg = self
            .shared
            .update_msg
            .lock()
            .ok()
            .and_then(|mut m| m.take());
        match kind {
            k if k == UpdMsg::Found as usize => {
                if let Some(rel) = self.shared.update.lock().ok().and_then(|u| u.clone()) {
                    self.toast(
                        &format!("AudioPulse {} disponible", rel.label()),
                        "Clic droit sur l'icône › Mettre à jour (un clic, relance automatique).",
                    );
                }
            }
            k if k == UpdMsg::Installed as usize => {
                // Le nouvel exe a pris la place de l'ancien : on le lance, il
                // prendra la relève de cette instance.
                if let Ok(exe) = std::env::current_exe() {
                    if std::process::Command::new(&exe).spawn().is_ok() {
                        unsafe {
                            let _ = DestroyWindow(self.hwnd);
                        }
                        return;
                    }
                }
                self.toast(
                    "Mise à jour installée",
                    "Quitte puis relance AudioPulse pour utiliser la nouvelle version.",
                );
            }
            _ => {
                if let Some((t, m)) = msg {
                    self.toast(&t, &m);
                }
            }
        }
    }

    fn icon_size(&self) -> i32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.max(16)
    }

    fn nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    fn add_tray_icon(&mut self) {
        let snap = self.shared.snapshot.lock().map(|s| s.clone()).ok();
        self.icon_spec = None;
        let mut nid = self.nid();
        nid.uFlags = NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        copy_wide(&mut nid.szTip, "AudioPulse Tray");
        if let Some(s) = &snap {
            if let Some(i) = self.make_icon(s) {
                nid.hIcon = i;
                nid.uFlags |= NIF_ICON;
            }
            copy_wide(&mut nid.szTip, &s.tooltip);
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn remove_tray_icon(&self) {
        let nid = self.nid();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    /// Recrée l'icône seulement si son apparence change.
    fn make_icon(&mut self, s: &Snapshot) -> Option<HICON> {
        let spec = IconSpec {
            badge: s.badge.clone(),
            situation: s.situation,
            partial: s.partial,
            heights: s.heights,
            light: util::light_taskbar(),
        };
        if self.icon_spec.as_ref() == Some(&spec) {
            return None;
        }
        let new = icon::render(&spec, self.icon_size())?;
        if let Some(old) = self.icon.replace(new) {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        self.icon_spec = Some(spec);
        Some(new)
    }

    fn on_snapshot(&mut self) {
        let Ok(s) = self.shared.snapshot.lock().map(|s| s.clone()) else {
            return;
        };
        let mut nid = self.nid();
        nid.uFlags = NIF_TIP;
        copy_wide(&mut nid.szTip, &s.tooltip);
        if let Some(i) = self.make_icon(&s) {
            nid.hIcon = i;
            nid.uFlags |= NIF_ICON;
        }
        unsafe {
            if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                // L'Explorateur a pu perdre l'icône : on la remet.
                self.add_tray_icon();
            }
        }
        // Notification (toast Windows), une seule fois par événement.
        if s.notify_id > self.last_notify_id {
            self.last_notify_id = s.notify_id;
            if let Some((title, text)) = &s.notify {
                let mut n = self.nid();
                n.uFlags = NIF_INFO;
                n.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
                copy_wide(&mut n.szInfoTitle, title);
                copy_wide(&mut n.szInfo, text);
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
                }
            }
        }
        // Le collecteur accélère quand la fenêtre est ouverte : on resynchronise
        // ce drapeau ici au cas où un message de fermeture aurait été perdu.
        self.shared
            .detail_open
            .store(self.detail.is_open(), Ordering::Relaxed);
        if self.detail.is_open() {
            let badge_icon = icon::render(
                &IconSpec {
                    badge: s.badge.clone(),
                    situation: s.situation,
                    partial: s.partial,
                    heights: s.heights,
                    light: false,
                },
                32,
            );
            self.detail.update(s, badge_icon);
        }
    }

    fn toggle_detail(&mut self) {
        if self.detail.is_open() {
            self.detail.close();
            self.shared.detail_open.store(false, Ordering::Relaxed);
            return;
        }
        if self.detail.just_closed() {
            // Le clic sur l'icône vient de fermer la fenêtre (perte de focus) :
            // ne pas la rouvrir aussitôt.
            return;
        }
        let Ok(s) = self.shared.snapshot.lock().map(|s| s.clone()) else {
            return;
        };
        let badge_icon = icon::render(
            &IconSpec {
                badge: s.badge.clone(),
                situation: s.situation,
                partial: s.partial,
                heights: s.heights,
                light: false,
            },
            32,
        );
        self.detail.open(s, badge_icon);
        self.shared.detail_open.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Refresh);
    }

    fn open_options(&self) {
        // Icône de la barre des tâches : la même que dans la zone de notification.
        let icon = self.shared.snapshot.lock().ok().and_then(|s| {
            icon::render(
                &IconSpec {
                    badge: s.badge.clone(),
                    situation: s.situation,
                    partial: s.partial,
                    heights: s.heights,
                    light: false,
                },
                32,
            )
        });
        options::open(
            self.hwnd,
            self.config_path.clone(),
            self.shared.upmix.clone(),
            icon,
        );
    }

    fn copy_summary(&self) {
        if let Ok(s) = self.shared.snapshot.lock() {
            util::set_clipboard_text(self.hwnd, &s.summary);
        }
    }

    fn set_priority(&self, p: SourcePriority) {
        if let Ok(mut cur) = self.shared.priority.lock() {
            *cur = p;
        }
        // Persiste dans config.toml (le collecteur la relira).
        let (mut cfg, _) = config::load_or_create(&self.config_path);
        cfg.ui.source_priority = p;
        let _ = config::save(&self.config_path, &cfg);
        let _ = self.tx.send(Cmd::Refresh);
    }

    fn on_command(&mut self, id: usize) {
        match id {
            ID_DETAILS => self.toggle_detail(),
            ID_COPY => self.copy_summary(),
            ID_REFRESH => {
                let _ = self.tx.send(Cmd::Refresh);
            }
            ID_PRIO_AUTO => self.set_priority(SourcePriority::Auto),
            ID_PRIO_VLC => self.set_priority(SourcePriority::Vlc),
            ID_PRIO_MPC => self.set_priority(SourcePriority::Mpc),
            ID_PRIO_WIN => self.set_priority(SourcePriority::Windows),
            ID_SETTINGS => self.open_options(),
            ID_HDR_OPTIONS => {
                self.open_options();
                options::show_page(crate::options::Page::Hdr);
            }
            ID_SOUND => unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    w!("ms-settings:sound"),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            },
            ID_AUTOSTART => {
                util::set_autostart(!util::autostart_enabled());
            }
            ID_UPDATE_INSTALL => self.install_update(),
            ID_UPDATE_CHECK => self.check_update_now(),
            ID_QUIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }
}

/// Menu contextuel. Appelé hors de tout emprunt de `APP` : `TrackPopupMenu`
/// et `MessageBoxW` font tourner leur propre boucle de messages, et les mises
/// à jour de l'icône doivent continuer pendant ce temps.
fn show_menu() {
    let Some((hwnd, header, prio, upd, updating, path)) = with_app(|a| {
        let header = a
            .shared
            .snapshot
            .lock()
            .map(|s| s.menu_header.clone())
            .unwrap_or_default();
        let prio = a.shared.priority.lock().map(|p| *p).unwrap_or_default();
        let upd = a.shared.update.lock().ok().and_then(|u| u.clone());
        let updating = a.shared.updating.load(Ordering::SeqCst);
        (a.hwnd, header, prio, upd, updating, a.config_path.clone())
    }) else {
        return;
    };
    let menu_cfg = config::load_or_create(&path).0;
    // Ce qui s'applique vraiment, règle par appli comprise.
    let keep_awake = rules::keep_awake(&menu_cfg);
    let up_mode = rules::upmix_mode(&menu_cfg);
    let up = with_app(|a| a.shared.upmix.lock().map(|u| u.clone()).unwrap_or_default())
        .unwrap_or_default();
    let vlc_installed = vlc_module::installed();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
            let t = wide(text);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
        };
        add(MF_STRING | MF_GRAYED, 0, &header);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        if let Some(rel) = &upd {
            if updating {
                add(MF_STRING | MF_GRAYED, 0, "Mise à jour en cours…");
            } else {
                add(
                    MF_STRING,
                    ID_UPDATE_INSTALL,
                    &format!("Mettre à jour vers {}", rel.label()),
                );
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        add(MF_STRING, ID_DETAILS, "Afficher les détails\tclic gauche");
        add(MF_STRING, ID_COPY, "Copier le résumé");
        add(MF_STRING, ID_REFRESH, "Rafraîchir maintenant");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        if let Ok(sub) = CreatePopupMenu() {
            let item = |id: usize, text: &str, on: bool| {
                let t = wide(text);
                let f = if on {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(sub, f, id, PCWSTR(t.as_ptr()));
            };
            item(ID_PRIO_AUTO, "Automatique", prio == SourcePriority::Auto);
            item(ID_PRIO_VLC, "VLC", prio == SourcePriority::Vlc);
            item(ID_PRIO_MPC, "MPC-HC / MPC-BE", prio == SourcePriority::Mpc);
            item(
                ID_PRIO_WIN,
                "Windows seulement",
                prio == SourcePriority::Windows,
            );
            let t = wide("Source prioritaire");
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(t.as_ptr()));
        }
        // Upmix : n'existe que si la sortie a les enceintes pour (5.1 / 7.1).
        if up.can_x2 || up.can_x3 || up.running != Mode::Off || up_mode != Mode::Off {
            if let Ok(sub) = CreatePopupMenu() {
                let item = |flags: MENU_ITEM_FLAGS, id: usize, text: &str| {
                    let t = wide(text);
                    let _ = AppendMenuW(sub, flags, id, PCWSTR(t.as_ptr()));
                };
                let check = |on: bool| {
                    if on {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    }
                };
                item(check(up_mode == Mode::Off), ID_UPMIX_OFF, "Désactivé");
                if up.can_x2 || up_mode == Mode::X2 {
                    item(
                        check(up_mode == Mode::X2),
                        ID_UPMIX_X2,
                        "Stéréo X2 : avant recopié à l'arrière (5.1)",
                    );
                }
                if up.can_x3 || up_mode == Mode::X3 {
                    item(
                        check(up_mode == Mode::X3),
                        ID_UPMIX_X3,
                        "Stéréo X3 : avant recopié sur les côtés et l'arrière (7.1)",
                    );
                }
                if !up.cable {
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
                    item(
                        MF_STRING | MF_GRAYED,
                        0,
                        "Nécessite une carte son virtuelle (VB-Cable)",
                    );
                    item(MF_STRING, ID_UPMIX_HELP, "Où trouver VB-Cable…");
                } else if up_mode != Mode::Off && up.running == Mode::Off {
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
                    let why = up
                        .error
                        .clone()
                        .unwrap_or_else(|| "En attente : sortie incompatible".into());
                    item(MF_STRING | MF_GRAYED, 0, &why);
                } else if up.native {
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
                    item(
                        MF_STRING | MF_GRAYED,
                        0,
                        "Source multicanale : passée telle quelle",
                    );
                }
                let t = wide("Upmix stéréo");
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(t.as_ptr()));
            }
        }
        // HDR : un interrupteur par écran compatible.
        let mut screens = rules::screens();
        screens.retain(|s| s.hdr);
        if !screens.is_empty() {
            if let Ok(sub) = CreatePopupMenu() {
                for (i, s) in screens.iter().enumerate() {
                    let f = if s.on {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    // « & » souligne la lettre suivante dans un menu.
                    let t = wide(&s.name.replace('&', "&&"));
                    let _ = AppendMenuW(sub, f, ID_HDR_SCREEN + i, PCWSTR(t.as_ptr()));
                }
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(sub, MF_STRING, ID_HDR_OPTIONS, w!("Options HDR…"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("HDR"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(MF_STRING, ID_SETTINGS, "Options…");
        add(MF_STRING, ID_SOUND, "Paramètres son de Windows");
        let auto = if util::autostart_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        add(auto, ID_AUTOSTART, "Lancer au démarrage");
        add(
            MF_STRING,
            ID_VLC_MODULE,
            if vlc_installed {
                "Retirer le module VLC"
            } else {
                "Installer le module VLC (piste exacte)"
            },
        );
        add(
            if keep_awake {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
            ID_KEEP_AWAKE,
            "Garder la sortie numérique éveillée",
        );
        add(MF_STRING, ID_UPDATE_CHECK, "Rechercher une mise à jour");
        add(MF_STRING, ID_ABOUT, "À propos et mentions légales");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(MF_STRING, ID_QUIT, "Quitter");

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Sans ça, le menu ne se ferme pas quand on clique ailleurs.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let id = cmd.0 as usize;
        if id == ID_ABOUT {
            let text = wide(&about_text());
            MessageBoxW(
                Some(hwnd),
                PCWSTR(text.as_ptr()),
                w!("À propos d'AudioPulse Tray"),
                MB_OK | MB_ICONINFORMATION,
            );
        } else if matches!(id, ID_UPMIX_OFF | ID_UPMIX_X2 | ID_UPMIX_X3) {
            let mode = match id {
                ID_UPMIX_X2 => Mode::X2,
                ID_UPMIX_X3 => Mode::X3,
                _ => Mode::Off,
            };
            upmix_dialog(hwnd, &path, up_mode, mode);
        } else if id == ID_UPMIX_HELP {
            ShellExecuteW(
                None,
                w!("open"),
                w!("https://vb-audio.com/Cable/"),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        } else if let Some(s) = id.checked_sub(ID_HDR_SCREEN).and_then(|i| screens.get(i)) {
            rules::set_hdr(&s.path, !s.on);
        } else if id == ID_KEEP_AWAKE {
            keep_awake_dialog(hwnd, &path, keep_awake);
        } else if id == ID_VLC_MODULE {
            vlc_module_dialog(hwnd, vlc_installed);
            with_app(|a| {
                let _ = a.tx.send(Cmd::Refresh);
            });
        } else if id != 0 {
            with_app(|a| a.on_command(id));
        }
    }
}

/// Installe ou retire le module VLC, en expliquant ce qui va se passer.
/// Appelé hors de l'emprunt de `APP` (boîtes de dialogue modales).
pub(super) fn vlc_module_dialog(hwnd: HWND, installed: bool) {
    let msgbox = |text: &str, flags: MESSAGEBOX_STYLE| -> MESSAGEBOX_RESULT {
        let t = wide(text);
        unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), w!("Module VLC"), flags) }
    };
    if process::is_running("vlc") {
        msgbox(
            "Ferme VLC d'abord, puis recommence.\n\nVLC réécrit sa configuration en quittant : la modifier pendant qu'il tourne ne tiendrait pas.",
            MB_OK | MB_ICONINFORMATION,
        );
        return;
    }
    if installed {
        let r = match vlc_module::uninstall() {
            Ok(()) => "Module retiré. VLC reprend sa configuration d'avant.".to_string(),
            Err(e) => format!("Impossible de retirer le module : {e}"),
        };
        msgbox(&r, MB_OK | MB_ICONINFORMATION);
        return;
    }
    let ok = msgbox(
        "Le module VLC permet de voir la piste audio réellement choisie (codec, canaux, langue), même avec 15 pistes.\n\n\
         • Un petit script est copié dans %APPDATA%\\vlc\\lua\\intf\\audiopulse.lua.\n\
         • Deux lignes sont ajoutées à la configuration de VLC (une copie de sécurité est gardée).\n\
         • Rien ne passe par le réseau, aucun mot de passe.\n\n\
         Tu pourras le retirer au même endroit. Installer ?",
        MB_OKCANCEL | MB_ICONQUESTION,
    );
    if ok != IDOK {
        return;
    }
    let r = match vlc_module::install() {
        Ok(()) => {
            "Module installé. Lance VLC : la piste choisie s'affichera dans AudioPulse.".to_string()
        }
        Err(e) => format!("Installation impossible : {e}"),
    };
    msgbox(&r, MB_OK | MB_ICONINFORMATION);
}

/// « 1,5 » pour -1.5 dB.
fn db_label(db: f32) -> String {
    format!("{}", -db).replace('.', ",")
}

/// Change le mode d'upmix ; explique le fonctionnement à la première
/// activation. Appelé hors de l'emprunt de `APP` (boîte modale).
pub(super) fn upmix_dialog(hwnd: HWND, path: &std::path::Path, current: Mode, mode: Mode) {
    if mode == current {
        return;
    }
    let (mut cfg, _) = config::load_or_create(path);
    if current == Mode::Off {
        let what = match mode {
            Mode::X3 => format!(
                "Stéréo X3 : l'avant gauche/droite est recopié sur les côtés et l'arrière, \
                 les six enceintes baissées de {} dB.",
                db_label(cfg.upmix.x3_db)
            ),
            _ => format!(
                "Stéréo X2 : l'avant gauche/droite est recopié à l'arrière, \
                 les quatre enceintes baissées de {} dB.",
                db_label(cfg.upmix.x2_db)
            ),
        };
        let t = wide(&format!(
            "{what}\n\n\
             • La carte virtuelle « CABLE Input » devient la sortie par défaut de Windows : \
             les applis y jouent, AudioPulse recopie les canaux et envoie le tout à ta vraie sortie.\n\
             • Délai ajouté : environ 40 ms (sans effet sur un film, sensible dans un jeu nerveux).\n\
             • Les graves vont aussi au caisson. Un film déjà en 5.1/7.1 passe tel quel.\n\
             • Le volume de Windows reste le même curseur.\n\
             • En désactivant (ou en quittant AudioPulse), ta sortie habituelle est rétablie.\n\n\
             Activer ?"
        ));
        let r = unsafe {
            MessageBoxW(
                Some(hwnd),
                PCWSTR(t.as_ptr()),
                w!("Upmix stéréo"),
                MB_OKCANCEL | MB_ICONQUESTION,
            )
        };
        if r != IDOK {
            return;
        }
    }
    cfg.upmix.mode = mode.key().into();
    let _ = config::save(path, &cfg);
    rules::user_chose_upmix();
}

/// Active ou coupe le flux de silence, en expliquant à quoi il sert.
/// Appelé hors de l'emprunt de `APP` (boîte de dialogue modale).
fn keep_awake_dialog(hwnd: HWND, path: &std::path::Path, on: bool) {
    let (mut cfg, _) = config::load_or_create(path);
    if !on {
        let t = wide(
            "Activer « Garder la sortie numérique éveillée » ?\n\n\
             Sans son, Windows coupe le signal numérique (S/PDIF optique ou coaxial, HDMI). \
             Au son suivant, l'ampli ou le décodeur doit se recaler et reste muet un instant : \
             le début des notifications est coupé.\n\n\
             • AudioPulse envoie en continu du silence (inaudible) sur la sortie par défaut, \
             seulement quand elle est numérique.\n\
             • Le flux est lâché après 10 min sans clavier ni souris, pour que le PC puisse se mettre en veille.\n\
             • Une appli en mode exclusif (bitstream Dolby/DTS) reste prioritaire.\n\
             • Coût négligeable : aucun calcul, Windows gère le silence.",
        );
        let r = unsafe {
            MessageBoxW(
                Some(hwnd),
                PCWSTR(t.as_ptr()),
                w!("Sortie numérique"),
                MB_OKCANCEL | MB_ICONQUESTION,
            )
        };
        if r != IDOK {
            return;
        }
    }
    cfg.output.keep_awake = !on;
    let _ = config::save(path, &cfg);
    rules::user_chose_awake();
}

fn about_text() -> String {
    format!(
        "AudioPulse Tray {}\n\
         Ce que joue l'app, ce que fait Windows, ce qui sort vers les enceintes.\n\n\
         Licence MIT · https://github.com/RynuX/audiopulse-tray\n\n\
         Mentions légales\n\
         Dolby, Dolby Atmos, Dolby Digital, Dolby Digital Plus et Dolby TrueHD sont des marques de Dolby Laboratories. \
         DTS et DTS-HD sont des marques de DTS, Inc. (Xperi). VLC est une marque de VideoLAN. \
         Ces noms servent uniquement à décrire le format détecté. AudioPulse Tray n'est ni affilié, \
         ni approuvé, ni certifié par ces sociétés.",
        env!("CARGO_PKG_VERSION")
    )
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP => {
                    with_app(|a| a.toggle_detail());
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_SNAPSHOT => {
            with_app(|a| a.on_snapshot());
            LRESULT(0)
        }
        WM_UPDATE => {
            with_app(|a| a.on_update_msg(wparam.0));
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DPICHANGED => {
            // Thème clair/sombre ou échelle changés : redessiner l'icône.
            with_app(|a| {
                a.icon_spec = None;
                a.on_snapshot();
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            let tc = with_app(|a| a.taskbar_created).unwrap_or(0);
            if tc != 0 && msg == tc {
                with_app(|a| a.add_tray_icon());
                return LRESULT(0);
            }
            if msg == detail::WM_DETAIL_CLOSED {
                with_app(|a| a.shared.detail_open.store(false, Ordering::Relaxed));
                return LRESULT(0);
            }
            if msg == options::WM_OPTIONS_CHANGED {
                with_app(|a| {
                    let _ = a.tx.send(Cmd::Refresh);
                });
                return LRESULT(0);
            }
            if msg == detail::WM_DETAIL_COPY {
                with_app(|a| a.copy_summary());
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

// ---------------------------------------------------------------------------
// Thread de collecte
// ---------------------------------------------------------------------------

fn collector(
    hwnd_raw: isize,
    shared: Arc<Shared>,
    rx: Receiver<Cmd>,
    path: PathBuf,
    mut cfg: Config,
) {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    let mut wasapi = Wasapi::new().ok();
    let mut cfg_mtime = config::modified(&path);
    let mut cfg_error: Option<String> = None;
    let mut next_full = Instant::now();
    let mut last_sound = Instant::now();
    let mut media_cache: MediaCache = None;
    let mut vlc_cache: MediaCache = None;
    let mut open_cache = OpenFileCache::default();
    // Fichier en lecture par lecteur : un changement remet à zéro la mémoire
    // des canaux de ce lecteur.
    let mut last_titles: Vec<(String, Option<String>)> = Vec::new();
    let mut tracker = Tracker::default();
    let mut memory = crate::activity::Memory::default();
    let mut notify_id: u64 = 0;

    loop {
        let detail_open = shared.detail_open.load(Ordering::Relaxed);
        let silent_long = last_sound.elapsed() > Duration::from_secs(cfg.ui.silence_after_s);
        // Veille : on échantillonne moins souvent quand rien ne joue.
        let sample_every = if detail_open {
            Duration::from_millis(50)
        } else if silent_long {
            Duration::from_millis(400)
        } else {
            Duration::from_millis(100)
        };

        if let Some(w) = wasapi.as_mut() {
            w.sample();
        }

        if Instant::now() >= next_full {
            // Config modifiée à la main ? On la relit.
            let m = config::modified(&path);
            if m != cfg_mtime {
                cfg_mtime = m;
                let (c, err) = config::load_or_create(&path);
                cfg = c;
                cfg_error = err;
                if let Ok(mut p) = shared.priority.lock() {
                    *p = cfg.ui.source_priority;
                }
            }
            if let Ok(p) = shared.priority.lock() {
                cfg.ui.source_priority = *p;
            }

            if wasapi.is_none() {
                wasapi = Wasapi::new().ok();
            }
            if let Some(w) = wasapi.as_mut() {
                w.route = shared.upmix.lock().ok().and_then(|u| u.route.clone());
            }
            let win = match wasapi.as_mut() {
                Some(w) => {
                    w.refresh_device();
                    w.refresh_sessions();
                    let (peaks, apps) = w.take_peaks();
                    // Mémoire courte : canaux utilisés sur les ~20 dernières secondes.
                    let now = Instant::now();
                    let th = analysis::ACTIVE_THRESHOLD;
                    let recent = memory.observe("", &peaks, th, now);
                    let mut apps = apps;
                    for a in &mut apps {
                        if !a.channels.is_empty() {
                            a.recent = memory.observe(&a.name, &a.channels, th, now);
                        }
                    }
                    let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
                    memory.retain(&names);
                    // Navigateur : nouvel onglet ou nouvelle vidéo (titre de
                    // fenêtre changé) = on repart de zéro pour ses canaux.
                    let browsers: Vec<String> = apps
                        .iter()
                        .filter(|a| crate::activity::is_browser(&a.name))
                        .map(|a| a.name.to_lowercase())
                        .collect();
                    for (exe, title) in super::process::window_titles(&browsers) {
                        let key = format!("titre:{exe}");
                        let title = Some(title);
                        match last_titles.iter_mut().find(|(k, _)| *k == key) {
                            Some((_, t)) if *t != title => {
                                *t = title;
                                memory.forget_prefix(&exe);
                            }
                            Some(_) => {}
                            None => last_titles.push((key, title)),
                        }
                    }
                    // Capture de la sortie seulement quand du son sort sur
                    // plus de deux canaux (rien à comparer sinon).
                    let multi = w.mix.as_ref().is_some_and(|m| m.channels > 2);
                    let silent_long =
                        last_sound.elapsed() > Duration::from_secs(cfg.ui.silence_after_s);
                    // Pendant l'upmix, la recopie des canaux est voulue : rien
                    // à signaler comme faux surround.
                    w.set_loopback(
                        cfg.analysis.loopback && multi && !silent_long && w.route.is_none(),
                    );
                    WindowsAudio {
                        device_name: w.device_name.clone(),
                        device_id: w.device_id.clone(),
                        mix: w.mix.clone(),
                        device_format: w.device_format.clone(),
                        output_kind: w.output_kind.clone(),
                        port: w.port,
                        peaks,
                        recent,
                        apps,
                        error: w.error.clone(),
                        exclusive: None,
                        physical_speakers: w.physical_speakers(),
                        spatial: w.spatial(),
                        surround: w.surround_report(),
                    }
                }
                None => WindowsAudio {
                    error: Some("WASAPI indisponible".into()),
                    ..Default::default()
                },
            };
            rules::heard(win.apps.iter().map(|a| a.pid));
            if win.peaks.iter().any(|p| *p > analysis::ACTIVE_THRESHOLD) {
                last_sound = Instant::now();
            }

            let players = probe_players(
                &cfg,
                &win.apps,
                win.peaks.iter().any(|p| *p > analysis::ACTIVE_THRESHOLD),
                &mut media_cache,
                &mut vlc_cache,
                &mut open_cache,
            );
            for p in &players {
                if let PlayerProbe::Ok(st) = p {
                    let key = st.exe_prefix.clone();
                    let title = st.file.clone().or_else(|| st.title.clone());
                    match last_titles.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, t)) if *t != title => {
                            *t = title;
                            memory.forget_prefix(&key);
                            if let Some(w) = wasapi.as_mut() {
                                w.reset_surround();
                            }
                        }
                        Some(_) => {}
                        None => last_titles.push((key, title)),
                    }
                }
            }
            // Lecteur en lecture mais mixeur muet : a-t-il pris la sortie en
            // mode exclusif (bitstream, sortie « bit-perfect ») ? On ne le
            // vérifie que dans ce cas, pas en permanence.
            let mut win = win;
            let player_playing = players.iter().any(|p| {
                matches!(p, PlayerProbe::Ok(st) if st.state == crate::model::PlayState::Playing)
            });
            if win.peaks.iter().any(|p| *p > analysis::ACTIVE_THRESHOLD) {
                win.exclusive = Some(false);
            } else if player_playing {
                win.exclusive = wasapi.as_ref().and_then(|w| w.exclusive_in_use());
            }
            let mut snap = analysis::analyze(&Inputs {
                cfg: &cfg,
                players: &players,
                win: &win,
                silent_for: last_sound.elapsed(),
                hdr_on: rules::hdr_on(detail_open && cfg.ui.show_hdr),
            });
            if let Some(e) = &cfg_error {
                snap.warnings.push((e.clone(), crate::model::Tone::Warn));
            }
            if let Some(n) =
                tracker.observe(&snap, &local_stamp(), Instant::now(), cfg.ui.notifications)
            {
                notify_id += 1;
                snap.notify = Some(n);
                snap.notify_id = notify_id;
            }
            snap.history = tracker.entries();
            if !snap.history.is_empty() {
                snap.summary.push_str("\nHistorique :\n");
                for (t, h) in &snap.history {
                    snap.summary.push_str(&format!("  {t}  {h}\n"));
                }
            }
            if let Ok(mut s) = shared.snapshot.lock() {
                *s = snap;
            }
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_SNAPSHOT, WPARAM(0), LPARAM(0));
            }
            let interval = if detail_open {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(cfg.poll_interval_ms)
            };
            next_full = Instant::now() + interval;
        }

        match rx.recv_timeout(sample_every) {
            Ok(Cmd::Refresh) => next_full = Instant::now(),
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    drop(wasapi);
    unsafe { CoUninitialize() };
}

/// Dernier fichier inspecté (chemin, résultat) : on ne relit pas l'en-tête
/// à chaque relevé.
type MediaCache = Option<(String, Result<media::MediaAudio, String>)>;

/// Interroge les lecteurs lancés, dans l'ordre de priorité.
fn probe_players(
    cfg: &Config,
    apps: &[crate::model::AppActivity],
    sound: bool,
    cache: &mut MediaCache,
    vlc_cache: &mut MediaCache,
    open_cache: &mut OpenFileCache,
) -> Vec<PlayerProbe> {
    if cfg.ui.source_priority == SourcePriority::Windows {
        return Vec::new();
    }
    let mut vlc_probe = None;
    let mut mpc_probe = None;
    // Pas de requête HTTP si le lecteur ne tourne pas : rien à payer au repos.
    if cfg.vlc.enabled && process::is_running("vlc") {
        vlc_probe = Some(probe_vlc(cfg, vlc_cache));
    }
    if cfg.mpc.enabled {
        if let Some(exe) = process::running_name(&["mpc-hc", "mpc-be"]) {
            mpc_probe = Some(probe_mpc(cfg, &exe, cache));
        }
    }
    let order = if cfg.ui.source_priority == SourcePriority::Mpc {
        [mpc_probe, vlc_probe]
    } else {
        [vlc_probe, mpc_probe]
    };
    let mut out: Vec<PlayerProbe> = order.into_iter().flatten().collect();
    // Autre lecteur (Films & TV, mpv…) : le fichier qu'il a ouvert, lu comme
    // MediaInfo. Passe devant s'il est l'appli qui sonne.
    if let Some(p) = probe_open_file(cfg, apps, sound, &out, open_cache) {
        out.insert(0, p);
    }
    out
}

/// Fichier ouvert par l'appli la plus forte, relu toutes les 5 s au plus.
#[derive(Default)]
struct OpenFileCache {
    pid: u32,
    at: Option<Instant>,
    path: Option<String>,
    media: MediaCache,
}

fn probe_open_file(
    cfg: &Config,
    apps: &[crate::model::AppActivity],
    sound: bool,
    known: &[PlayerProbe],
    c: &mut OpenFileCache,
) -> Option<PlayerProbe> {
    if !cfg.mpc.read_files {
        return None;
    }
    let loudest = apps
        .iter()
        .filter(|a| a.peak > analysis::ACTIVE_THRESHOLD)
        .max_by(|a, b| a.peak.total_cmp(&b.peak));
    // Pas d'appli qui sonne, alors que du son sort : Windows ne l'attribue à
    // personne (vieux Windows Media Player…). On cherche un lecteur connu.
    let (exe, pid) = match loudest {
        Some(a) => (a.name.clone(), a.pid),
        None if sound => {
            let names: Vec<&str> = openfile::known_players().collect();
            process::running(&names)?
        }
        None => return None,
    };
    let exe_l = exe.to_lowercase();
    if crate::activity::is_browser(&exe_l) || pid == 0 {
        return None;
    }
    // Déjà décrit par son propre collecteur (module VLC, interface MPC).
    let covered = known.iter().any(|p| match p {
        PlayerProbe::Ok(st) => exe_l.starts_with(&st.exe_prefix.to_lowercase()),
        _ => false,
    });
    if covered {
        return None;
    }
    let stale = c.pid != pid || c.at.is_none_or(|t| t.elapsed() > Duration::from_secs(5));
    if stale {
        let files = openfiles::open_files(pid);
        c.pid = pid;
        c.at = Some(Instant::now());
        c.path = openfile::pick(files.iter().map(String::as_str)).map(str::to_string);
    }
    let path = c.path.clone()?;
    if c.media.as_ref().map(|m| &m.0) != Some(&path) {
        c.media = Some((path.clone(), media::inspect(std::path::Path::new(&path))));
    }
    match c.media.as_ref().map(|m| &m.1) {
        Some(Ok(m)) => Some(PlayerProbe::Ok(openfile::status(&exe, &path, m))),
        Some(Err(e)) => Some(PlayerProbe::Err {
            player: openfile::player_name(&exe),
            message: format!(
                "fichier {} illisible : {e}",
                path.rsplit('\\').next().unwrap_or(&path)
            ),
            hint: String::new(),
        }),
        None => None,
    }
}

/// VLC : module (fichier local) d'abord, interface web seulement si un mot
/// de passe est configuré, sinon un simple conseil.
fn probe_vlc(cfg: &Config, cache: &mut MediaCache) -> PlayerProbe {
    match vlc_module::read_now() {
        Some(Ok(mut s)) => {
            // Détails façon MediaInfo : débit, CBR/VBR, résolution, lus une
            // fois par fichier dans ses en-têtes et sa première trame.
            if let (Some(path), true) = (s.file.clone(), cfg.mpc.read_files) {
                if cache.as_ref().map(|c| &c.0) != Some(&path) {
                    *cache = Some((path.clone(), media::inspect(std::path::Path::new(&path))));
                }
                if let Some((_, Ok(m))) = cache.as_ref() {
                    vlc_module::enrich(&mut s, m);
                }
            }
            return PlayerProbe::Ok(s);
        }
        Some(Err(e)) => {
            return PlayerProbe::Err {
                player: "VLC".into(),
                message: format!("module VLC illisible ({e})"),
                hint: String::new(),
            }
        }
        None => {}
    }
    if !cfg.vlc.password.is_empty() {
        return match vlc::fetch(
            &cfg.vlc.url,
            &cfg.vlc.password,
            Duration::from_millis(cfg.vlc.timeout_ms),
        ) {
            Ok(s) => PlayerProbe::Ok(s),
            Err(e) => PlayerProbe::Err {
                player: "VLC".into(),
                message: e.message(),
                hint: e.hint().into(),
            },
        };
    }
    PlayerProbe::Unknown {
        player: "VLC".into(),
        hint: if vlc_module::installed() {
            "Module VLC installé : relance VLC pour l'activer".into()
        } else {
            "Piste exacte : clic droit › Installer le module VLC".into()
        },
    }
}

fn probe_mpc(cfg: &Config, exe: &str, cache: &mut MediaCache) -> PlayerProbe {
    let be = exe.to_lowercase().starts_with("mpc-be");
    let player = if be { "MPC-BE" } else { "MPC-HC" };
    let prefix = if be { "mpc-be" } else { "mpc-hc" };
    let vars = match mpc::fetch(&cfg.mpc.url, Duration::from_millis(cfg.mpc.timeout_ms)) {
        Ok(v) => v,
        Err(e) => {
            return PlayerProbe::Err {
                player: player.into(),
                message: e.message(),
                hint: e.hint().into(),
            }
        }
    };
    let mut status = PlayerStatus {
        player: player.into(),
        exe_prefix: prefix.into(),
        via: "HTTP".into(),
        state: vars.state,
        title: vars.file.clone(),
        audio: Vec::new(),
        track_note: None,
        active: None,
        file: None,
        video: Default::default(),
    };
    if vars.state == PlayState::Stopped {
        return PlayerProbe::Ok(status);
    }
    let Some(path) = vars.filepath.clone() else {
        return PlayerProbe::Ok(status);
    };
    if !cfg.mpc.read_files {
        return PlayerProbe::Err {
            player: player.into(),
            message: "codec inconnu (lecture des fichiers désactivée)".into(),
            hint: "Options › Lecteurs › Lire les fichiers.".into(),
        };
    }
    if cache.as_ref().map(|c| &c.0) != Some(&path) {
        *cache = Some((path.clone(), media::inspect(std::path::Path::new(&path))));
    }
    match cache.as_ref().map(|c| &c.1) {
        Some(Ok(m)) => {
            status.via = "HTTP + fichier".into();
            status.audio = m.tracks.clone();
            status.video = m.video;
            if m.tracks.len() > 1 {
                status.track_note = Some(format!(
                    "{} pistes audio : celle par défaut du fichier est affichée (MPC ne dit pas laquelle est active)",
                    m.tracks.len()
                ));
            }
            PlayerProbe::Ok(status)
        }
        Some(Err(e)) => PlayerProbe::Err {
            player: player.into(),
            message: format!("codec illisible : {e}"),
            hint: String::new(),
        },
        None => PlayerProbe::Ok(status),
    }
}

/// Heure locale « HH:MM:SS » pour l'historique.
fn local_stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}
