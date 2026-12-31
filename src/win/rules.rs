//! Thread des règles par application (`crate::rules`).
//!
//! Upmix et maintien en éveil : la règle ne touche pas à `config.toml`, elle
//! passe devant ([`upmix_mode`], [`keep_awake`]) tant que l'appli tourne.
//! Sortie : c'est le thread `upmix` qui change la sortie par défaut
//! ([`take_output`]), car il la remplace déjà par la carte virtuelle ; deux
//! threads qui l'écrivent se battraient. Sortie et HDR d'avant sont notés sur
//! disque avant tout changement, pour être rétablis même après un plantage.

use super::upmix_engine::SharedStatus;
use super::{hdr, policy, process, profile};
use crate::config::{self, Config};
use crate::rules::{KnownApp, Saved, ScreenInfo, ScreenProfile, Tracker, Wanted};
use crate::upmix::Mode;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_secs(1);
/// Une fenêtre a demandé l'état des écrans il y a moins que ça.
const WATCH: Duration = Duration::from_secs(5);
/// Une sortie HDMI disparaît un instant quand le HDR change : la demande
/// attend son retour.
const OUTPUT_WAIT: Duration = Duration::from_secs(15);
/// Applis proposées dans les options, et applis dont on garde le chemin.
const MAX_APPS: usize = 8;
const MAX_KNOWN: usize = 64;

struct Live {
    wanted: Wanted,
    /// L'utilisateur a changé le réglage à la main pendant la règle : son
    /// choix passe devant jusqu'à la fin de celle-ci.
    skip_upmix: bool,
    skip_awake: bool,
    /// Sortie à mettre par défaut, et date de la demande.
    output: Option<(String, Instant)>,
    /// Applis vues, la plus récente d'abord ; gardées dans `apps.json`.
    apps: Vec<KnownApp>,
    apps_changed: bool,
    /// Écrans allumés, si quelqu'un l'a demandé.
    screens: Option<Vec<ScreenInfo>>,
    /// Changements demandés à la main : (écran, HDR).
    asks: Vec<(String, bool)>,
    watched: Option<Instant>,
    hdr_failed: bool,
    profile_failed: bool,
    stopping: bool,
}

static LIVE: Mutex<Live> = Mutex::new(Live {
    wanted: Wanted {
        apps: Vec::new(),
        output: None,
        upmix: None,
        keep_awake: None,
        hdr: None,
        profiles: Vec::new(),
    },
    skip_upmix: false,
    skip_awake: false,
    output: None,
    apps: Vec::new(),
    apps_changed: false,
    screens: None,
    asks: Vec::new(),
    watched: None,
    hdr_failed: false,
    profile_failed: false,
    stopping: false,
});

/// Réveille le thread sans attendre son prochain passage.
static WAKE: Condvar = Condvar::new();

/// Ce qu'il faudra remettre. Verrouillé pendant tout changement, pour que la
/// fermeture d'AudioPulse ne se croise pas avec le thread.
static SAVED: Mutex<Option<Saved>> = Mutex::new(None);

fn live() -> MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mode d'upmix à appliquer, règle comprise.
pub fn upmix_mode(cfg: &Config) -> Mode {
    let l = live();
    let forced = l.wanted.upmix.filter(|_| !l.skip_upmix);
    forced.unwrap_or_else(|| Mode::parse(&cfg.upmix.mode))
}

pub fn keep_awake(cfg: &Config) -> bool {
    let l = live();
    let forced = l.wanted.keep_awake.filter(|_| !l.skip_awake);
    forced.unwrap_or(cfg.output.keep_awake)
}

/// L'utilisateur vient de choisir lui-même un mode d'upmix.
pub fn user_chose_upmix() {
    live().skip_upmix = true;
}

pub fn user_chose_awake() {
    live().skip_awake = true;
}

/// AudioPulse se ferme : plus personne ne doit changer la sortie.
pub fn stopping() -> bool {
    live().stopping
}

/// Sortie demandée par une règle, si elle est branchée (`active`).
pub fn take_output(active: impl Fn(&str) -> bool) -> Option<String> {
    let mut l = live();
    let (id, since) = l.output.as_ref()?;
    if active(id) {
        return l.output.take().map(|(id, _)| id);
    }
    if since.elapsed() > OUTPUT_WAIT {
        l.output = None;
    }
    None
}

/// Applis qui jouent du son, relevées par la collecte.
pub fn heard(pids: impl Iterator<Item = u32>) {
    let paths: Vec<String> = pids
        .filter(|p| *p != std::process::id())
        .filter_map(process::exe_path)
        .collect();
    for p in paths {
        note_app(&p, false);
    }
}

/// Retient une appli et son chemin. `front` la remet en tête de liste.
pub fn note_app(path: &str, front: bool) {
    let name = crate::rules::file_name(path);
    if name.is_empty() {
        return;
    }
    let mut l = live();
    let app = KnownApp {
        name: name.to_string(),
        path: path.to_string(),
    };
    let old = l
        .apps
        .iter()
        .position(|a| a.name.eq_ignore_ascii_case(name));
    match old {
        // Appli mise à jour ou déplacée : le chemin change parfois.
        Some(i) if !front && i < MAX_APPS => {
            if l.apps[i].path == path {
                return;
            }
            l.apps[i] = app;
        }
        _ => {
            if let Some(i) = old {
                l.apps.remove(i);
            }
            l.apps.insert(0, app);
            l.apps.truncate(MAX_KNOWN);
        }
    }
    l.apps_changed = true;
}

fn apps_path(config: &Path) -> PathBuf {
    config.with_file_name("apps.json")
}

fn load_apps(config: &Path) {
    let saved: Vec<KnownApp> = std::fs::read_to_string(apps_path(config))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut l = live();
    for a in saved {
        if !l.apps.iter().any(|x| x.name.eq_ignore_ascii_case(&a.name)) {
            l.apps.push(a);
        }
    }
}

fn save_apps(config: &Path) {
    let apps = {
        let mut l = live();
        if !std::mem::take(&mut l.apps_changed) {
            return;
        }
        l.apps.clone()
    };
    if let Ok(t) = serde_json::to_string(&apps) {
        let _ = std::fs::write(apps_path(config), t);
    }
}

/// Applis proposées pour une règle, d'après celles déjà vues.
pub fn recent(apps: &[KnownApp]) -> Vec<String> {
    apps.iter().take(MAX_APPS).map(|a| a.name.clone()).collect()
}

/// État lu par la fenêtre d'options.
pub struct Info {
    /// Applis vues, la plus récente d'abord.
    pub apps: Vec<KnownApp>,
    pub running: Vec<String>,
    pub screens: Option<Vec<ScreenInfo>>,
    pub hdr_failed: bool,
    pub profile_failed: bool,
    /// Mode d'upmix imposé en ce moment par une règle.
    pub upmix: Option<Mode>,
}

pub fn info() -> Info {
    let mut l = live();
    watch(&mut l);
    Info {
        apps: l.apps.clone(),
        running: l.wanted.apps.clone(),
        screens: l.screens.clone(),
        hdr_failed: l.hdr_failed,
        profile_failed: l.profile_failed,
        upmix: l.wanted.upmix.filter(|_| !l.skip_upmix),
    }
}

/// Demande un état des écrans à jour, tout de suite si personne ne regardait.
fn watch(l: &mut Live) {
    if l.watched.is_none_or(|t| t.elapsed() >= WATCH) {
        WAKE.notify_one();
    }
    l.watched = Some(Instant::now());
}

/// Un écran est-il en HDR ? Dernier état connu si `fresh` est faux.
pub fn hdr_on(fresh: bool) -> Option<bool> {
    let mut l = live();
    if fresh {
        watch(&mut l);
    }
    l.screens.as_ref().map(|v| v.iter().any(|s| s.on))
}

/// Écrans allumés, tels que Windows les décrit maintenant.
pub fn screens() -> Vec<ScreenInfo> {
    hdr::screens()
        .into_iter()
        .enumerate()
        .map(|(i, s)| ScreenInfo {
            name: if s.name.trim().is_empty() {
                format!("Écran {}", i + 1)
            } else {
                s.name
            },
            path: s.path,
            hdr: s.capable,
            on: s.on,
            profiles: profile::list(s.source.0, s.source.1),
        })
        .collect()
}

/// L'utilisateur active ou coupe le HDR d'un écran. Fait par le thread des
/// règles : l'écran peut mettre une seconde ou deux à changer de mode.
pub fn set_hdr(screen: &str, on: bool) {
    let mut l = live();
    l.asks.push((screen.to_string(), on));
    // Affiché aussitôt ; le prochain relevé corrige si Windows a refusé.
    for s in l.screens.iter_mut().flatten().filter(|s| s.path == screen) {
        s.on = on;
    }
    WAKE.notify_one();
}

/// Applique les demandes faites à la main. Un écran choisi ainsi n'est plus
/// remis comme avant à la fin d'une règle.
fn apply_asks(config: &Path) {
    let asks = std::mem::take(&mut live().asks);
    if asks.is_empty() {
        return;
    }
    let mut ok = true;
    if let Ok(mut g) = SAVED.lock() {
        if stopping() {
            return;
        }
        let s = g.get_or_insert_with(Saved::default);
        let screens = hdr::screens();
        for (path, on) in &asks {
            if s.hdr_before.iter().any(|m| m.screen == *path) {
                s.hdr_before.retain(|m| m.screen != *path);
                store(config, s);
            }
            ok &= screens
                .iter()
                .find(|x| x.path == *path)
                .is_some_and(|x| x.on == *on || hdr::set(x, *on));
        }
    }
    live().hdr_failed = !ok;
}

fn state_path(config: &Path) -> PathBuf {
    config.with_file_name("rules-state.json")
}

fn load(config: &Path) -> Saved {
    std::fs::read_to_string(state_path(config))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn store(config: &Path, s: &Saved) {
    let p = state_path(config);
    if *s == Saved::default() {
        let _ = std::fs::remove_file(p);
    } else if let Ok(t) = serde_json::to_string(s) {
        let _ = std::fs::write(p, t);
    }
}

/// Active, coupe ou remet le HDR des écrans compatibles. Renvoie `false` si
/// Windows a refusé.
fn apply_hdr(config: &Path, s: &mut Saved, want: Option<bool>) -> bool {
    if want == s.hdr {
        return true;
    }
    let screens = hdr::screens();
    let list: Vec<(String, bool)> = screens
        .iter()
        .filter(|x| x.capable)
        .map(|x| (x.path.clone(), x.on))
        .collect();
    let changes = s.plan_hdr(want, &list);
    // Noté avant de changer quoi que ce soit.
    if want.is_some() {
        store(config, s);
    }
    let mut ok = true;
    for (path, on) in changes {
        ok &= screens
            .iter()
            .find(|x| x.path == path)
            .is_some_and(|x| hdr::set(x, on));
    }
    ok
}

/// Met ou remet les profils couleur. Renvoie `false` en cas d'échec.
fn apply_profiles(config: &Path, s: &mut Saved, want: &[ScreenProfile]) -> bool {
    if want.is_empty() && s.profiles.is_empty() {
        return true;
    }
    let screens = hdr::screens();
    let list: Vec<(String, bool)> = screens.iter().map(|x| (x.path.clone(), x.on)).collect();
    let source = |path: &str| screens.iter().find(|x| x.path == path).map(|x| x.source);
    let before = s.clone();
    let (changes, mut ok) = s.plan_profiles(want, &list, |path, hdr| {
        source(path).and_then(|(a, id)| profile::current(a, id, hdr))
    });
    if *s != before && !want.is_empty() {
        store(config, s);
    }
    for (path, hdr, name) in changes {
        ok &= source(&path).is_some_and(|(a, id)| profile::set(a, id, hdr, &name));
    }
    ok
}

/// Une règle en cours ? Compare aussi le chemin si la règle en donne un.
fn is_open(r: &crate::rules::Rule, list: &[(String, u32)]) -> bool {
    let exe = r.exe();
    list.iter().filter(|(n, _)| *n == exe).any(|(_, pid)| {
        !r.wants_path()
            || process::exe_path(*pid)
                .is_some_and(|p| p.to_lowercase() == r.app.replace('/', "\\").to_lowercase())
    })
}

pub fn run(path: PathBuf, status: SharedStatus) {
    let mut cfg = config::load_or_create(&path).0;
    let mut mtime = config::modified(&path);
    let mut tracker = Tracker::default();
    if let Ok(mut s) = SAVED.lock() {
        *s = Some(load(&path));
    }
    load_apps(&path);
    loop {
        save_apps(&path);
        let m = config::modified(&path);
        if m != mtime {
            // Fichier invalide, ou vide car en cours d'écriture : on garde les
            // règles connues plutôt que de tout remettre à zéro.
            let ok = std::fs::read_to_string(&path)
                .ok()
                .filter(|t| !t.trim().is_empty())
                .and_then(|t| Config::parse(&t).ok());
            if let Some(c) = ok {
                cfg = c;
                mtime = m;
            }
        }
        let wanted = if cfg.rules.iter().any(|r| r.enabled) {
            let list = process::list();
            tracker.update(&cfg.rules, |r| is_open(r, &list), Instant::now())
        } else {
            Wanted::default()
        };

        let watched = {
            let mut l = live();
            if wanted.upmix != l.wanted.upmix {
                l.skip_upmix = false;
            }
            if wanted.keep_awake != l.wanted.keep_awake {
                l.skip_awake = false;
            }
            if l.wanted != wanted {
                l.wanted = wanted.clone();
            }
            l.watched.is_some_and(|t| t.elapsed() < WATCH)
        };
        apply_asks(&path);
        if watched {
            let v = screens();
            let mut l = live();
            // Une demande arrivée entre-temps est déjà affichée.
            if l.asks.is_empty() {
                l.screens = Some(v);
            }
        }

        if let Ok(mut g) = SAVED.lock() {
            if stopping() {
                return;
            }
            let s = g.get_or_insert_with(Saved::default);
            let before = s.clone();
            // La sortie d'abord : couper le HDR fait disparaître un instant
            // la sortie HDMI.
            if wanted.output.is_some() || s.output.is_some() {
                let (current, present) = status
                    .lock()
                    .map(|u| {
                        let w = wanted.output.as_deref();
                        let p = u.outputs.iter().any(|(id, _)| Some(id.as_str()) == w);
                        (u.real.clone(), p)
                    })
                    .unwrap_or_default();
                let change = s.plan_output(wanted.output.as_deref(), present, current.as_deref());
                if *s != before {
                    store(&path, s);
                }
                if let Some(id) = change {
                    live().output = Some((id, Instant::now()));
                }
            }
            if wanted.hdr != s.hdr {
                let ok = apply_hdr(&path, s, wanted.hdr);
                store(&path, s);
                live().hdr_failed = !ok;
            }
            // Après le HDR : chaque mode a son profil.
            let marks = s.profiles.clone();
            let ok = apply_profiles(&path, s, &wanted.profiles);
            let changed = s.profiles != marks;
            if changed {
                store(&path, s);
            }
            if changed || !ok {
                live().profile_failed = !ok;
            }
        }
        let l = live();
        if l.asks.is_empty() {
            let _ = WAKE.wait_timeout(l, TICK);
        }
    }
}

/// À la fermeture d'AudioPulse, après l'arrêt de l'upmix : remet la sortie et
/// le HDR d'avant les règles.
pub fn shutdown(config: &Path, status: &SharedStatus) {
    let Ok(mut g) = SAVED.lock() else { return };
    let Some(mut s) = g.take() else { return };
    if s == Saved::default() {
        return;
    }
    let current = status.lock().ok().and_then(|u| u.real.clone());
    if let Some(id) = s.plan_output(None, false, current.as_deref()) {
        let _ = policy::set_default_output(&id);
    }
    // Les profils d'abord : ils sont remis pour chaque mode, HDR ou SDR.
    apply_profiles(config, &mut s, &[]);
    apply_hdr(config, &mut s, None);
    // Sortie inconnue pour l'instant : elle reste notée pour la prochaine fois.
    store(config, &s);
}

/// À appeler avant toute remise en état : les threads ne changent plus rien.
pub fn stop() {
    live().stopping = true;
}
