//! Capture « loopback » de la sortie : ce que le mixeur Windows envoie au
//! périphérique, avec tous ses canaux (un 7.1 reste un 7.1). Sert seulement
//! à repérer les canaux recopiés (voir `surround.rs`) ; rien n'est enregistré.
//!
//! Le flux est ouvert en mode partagé. Une appli qui prend la sortie en mode
//! exclusif reste prioritaire (réglage Windows par défaut) : notre flux est
//! alors invalidé et on le referme.

use crate::surround::SurroundAnalyzer;
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};

const WAVE_FORMAT_PCM: u32 = 1;

#[derive(Clone, Copy)]
enum Kind {
    F32,
    I16,
    I32,
}

pub struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: usize,
    kind: Kind,
    pub analyzer: SurroundAnalyzer,
    scratch: Vec<f32>,
}

impl Loopback {
    /// Ouvre la capture sur `dev`. `None` si le format du mixeur n'est pas
    /// lisible ou si Windows refuse (sortie prise en mode exclusif…).
    pub fn open(dev: &IMMDevice) -> Option<Loopback> {
        unsafe {
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
            let p = client.GetMixFormat().ok()?;
            if p.is_null() {
                return None;
            }
            let res = Self::init(client, p);
            CoTaskMemFree(Some(p as *const _));
            res
        }
    }

    unsafe fn init(client: IAudioClient, p: *const WAVEFORMATEX) -> Option<Loopback> {
        let base = std::ptr::read_unaligned(p);
        let tag = base.wFormatTag as u32;
        let mut mask = 0u32;
        let kind = if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
            let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
            mask = ext.dwChannelMask;
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && base.wBitsPerSample == 32 {
                Kind::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && base.wBitsPerSample == 16 {
                Kind::I16
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && base.wBitsPerSample == 32 {
                Kind::I32
            } else {
                return None;
            }
        } else if tag == WAVE_FORMAT_IEEE_FLOAT && base.wBitsPerSample == 32 {
            Kind::F32
        } else if tag == WAVE_FORMAT_PCM && base.wBitsPerSample == 16 {
            Kind::I16
        } else {
            return None;
        };
        let channels = base.nChannels as usize;
        if channels == 0 {
            return None;
        }
        if mask == 0 {
            mask = crate::channels::default_mask_for_count(base.nChannels);
        }
        // Tampon d'une seconde : on vide toutes les 50 à 100 ms.
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                10_000_000,
                0,
                p,
                None,
            )
            .ok()?;
        let capture: IAudioCaptureClient = client.GetService().ok()?;
        client.Start().ok()?;
        Some(Loopback {
            client,
            capture,
            channels,
            kind,
            analyzer: SurroundAnalyzer::new(mask, base.nSamplesPerSec),
            scratch: Vec::new(),
        })
    }

    /// Vide la capture dans l'analyseur. Une erreur (périphérique changé,
    /// mode exclusif) veut dire qu'il faut refermer ce flux.
    pub fn drain(&mut self) -> windows::core::Result<()> {
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * self.channels;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.analyzer.push_silence(frames as usize);
                } else {
                    self.scratch.clear();
                    match self.kind {
                        Kind::F32 => {
                            let s = std::slice::from_raw_parts(data as *const f32, count);
                            self.scratch.extend_from_slice(s);
                        }
                        Kind::I16 => {
                            let s = std::slice::from_raw_parts(data as *const i16, count);
                            self.scratch.extend(s.iter().map(|v| *v as f32 / 32768.0));
                        }
                        Kind::I32 => {
                            let s = std::slice::from_raw_parts(data as *const i32, count);
                            self.scratch
                                .extend(s.iter().map(|v| *v as f32 / 2_147_483_648.0));
                        }
                    }
                    self.analyzer.push(&self.scratch);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
