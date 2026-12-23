//! Moteur de l'upmix Stéréo X2 / X3 par carte son virtuelle (VB-Cable).
//!
//! Pendant l'upmix, « CABLE Input » devient la sortie par défaut de Windows :
//! les applis y jouent, on lit « CABLE Output », on recopie les canaux
//! (`crate::upmix`) et on envoie le résultat à la vraie sortie. Délai total
//! visé : une quarantaine de millisecondes.
//!
//! Quand l'upmix s'arrête (menu, config, sortie incompatible), la vraie
//! sortie redevient la sortie par défaut. Si AudioPulse a été fermé de force
//! pendant l'upmix, la vraie sortie est rétablie au lancement suivant (son
//! ID est gardé dans `[upmix] device`).
//!
//! Thread à part, prioritaire (MMCSS « Pro Audio ») : la collecte peut
//! bloquer plusieurs secondes sur VLC ou MPC.

use super::{policy, rules, wasapi};
use crate::channels::{self, Layout};
use crate::config::{self, Config};
use crate::upmix::{self, DriftBuffer, Mode, Params, Router};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    eCapture, eMultimedia, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt32;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::Win32::System::Variant::VT_EMPTY;

/// Remplissage visé du tampon de dérive (ms).
const DRIFT_TARGET_MS: u32 = 15;
/// Avance d'écriture visée dans la vraie sortie (ms).
const RENDER_AHEAD_MS: u32 = 20;
const CHECK_EVERY: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(5);

/// État lu par le menu et la collecte.
#[derive(Debug, Clone, Default)]
pub struct UpmixStatus {
    /// Une carte virtuelle VB-Cable est installée.
    pub cable: bool,
    pub can_x2: bool,
    pub can_x3: bool,
    /// Mode qui tourne réellement.
    pub running: Mode,
    /// Source déjà multicanale, passée telle quelle.
    pub native: bool,
    /// (ID de la vraie sortie, ID de « CABLE Input ») pendant l'upmix.
    pub route: Option<(String, String)>,
    pub error: Option<String>,
    /// ID de la vraie sortie, avec ou sans upmix.
    pub real: Option<String>,
    /// Sorties branchées (ID, nom), sans la carte virtuelle.
    pub outputs: Vec<(String, String)>,
}

pub type SharedStatus = Arc<Mutex<UpmixStatus>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    F32,
    I16,
    I32,
}

#[derive(Clone, Copy)]
struct Fmt {
    channels: usize,
    mask: u32,
    rate: u32,
    kind: Kind,
}

const WAVE_FORMAT_PCM: u32 = 1;

unsafe fn parse_fmt(p: *const WAVEFORMATEX) -> Option<Fmt> {
    let base = std::ptr::read_unaligned(p);
    let tag = base.wFormatTag as u32;
    let mut mask = 0;
    let kind = if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        mask = ext.dwChannelMask;
        let sub = ext.SubFormat;
        match (sub, base.wBitsPerSample) {
            (s, 32) if s == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => Kind::F32,
            (s, 16) if s == KSDATAFORMAT_SUBTYPE_PCM => Kind::I16,
            (s, 32) if s == KSDATAFORMAT_SUBTYPE_PCM => Kind::I32,
            _ => return None,
        }
    } else if tag == WAVE_FORMAT_IEEE_FLOAT && base.wBitsPerSample == 32 {
        Kind::F32
    } else if tag == WAVE_FORMAT_PCM && base.wBitsPerSample == 16 {
        Kind::I16
    } else {
        return None;
    };
    if base.nChannels == 0 {
        return None;
    }
    if mask == 0 {
        mask = channels::default_mask_for_count(base.nChannels);
    }
    Some(Fmt {
        channels: base.nChannels as usize,
        mask,
        rate: base.nSamplesPerSec,
        kind,
    })
}

/// Ouvre un flux partagé sur `dev` au format du mixeur.
fn open_client(dev: &IMMDevice) -> Option<(IAudioClient, Fmt)> {
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let p = client.GetMixFormat().ok()?;
        if p.is_null() {
            return None;
        }
        let fmt = parse_fmt(p);
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, p, None);
        CoTaskMemFree(Some(p as *const _));
        init.ok()?;
        Some((client, fmt?))
    }
}

fn mix_fmt(dev: &IMMDevice) -> Option<Fmt> {
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let p = client.GetMixFormat().ok()?;
        if p.is_null() {
            return None;
        }
        let f = parse_fmt(p);
        CoTaskMemFree(Some(p as *const _));
        f
    }
}

fn physical_speakers(dev: &IMMDevice) -> Option<u32> {
    use windows::Win32::Media::Audio::PKEY_AudioEndpoint_PhysicalSpeakers;
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_AudioEndpoint_PhysicalSpeakers).ok()?;
        if pv.vt() == VT_EMPTY {
            return None;
        }
        PropVariantToUInt32(&pv).ok().filter(|m| *m != 0)
    }
}

fn device_id(dev: &IMMDevice) -> String {
    unsafe {
        dev.GetId()
            .ok()
            .map(|p| {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default()
    }
}

struct Cable {
    render_id: String,
    capture: IMMDevice,
}

/// Cherche la paire VB-Cable : « CABLE Input » (sortie) et « CABLE Output »
/// (entrée).
fn find_cable(en: &IMMDeviceEnumerator) -> Option<Cable> {
    let find = |flow, word: &str| -> Option<IMMDevice> {
        unsafe {
            let col = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).ok()?;
            let n = col.GetCount().ok()?;
            (0..n).filter_map(|i| col.Item(i).ok()).find(|d| {
                let name = wasapi::friendly_name(d).unwrap_or_default().to_lowercase();
                name.contains("vb-audio virtual cable") && name.starts_with(word)
            })
        }
    };
    let render = find(eRender, "cable input")?;
    let capture = find(eCapture, "cable output")?;
    Some(Cable {
        render_id: device_id(&render),
        capture,
    })
}

/// Nombre d'enceintes principales (hors caisson) : config, sinon Windows,
/// sinon le format du mixeur.
fn main_speakers(cfg: &Config, dev: &IMMDevice, fmt: &Fmt) -> u8 {
    Layout::parse(&cfg.speakers)
        .or_else(|| physical_speakers(dev).map(Layout::from_mask))
        .unwrap_or_else(|| Layout::from_mask(fmt.mask))
        .main
}

fn params(cfg: &Config, mode: Mode) -> Params {
    Params {
        mode,
        x2_db: cfg.upmix.x2_db,
        x3_db: cfg.upmix.x3_db,
        lfe: cfg.upmix.lfe,
    }
}

/// Flux en cours : carte virtuelle → vraie sortie.
struct Active {
    real_id: String,
    mode: Mode,
    params_key: String,
    cap_client: IAudioClient,
    capture: IAudioCaptureClient,
    in_fmt: Fmt,
    out_client: IAudioClient,
    render: IAudioRenderClient,
    out_fmt: Fmt,
    router: Router,
    drift: DriftBuffer,
    ahead: u32,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    pull: Vec<f32>,
}

fn params_key(p: &Params) -> String {
    format!("{:?}{}{}{}", p.mode, p.x2_db, p.x3_db, p.lfe)
}

impl Active {
    fn open(cable: &Cable, real: &IMMDevice, real_id: String, p: Params) -> Option<Active> {
        unsafe {
            let (cap_client, in_fmt) = open_client(&cable.capture)?;
            let (out_client, out_fmt) = open_client(real)?;
            let capture: IAudioCaptureClient = cap_client.GetService().ok()?;
            let render: IAudioRenderClient = out_client.GetService().ok()?;
            let router = Router::new(in_fmt.mask, out_fmt.mask, in_fmt.rate, p);
            let drift = DriftBuffer::new(
                router.out_channels(),
                in_fmt.rate,
                out_fmt.rate,
                (in_fmt.rate * DRIFT_TARGET_MS / 1000) as usize,
            );
            let a = Active {
                real_id,
                mode: p.mode,
                params_key: params_key(&p),
                cap_client,
                capture,
                in_fmt,
                out_client,
                render,
                out_fmt,
                router,
                drift,
                ahead: out_fmt.rate * RENDER_AHEAD_MS / 1000,
                scratch_in: Vec::new(),
                scratch_out: Vec::new(),
                pull: Vec::new(),
            };
            a.out_client.Start().ok()?;
            a.cap_client.Start().ok()?;
            Some(a)
        }
    }

    fn set_params(&mut self, p: Params) {
        self.router = Router::new(self.in_fmt.mask, self.out_fmt.mask, self.in_fmt.rate, p);
        self.mode = p.mode;
        self.params_key = params_key(&p);
    }

    /// Lit la carte virtuelle, traite, écrit dans la vraie sortie. Une
    /// erreur = un des deux périphériques a changé : on referme.
    fn pump(&mut self) -> windows::core::Result<()> {
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * self.in_fmt.channels;
                self.scratch_in.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.scratch_in.resize(count, 0.0);
                } else {
                    match self.in_fmt.kind {
                        Kind::F32 => self
                            .scratch_in
                            .extend_from_slice(std::slice::from_raw_parts(
                                data as *const f32,
                                count,
                            )),
                        Kind::I16 => self.scratch_in.extend(
                            std::slice::from_raw_parts(data as *const i16, count)
                                .iter()
                                .map(|v| *v as f32 / 32768.0),
                        ),
                        Kind::I32 => self.scratch_in.extend(
                            std::slice::from_raw_parts(data as *const i32, count)
                                .iter()
                                .map(|v| *v as f32 / 2_147_483_648.0),
                        ),
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
                self.scratch_out.clear();
                self.router.process(&self.scratch_in, &mut self.scratch_out);
                self.drift.push(&self.scratch_out);
            }

            let padding = self.out_client.GetCurrentPadding()?;
            let want = self.ahead.saturating_sub(padding);
            if want == 0 {
                return Ok(());
            }
            let ch = self.out_fmt.channels;
            self.pull.resize(want as usize * ch, 0.0);
            self.drift.pull(&mut self.pull);
            let buf = self.render.GetBuffer(want)?;
            let n = want as usize * ch;
            match self.out_fmt.kind {
                Kind::F32 => {
                    std::slice::from_raw_parts_mut(buf as *mut f32, n).copy_from_slice(&self.pull)
                }
                Kind::I16 => {
                    for (d, s) in std::slice::from_raw_parts_mut(buf as *mut i16, n)
                        .iter_mut()
                        .zip(&self.pull)
                    {
                        *d = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                }
                Kind::I32 => {
                    for (d, s) in std::slice::from_raw_parts_mut(buf as *mut i32, n)
                        .iter_mut()
                        .zip(&self.pull)
                    {
                        *d = (s.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0) as i32;
                    }
                }
            }
            self.render.ReleaseBuffer(want, 0)?;
            Ok(())
        }
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        unsafe {
            let _ = self.cap_client.Stop();
            let _ = self.out_client.Stop();
        }
    }
}

fn save_device(path: &Path, cfg: &mut Config, id: &str) {
    if cfg.upmix.device != id {
        cfg.upmix.device = id.to_string();
        let (mut disk, _) = config::load_or_create(path);
        disk.upmix.device = id.to_string();
        let _ = config::save(path, &disk);
    }
}

fn is_active(en: &IMMDeviceEnumerator, id: &str) -> bool {
    unsafe {
        en.GetDevice(&windows::core::HSTRING::from(id))
            .and_then(|d| d.GetState())
            .is_ok_and(|st| st == DEVICE_STATE_ACTIVE)
    }
}

/// Sorties branchées : (ID, nom), sans la carte virtuelle.
fn outputs(en: &IMMDeviceEnumerator, cable_id: Option<&str>) -> Vec<(String, String)> {
    unsafe {
        let Ok(col) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        (0..col.GetCount().unwrap_or(0))
            .filter_map(|i| col.Item(i).ok())
            .map(|d| (device_id(&d), wasapi::friendly_name(&d).unwrap_or_default()))
            .filter(|(id, _)| !id.is_empty() && Some(id.as_str()) != cable_id)
            .collect()
    }
}

fn restore(real_id: &str) {
    if !real_id.is_empty() {
        let _ = policy::set_default_output(real_id);
    }
}

/// Rend la vraie sortie ; si elle a disparu (débranchée), prend la première
/// autre sortie active pour ne pas laisser Windows muet sur la carte virtuelle.
fn restore_or_fallback(en: &IMMDeviceEnumerator, real_id: &str, cable_id: Option<&str>) {
    if !real_id.is_empty() && is_active(en, real_id) && policy::set_default_output(real_id).is_ok()
    {
        return;
    }
    if let Some((id, _)) = outputs(en, cable_id).into_iter().next() {
        let _ = policy::set_default_output(&id);
    }
}

pub fn run(path: PathBuf, status: SharedStatus) {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
    }
    let Ok(en) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return;
    };
    let mut mmcss: Option<HANDLE> = None;
    let mut boosted = false;
    let mut cfg = config::load_or_create(&path).0;
    let mut mtime = config::modified(&path);
    let mut active: Option<Active> = None;
    let mut next_check = Instant::now();
    let mut retry_at: Option<Instant> = None;
    loop {
        if Instant::now() >= next_check {
            if rules::stopping() {
                return;
            }
            next_check = Instant::now() + CHECK_EVERY;
            let m = config::modified(&path);
            if m != mtime {
                mtime = m;
                cfg = config::load_or_create(&path).0;
            }
            let mode = rules::upmix_mode(&cfg);
            let cable = find_cable(&en);
            let default = || unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok();
            let cable_id = cable.as_ref().map(|c| c.render_id.as_str());
            // Une règle demande une autre sortie. Pendant l'upmix, la carte
            // virtuelle reste la sortie par défaut : seule la vraie change.
            if let Some(id) = rules::take_output(|id| is_active(&en, id)) {
                let now = default().as_ref().map(device_id).unwrap_or_default();
                if cable_id == Some(now.as_str()) {
                    active = None;
                    retry_at = None;
                    save_device(&path, &mut cfg, &id);
                } else if now != id {
                    let _ = policy::set_default_output(&id);
                }
            }
            let default = default();
            let default_id = default.as_ref().map(device_id).unwrap_or_default();
            let on_cable = cable.as_ref().is_some_and(|c| c.render_id == default_id);

            // Sortie changée à la main pendant l'upmix : on la suit.
            if active.is_some() && !on_cable {
                active = None;
                save_device(&path, &mut cfg, "");
            }
            // Vraie sortie : celle gardée si la carte virtuelle est la sortie
            // par défaut, sinon la sortie par défaut.
            let real = if on_cable {
                (!cfg.upmix.device.is_empty())
                    .then(|| unsafe {
                        en.GetDevice(&windows::core::HSTRING::from(&cfg.upmix.device))
                    })
                    .and_then(|r| r.ok())
                    .map(|d| (d, cfg.upmix.device.clone()))
            } else {
                default.clone().map(|d| (d, default_id.clone()))
            };
            let (mut can_x2, mut can_x3) = (false, false);
            if let Some((dev, _)) = &real {
                if let Some(f) = mix_fmt(dev) {
                    let sp = main_speakers(&cfg, dev, &f);
                    can_x2 = upmix::supported(Mode::X2, f.mask, sp);
                    can_x3 = upmix::supported(Mode::X3, f.mask, sp);
                }
            }
            let possible = match mode {
                Mode::Off => false,
                Mode::X2 => can_x2,
                Mode::X3 => can_x3,
            };
            let want = possible && cable.is_some() && real.is_some();
            let mut error = None;

            if want {
                if let Some(a) = active.as_mut() {
                    let p = params(&cfg, mode);
                    if params_key(&p) != a.params_key {
                        a.set_params(p);
                    }
                } else if retry_at.is_none_or(|t| Instant::now() >= t) {
                    if let (Some((dev, id)), Some(c)) = (real.as_ref(), cable.as_ref()) {
                        save_device(&path, &mut cfg, id);
                        active = Active::open(c, dev, id.clone(), params(&cfg, mode));
                        if active.is_some()
                            && !on_cable
                            && policy::set_default_output(&c.render_id).is_err()
                        {
                            active = None;
                            error = Some("Impossible de changer la sortie par défaut".into());
                        }
                        if active.is_none() {
                            retry_at = Some(Instant::now() + RETRY);
                            if on_cable {
                                restore_or_fallback(&en, id, cable_id);
                            }
                            error.get_or_insert_with(|| {
                                "Impossible d'ouvrir la carte virtuelle ou la sortie".into()
                            });
                        } else {
                            retry_at = None;
                        }
                    }
                }
            } else if let Some(a) = active.take() {
                let id = a.real_id.clone();
                drop(a);
                if on_cable {
                    restore_or_fallback(&en, &id, cable_id);
                }
                save_device(&path, &mut cfg, "");
            } else if on_cable && !cfg.upmix.device.is_empty() {
                // Reste d'un arrêt brutal, ou vraie sortie débranchée : on
                // rend une vraie sortie.
                let id = cfg.upmix.device.clone();
                restore_or_fallback(&en, &id, cable_id);
                save_device(&path, &mut cfg, "");
            }

            let outputs = outputs(&en, cable_id);
            if let Ok(mut s) = status.lock() {
                s.real = real.as_ref().map(|(_, id)| id.clone());
                s.outputs = outputs;
                s.cable = cable.is_some();
                s.can_x2 = can_x2;
                s.can_x3 = can_x3;
                s.running = active.as_ref().map(|a| a.mode).unwrap_or_default();
                s.native = active.as_ref().is_some_and(|a| a.router.native());
                s.route = active
                    .as_ref()
                    .zip(cable.as_ref())
                    .map(|(a, c)| (a.real_id.clone(), c.render_id.clone()));
                s.error = error;
            }
        }

        match &mut active {
            Some(a) => {
                if !boosted {
                    boosted = true;
                    // Minuterie à 1 ms et priorité audio pour des réveils réguliers.
                    let mut idx = 0u32;
                    unsafe {
                        windows::Win32::Media::timeBeginPeriod(1);
                        mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut idx).ok();
                    }
                }
                if a.pump().is_err() {
                    active = None;
                    retry_at = Some(Instant::now() + Duration::from_secs(1));
                    next_check = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            None => {
                if boosted {
                    boosted = false;
                    unsafe {
                        if let Some(h) = mmcss.take() {
                            let _ = AvRevertMmThreadCharacteristics(h);
                        }
                        windows::Win32::Media::timeEndPeriod(1);
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// À la fermeture d'AudioPulse : rend la vraie sortie si l'upmix tournait.
pub fn shutdown(status: &SharedStatus) {
    // Le thread UI n'a peut-être pas initialisé COM : sans effet sinon.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    let route = status.lock().ok().and_then(|s| s.route.clone());
    if let Some((real, _)) = route {
        restore(&real);
    }
}
