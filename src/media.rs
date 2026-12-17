//! Lecture des pistes audio d'un fichier vidéo (Matroska/MKV/WebM et
//! MP4/MOV), sans dépendance externe. Sert au collecteur MPC, dont
//! l'interface web ne donne que le chemin du fichier.
//!
//! On ne lit que les en-têtes (quelques Mo au plus) : jamais le flux.

use crate::channels::{self, BL, BR, FC, FL, FR, LFE, SL, SR};
use crate::model::{AudioStream, Codec};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Taille max d'un élément d'en-tête qu'on accepte de lire en mémoire.
const MAX_HEADER: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct MediaAudio {
    /// Pistes audio, la piste « par défaut » du fichier en premier.
    pub tracks: Vec<AudioStream>,
}

pub fn inspect(path: &Path) -> Result<MediaAudio, String> {
    let mut f = File::open(path).map_err(|e| format!("fichier illisible ({e})"))?;
    let mut magic = [0u8; 12];
    let n = f.read(&mut magic).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    if n >= 4 && magic[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        mkv::inspect(&mut f)
    } else if n >= 8
        && (&magic[4..8] == b"ftyp"
            || &magic[4..8] == b"moov"
            || &magic[4..8] == b"free"
            || &magic[4..8] == b"mdat")
    {
        mp4::inspect(&mut f)
    } else {
        Err("format de fichier non pris en charge (MKV et MP4 seulement)".into())
    }
}

fn mask_for(channels: Option<u32>) -> Option<u32> {
    channels
        .filter(|c| (1..=24).contains(c))
        .map(|c| channels::default_mask_for_count(c as u16))
}

// ---------------------------------------------------------------------------
// Matroska
// ---------------------------------------------------------------------------

mod mkv {
    use super::*;

    const SEGMENT: u32 = 0x1853_8067;
    const SEEK_HEAD: u32 = 0x114D_9B74;
    const SEEK: u32 = 0x4DBB;
    const SEEK_ID: u32 = 0x53AB;
    const SEEK_POS: u32 = 0x53AC;
    const TRACKS: u32 = 0x1654_AE6B;
    const CLUSTER: u32 = 0x1F43_B675;
    const TRACK_ENTRY: u32 = 0xAE;
    const TRACK_TYPE: u32 = 0x83;
    const CODEC_ID: u32 = 0x86;
    const LANGUAGE: u32 = 0x22_B59C;
    const LANGUAGE_BCP47: u32 = 0x22_B59D;
    const NAME: u32 = 0x536E;
    const FLAG_DEFAULT: u32 = 0x88;
    const AUDIO: u32 = 0xE1;
    const SAMPLING: u32 = 0xB5;
    const OUT_SAMPLING: u32 = 0x78B5;
    const CHANNELS: u32 = 0x9F;

    /// Lit un entier à longueur variable EBML. `keep_marker` pour les IDs.
    fn vint(r: &mut impl Read, keep_marker: bool) -> Option<(u64, usize, bool)> {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).ok()?;
        let first = b[0];
        let len = first.leading_zeros() as usize + 1;
        if len > 8 {
            return None;
        }
        let mut v: u64 = if keep_marker {
            first as u64
        } else {
            (first as u64) & ((1u64 << (8 - len)) - 1)
        };
        let mut all_ones = v == (1u64 << (8 - len)) - 1;
        for _ in 1..len {
            r.read_exact(&mut b).ok()?;
            v = (v << 8) | b[0] as u64;
            all_ones &= b[0] == 0xFF;
        }
        Some((v, len, !keep_marker && all_ones))
    }

    struct Elem {
        id: u32,
        size: Option<u64>, // None = taille inconnue
        data_start: u64,
    }

    fn header(f: &mut (impl Read + Seek)) -> Option<Elem> {
        let (id, _, _) = vint(f, true)?;
        let (size, _, unknown) = vint(f, false)?;
        let data_start = f.stream_position().ok()?;
        Some(Elem {
            id: id as u32,
            size: (!unknown).then_some(size),
            data_start,
        })
    }

    /// Itère sur les enfants d'un tampon en mémoire.
    fn children(buf: &[u8]) -> Vec<(u32, &[u8])> {
        let mut out = Vec::new();
        let mut c = std::io::Cursor::new(buf);
        while (c.position() as usize) < buf.len() {
            let Some((id, _, _)) = vint(&mut c, true) else {
                break;
            };
            let Some((size, _, unknown)) = vint(&mut c, false) else {
                break;
            };
            let start = c.position() as usize;
            let end = if unknown {
                buf.len()
            } else {
                (start as u64 + size).min(buf.len() as u64) as usize
            };
            out.push((id as u32, &buf[start..end]));
            c.set_position(end as u64);
        }
        out
    }

    fn uint(d: &[u8]) -> u64 {
        d.iter().take(8).fold(0u64, |a, b| (a << 8) | *b as u64)
    }

    fn float(d: &[u8]) -> Option<f64> {
        match d.len() {
            4 => Some(f32::from_be_bytes(d.try_into().ok()?) as f64),
            8 => Some(f64::from_be_bytes(d.try_into().ok()?)),
            _ => None,
        }
    }

    fn string(d: &[u8]) -> String {
        String::from_utf8_lossy(d)
            .trim_end_matches('\0')
            .to_string()
    }

    pub fn codec_from_id(id: &str) -> Codec {
        let up = id.to_uppercase();
        match up.as_str() {
            "A_AC3" | "A_AC3/BSID9" | "A_AC3/BSID10" => Codec::Ac3,
            "A_EAC3" => Codec::Eac3,
            "A_DTS" => Codec::Dts,
            "A_DTS/EXPRESS" | "A_DTS/LOSSLESS" => Codec::DtsHd,
            "A_TRUEHD" | "A_MLP" => Codec::TrueHd,
            "A_FLAC" => Codec::Flac,
            "A_OPUS" => Codec::Opus,
            "A_VORBIS" => Codec::Vorbis,
            "A_ALAC" => Codec::Alac,
            "A_MPEG/L3" | "A_MPEG/L2" => Codec::Mp3,
            s if s.starts_with("A_AAC") => Codec::Aac,
            s if s.starts_with("A_PCM") => Codec::Pcm,
            other => Codec::Unknown(other.trim_start_matches("A_").to_lowercase()),
        }
    }

    fn read_elem(f: &mut (impl Read + Seek), e: &Elem) -> Result<Vec<u8>, String> {
        let size = e.size.ok_or("élément de taille inconnue")?;
        if size > MAX_HEADER {
            return Err("en-tête anormalement grand".into());
        }
        f.seek(SeekFrom::Start(e.data_start))
            .map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; size as usize];
        f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    }

    pub fn parse_tracks(buf: &[u8]) -> Vec<(AudioStream, bool)> {
        let mut out = Vec::new();
        for (id, entry) in children(buf) {
            if id != TRACK_ENTRY {
                continue;
            }
            let mut kind = 0;
            let mut codec = String::new();
            let mut lang: Option<String> = None;
            let mut bcp47: Option<String> = None;
            let mut name: Option<String> = None;
            let mut default = true; // valeur par défaut de la spec Matroska
            let mut sr: Option<f64> = None;
            let mut out_sr: Option<f64> = None;
            let mut ch: Option<u32> = None;
            for (cid, d) in children(entry) {
                match cid {
                    TRACK_TYPE => kind = uint(d),
                    CODEC_ID => codec = string(d),
                    LANGUAGE => lang = Some(string(d)),
                    LANGUAGE_BCP47 => bcp47 = Some(string(d)),
                    NAME => name = Some(string(d)),
                    FLAG_DEFAULT => default = uint(d) != 0,
                    AUDIO => {
                        for (aid, ad) in children(d) {
                            match aid {
                                SAMPLING => sr = float(ad),
                                OUT_SAMPLING => out_sr = float(ad),
                                CHANNELS => ch = Some(uint(ad) as u32),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            if kind != 2 {
                continue;
            }
            let language = bcp47
                .or(lang)
                .filter(|l| !l.is_empty() && l != "und")
                .map(|l| match name.as_deref() {
                    Some(n) if !n.is_empty() => format!("{l}, {n}"),
                    _ => l,
                })
                .or(name);
            out.push((
                AudioStream {
                    name: format!("Piste {}", out.len() + 1),
                    codec: codec_from_id(&codec),
                    // Matroska donne 1 canal par défaut si l'élément manque.
                    channel_mask: mask_for(Some(ch.unwrap_or(1))),
                    sample_rate: out_sr.or(sr).map(|v| v.round() as u32).filter(|v| *v > 0),
                    bitrate_kbps: None,
                    language,
                },
                default,
            ));
        }
        out
    }

    pub fn inspect(f: &mut (impl Read + Seek)) -> Result<MediaAudio, String> {
        // En-tête EBML.
        let ebml = header(f).ok_or("en-tête EBML illisible")?;
        let skip = ebml.size.ok_or("en-tête EBML invalide")?;
        f.seek(SeekFrom::Start(ebml.data_start + skip))
            .map_err(|e| e.to_string())?;
        let seg = header(f).ok_or("segment illisible")?;
        if seg.id != SEGMENT {
            return Err("pas de segment Matroska".into());
        }
        let seg_start = seg.data_start;
        let seg_end = seg.size.map(|s| seg_start + s);
        let mut tracks_pos: Option<u64> = None;
        let mut pos = seg_start;
        for _ in 0..64 {
            if seg_end.is_some_and(|e| pos >= e) {
                break;
            }
            f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            let Some(e) = header(f) else { break };
            match e.id {
                TRACKS => return finish(parse_tracks(&read_elem(f, &e)?)),
                SEEK_HEAD => {
                    let buf = read_elem(f, &e)?;
                    for (sid, sd) in children(&buf) {
                        if sid != SEEK {
                            continue;
                        }
                        let mut target = 0u64;
                        let mut at = None;
                        for (k, v) in children(sd) {
                            match k {
                                SEEK_ID => target = uint(v),
                                SEEK_POS => at = Some(uint(v)),
                                _ => {}
                            }
                        }
                        if target == TRACKS as u64 {
                            tracks_pos = at.map(|p| seg_start + p);
                        }
                    }
                }
                CLUSTER => break,
                _ => {}
            }
            match e.size {
                Some(s) => pos = e.data_start + s,
                None => break,
            }
        }
        // Pistes placées après les données : on suit l'index (SeekHead).
        let p = tracks_pos.ok_or("pistes introuvables dans l'en-tête")?;
        f.seek(SeekFrom::Start(p)).map_err(|e| e.to_string())?;
        let e = header(f).ok_or("pistes illisibles")?;
        if e.id != TRACKS {
            return Err("index Matroska incohérent".into());
        }
        finish(parse_tracks(&read_elem(f, &e)?))
    }

    fn finish(mut tracks: Vec<(AudioStream, bool)>) -> Result<MediaAudio, String> {
        if tracks.is_empty() {
            return Err("aucune piste audio".into());
        }
        // Piste par défaut en premier (tri stable).
        tracks.sort_by_key(|(_, d)| !*d);
        Ok(MediaAudio {
            tracks: tracks.into_iter().map(|(a, _)| a).collect(),
        })
    }
}

// ---------------------------------------------------------------------------
// MP4 / MOV
// ---------------------------------------------------------------------------

mod mp4 {
    use super::*;

    /// Boîtes enfants d'un tampon : (type, contenu).
    fn boxes(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + 8 <= buf.len() {
            let mut size = u32::from_be_bytes(buf[i..i + 4].try_into().unwrap_or([0; 4])) as u64;
            let kind: [u8; 4] = buf[i + 4..i + 8].try_into().unwrap_or([0; 4]);
            let mut hdr = 8u64;
            if size == 1 {
                if i + 16 > buf.len() {
                    break;
                }
                size = u64::from_be_bytes(buf[i + 8..i + 16].try_into().unwrap_or([0; 8]));
                hdr = 16;
            } else if size == 0 {
                size = (buf.len() - i) as u64;
            }
            if size < hdr || i as u64 + size > buf.len() as u64 {
                break;
            }
            out.push((kind, &buf[i + hdr as usize..i + size as usize]));
            i += size as usize;
        }
        out
    }

    fn child<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
        boxes(buf)
            .into_iter()
            .find(|(k, _)| k == kind)
            .map(|(_, d)| d)
    }

    fn ac3_mask(acmod: u8, lfe: bool) -> u32 {
        let m = match acmod {
            0 | 2 => FL | FR,
            1 => FC,
            3 => FL | FR | FC,
            4 => FL | FR | channels::BC,
            5 => FL | FR | FC | channels::BC,
            6 => FL | FR | SL | SR,
            _ => FL | FR | FC | SL | SR,
        };
        if lfe {
            m | LFE
        } else {
            m
        }
    }

    /// Canaux AAC depuis l'AudioSpecificConfig du descripteur `esds`.
    fn aac_channels(esds: &[u8]) -> Option<u32> {
        // Cherche le tag DecoderSpecificInfo (0x05) puis lit la config.
        let mut i = 4; // version + flags
        while i < esds.len() {
            let tag = esds[i];
            i += 1;
            let mut len = 0usize;
            for _ in 0..4 {
                let b = *esds.get(i)?;
                i += 1;
                len = (len << 7) | (b & 0x7F) as usize;
                if b & 0x80 == 0 {
                    break;
                }
            }
            match tag {
                0x03 => i += 3, // ES_ID + flags, on descend
                0x04 => i += 13,
                0x05 => {
                    let asc = esds.get(i..i + len.min(esds.len() - i))?;
                    let bits = u32::from_be_bytes([
                        *asc.first()?,
                        *asc.get(1).unwrap_or(&0),
                        *asc.get(2).unwrap_or(&0),
                        0,
                    ]);
                    let freq_idx = (bits >> 23) & 0xF;
                    let ch = if freq_idx == 15 {
                        let b = u64::from_be_bytes([
                            *asc.first()?,
                            *asc.get(1)?,
                            *asc.get(2)?,
                            *asc.get(3)?,
                            *asc.get(4).unwrap_or(&0),
                            0,
                            0,
                            0,
                        ]);
                        ((b >> (64 - 5 - 4 - 24 - 4)) & 0xF) as u32
                    } else {
                        (bits >> 19) & 0xF
                    };
                    return match ch {
                        0 => None,
                        1..=6 => Some(ch),
                        7 => Some(8),
                        _ => None,
                    };
                }
                _ => i += len,
            }
        }
        None
    }

    pub fn parse_moov(moov: &[u8]) -> Vec<AudioStream> {
        let mut out = Vec::new();
        for (k, trak) in boxes(moov) {
            if &k != b"trak" {
                continue;
            }
            let Some(mdia) = child(trak, b"mdia") else {
                continue;
            };
            let Some(hdlr) = child(mdia, b"hdlr") else {
                continue;
            };
            if hdlr.get(8..12) != Some(b"soun") {
                continue;
            }
            let Some(stsd) = child(mdia, b"minf")
                .and_then(|m| child(m, b"stbl"))
                .and_then(|s| child(s, b"stsd"))
            else {
                continue;
            };
            let Some((fourcc, entry)) = stsd.get(8..).and_then(|e| boxes(e).into_iter().next())
            else {
                continue;
            };
            if entry.len() < 28 {
                continue;
            }
            let channelcount = u16::from_be_bytes([entry[16], entry[17]]) as u32;
            let rate = u32::from_be_bytes([entry[24], entry[25], entry[26], entry[27]]) >> 16;
            let ext = &entry[28..];
            let code = String::from_utf8_lossy(&fourcc).to_lowercase();
            let (codec, mask) = match code.as_str() {
                "ac-3" => {
                    let m = child(ext, b"dac3").filter(|d| d.len() >= 2).map(|d| {
                        let v = u16::from_be_bytes([d[0], d[1]]);
                        ac3_mask(((v >> 3) & 7) as u8, (v >> 2) & 1 == 1)
                    });
                    (Codec::Ac3, m)
                }
                "ec-3" => {
                    let m = child(ext, b"dec3").filter(|d| d.len() >= 5).map(|d| {
                        let acmod = (d[3] >> 1) & 7;
                        let lfe = d[3] & 1 == 1;
                        let num_dep = (d[4] >> 1) & 0xF;
                        let base = ac3_mask(acmod, lfe);
                        // Sous-flux dépendant : en pratique la paire arrière du 7.1.
                        if num_dep > 0 {
                            base | BL | BR
                        } else {
                            base
                        }
                    });
                    (Codec::Eac3, m)
                }
                "mp4a" => (
                    Codec::Aac,
                    child(ext, b"esds")
                        .and_then(aac_channels)
                        .and_then(|c| mask_for(Some(c))),
                ),
                "dtsc" | "dtse" => (Codec::Dts, None),
                "dtsh" | "dtsl" | "dtsx" => (Codec::DtsHd, None),
                "mlpa" => (Codec::TrueHd, None),
                "flac" => (Codec::Flac, None),
                "opus" => (Codec::Opus, None),
                "alac" => (Codec::Alac, None),
                ".mp3" => (Codec::Mp3, None),
                "lpcm" | "sowt" | "twos" | "ipcm" | "fpcm" | "in24" | "fl32" => (Codec::Pcm, None),
                other => (Codec::Unknown(other.to_string()), None),
            };
            out.push(AudioStream {
                name: format!("Piste {}", out.len() + 1),
                codec,
                channel_mask: mask.or_else(|| mask_for(Some(channelcount))),
                sample_rate: (rate > 0).then_some(rate),
                bitrate_kbps: None,
                language: None,
            });
        }
        out
    }

    pub fn inspect(f: &mut (impl Read + Seek)) -> Result<MediaAudio, String> {
        let len = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        let mut pos = 0u64;
        for _ in 0..64 {
            if pos + 8 > len {
                break;
            }
            f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            let mut h = [0u8; 16];
            f.read_exact(&mut h[..8]).map_err(|e| e.to_string())?;
            let mut size = u32::from_be_bytes(h[..4].try_into().unwrap_or([0; 4])) as u64;
            let mut hdr = 8;
            if size == 1 {
                f.read_exact(&mut h[8..16]).map_err(|e| e.to_string())?;
                size = u64::from_be_bytes(h[8..16].try_into().unwrap_or([0; 8]));
                hdr = 16;
            } else if size == 0 {
                size = len - pos;
            }
            if size < hdr {
                break;
            }
            if &h[4..8] == b"moov" {
                if size - hdr > MAX_HEADER {
                    return Err("en-tête MP4 anormalement grand".into());
                }
                let mut buf = vec![0u8; (size - hdr) as usize];
                f.read_exact(&mut buf).map_err(|e| e.to_string())?;
                let tracks = parse_moov(&buf);
                if tracks.is_empty() {
                    return Err("aucune piste audio".into());
                }
                return Ok(MediaAudio { tracks });
            }
            pos += size;
        }
        Err("en-tête MP4 (moov) introuvable".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{MASK_5_1, MASK_7_1};

    // --- Petit écrivain EBML pour fabriquer des MKV de test ---------------
    fn id_bytes(id: u32) -> Vec<u8> {
        let b = id.to_be_bytes();
        let skip = b.iter().position(|x| *x != 0).unwrap_or(3);
        b[skip..].to_vec()
    }
    fn el(id: u32, data: &[u8]) -> Vec<u8> {
        let mut v = id_bytes(id);
        // Taille sur 8 octets (0x01 + 7 octets), toujours valide.
        v.push(0x01);
        v.extend_from_slice(&(data.len() as u64).to_be_bytes()[1..]);
        v.extend_from_slice(data);
        v
    }
    fn u(id: u32, x: u64) -> Vec<u8> {
        el(id, &x.to_be_bytes())
    }
    fn track(codec: &str, ch: u64, sr: f64, lang: &str, default: bool) -> Vec<u8> {
        let audio = [el(0xB5, &sr.to_be_bytes()), u(0x9F, ch)].concat();
        let entry = [
            u(0xD7, 1),
            u(0x83, 2),
            el(0x86, codec.as_bytes()),
            el(0x22B59C, lang.as_bytes()),
            u(0x88, default as u64),
            el(0xE1, &audio),
        ]
        .concat();
        el(0xAE, &entry)
    }
    fn mkv(tracks: &[Vec<u8>], tracks_after_cluster: bool) -> Vec<u8> {
        let ebml = el(0x1A45DFA3, &el(0x4282, b"matroska"));
        let tracks_el = el(0x1654AE6B, &tracks.concat());
        let video = el(0x1654AE6B, &[]); // jamais utilisé
        let _ = video;
        let cluster = el(0x1F43B675, &[0u8; 64]);
        let body = if tracks_after_cluster {
            // SeekHead pointant vers les pistes placées après un cluster.
            let info = el(0x1549A966, &[0u8; 8]);
            let seek_len = el(
                0x114D9B74,
                &el(
                    0x4DBB,
                    &[el(0x53AB, &id_bytes(0x1654AE6B)), u(0x53AC, 0)].concat(),
                ),
            )
            .len();
            let pos = (seek_len + info.len() + cluster.len()) as u64;
            let seek = el(
                0x114D9B74,
                &el(
                    0x4DBB,
                    &[el(0x53AB, &id_bytes(0x1654AE6B)), u(0x53AC, pos)].concat(),
                ),
            );
            [seek, info, cluster, tracks_el].concat()
        } else {
            [tracks_el, cluster].concat()
        };
        [ebml, el(0x18538067, &body)].concat()
    }

    fn inspect_bytes(b: Vec<u8>) -> Result<MediaAudio, String> {
        let dir =
            std::env::temp_dir().join(format!("apt-media-{}-{}", std::process::id(), b.len()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.bin");
        std::fs::write(&p, b).unwrap();
        let r = inspect(&p);
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    #[test]
    fn mkv_default_track_first() {
        let file = mkv(
            &[
                track("A_AC3", 2, 48000.0, "eng", false),
                track("A_DTS/LOSSLESS", 8, 48000.0, "fre", true),
            ],
            false,
        );
        let m = inspect_bytes(file).unwrap();
        assert_eq!(m.tracks.len(), 2);
        assert_eq!(m.tracks[0].codec, Codec::DtsHd);
        assert_eq!(m.tracks[0].channel_mask, Some(MASK_7_1));
        assert_eq!(m.tracks[0].sample_rate, Some(48000));
        assert_eq!(m.tracks[0].language.as_deref(), Some("fre"));
        assert_eq!(m.tracks[1].codec, Codec::Ac3);
    }

    #[test]
    fn mkv_tracks_found_through_seekhead() {
        let m = inspect_bytes(mkv(&[track("A_EAC3", 6, 48000.0, "fre", true)], true)).unwrap();
        assert_eq!(m.tracks[0].codec, Codec::Eac3);
        assert_eq!(m.tracks[0].channel_mask, Some(MASK_5_1));
    }

    #[test]
    fn mkv_codec_ids() {
        assert_eq!(mkv::codec_from_id("A_TRUEHD"), Codec::TrueHd);
        assert_eq!(mkv::codec_from_id("A_AAC/MPEG4/LC"), Codec::Aac);
        assert_eq!(mkv::codec_from_id("A_PCM/INT/LIT"), Codec::Pcm);
        assert_eq!(mkv::codec_from_id("A_DTS"), Codec::Dts);
    }

    // --- MP4 ------------------------------------------------------------------
    fn bx(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(data);
        v
    }
    fn audio_entry(fourcc: &[u8; 4], ch: u16, rate: u32, ext: Vec<u8>) -> Vec<u8> {
        let mut e = vec![0u8; 6];
        e.extend_from_slice(&1u16.to_be_bytes());
        e.extend_from_slice(&[0u8; 8]);
        e.extend_from_slice(&ch.to_be_bytes());
        e.extend_from_slice(&16u16.to_be_bytes());
        e.extend_from_slice(&[0u8; 4]);
        e.extend_from_slice(&(rate << 16).to_be_bytes());
        e.extend_from_slice(&ext);
        bx(fourcc, &e)
    }
    fn mp4(entry: Vec<u8>) -> Vec<u8> {
        let mut stsd = vec![0u8; 4];
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&entry);
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(b"soun");
        hdlr.extend_from_slice(&[0u8; 12]);
        let minf = bx(b"minf", &bx(b"stbl", &bx(b"stsd", &stsd)));
        let mdia = bx(b"mdia", &[bx(b"hdlr", &hdlr), minf].concat());
        let moov = bx(b"moov", &bx(b"trak", &mdia));
        [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", &[0u8; 32]), moov].concat()
    }

    #[test]
    fn mp4_eac3_7_1() {
        // dec3 : data_rate+num_ind_sub, puis fscod/bsid/.../acmod=7/lfeon=1, num_dep_sub=1.
        let dec3 = vec![0x06, 0x00, 0x20, 0x0F, 0x02, 0x00];
        let m = inspect_bytes(mp4(audio_entry(b"ec-3", 2, 48000, bx(b"dec3", &dec3)))).unwrap();
        assert_eq!(m.tracks[0].codec, Codec::Eac3);
        assert_eq!(m.tracks[0].channel_mask, Some(MASK_7_1));
        assert_eq!(m.tracks[0].sample_rate, Some(48000));
    }

    #[test]
    fn mp4_ac3_5_1() {
        // dac3 : fscod=0 bsid=8 bsmod=0 acmod=7 lfeon=1 -> 0x10 0x3C 0x..
        let dac3 = vec![0x10, 0x3C, 0x00];
        let m = inspect_bytes(mp4(audio_entry(b"ac-3", 2, 48000, bx(b"dac3", &dac3)))).unwrap();
        assert_eq!(m.tracks[0].channel_mask, Some(MASK_5_1));
    }

    #[test]
    fn mp4_aac_from_esds() {
        // esds : ES_Descriptor > DecoderConfig > DecoderSpecificInfo (AAC LC, 48 kHz, 6 canaux).
        let asc = [0x11u8, 0xB0]; // objet 2, fréquence 3 (48 kHz), canaux 6
        let dsi = [vec![0x05, asc.len() as u8], asc.to_vec()].concat();
        let dcd = [vec![0x04, (13 + dsi.len()) as u8], vec![0u8; 13], dsi].concat();
        let esd = [vec![0x03, (3 + dcd.len()) as u8], vec![0u8; 3], dcd].concat();
        let esds = [vec![0u8; 4], esd].concat();
        let m = inspect_bytes(mp4(audio_entry(b"mp4a", 2, 48000, bx(b"esds", &esds)))).unwrap();
        assert_eq!(m.tracks[0].codec, Codec::Aac);
        assert_eq!(m.tracks[0].channel_mask, Some(MASK_5_1));
    }

    #[test]
    fn rejects_unknown_files() {
        assert!(inspect_bytes(b"RIFF....AVI LIST".to_vec()).is_err());
        assert!(inspect(Path::new("/chemin/qui/n/existe/pas.mkv")).is_err());
    }
}
