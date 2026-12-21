//! Collecteur WASAPI : périphérique de sortie par défaut, format du mixeur,
//! niveau par canal et applis qui émettent du son.
//!
//! Toutes les interfaces COM de ce module vivent sur le thread de collecte,
//! initialisé en MTA (`CoInitializeEx(COINIT_MULTITHREADED)`) par l'appelant.
//! Aucune n'est partagée avec le thread de l'interface.

use super::loopback::Loopback;
use super::process;
use crate::model::{AppActivity, Port, SampleFormat, Spatial, SpatialRender};
use crate::surround::SurroundReport;
use std::time::{Duration, Instant};
use windows::core::{Interface, HSTRING};
use windows::Media::Audio::{SpatialAudioDeviceConfiguration, SpatialAudioFormatSubtype};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, AudioSessionStateExpired, IAudioClient, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    PKEY_AudioEndpoint_PhysicalSpeakers, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_SHAREMODE_SHARED,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantToStringAlloc, PropVariantToUInt32,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Variant::VT_EMPTY;

/// Délai avant de rouvrir la capture après un refus (mode exclusif…).
const LOOPBACK_RETRY: Duration = Duration::from_secs(5);
/// Fréquence de relecture du format d'audio spatial.
const SPATIAL_EVERY: Duration = Duration::from_secs(5);

struct Session {
    pid: u32,
    name: String,
    meter: IAudioMeterInformation,
    peak: f32,
    /// Pic par canal (ordre du mixeur) depuis le dernier `take_peaks`.
    chan: Vec<f32>,
}

pub struct Wasapi {
    enumerator: IMMDeviceEnumerator,
    device: Option<IMMDevice>,
    pub device_id: String,
    pub device_name: String,
    pub mix: Option<SampleFormat>,
    /// Format envoyé au pilote après le mixeur (réglage « Format par défaut »
    /// des Paramètres son, ex. 24 bits / 48 kHz).
    pub device_format: Option<SampleFormat>,
    /// Type de sortie déclaré par le pilote (EndpointFormFactor).
    pub output_kind: Option<String>,
    /// Prise de la sortie (HDMI, USB, S/PDIF…).
    pub port: Option<Port>,
    meter: Option<IAudioMeterInformation>,
    /// Pic max par canal depuis le dernier `take_peaks`.
    peak_acc: Vec<f32>,
    sessions: Vec<Session>,
    pub error: Option<String>,
    loopback: Option<Loopback>,
    loopback_retry: Option<Instant>,
    spatial: Option<Spatial>,
    spatial_at: Option<Instant>,
    /// Upmix en cours : (vraie sortie, carte virtuelle). On suit alors la
    /// vraie sortie, et les applis sur la carte virtuelle où elles jouent.
    pub route: Option<(String, String)>,
    route_key: String,
    session_dev: Option<IMMDevice>,
}

impl Wasapi {
    pub fn new() -> windows::core::Result<Wasapi> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let mut w = Wasapi {
            enumerator,
            device: None,
            device_id: String::new(),
            device_name: String::new(),
            mix: None,
            device_format: None,
            output_kind: None,
            port: None,
            meter: None,
            peak_acc: Vec::new(),
            sessions: Vec::new(),
            error: None,
            loopback: None,
            loopback_retry: None,
            spatial: None,
            spatial_at: None,
            route: None,
            route_key: String::new(),
            session_dev: None,
        };
        w.refresh_device();
        Ok(w)
    }

    /// Suit le périphérique par défaut (casque branché, TV allumée…).
    /// Ne rouvre les interfaces que si l'ID a changé ou après une erreur.
    pub fn refresh_device(&mut self) {
        let default = match &self.route {
            Some((real, _)) => unsafe { self.enumerator.GetDevice(&HSTRING::from(real)) },
            None => unsafe {
                self.enumerator
                    .GetDefaultAudioEndpoint(eRender, eMultimedia)
            },
        };
        let route_key = self.route.as_ref().map(|r| r.1.clone()).unwrap_or_default();
        let dev = match default {
            Ok(d) => d,
            Err(e) => {
                self.device = None;
                self.loopback = None;
                self.meter = None;
                self.mix = None;
                self.sessions.clear();
                self.device_name = "Aucune sortie audio".into();
                self.error = Some(format!("Aucun périphérique de sortie ({})", e.message()));
                return;
            }
        };
        let id = unsafe { dev.GetId() }
            .ok()
            .map(|p| unsafe {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default();

        if id == self.device_id
            && route_key == self.route_key
            && self.device.is_some()
            && self.error.is_none()
        {
            // Le format de mix peut changer sans changer d'ID (Paramètres son).
            if let Some(fmt) = read_mix_format(&dev) {
                if self.mix.as_ref() != Some(&fmt) {
                    self.peak_acc = vec![0.0; fmt.channels as usize];
                    self.mix = Some(fmt);
                    self.loopback = None;
                }
            }
            self.device_format = read_device_format(&dev);
            self.output_kind = form_factor(&dev);
            self.port = port(&dev);
            return;
        }

        self.error = None;
        self.session_dev = (!route_key.is_empty())
            .then(|| unsafe { self.enumerator.GetDevice(&HSTRING::from(&route_key)) }.ok())
            .flatten();
        self.route_key = route_key;
        self.loopback = None;
        self.loopback_retry = None;
        self.spatial_at = None;
        self.device_id = id;
        self.device_name = friendly_name(&dev).unwrap_or_else(|| "Sortie audio".into());
        self.mix = read_mix_format(&dev);
        self.device_format = read_device_format(&dev);
        self.output_kind = form_factor(&dev);
        self.port = port(&dev);
        if self.mix.is_none() {
            self.error = Some("Format du mixeur illisible".into());
        }
        self.meter = unsafe { dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) }.ok();
        let n = self
            .meter
            .as_ref()
            .and_then(|m| unsafe { m.GetMeteringChannelCount() }.ok())
            .unwrap_or(0);
        self.peak_acc = vec![0.0; n as usize];
        self.device = Some(dev);
        self.sessions.clear();
        self.refresh_sessions();
    }

    /// Relit la liste des sessions audio (une par appli qui a ouvert la sortie).
    pub fn refresh_sessions(&mut self) {
        let routed = self.session_dev.is_some();
        let Some(dev) = self.session_dev.as_ref().or(self.device.as_ref()) else {
            return;
        };
        let mgr: IAudioSessionManager2 = match unsafe { dev.Activate(CLSCTX_ALL, None) } {
            Ok(m) => m,
            Err(_) => return,
        };
        let Ok(en) = (unsafe { mgr.GetSessionEnumerator() }) else {
            return;
        };
        let count = unsafe { en.GetCount() }.unwrap_or(0);
        let mut fresh = Vec::new();
        for i in 0..count {
            let Ok(ctl) = (unsafe { en.GetSession(i) }) else {
                continue;
            };
            if unsafe { ctl.GetState() }
                .map(|s| s == AudioSessionStateExpired)
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // Sons système Windows : on les nomme plutôt que d'afficher « PID 0 ».
            let system = unsafe { ctl2.IsSystemSoundsSession() }.0 == 0;
            let pid = unsafe { ctl2.GetProcessId() }.unwrap_or(0);
            // Nos propres sons (notifications) ne sont pas une appli à suivre.
            if pid != 0 && pid == std::process::id() {
                continue;
            }
            let Ok(meter) = ctl.cast::<IAudioMeterInformation>() else {
                continue;
            };
            let name = if system {
                "Sons système".to_string()
            } else {
                process::exe_name(pid).unwrap_or_else(|| format!("PID {pid}"))
            };
            let prev = self
                .sessions
                .iter()
                .find(|s| s.pid == pid && s.name == name);
            let peak = prev.map(|s| s.peak).unwrap_or(0.0);
            // Le vumètre d'une session suit le format du mixeur : un niveau
            // par canal de sortie, pour cette appli seulement.
            // Pendant l'upmix, l'appli joue sur la carte virtuelle : ses
            // canaux ne sont pas ceux de la sortie, on ne garde que son niveau.
            let n = if routed {
                0
            } else {
                unsafe { meter.GetMeteringChannelCount() }.unwrap_or(0) as usize
            };
            let chan = match prev {
                Some(p) if p.chan.len() == n => p.chan.clone(),
                _ => vec![0.0; n],
            };
            fresh.push(Session {
                pid,
                name,
                meter,
                peak,
                chan,
            });
        }
        self.sessions = fresh;
    }

    /// Échantillonne les niveaux (appelé ~10 fois par seconde) et garde le max.
    pub fn sample(&mut self) {
        if let Some(lb) = self.loopback.as_mut() {
            if lb.drain().is_err() {
                // Périphérique changé ou pris en mode exclusif.
                self.loopback = None;
                self.loopback_retry = Some(Instant::now() + LOOPBACK_RETRY);
            }
        }
        if let Some(m) = &self.meter {
            if self.peak_acc.is_empty() {
                return;
            }
            let mut buf = vec![0.0f32; self.peak_acc.len()];
            match unsafe { m.GetChannelsPeakValues(&mut buf) } {
                Ok(()) => {
                    for (a, v) in self.peak_acc.iter_mut().zip(buf) {
                        *a = a.max(v);
                    }
                }
                Err(_) => {
                    // Périphérique débranché : on rouvrira au prochain tour complet.
                    self.device_id.clear();
                }
            }
        }
        for s in &mut self.sessions {
            if let Ok(p) = unsafe { s.meter.GetPeakValue() } {
                s.peak = s.peak.max(p);
            }
            if !s.chan.is_empty() {
                let mut buf = vec![0.0f32; s.chan.len()];
                if unsafe { s.meter.GetChannelsPeakValues(&mut buf) }.is_ok() {
                    for (a, v) in s.chan.iter_mut().zip(buf) {
                        *a = a.max(v);
                    }
                }
            }
        }
    }

    /// Renvoie les pics accumulés et remet les compteurs à zéro.
    pub fn take_peaks(&mut self) -> (Vec<f32>, Vec<AppActivity>) {
        let n = self.peak_acc.len();
        let peaks = std::mem::replace(&mut self.peak_acc, vec![0.0; n]);
        // Regroupe par appli (un navigateur a souvent plusieurs sessions).
        let mut apps: Vec<AppActivity> = Vec::new();
        for s in &mut self.sessions {
            match apps.iter_mut().find(|a| a.name == s.name) {
                Some(a) => {
                    a.peak = a.peak.max(s.peak);
                    if a.channels.len() == s.chan.len() {
                        for (x, v) in a.channels.iter_mut().zip(&s.chan) {
                            *x = x.max(*v);
                        }
                    } else if a.channels.is_empty() {
                        a.channels = s.chan.clone();
                    }
                }
                None => apps.push(AppActivity {
                    name: s.name.clone(),
                    pid: s.pid,
                    peak: s.peak,
                    channels: s.chan.clone(),
                    recent: Vec::new(),
                }),
            }
            s.peak = 0.0;
            s.chan.fill(0.0);
        }
        (peaks, apps)
    }
}

impl Wasapi {
    /// Ouvre ou ferme la capture de la sortie (analyse des copies entre canaux).
    pub fn set_loopback(&mut self, want: bool) {
        if !want {
            self.loopback = None;
            return;
        }
        if self.loopback.is_some() {
            return;
        }
        if self.loopback_retry.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let Some(dev) = &self.device else { return };
        self.loopback = Loopback::open(dev);
        if self.loopback.is_none() {
            self.loopback_retry = Some(Instant::now() + LOOPBACK_RETRY);
        }
    }

    pub fn surround_report(&self) -> Option<SurroundReport> {
        self.loopback.as_ref().map(|l| l.analyzer.report())
    }

    /// Oublie l'analyse en cours (nouveau fichier, nouvelle appli).
    pub fn reset_surround(&mut self) {
        if let Some(l) = self.loopback.as_mut() {
            l.analyzer.reset();
        }
    }

    /// Une appli tient-elle la sortie en mode exclusif ? On tente d'ouvrir
    /// un flux partagé (sans le démarrer) : Windows le refuse alors avec
    /// `AUDCLNT_E_DEVICE_IN_USE`.
    pub fn exclusive_in_use(&self) -> Option<bool> {
        let dev = self.device.as_ref()?;
        unsafe {
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
            let p = client.GetMixFormat().ok()?;
            if p.is_null() {
                return None;
            }
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, p, None);
            CoTaskMemFree(Some(p as *const _));
            match r {
                Ok(()) => Some(false),
                Err(e) if e.code() == AUDCLNT_E_DEVICE_IN_USE => Some(true),
                Err(_) => None,
            }
        }
    }

    /// Enceintes cochées dans « Configurer les haut-parleurs » de Windows.
    pub fn physical_speakers(&self) -> Option<u32> {
        let dev = self.device.as_ref()?;
        unsafe {
            let store = dev.OpenPropertyStore(STGM_READ).ok()?;
            let pv = store.GetValue(&PKEY_AudioEndpoint_PhysicalSpeakers).ok()?;
            if pv.vt() == VT_EMPTY {
                return None;
            }
            PropVariantToUInt32(&pv).ok().filter(|m| *m != 0)
        }
    }

    /// Format d'audio spatial actif sur la sortie (relu toutes les 5 s).
    pub fn spatial(&mut self) -> Option<Spatial> {
        if self.spatial_at.is_some_and(|t| t.elapsed() < SPATIAL_EVERY) {
            return self.spatial.clone();
        }
        self.spatial_at = Some(Instant::now());
        self.spatial = read_spatial(&self.device_id);
        self.spatial.clone()
    }
}

/// Lit le format d'audio spatial par l'API WinRT (Windows 10 1903 et plus).
fn read_spatial(device_id: &str) -> Option<Spatial> {
    if device_id.is_empty() {
        return None;
    }
    // Chemin d'interface du point de terminaison MMDevice (classe audio
    // de rendu e6327cad…), attendu par `GetForDeviceId`.
    let path = format!(r"\\?\SWD#MMDEVAPI#{device_id}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}");
    let cfg = SpatialAudioDeviceConfiguration::GetForDeviceId(&HSTRING::from(path)).ok()?;
    let active = cfg.ActiveSpatialAudioFormat().ok()?.to_string_lossy();
    if active.trim().is_empty() {
        return None;
    }
    let same = |f: windows::core::Result<HSTRING>| {
        f.map(|h| h.to_string_lossy().eq_ignore_ascii_case(active.trim()))
            .unwrap_or(false)
    };
    let (name, render) = if same(SpatialAudioFormatSubtype::WindowsSonic()) {
        ("Windows Sonic for Headphones", SpatialRender::Virtual)
    } else if same(SpatialAudioFormatSubtype::DolbyAtmosForHeadphones()) {
        ("Dolby Atmos for Headphones", SpatialRender::Virtual)
    } else if same(SpatialAudioFormatSubtype::DolbyAtmosForSpeakers()) {
        ("Dolby Atmos for built-in speakers", SpatialRender::Virtual)
    } else if same(SpatialAudioFormatSubtype::DTSHeadphoneX()) {
        ("DTS Headphone:X", SpatialRender::Virtual)
    } else if same(SpatialAudioFormatSubtype::DTSXUltra()) {
        ("DTS:X Ultra", SpatialRender::Virtual)
    } else if same(SpatialAudioFormatSubtype::DolbyAtmosForHomeTheater()) {
        ("Dolby Atmos for Home Theater", SpatialRender::Encoded)
    } else if same(SpatialAudioFormatSubtype::DTSXForHomeTheater()) {
        ("DTS:X for Home Theater", SpatialRender::Encoded)
    } else {
        (
            "format tiers (logiciel du casque ou de la carte son)",
            SpatialRender::Unknown,
        )
    };
    Some(Spatial {
        name: name.to_string(),
        render,
    })
}

pub(super) fn friendly_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let p = PropVariantToStringAlloc(&pv).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Type de sortie déclaré par le pilote (PKEY_AudioEndpoint_FormFactor) :
/// plus fiable que le nom, que l'utilisateur peut changer.
fn form_factor(dev: &IMMDevice) -> Option<String> {
    use windows::Win32::Media::Audio::PKEY_AudioEndpoint_FormFactor;
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_UI4;
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let mut pv = store.GetValue(&PKEY_AudioEndpoint_FormFactor).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let v = (inner.vt == VT_UI4).then(|| inner.Anonymous.ulVal);
        let _ = PropVariantClear(&mut pv);
        form_factor_label(v?).map(str::to_string)
    }
}

/// Texte d'une propriété VT_LPWSTR du magasin du périphérique.
fn prop_string(dev: &IMMDevice, key: &windows::Win32::Foundation::PROPERTYKEY) -> Option<String> {
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_LPWSTR;
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let mut pv = store.GetValue(key).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let s = (inner.vt == VT_LPWSTR)
            .then(|| inner.Anonymous.pwszVal.to_string().ok())
            .flatten();
        let _ = PropVariantClear(&mut pv);
        s
    }
}

/// Prise de la sortie : le bus (USB, Bluetooth) d'après l'énumérateur du
/// pilote, sinon le type de prise publié par le pilote (JackSubType).
pub(super) fn port(dev: &IMMDevice) -> Option<Port> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_EnumeratorName;
    use windows::Win32::Media::Audio::PKEY_AudioEndpoint_JackSubType;
    use windows::Win32::Media::KernelStreaming::{
        KSNODETYPE_DISPLAYPORT_INTERFACE, KSNODETYPE_HDMI_INTERFACE, KSNODETYPE_HEADPHONES,
        KSNODETYPE_LINE_CONNECTOR, KSNODETYPE_SPDIF_INTERFACE,
    };
    let bus = prop_string(dev, &PKEY_Device_EnumeratorName)
        .unwrap_or_default()
        .to_uppercase();
    if bus == "USB" {
        return Some(Port::Usb);
    }
    if bus.starts_with("BTH") {
        return Some(Port::Bluetooth);
    }
    let jack = prop_string(dev, &PKEY_AudioEndpoint_JackSubType)?;
    let g = windows::core::GUID::try_from(jack.trim_matches(['{', '}'])).ok()?;
    if g == KSNODETYPE_HDMI_INTERFACE {
        Some(Port::Hdmi)
    } else if g == KSNODETYPE_DISPLAYPORT_INTERFACE {
        Some(Port::Dp)
    } else if g == KSNODETYPE_SPDIF_INTERFACE {
        Some(Port::Spdif)
    } else if g == KSNODETYPE_HEADPHONES || g == KSNODETYPE_LINE_CONNECTOR {
        Some(Port::Jack)
    } else {
        None
    }
}

/// Libellé d'un EndpointFormFactor.
fn form_factor_label(v: u32) -> Option<&'static str> {
    Some(match v {
        1 => "Enceintes",
        2 => "Sortie ligne",
        3 => "Casque",
        5 => "Micro-casque",
        6 => "Combiné",
        8 => "S/PDIF",
        9 => "HDMI / écran",
        _ => return None,
    })
}

/// Format du périphérique (PKEY_AudioEngine_DeviceFormat : un
/// WAVEFORMATEX dans un blob), celui que Windows envoie au pilote.
fn read_device_format(dev: &IMMDevice) -> Option<SampleFormat> {
    use windows::Win32::Media::Audio::PKEY_AudioEngine_DeviceFormat;
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Variant::VT_BLOB;
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let mut pv = store.GetValue(&PKEY_AudioEngine_DeviceFormat).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let out = if inner.vt == VT_BLOB
            && inner.Anonymous.blob.cbSize as usize >= std::mem::size_of::<WAVEFORMATEX>()
            && !inner.Anonymous.blob.pBlobData.is_null()
        {
            Some(parse_format(
                inner.Anonymous.blob.pBlobData as *const WAVEFORMATEX,
            ))
        } else {
            None
        };
        let _ = PropVariantClear(&mut pv);
        out
    }
}

fn read_mix_format(dev: &IMMDevice) -> Option<SampleFormat> {
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
        let p = client.GetMixFormat().ok()?;
        if p.is_null() {
            return None;
        }
        let fmt = parse_format(p);
        CoTaskMemFree(Some(p as *const _));
        Some(fmt)
    }
}

/// Lit un `WAVEFORMATEX` ou `WAVEFORMATEXTENSIBLE` (champs non alignés :
/// lecture par `read_unaligned`).
unsafe fn parse_format(p: *const WAVEFORMATEX) -> SampleFormat {
    let base = std::ptr::read_unaligned(p);
    let tag = base.wFormatTag as u32;
    let channels = base.nChannels;
    let mut mask = 0u32;
    let mut bits = base.wBitsPerSample;
    let mut float = tag == WAVE_FORMAT_IEEE_FLOAT;
    if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        mask = ext.dwChannelMask;
        let valid = ext.Samples.wValidBitsPerSample;
        if valid != 0 {
            bits = valid;
        }
        let sub = ext.SubFormat;
        float = sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    }
    SampleFormat {
        channel_mask: mask,
        channels,
        sample_rate: base.nSamplesPerSec,
        bits,
        float,
    }
}
