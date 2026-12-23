//! « Garder la sortie numérique éveillée » : un flux de silence permanent sur
//! la sortie par défaut quand elle est numérique (S/PDIF, HDMI, DisplayPort).
//!
//! Sans son, Windows arrête d'envoyer le signal numérique. Au son suivant,
//! l'ampli ou le décodeur doit se recaler et reconnaître le format (PCM,
//! Dolby, DTS) : il reste muet pendant ce temps (0,3 à 1 s), ce qui coupe le
//! début des notifications. Un flux de zéros garde le récepteur accroché.
//!
//! Le flux est en mode partagé : une appli qui prend la sortie en mode
//! exclusif (bitstream) reste prioritaire, on rouvre plus tard. Un flux audio
//! ouvert empêche aussi la mise en veille automatique du PC : on le lâche
//! après `IDLE_RELEASE` sans clavier ni souris.
//!
//! Thread à part (MTA COM), indépendant de la collecte : celle-ci peut
//! bloquer quelques secondes sur VLC ou MPC, ce qui viderait le tampon.

use super::{rules, wasapi};
use crate::config;
use crate::model::Port;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

/// Sans clavier ni souris depuis ce délai, on ferme le flux pour laisser le
/// PC se mettre en veille.
const IDLE_RELEASE: Duration = Duration::from_secs(10 * 60);
/// Tampon de 200 ms, complété toutes les 50 ms.
const BUFFER_HNS: i64 = 2_000_000;
const TICK: Duration = Duration::from_millis(50);
/// Relecture de la config et du périphérique par défaut.
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// Délai avant de réessayer après un refus (mode exclusif…).
const RETRY: Duration = Duration::from_secs(5);

/// Vrai si la sortie est numérique : prise déclarée par le pilote, sinon
/// indice dans le nom (« Digital Output », « SPDIF », « Optique »…).
pub fn is_digital(port: Option<Port>, name: &str) -> bool {
    if matches!(port, Some(Port::Spdif | Port::Hdmi | Port::Dp)) {
        return true;
    }
    if matches!(port, Some(Port::Bluetooth)) {
        return false;
    }
    let n = name.to_lowercase();
    [
        "spdif",
        "s/pdif",
        "digital",
        "numérique",
        "optical",
        "optique",
        "toslink",
        "hdmi",
    ]
    .iter()
    .any(|k| n.contains(k))
}

/// Temps depuis la dernière action au clavier ou à la souris.
fn user_idle() -> Duration {
    let mut li = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return Duration::ZERO;
        }
        Duration::from_millis(GetTickCount().wrapping_sub(li.dwTime) as u64)
    }
}

struct Stream {
    device_id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    frames: u32,
}

impl Stream {
    fn open(dev: &IMMDevice, device_id: String) -> Option<Stream> {
        unsafe {
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
            let fmt = client.GetMixFormat().ok()?;
            if fmt.is_null() {
                return None;
            }
            let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, fmt, None);
            CoTaskMemFree(Some(fmt as *const _));
            init.ok()?;
            let frames = client.GetBufferSize().ok()?;
            let render: IAudioRenderClient = client.GetService().ok()?;
            let s = Stream {
                device_id,
                client,
                render,
                frames,
            };
            s.fill().ok()?;
            s.client.Start().ok()?;
            Some(s)
        }
    }

    /// Complète le tampon avec du silence (rien à écrire : le drapeau suffit).
    fn fill(&self) -> windows::core::Result<()> {
        unsafe {
            let padding = self.client.GetCurrentPadding()?;
            let free = self.frames.saturating_sub(padding);
            if free > 0 {
                self.render.GetBuffer(free)?;
                self.render
                    .ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
            Ok(())
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Sortie par défaut si elle est numérique : (périphérique, ID).
fn digital_default(en: &IMMDeviceEnumerator) -> Option<(IMMDevice, String)> {
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        let p = dev.GetId().ok()?;
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        let name = wasapi::friendly_name(&dev).unwrap_or_default();
        is_digital(wasapi::port(&dev), &name).then_some((dev, id))
    }
}

/// Boucle du thread : suit la config (`[output] keep_awake`), la sortie par
/// défaut et l'activité de l'utilisateur.
pub fn run(path: PathBuf) {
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
    let mut mtime = None;
    let mut cfg = config::Config::default();
    let mut stream: Option<Stream> = None;
    let mut next_check = Instant::now();
    let mut retry_at: Option<Instant> = None;
    loop {
        if Instant::now() >= next_check {
            next_check = Instant::now() + CHECK_EVERY;
            let m = config::modified(&path);
            if m != mtime || mtime.is_none() {
                mtime = m;
                cfg = config::load_or_create(&path).0;
            }
            let want = rules::keep_awake(&cfg) && user_idle() < IDLE_RELEASE;
            let target = if want { digital_default(&en) } else { None };
            match target {
                None => {
                    stream = None;
                    retry_at = None;
                }
                Some((dev, id)) => {
                    if stream.as_ref().is_some_and(|s| s.device_id != id) {
                        stream = None;
                        retry_at = None;
                    }
                    if stream.is_none() && retry_at.is_none_or(|t| Instant::now() >= t) {
                        stream = Stream::open(&dev, id);
                        retry_at = stream.is_none().then(|| Instant::now() + RETRY);
                    }
                }
            }
        }
        if let Some(s) = &stream {
            // Erreur = périphérique changé ou pris en mode exclusif.
            if s.fill().is_err() {
                stream = None;
                retry_at = Some(Instant::now() + RETRY);
            }
        }
        std::thread::sleep(if stream.is_some() {
            TICK
        } else {
            Duration::from_millis(500)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digital_detection() {
        assert!(is_digital(Some(Port::Spdif), "Realtek"));
        assert!(is_digital(Some(Port::Hdmi), "LG TV"));
        assert!(is_digital(Some(Port::Jack), "Realtek Digital Output"));
        assert!(!is_digital(Some(Port::Jack), "Haut-parleurs"));
        assert!(!is_digital(Some(Port::Bluetooth), "Digital BT"));
        assert!(!is_digital(Some(Port::Usb), "JBL Quantum 400"));
        assert!(is_digital(None, "Realtek Digital Output"));
        assert!(is_digital(None, "Sortie numérique (SPDIF)"));
        assert!(!is_digital(None, "Haut-parleurs (Realtek)"));
    }
}
