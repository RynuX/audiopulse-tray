//! En-têtes de trames audio (comme MediaInfo) : débit nominal, débit
//! constant ou variable, extensions DTS-HD. On ne lit que les premiers
//! octets d'une trame, jamais le flux complet.

use crate::model::{Codec, RateMode};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrameInfo {
    /// Débit nominal en kb/s (tous les sous-flux d'une trame E-AC3 compris).
    pub kbps: Option<u32>,
    pub mode: Option<RateMode>,
    /// Codec précisé par la trame (DTS → DTS-HD quand une extension est là).
    pub codec: Option<Codec>,
    /// Extension sans perte (DTS-HD MA, TrueHD).
    pub lossless: bool,
}

/// Mode de débit propre au format, quand il ne dépend pas de l'encodeur.
pub fn mode_of(codec: &Codec) -> Option<RateMode> {
    match codec {
        Codec::Ac3 | Codec::Eac3 | Codec::Dts => Some(RateMode::Cbr),
        Codec::TrueHd | Codec::Flac | Codec::Alac | Codec::Opus | Codec::Vorbis => {
            Some(RateMode::Vbr)
        }
        Codec::Pcm => Some(RateMode::Cbr),
        _ => None,
    }
}

fn find(buf: &[u8], pat: &[u8], limit: usize) -> Option<usize> {
    let end = buf.len().min(limit + pat.len());
    buf[..end].windows(pat.len()).position(|w| w == pat)
}

/// Débits AC3 (kb/s) par `frmsizecod / 2`.
pub const AC3_KBPS: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

/// AC3 et E-AC3 : additionne les sous-flux d'une même trame (un 7.1 E-AC3
/// = un flux indépendant 5.1 + un flux dépendant).
pub fn dolby(payload: &[u8]) -> Option<FrameInfo> {
    let start = find(payload, &[0x0B, 0x77], 64)?;
    let mut i = start;
    let mut total_bits: f64 = 0.0;
    let mut duration_s: Option<f64> = None;
    let mut is_eac3 = false;
    let mut frames = 0;
    while i + 6 <= payload.len() && payload[i] == 0x0B && payload[i + 1] == 0x77 {
        let bsid = payload[i + 5] >> 3;
        if bsid <= 10 {
            // AC3 : débit directement dans frmsizecod.
            let code = (payload[i + 4] & 0x3F) as usize / 2;
            let kbps = *AC3_KBPS.get(code)?;
            return Some(FrameInfo {
                kbps: Some(kbps),
                mode: Some(RateMode::Cbr),
                codec: Some(Codec::Ac3),
                lossless: false,
            });
        }
        if !(11..=16).contains(&bsid) {
            break;
        }
        is_eac3 = true;
        let strmtyp = payload[i + 2] >> 6;
        let substreamid = (payload[i + 2] >> 3) & 7;
        if frames > 0 && strmtyp == 0 && substreamid == 0 {
            break; // trame suivante
        }
        let frmsiz = (((payload[i + 2] & 7) as usize) << 8) | payload[i + 3] as usize;
        let bytes = (frmsiz + 1) * 2;
        let fscod = payload[i + 4] >> 6;
        let (rate, blocks) = if fscod == 3 {
            let fscod2 = (payload[i + 4] >> 4) & 3;
            (
                [24000.0, 22050.0, 16000.0].get(fscod2 as usize).copied()?,
                6.0,
            )
        } else {
            let numblkscod = (payload[i + 4] >> 4) & 3;
            (
                [48000.0, 44100.0, 32000.0][fscod as usize],
                [1.0, 2.0, 3.0, 6.0][numblkscod as usize],
            )
        };
        if duration_s.is_none() {
            duration_s = Some(blocks * 256.0 / rate);
        }
        total_bits += bytes as f64 * 8.0;
        frames += 1;
        i += bytes;
    }
    if !is_eac3 {
        return None;
    }
    let d = duration_s?;
    Some(FrameInfo {
        kbps: Some((total_bits / d / 1000.0).round() as u32),
        mode: Some(RateMode::Cbr),
        codec: Some(Codec::Eac3),
        lossless: false,
    })
}

/// Débits DTS (kb/s) par code RATE (0 = ouvert, ignoré).
const DTS_KBPS: [u32; 29] = [
    32, 56, 64, 96, 112, 128, 192, 224, 256, 320, 384, 448, 512, 576, 640, 768, 960, 1024, 1152,
    1280, 1344, 1408, 1411, 1472, 1536, 1920, 2048, 3072, 3840,
];

/// DTS : débit du cœur, et extensions DTS-HD (sous-flux, XLL sans perte).
pub fn dts(payload: &[u8]) -> Option<FrameInfo> {
    let core = find(payload, &[0x7F, 0xFE, 0x80, 0x01], 64);
    let hd = find(payload, &[0x64, 0x58, 0x20, 0x25], payload.len());
    let lossless = find(payload, &[0x41, 0xA2, 0x95, 0x47], payload.len()).is_some();
    if core.is_none() && hd.is_none() {
        return None;
    }
    let core_kbps = core.and_then(|c| {
        let h = payload.get(c..c + 10)?;
        // 32 bits de synchro puis FTYPE(1) SHORT(5) CPF(1) NBLKS(7) FSIZE(14)
        // AMODE(6) SFREQ(4) RATE(5) : RATE commence au bit 70.
        let bits = u64::from_be_bytes(h[2..10].try_into().ok()?);
        let rate = ((bits >> (64 - (70 - 16) - 5)) & 0x1F) as usize;
        DTS_KBPS.get(rate).copied()
    });
    let codec = if hd.is_some() {
        Codec::DtsHd
    } else {
        Codec::Dts
    };
    Some(FrameInfo {
        // Avec une extension, le débit du cœur n'est qu'une partie du total.
        kbps: if hd.is_some() { None } else { core_kbps },
        mode: Some(if lossless {
            RateMode::Vbr
        } else {
            RateMode::Cbr
        }),
        codec: Some(codec),
        lossless,
    })
}

/// TrueHD / MLP : synchro majeure en tête d'unité d'accès.
pub fn truehd(payload: &[u8]) -> Option<FrameInfo> {
    find(payload, &[0xF8, 0x72, 0x6F, 0xBA], 64)
        .or_else(|| find(payload, &[0xF8, 0x72, 0x6F, 0xBB], 64))?;
    Some(FrameInfo {
        kbps: None,
        mode: Some(RateMode::Vbr),
        codec: Some(Codec::TrueHd),
        lossless: true,
    })
}

/// Analyse la première trame d'une piste selon son codec annoncé.
pub fn analyze(codec: &Codec, payload: &[u8]) -> Option<FrameInfo> {
    match codec {
        Codec::Ac3 | Codec::Eac3 => dolby(payload),
        Codec::Dts | Codec::DtsHd => dts(payload),
        Codec::TrueHd => truehd(payload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trame E-AC3 indépendante : 48 kHz, 6 blocs, `frmsiz` donné.
    fn eac3_frame(strmtyp: u8, sub: u8, frmsiz: u16) -> Vec<u8> {
        let bytes = (frmsiz as usize + 1) * 2;
        let mut f = vec![0u8; bytes];
        f[0] = 0x0B;
        f[1] = 0x77;
        f[2] = (strmtyp << 6) | (sub << 3) | ((frmsiz >> 8) as u8 & 7);
        f[3] = frmsiz as u8;
        f[4] = 0x30; // fscod 0 (48 kHz), numblkscod 3 (6 blocs)
        f[5] = 16 << 3; // bsid 16
        f
    }

    #[test]
    fn eac3_bitrate_sums_substreams() {
        // 640 kb/s sur 32 ms (6 × 256 / 48000) = 2560 octets → frmsiz 1279.
        let one = eac3_frame(0, 0, 1279);
        let i = dolby(&one).unwrap();
        assert_eq!(i.kbps, Some(640));
        assert_eq!(i.codec, Some(Codec::Eac3));
        assert_eq!(i.mode, Some(RateMode::Cbr));
        // 7.1 : flux indépendant 640 + dépendant 384 (1536 octets).
        let mut both = eac3_frame(0, 0, 1279);
        both.extend(eac3_frame(1, 0, 767));
        both.extend(eac3_frame(0, 0, 1279)); // trame suivante : ignorée
        assert_eq!(dolby(&both).unwrap().kbps, Some(1024));
    }

    #[test]
    fn ac3_bitrate_from_frmsizecod() {
        let mut f = vec![0u8; 16];
        f[0] = 0x0B;
        f[1] = 0x77;
        f[4] = 0x1E; // fscod 0, frmsizecod 30 → 448 kb/s
        f[5] = 8 << 3; // bsid 8
        assert_eq!(dolby(&f).unwrap().kbps, Some(448));
    }

    #[test]
    fn dts_core_and_hd() {
        // RATE = 15 (768 kb/s) au bit 70.
        let mut h = vec![0u8; 32];
        h[..4].copy_from_slice(&[0x7F, 0xFE, 0x80, 0x01]);
        let mut bits: u128 = 0;
        bits |= 15u128 << (128 - 70 - 5);
        let b = bits.to_be_bytes();
        for (k, byte) in b.iter().enumerate().take(16).skip(4) {
            h[k] |= byte;
        }
        let i = dts(&h).unwrap();
        assert_eq!(i.kbps, Some(768));
        assert_eq!(i.codec, Some(Codec::Dts));
        // Ajout d'une extension DTS-HD avec XLL : MA, sans perte, VBR.
        h.extend([0x64, 0x58, 0x20, 0x25, 0, 0, 0x41, 0xA2, 0x95, 0x47]);
        let i = dts(&h).unwrap();
        assert_eq!(i.codec, Some(Codec::DtsHd));
        assert!(i.lossless);
        assert_eq!(i.mode, Some(RateMode::Vbr));
        assert_eq!(i.kbps, None);
    }
}
