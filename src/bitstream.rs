//! En-têtes de trames audio (comme MediaInfo) : débit nominal, débit
//! constant ou variable, extensions DTS-HD, Atmos et DTS:X, résolution
//! des formats sans perte. On ne lit que les en-têtes d'une trame, jamais
//! le flux complet. Positions des champs : ETSI TS 102 366 (E-AC3), et le
//! code de FFmpeg (ac3_parser.c, mlp_parse.c, mlpdec.c, dca_xll.c).

use crate::model::{Codec, Immersive, RateMode};

/// Lecteur de bits, poids fort d'abord.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Bits { data, pos: 0 }
    }

    fn get(&mut self, n: usize) -> Option<u32> {
        let mut v: u32 = 0;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            v = (v << 1) | bit as u32;
            self.pos += 1;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        self.get(1).map(|b| b == 1)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos += n;
        (self.pos <= self.data.len() * 8).then_some(())
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrameInfo {
    /// Débit nominal en kb/s (tous les sous-flux d'une trame E-AC3 compris).
    pub kbps: Option<u32>,
    pub mode: Option<RateMode>,
    /// Codec précisé par la trame (DTS → DTS-HD quand une extension est là).
    pub codec: Option<Codec>,
    /// Extension sans perte (DTS-HD MA, TrueHD).
    pub lossless: bool,
    /// Atmos ou DTS:X signalé dans la trame.
    pub immersive: Option<Immersive>,
    /// Résolution écrite dans le flux (DTS-HD MA, MLP).
    pub bit_depth: Option<u32>,
}

/// Mode de débit propre au format, quand il ne dépend pas de l'encodeur.
pub fn mode_of(codec: &Codec) -> Option<RateMode> {
    match codec {
        Codec::Ac3 | Codec::Eac3 | Codec::Dts | Codec::DtsCore => Some(RateMode::Cbr),
        Codec::DtsHdMa => Some(RateMode::Vbr),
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
    let mut atmos = false;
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
                ..Default::default()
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
        if frames == 0 && strmtyp == 0 && substreamid == 0 {
            atmos = eac3_atmos(&payload[i..]) == Some(true);
        }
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
        immersive: atmos.then_some(Immersive::Atmos),
        ..Default::default()
    })
}

/// Atmos sur Dolby Digital Plus (JOC) : bit `flag_ec3_extension_type_a` en
/// tête des infos additionnelles (addbsi) du flux indépendant 0. Il faut
/// parcourir tout le bsi pour l'atteindre.
fn eac3_atmos(frame: &[u8]) -> Option<bool> {
    let mut b = Bits::new(frame);
    b.skip(16)?; // synchro
    let strmtyp = b.get(2)?;
    b.skip(3 + 11)?; // substreamid, frmsiz
    let fscod = b.get(2)?;
    let numblks = if fscod == 3 {
        b.skip(2)?;
        6
    } else {
        [1, 2, 3, 6][b.get(2)? as usize]
    };
    let acmod = b.get(3)?;
    let lfeon = b.flag()?;
    b.skip(5)?; // bsid
    let dual = if acmod == 0 { 2 } else { 1 };
    for _ in 0..dual {
        b.skip(5)?; // dialnorm
        if b.flag()? {
            b.skip(8)?; // compr
        }
    }
    if strmtyp == 1 && b.flag()? {
        b.skip(16)?; // chanmap
    }
    if b.flag()? {
        // mixmdate
        if acmod > 2 {
            b.skip(2)?; // dmixmod
            if acmod & 1 == 1 {
                b.skip(6)?; // ltrtcmixlev, lorocmixlev
            }
            if acmod & 4 == 4 {
                b.skip(6)?; // ltrtsurmixlev, lorosurmixlev
            }
        }
        if lfeon && b.flag()? {
            b.skip(5)?; // lfemixlevcod
        }
        if strmtyp == 0 {
            for _ in 0..dual {
                if b.flag()? {
                    b.skip(6)?; // pgmscl
                }
            }
            if b.flag()? {
                b.skip(6)?; // extpgmscl
            }
            match b.get(2)? {
                1 => b.skip(5)?,
                2 => b.skip(12)?,
                3 => {
                    let len = b.get(5)? as usize;
                    b.skip((len + 2) * 8)?;
                }
                _ => {}
            }
            if acmod < 2 {
                for _ in 0..dual {
                    if b.flag()? {
                        b.skip(14)?; // panmean, paninfo
                    }
                }
            }
            if b.flag()? {
                // frmmixcfginfoe
                for _ in 0..numblks {
                    if numblks == 1 || b.flag()? {
                        b.skip(5)?;
                    }
                }
            }
        }
    }
    if b.flag()? {
        // infomdate
        b.skip(3 + 2)?; // bsmod, copyrightb, origbs
        if acmod == 2 {
            b.skip(4)?; // dsurmod, dheadphonmod
        }
        if acmod >= 6 {
            b.skip(2)?; // dsurexmod
        }
        for _ in 0..dual {
            if b.flag()? {
                b.skip(8)?; // mixlevel, roomtyp, adconvtyp
            }
        }
        if fscod < 3 {
            b.skip(1)?; // sourcefscod
        }
    }
    if strmtyp == 0 && numblks != 6 {
        b.skip(1)?; // convsync
    }
    if strmtyp == 2 && (numblks == 6 || b.flag()?) {
        b.skip(6)?; // frmsizecod
    }
    if !b.flag()? {
        return Some(false); // pas d'addbsi
    }
    b.skip(6)?; // addbsil
    b.skip(7)?;
    b.flag()
}

/// Débits DTS (kb/s) par code RATE (0 = ouvert, ignoré).
const DTS_KBPS: [u32; 29] = [
    32, 56, 64, 96, 112, 128, 192, 224, 256, 320, 384, 448, 512, 576, 640, 768, 960, 1024, 1152,
    1280, 1344, 1408, 1411, 1472, 1536, 1920, 2048, 3072, 3840,
];

/// DTS : débit du cœur, et extensions DTS-HD (sous-flux, XLL sans perte),
/// résolution et DTS:X lus dans l'extension sans perte.
pub fn dts(payload: &[u8]) -> Option<FrameInfo> {
    let core = find(payload, &[0x7F, 0xFE, 0x80, 0x01], 64);
    let hd = find(payload, &[0x64, 0x58, 0x20, 0x25], payload.len());
    let xll = find(payload, &[0x41, 0xA2, 0x95, 0x47], payload.len());
    if core.is_none() && hd.is_none() {
        return None;
    }
    let core_kbps = core.and_then(|c| core_rate(&payload[c..]));
    // Avec extension sans perte : DTS-HD MA. Un cœur seul à 1509 kb/s est
    // celui d'une piste DTS-HD dont on a retiré les extensions ; le DTS
    // « classique » des disques est à 1536 (ou 768) kb/s.
    let codec = if xll.is_some() {
        Codec::DtsHdMa
    } else if hd.is_some() {
        Codec::DtsHd
    } else if core_kbps.is_some_and(|k| (1500..=1520).contains(&k)) {
        Codec::DtsCore
    } else {
        Codec::Dts
    };
    let (bit_depth, immersive) = match xll {
        Some(x) => (xll_bit_depth(&payload[x..]), dts_x(&payload[x..])),
        None => (None, None),
    };
    Some(FrameInfo {
        // Avec une extension, le débit du cœur n'est qu'une partie du total.
        kbps: if hd.is_some() { None } else { core_kbps },
        mode: Some(if xll.is_some() {
            RateMode::Vbr
        } else {
            RateMode::Cbr
        }),
        codec: Some(codec),
        lossless: xll.is_some(),
        immersive,
        bit_depth,
    })
}

/// Débit réel du cœur DTS, d'après la taille de trame (FSIZE), le nombre
/// de blocs (NBLKS) et la fréquence (SFREQ) ; repli sur le code RATE.
fn core_rate(core: &[u8]) -> Option<u32> {
    let mut b = Bits::new(core);
    b.skip(32 + 1 + 5 + 1)?; // synchro, FTYPE, SHORT, CPF
    let nblks = b.get(7)? + 1;
    let fsize = b.get(14)? + 1;
    b.skip(6)?; // AMODE
    let sfreq = b.get(4)? as usize;
    let rate = b.get(5)? as usize;
    const SFREQ: [u32; 16] = [
        0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0,
    ];
    let hz = SFREQ[sfreq];
    if hz > 0 && nblks >= 5 && fsize >= 96 {
        let bps = fsize as u64 * 8 * hz as u64 / (nblks as u64 * 32);
        return Some(((bps + 500) / 1000) as u32);
    }
    DTS_KBPS.get(rate).copied()
}

/// Résolution PCM du premier jeu de canaux de l'extension XLL (DTS-HD MA).
/// `xll` commence à la synchro XLL.
fn xll_bit_depth(xll: &[u8]) -> Option<u32> {
    let mut b = Bits::new(xll);
    b.skip(32 + 4)?; // synchro, version
    let header_size = b.get(8)? as usize + 1;
    // Le sous-en-tête du premier jeu de canaux suit l'en-tête commun.
    let mut c = Bits::new(xll.get(header_size..)?);
    c.skip(10)?; // taille du sous-en-tête
    let nchannels = c.get(4)? as usize + 1;
    c.skip(nchannels)?; // type de résidu par canal
    let pcm = c.get(5)? + 1;
    let storage = c.get(5)? + 1;
    (matches!(storage, 16 | 20 | 24) && pcm <= storage && pcm >= 8).then_some(pcm)
}

/// DTS:X : données de hauteur ajoutées à la fin de la trame XLL, avec leur
/// propre synchro, alignée sur 32 bits depuis le début de l'extension.
fn dts_x(xll: &[u8]) -> Option<Immersive> {
    xll.chunks_exact(4).skip(1).find_map(|w| {
        let v = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
        if v == 0x0200_0850 {
            Some(Immersive::DtsX)
        } else if v >> 1 == 0xF140_00D0 >> 1 {
            Some(Immersive::DtsXImax)
        } else {
            None
        }
    })
}

/// TrueHD / MLP : synchro majeure en tête d'unité d'accès. Atmos = un
/// quatrième sous-flux qui porte une présentation 16 canaux.
pub fn truehd(payload: &[u8]) -> Option<FrameInfo> {
    let s = find(payload, &[0xF8, 0x72, 0x6F, 0xBA], 64)
        .or_else(|| find(payload, &[0xF8, 0x72, 0x6F, 0xBB], 64))?;
    let h = payload.get(s..s + 18);
    let mut immersive = None;
    let mut bit_depth = None;
    if let Some(h) = h {
        if h[3] == 0xBA {
            // Après la synchro : 32 bits de format, 48 bits de signature et
            // drapeaux, 16 bits de débit crête, puis nombre de sous-flux.
            let num_substreams = h[16] >> 4;
            let substream_info = h[17];
            if num_substreams == 4 && substream_info >> 7 == 1 {
                immersive = Some(Immersive::Atmos);
            }
        } else {
            // MLP : quantification du groupe 1 écrite dans l'en-tête.
            bit_depth = match h[4] >> 4 {
                0 => Some(16),
                1 => Some(20),
                2 => Some(24),
                _ => None,
            };
        }
    }
    Some(FrameInfo {
        kbps: None,
        mode: Some(RateMode::Vbr),
        codec: Some(Codec::TrueHd),
        lossless: true,
        immersive,
        bit_depth,
    })
}

/// Analyse la première trame d'une piste selon son codec annoncé.
pub fn analyze(codec: &Codec, payload: &[u8]) -> Option<FrameInfo> {
    match codec {
        Codec::Ac3 | Codec::Eac3 => dolby(payload),
        Codec::Dts | Codec::DtsCore | Codec::DtsHd | Codec::DtsHdMa => dts(payload),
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
        assert_eq!(i.codec, Some(Codec::DtsHdMa));
        assert!(i.lossless);
        assert_eq!(i.mode, Some(RateMode::Vbr));
        assert_eq!(i.kbps, None);
    }

    /// Écrit des champs de bits, poids fort d'abord.
    #[derive(Default)]
    struct W {
        bits: Vec<u8>,
    }
    impl W {
        fn put(&mut self, n: usize, v: u32) -> &mut Self {
            for k in (0..n).rev() {
                self.bits.push(((v >> k) & 1) as u8);
            }
            self
        }
        fn bytes(&self, total: usize) -> Vec<u8> {
            let mut out = vec![0u8; total];
            for (k, b) in self.bits.iter().enumerate() {
                out[k / 8] |= b << (7 - k % 8);
            }
            out
        }
    }

    /// En-tête E-AC3 5.1, flux indépendant, 6 blocs, 640 kb/s, avec ou sans
    /// Atmos. Les métadonnées de mixage et d'information sont présentes pour
    /// exercer tout le chemin du bsi.
    fn eac3_bsi(atmos: Option<bool>) -> Vec<u8> {
        let mut w = W::default();
        w.put(16, 0x0B77).put(2, 0).put(3, 0).put(11, 1279);
        w.put(2, 0).put(2, 3); // 48 kHz, 6 blocs
        w.put(3, 7).put(1, 1).put(5, 16); // 3/2 + LFE, bsid 16
        w.put(5, 27).put(1, 1).put(8, 0xAA); // dialnorm, compr
                                             // mixmdate : dmixmod, niveaux centre et surround, LFE, programme.
        w.put(1, 1).put(2, 1).put(6, 0x15).put(6, 0x2A);
        w.put(1, 1).put(5, 10);
        w.put(1, 1).put(6, 3).put(1, 0);
        w.put(2, 3).put(5, 1).put(24, 0xABCDEF); // mixdef 3 : (1+2)×8 bits
        w.put(1, 1);
        for _ in 0..6 {
            w.put(1, 1).put(5, 0x11);
        }
        // infomdate : bsmod, copyright, dsurexmod (acmod ≥ 6), audprodi, sourcefscod.
        w.put(1, 1)
            .put(3, 0)
            .put(2, 3)
            .put(2, 0)
            .put(1, 1)
            .put(8, 0x55)
            .put(1, 0);
        match atmos {
            None => {
                w.put(1, 0);
            }
            Some(a) => {
                w.put(1, 1).put(6, 1).put(7, 0).put(1, a as u32).put(8, 16);
            }
        }
        w.bytes(2560)
    }

    #[test]
    fn eac3_atmos_flag() {
        let i = dolby(&eac3_bsi(Some(true))).unwrap();
        assert_eq!(i.immersive, Some(Immersive::Atmos));
        assert_eq!(i.kbps, Some(640));
        assert_eq!(dolby(&eac3_bsi(Some(false))).unwrap().immersive, None);
        assert_eq!(dolby(&eac3_bsi(None)).unwrap().immersive, None);
    }

    #[test]
    fn eac3_real_frame_from_ffmpeg() {
        // Trame produite par l'encodeur E-AC3 de FFmpeg (5.1, 640 kb/s).
        let f = include_bytes!("../tests/data/ffmpeg-5.1.eac3");
        let i = dolby(f).unwrap();
        assert_eq!(i.kbps, Some(640));
        assert_eq!(i.immersive, None);
        assert_eq!(eac3_atmos(f), Some(false));
    }

    #[test]
    fn truehd_real_and_atmos() {
        // Unité d'accès de l'encodeur TrueHD de FFmpeg : 5.1, 2 sous-flux.
        let f = include_bytes!("../tests/data/ffmpeg-5.1.thd");
        let i = truehd(f).unwrap();
        assert_eq!(i.immersive, None);
        assert_eq!(i.bit_depth, None);
        // Même en-tête avec 4 sous-flux et présentation 16 canaux : Atmos.
        let mut a = f.to_vec();
        a[4 + 16] = 0x40 | (a[4 + 16] & 0x0F);
        a[4 + 17] |= 0x80;
        assert_eq!(truehd(&a).unwrap().immersive, Some(Immersive::Atmos));
        // MLP (0xBB) : quantification 24 bits écrite dans l'en-tête.
        let mut m = f.to_vec();
        m[7] = 0xBB;
        m[8] = 0x22;
        assert_eq!(truehd(&m).unwrap().bit_depth, Some(24));
    }

    /// Cœur DTS + sous-flux DTS-HD + XLL avec un jeu de canaux, puis la
    /// synchro de hauteur DTS:X si demandée.
    fn dts_ma(pcm_bits: u32, x: Option<u32>) -> Vec<u8> {
        let mut out = vec![0x7F, 0xFE, 0x80, 0x01];
        out.extend([0u8; 12]);
        out.extend([0x64, 0x58, 0x20, 0x25, 0, 0, 0, 0]);
        let mut w = W::default();
        w.put(32, 0x41A2_9547).put(4, 0).put(8, 11); // en-tête commun : 12 octets
        let mut xll = w.bytes(12);
        let mut c = W::default();
        c.put(10, 20)
            .put(4, 5)
            .put(6, 0)
            .put(5, pcm_bits - 1)
            .put(5, 23);
        xll.extend(c.bytes(8));
        xll.extend([0u8; 12]);
        if let Some(sync) = x {
            xll.extend(sync.to_be_bytes());
        }
        out.extend(xll);
        out
    }

    /// En-tête de cœur DTS 48 kHz, 16 blocs (512 échantillons), `fsize` octets.
    fn dts_core(fsize: u32) -> Vec<u8> {
        let mut w = W::default();
        w.put(32, 0x7FFE_8001).put(1, 1).put(5, 31).put(1, 0);
        w.put(7, 15)
            .put(14, fsize - 1)
            .put(6, 9)
            .put(4, 13)
            .put(5, 24);
        w.bytes(16)
    }

    #[test]
    fn dts_core_vs_classic() {
        // Cœur d'un DTS-HD MA : 2012 octets → 1509 kb/s, « DTS Core ».
        let core = dts(&dts_core(2012)).unwrap();
        assert_eq!(core.kbps, Some(1509));
        assert_eq!(core.codec, Some(Codec::DtsCore));
        // DTS classique à pleine vitesse : 2048 octets → 1536 kb/s.
        let full = dts(&dts_core(2048)).unwrap();
        assert_eq!(full.kbps, Some(1536));
        assert_eq!(full.codec, Some(Codec::Dts));
        // Le même cœur suivi d'une extension XLL : DTS-HD MA.
        let mut ma = dts_core(2012);
        ma.extend([0x64, 0x58, 0x20, 0x25, 0, 0, 0x41, 0xA2, 0x95, 0x47]);
        assert_eq!(dts(&ma).unwrap().codec, Some(Codec::DtsHdMa));
    }

    #[test]
    fn dts_hd_ma_depth_and_dts_x() {
        let i = dts(&dts_ma(24, None)).unwrap();
        assert_eq!(i.bit_depth, Some(24));
        assert_eq!(i.immersive, None);
        assert_eq!(dts(&dts_ma(16, None)).unwrap().bit_depth, Some(16));
        let x = dts(&dts_ma(24, Some(0x0200_0850))).unwrap();
        assert_eq!(x.immersive, Some(Immersive::DtsX));
        let imax = dts(&dts_ma(24, Some(0xF140_00D1))).unwrap();
        assert_eq!(imax.immersive, Some(Immersive::DtsXImax));
    }
}
