//! Collecteur WASAPI : périphérique de sortie par défaut, format du mixeur,
//! niveau par canal et applis qui émettent du son.
//!
//! Toutes les interfaces COM de ce module vivent sur le thread de collecte,
//! initialisé en MTA (`CoInitializeEx(COINIT_MULTITHREADED)`) par l'appelant.
//! Aucune n'est partagée avec le thread de l'interface.

use super::process;
use crate::model::{AppActivity, SampleFormat};
use windows::core::Interface;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, AudioSessionStateExpired, IAudioClient, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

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
    meter: Option<IAudioMeterInformation>,
    /// Pic max par canal depuis le dernier `take_peaks`.
    peak_acc: Vec<f32>,
    sessions: Vec<Session>,
    pub error: Option<String>,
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
            meter: None,
            peak_acc: Vec::new(),
            sessions: Vec::new(),
            error: None,
        };
        w.refresh_device();
        Ok(w)
    }

    /// Suit le périphérique par défaut (casque branché, TV allumée…).
    /// Ne rouvre les interfaces que si l'ID a changé ou après une erreur.
    pub fn refresh_device(&mut self) {
        let default = unsafe {
            self.enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
        };
        let dev = match default {
            Ok(d) => d,
            Err(e) => {
                self.device = None;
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

        if id == self.device_id && self.device.is_some() && self.error.is_none() {
            // Le format de mix peut changer sans changer d'ID (Paramètres son).
            if let Some(fmt) = read_mix_format(&dev) {
                if self.mix.as_ref() != Some(&fmt) {
                    self.peak_acc = vec![0.0; fmt.channels as usize];
                    self.mix = Some(fmt);
                }
            }
            self.device_format = read_device_format(&dev);
            return;
        }

        self.error = None;
        self.device_id = id;
        self.device_name = friendly_name(&dev).unwrap_or_else(|| "Sortie audio".into());
        self.mix = read_mix_format(&dev);
        self.device_format = read_device_format(&dev);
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
        let Some(dev) = &self.device else { return };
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
            let n = unsafe { meter.GetMeteringChannelCount() }.unwrap_or(0) as usize;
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

fn friendly_name(dev: &IMMDevice) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let pv = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let p = PropVariantToStringAlloc(&pv).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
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
