//! Lecture des pistes audio (et du format HDR de l'image) d'un fichier vidéo (Matroska/MKV/WebM et
//! MP4/MOV), sans dépendance externe. Sert au collecteur MPC, dont
//! l'interface web ne donne que le chemin du fichier.
//!
//! On lit les en-têtes, les étiquettes de statistiques (débit moyen écrit par
//! mkvmerge) et la première trame de chaque piste (débit nominal, extensions
//! DTS-HD), comme MediaInfo : quelques Mo au plus, jamais le flux entier.

use crate::channels::{self, BL, BR, FC, FL, FR, LFE, SL, SR};
use crate::model::{AudioStream, Codec};
use crate::video::{self, Transfer, VideoHdr};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Taille max d'un élément d'en-tête qu'on accepte de lire en mémoire.
const MAX_HEADER: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct MediaAudio {
    /// Pistes audio, la piste « par défaut » du fichier en premier.
    pub tracks: Vec<AudioStream>,
    /// Les mêmes, dans l'ordre du fichier (celui des pistes de VLC).
    pub in_order: Vec<AudioStream>,
    /// Format HDR de la première piste vidéo.
    pub video: VideoHdr,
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
    const CLUSTER_TIMESTAMP: u32 = 0xE7;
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
    const BIT_DEPTH: u32 = 0x6264;
    const TRACK_NUMBER: u32 = 0xD7;
    const TRACK_UID: u32 = 0x73C5;
    const TAGS: u32 = 0x1254_C367;
    const TAG: u32 = 0x7373;
    const TARGETS: u32 = 0x63C0;
    const TAG_TRACK_UID: u32 = 0x63C5;
    const SIMPLE_TAG: u32 = 0x67C8;
    const TAG_NAME: u32 = 0x45A3;
    const TAG_STRING: u32 = 0x4487;
    const SIMPLE_BLOCK: u32 = 0xA3;
    const BLOCK_GROUP: u32 = 0xA0;
    const BLOCK: u32 = 0xA1;
    const CODEC_PRIVATE: u32 = 0x63A2;
    const VIDEO: u32 = 0xE0;
    const COLOUR: u32 = 0x55B0;
    const TRANSFER: u32 = 0x55BA;
    const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
    const BLOCK_ADD_ID_TYPE: u32 = 0x41E7;

    /// Première piste vidéo.
    struct VideoTrack {
        number: u64,
        hdr: VideoHdr,
        frame: Option<video::Frame>,
    }

    fn parse_video(buf: &[u8]) -> Option<VideoTrack> {
        let entry = children(buf)
            .into_iter()
            .filter(|(id, _)| *id == TRACK_ENTRY)
            .map(|(_, e)| children(e))
            .find(|e| e.iter().any(|(id, d)| *id == TRACK_TYPE && uint(d) == 1))?;
        let get = |want: u32| entry.iter().find(|(id, _)| *id == want).map(|(_, d)| *d);
        let mut hdr = VideoHdr::default();
        if let Some(colour) =
            get(VIDEO).and_then(|v| children(v).into_iter().find(|(id, _)| *id == COLOUR))
        {
            for (id, d) in children(colour.1) {
                if id == TRANSFER {
                    hdr.transfer = Transfer::from_code(uint(d));
                }
            }
        }
        // Configuration Dolby Vision : « dvcC » ou « dvvC ».
        hdr.dolby_vision = entry
            .iter()
            .filter(|(id, _)| *id == BLOCK_ADDITION_MAPPING)
            .flat_map(|(_, d)| children(d))
            .any(|(id, d)| {
                let t = (uint(d) as u32).to_be_bytes();
                id == BLOCK_ADD_ID_TYPE && (&t == b"dvcC" || &t == b"dvvC")
            });
        let frame = match string(get(CODEC_ID)?).as_str() {
            "V_MPEGH/ISO/HEVC" => Some(video::hevc_config(
                get(CODEC_PRIVATE).unwrap_or_default(),
                &mut hdr,
            )),
            "V_AV1" => Some(video::Frame::Av1),
            _ => None,
        };
        Some(VideoTrack {
            number: uint(get(TRACK_NUMBER)?),
            hdr,
            frame,
        })
    }

    /// Cherche la première image de la piste vidéo et y lit les annonces HDR.
    fn scan_video(f: &mut (impl Read + Seek), start: u64, t: &mut VideoTrack) {
        let Some(kind) = t.frame else { return };
        let mut pos = start;
        for _ in 0..5_000 {
            if f.seek(SeekFrom::Start(pos)).is_err() {
                return;
            }
            let Some(e) = header(f) else { return };
            match (e.id, e.size) {
                (CLUSTER | BLOCK_GROUP, _) => pos = e.data_start,
                (SIMPLE_BLOCK | BLOCK, Some(size)) => {
                    let Some((num, n, _)) = vint(f, false) else {
                        return;
                    };
                    // Numéro de piste, horodatage (2), drapeaux (1).
                    let skip = n as u64 + 3;
                    if num == t.number && size > skip {
                        video::scan_frame(f, e.data_start + skip, size - skip, kind, &mut t.hdr);
                        return;
                    }
                    pos = e.data_start + size;
                }
                (_, Some(size)) => pos = e.data_start + size,
                (_, None) => return,
            }
        }
    }

    pub struct RawTrack {
        pub stream: AudioStream,
        pub default: bool,
        pub number: u64,
        pub uid: u64,
    }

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
            "A_DTS/EXPRESS" => Codec::DtsHd,
            "A_DTS/LOSSLESS" => Codec::DtsHdMa,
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

    pub fn parse_tracks(buf: &[u8]) -> Vec<RawTrack> {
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
            let mut depth: Option<u32> = None;
            let mut number = 0u64;
            let mut uid = 0u64;
            for (cid, d) in children(entry) {
                match cid {
                    TRACK_NUMBER => number = uint(d),
                    TRACK_UID => uid = uint(d),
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
                                BIT_DEPTH => depth = Some(uint(ad) as u32).filter(|b| *b > 0),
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
            let codec = codec_from_id(&codec);
            // Un format avec perte n'a pas de résolution, même si l'élément est là.
            let lossy = matches!(
                codec,
                Codec::Ac3
                    | Codec::Eac3
                    | Codec::Dts
                    | Codec::DtsCore
                    | Codec::Aac
                    | Codec::Mp3
                    | Codec::Opus
                    | Codec::Vorbis
            );
            out.push(RawTrack {
                stream: AudioStream {
                    name: format!("Piste {}", out.len() + 1),
                    rate_mode: crate::bitstream::mode_of(&codec),
                    codec,
                    // Matroska donne 1 canal par défaut si l'élément manque.
                    channel_mask: mask_for(Some(ch.unwrap_or(1))),
                    sample_rate: out_sr.or(sr).map(|v| v.round() as u32).filter(|v| *v > 0),
                    bitrate_kbps: None,
                    language,
                    bit_depth: depth.filter(|_| !lossy),
                    ..Default::default()
                },
                default,
                number,
                uid,
            });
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
        let mut tags_pos: Option<u64> = None;
        // Second index (en fin de fichier) quand le premier n'a pas tout.
        let mut second_seek: Option<u64> = None;
        let mut tracks: Option<Vec<RawTrack>> = None;
        let mut video: Option<VideoTrack> = None;
        let mut tags_buf: Option<Vec<u8>> = None;
        let mut cluster_pos: Option<u64> = None;
        let mut pos = seg_start;
        for _ in 0..64 {
            if seg_end.is_some_and(|e| pos >= e) {
                break;
            }
            f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            let Some(e) = header(f) else { break };
            match e.id {
                TRACKS => {
                    let buf = read_elem(f, &e)?;
                    video = parse_video(&buf);
                    tracks = Some(parse_tracks(&buf));
                }
                TAGS => tags_buf = read_elem(f, &e).ok(),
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
                        } else if target == TAGS as u64 {
                            tags_pos = at.map(|p| seg_start + p);
                        } else if target == SEEK_HEAD as u64 {
                            second_seek = at.map(|p| seg_start + p);
                        }
                    }
                }
                CLUSTER => {
                    cluster_pos = Some(e.data_start);
                    break;
                }
                _ => {}
            }
            match e.size {
                Some(s) => pos = e.data_start + s,
                None => break,
            }
        }
        // Éléments placés après les données : on suit l'index (SeekHead).
        let mut tracks = match tracks {
            Some(t) => t,
            None => {
                let p = tracks_pos.ok_or("pistes introuvables dans l'en-tête")?;
                let buf = read_at(f, p, TRACKS)?;
                video = parse_video(&buf);
                parse_tracks(&buf)
            }
        };
        if let (None, Some(p)) = (tags_pos, second_seek) {
            if let Ok(buf) = read_at(f, p, SEEK_HEAD) {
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
                    if target == TAGS as u64 {
                        tags_pos = at.map(|p| seg_start + p);
                    }
                }
            }
        }
        if tags_buf.is_none() {
            if let Some(p) = tags_pos {
                tags_buf = read_at(f, p, TAGS).ok();
            }
        }
        if let Some(t) = &tags_buf {
            apply_tags(&mut tracks, t);
        }
        if let Some(c) = cluster_pos {
            scan_frames(f, c, &mut tracks);
            if let Some(v) = video.as_mut() {
                scan_video(f, c, v);
            }
        }
        finish(tracks, video.map(|v| v.hdr).unwrap_or_default())
    }

    fn read_at(f: &mut (impl Read + Seek), at: u64, want: u32) -> Result<Vec<u8>, String> {
        f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        let e = header(f).ok_or("élément illisible")?;
        if e.id != want {
            return Err("index Matroska incohérent".into());
        }
        read_elem(f, &e)
    }

    /// Étiquettes de statistiques de mkvmerge : « BPS » = débit moyen (bit/s).
    fn apply_tags(tracks: &mut [RawTrack], buf: &[u8]) {
        for (id, tag) in children(buf) {
            if id != TAG {
                continue;
            }
            let mut uids = Vec::new();
            let mut bps: Option<u64> = None;
            for (cid, d) in children(tag) {
                match cid {
                    TARGETS => {
                        for (tid, td) in children(d) {
                            if tid == TAG_TRACK_UID {
                                uids.push(uint(td));
                            }
                        }
                    }
                    SIMPLE_TAG => {
                        let mut name = String::new();
                        let mut value = String::new();
                        for (sid, sd) in children(d) {
                            match sid {
                                TAG_NAME => name = string(sd),
                                TAG_STRING => value = string(sd),
                                _ => {}
                            }
                        }
                        if name.eq_ignore_ascii_case("BPS")
                            || name.to_uppercase().starts_with("BPS-")
                        {
                            bps = value.trim().parse().ok();
                        }
                    }
                    _ => {}
                }
            }
            if let Some(b) = bps.filter(|b| *b > 0) {
                for t in tracks.iter_mut().filter(|t| uids.contains(&t.uid)) {
                    if t.stream.bitrate_kbps.is_none() {
                        t.stream.bitrate_kbps = Some(((b as f64) / 1000.0).round() as u32);
                    }
                }
            }
        }
    }

    /// Analyse un bloc (SimpleBlock ou Block) si c'est la première trame
    /// vue de sa piste.
    fn frame_into(tracks: &mut [RawTrack], seen: &mut Vec<u64>, block: &[u8]) {
        let mut c = std::io::Cursor::new(block);
        let Some((num, _, _)) = vint(&mut c, false) else {
            return;
        };
        if seen.contains(&num) {
            return;
        }
        let hdr = c.position() as usize + 3;
        let Some(payload) = block.get(hdr..) else {
            return;
        };
        let Some(t) = tracks.iter_mut().find(|t| t.number == num) else {
            return;
        };
        seen.push(num);
        if let Some(info) = crate::bitstream::analyze(&t.stream.codec, payload) {
            if let Some(c) = info.codec {
                // DTS « simple » dont la trame porte une extension : DTS-HD.
                if t.stream.codec.is_dts() && c.is_dts() {
                    t.stream.codec = c;
                }
            }
            if info.mode.is_some() {
                t.stream.rate_mode = info.mode;
            }
            if info.immersive.is_some() {
                t.stream.immersive = info.immersive;
            }
            // La résolution écrite dans le flux prime sur celle du conteneur.
            if info.bit_depth.is_some() {
                t.stream.bit_depth = info.bit_depth;
            }
            // Débit nominal de la trame (exact pour un flux constant),
            // sinon on garde le débit moyen des statistiques.
            let nominal = info.mode == Some(crate::model::RateMode::Cbr) && info.kbps.is_some();
            if nominal || t.stream.bitrate_kbps.is_none() {
                t.stream.bitrate_kbps = info.kbps.or(t.stream.bitrate_kbps);
            }
        }
    }

    /// Octets et horodatages des blocs vus d'une piste, pour estimer un débit
    /// moyen quand le fichier n'a pas d'étiquette BPS.
    #[derive(Default, Clone)]
    struct Span {
        bytes: u64,
        first: Option<i64>,
        last: i64,
        count: u64,
    }

    impl Span {
        fn ms(&self) -> i64 {
            match self.first {
                Some(f) if self.count > 1 => {
                    let d = self.last - f;
                    d + d / (self.count as i64 - 1)
                }
                _ => 0,
            }
        }
    }

    /// Durée lue avant d'estimer un débit (horodatages en ms, l'échelle
    /// par défaut de Matroska).
    const ESTIMATE_MS: i64 = 10_000;

    fn track_and_ts(block: &[u8]) -> Option<(u64, i16, usize)> {
        let mut c = std::io::Cursor::new(block);
        let (num, _, _) = vint(&mut c, false)?;
        let at = c.position() as usize;
        let ts = i16::from_be_bytes([*block.get(at)?, *block.get(at + 1)?]);
        Some((num, ts, block.len().saturating_sub(at + 3)))
    }

    /// Parcourt les clusters depuis le fichier, en sautant les gros blocs
    /// (images vidéo) sans les lire : une trame par piste audio, puis une
    /// dizaine de secondes pour estimer le débit des pistes qui n'en ont pas.
    fn scan_frames(f: &mut (impl Read + Seek), start: u64, tracks: &mut [RawTrack]) {
        const MAX_BLOCK: u64 = 512 * 1024;
        const MAX_SPAN: u64 = 512 * 1024 * 1024;
        let mut seen: Vec<u64> = Vec::new();
        let mut spans: Vec<Span> = vec![Span::default(); tracks.len()];
        let mut cluster_ts: i64 = 0;
        let mut pos = start;
        let done = |seen: &Vec<u64>, spans: &Vec<Span>, tracks: &[RawTrack]| {
            seen.len() >= tracks.len()
                && tracks
                    .iter()
                    .zip(spans)
                    .all(|(t, s)| t.stream.bitrate_kbps.is_some() || s.ms() >= ESTIMATE_MS)
        };
        for _ in 0..60_000 {
            if done(&seen, &spans, tracks) || pos > start + MAX_SPAN {
                break;
            }
            if f.seek(SeekFrom::Start(pos)).is_err() {
                break;
            }
            let Some(e) = header(f) else { break };
            match (e.id, e.size) {
                // Cluster (taille connue ou non) : on descend dedans.
                (CLUSTER, _) => pos = e.data_start,
                (CLUSTER_TIMESTAMP, Some(size)) if size <= 8 => {
                    let mut d = vec![0u8; size as usize];
                    if f.read_exact(&mut d).is_err() {
                        break;
                    }
                    cluster_ts = uint(&d) as i64;
                    pos = e.data_start + size;
                }
                (SIMPLE_BLOCK | BLOCK_GROUP, Some(size)) => {
                    if size <= MAX_BLOCK {
                        let mut d = vec![0u8; size as usize];
                        if f.read_exact(&mut d).is_err() {
                            break;
                        }
                        let mut blocks: Vec<&[u8]> = Vec::new();
                        if e.id == SIMPLE_BLOCK {
                            blocks.push(&d);
                        } else {
                            for (bid, bd) in children(&d) {
                                if bid == BLOCK {
                                    blocks.push(bd);
                                }
                            }
                        }
                        for bl in blocks {
                            frame_into(tracks, &mut seen, bl);
                            if let Some((num, ts, len)) = track_and_ts(bl) {
                                if let Some(i) = tracks.iter().position(|t| t.number == num) {
                                    let s = &mut spans[i];
                                    let t = cluster_ts + ts as i64;
                                    s.first.get_or_insert(t);
                                    s.last = t;
                                    s.bytes += len as u64;
                                    s.count += 1;
                                }
                            }
                        }
                    }
                    pos = e.data_start + size;
                }
                (_, Some(size)) => pos = e.data_start + size,
                (_, None) => break,
            }
        }
        for (t, s) in tracks.iter_mut().zip(&spans) {
            let ms = s.ms();
            if t.stream.bitrate_kbps.is_none() && ms >= 2_000 {
                // bits par milliseconde = kb/s.
                t.stream.bitrate_kbps = Some((s.bytes * 8 / ms as u64) as u32);
                t.stream.bitrate_estimated = true;
            }
        }
    }

    fn finish(tracks: Vec<RawTrack>, video: VideoHdr) -> Result<MediaAudio, String> {
        if tracks.is_empty() {
            return Err("aucune piste audio".into());
        }
        let in_order: Vec<AudioStream> = tracks.iter().map(|t| t.stream.clone()).collect();
        // Piste par défaut en premier (tri stable).
        let mut sorted: Vec<(AudioStream, bool)> =
            tracks.into_iter().map(|t| (t.stream, t.default)).collect();
        sorted.sort_by_key(|(_, d)| !*d);
        Ok(MediaAudio {
            tracks: sorted.into_iter().map(|(a, _)| a).collect(),
            in_order,
            video,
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
            // Débit nominal donné par la configuration Dolby (dac3 / dec3).
            let mut kbps: Option<u32> = None;
            if code == "ac-3" {
                kbps = child(ext, b"dac3").filter(|d| d.len() >= 3).and_then(|d| {
                    let brc = (((d[1] & 3) << 3) | (d[2] >> 5)) as usize;
                    crate::bitstream::AC3_KBPS.get(brc).copied()
                });
            } else if code == "ec-3" {
                kbps = child(ext, b"dec3")
                    .filter(|d| d.len() >= 2)
                    .map(|d| ((d[0] as u32) << 5) | (d[1] as u32 >> 3))
                    .filter(|k| *k > 0);
            }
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
                "dtsh" | "dtsx" => (Codec::DtsHd, None),
                "dtsl" => (Codec::DtsHdMa, None),
                "mlpa" => (Codec::TrueHd, None),
                "flac" => (Codec::Flac, None),
                "opus" => (Codec::Opus, None),
                "alac" => (Codec::Alac, None),
                ".mp3" => (Codec::Mp3, None),
                "lpcm" | "sowt" | "twos" | "ipcm" | "fpcm" | "in24" | "fl32" => (Codec::Pcm, None),
                other => (Codec::Unknown(other.to_string()), None),
            };
            // Atmos sur DD+ : drapeau après la description des sous-flux de dec3.
            let immersive = if code == "ec-3" {
                child(ext, b"dec3").and_then(|d| {
                    let n = (d.get(1)? & 7) as usize + 1;
                    // 24 bits par sous-flux, 32 s'il a des sous-flux dépendants.
                    let mut at = 2;
                    for _ in 0..n {
                        let num_dep = (d.get(at + 2)? >> 1) & 0xF;
                        at += if num_dep > 0 { 4 } else { 3 };
                    }
                    let flag = d.get(at)? & 1;
                    (flag == 1).then_some(crate::model::Immersive::Atmos)
                })
            } else {
                None
            };
            out.push(AudioStream {
                name: format!("Piste {}", out.len() + 1),
                immersive,
                rate_mode: crate::bitstream::mode_of(&codec),
                codec,
                channel_mask: mask.or_else(|| mask_for(Some(channelcount))),
                sample_rate: (rate > 0).then_some(rate),
                bitrate_kbps: kbps,
                language: None,
                ..Default::default()
            });
        }
        out
    }

    /// Format HDR de la première piste vidéo.
    fn video_hdr(f: &mut (impl Read + Seek), moov: &[u8]) -> VideoHdr {
        let mut hdr = VideoHdr::default();
        let stbl = boxes(moov)
            .into_iter()
            .filter(|(k, _)| k == b"trak")
            .filter_map(|(_, t)| child(t, b"mdia"))
            .find(|m| child(m, b"hdlr").and_then(|h| h.get(8..12)) == Some(b"vide"))
            .and_then(|m| child(m, b"minf"))
            .and_then(|m| child(m, b"stbl"));
        let Some(stbl) = stbl else { return hdr };
        let Some((code, entry)) = child(stbl, b"stsd")
            .and_then(|s| s.get(8..))
            .and_then(|e| boxes(e).into_iter().next())
        else {
            return hdr;
        };
        let mut frame = None;
        // 78 octets fixes (taille de l'image…), puis les boîtes.
        for (k, d) in entry.get(78..).map(boxes).unwrap_or_default() {
            match &k {
                b"colr" if d.starts_with(b"nclx") && d.len() >= 8 => {
                    let t = u16::from_be_bytes([d[6], d[7]]);
                    hdr.transfer = Transfer::from_code(t as u64).or(hdr.transfer);
                }
                b"dvcC" | b"dvvC" => hdr.dolby_vision = true,
                b"hvcC" => frame = Some(video::hevc_config(d, &mut hdr)),
                b"av1C" => frame = Some(video::Frame::Av1),
                _ => {}
            }
        }
        hdr.dolby_vision |= matches!(&code, b"dvh1" | b"dvhe" | b"dav1");
        if let (Some(kind), Some((at, len))) = (frame, first_sample(stbl)) {
            video::scan_frame(f, at, len, kind, &mut hdr);
        }
        hdr
    }

    /// Place et taille de la première image dans le fichier.
    fn first_sample(stbl: &[u8]) -> Option<(u64, u64)> {
        let u32_at = |b: &[u8], i: usize| -> Option<u64> {
            Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as u64)
        };
        let stsz = child(stbl, b"stsz")?;
        // Taille commune à toutes les images, ou 0 et une liste.
        let len = match u32_at(stsz, 4)? {
            0 => u32_at(stsz, 12)?,
            n => n,
        };
        let at = match child(stbl, b"stco") {
            Some(d) => u32_at(d, 8)?,
            None => {
                let d = child(stbl, b"co64")?;
                (u32_at(d, 8)? << 32) | u32_at(d, 12)?
            }
        };
        Some((at, len))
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
                return Ok(MediaAudio {
                    in_order: tracks.clone(),
                    tracks,
                    video: video_hdr(f, &buf),
                });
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
        assert_eq!(m.tracks[0].codec, Codec::DtsHdMa);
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
    fn mkv_bitrate_from_frame_and_tags() {
        // Piste 1 : E-AC3 5.1 avec une trame à 640 kb/s dans le premier cluster.
        // Piste 2 : TrueHD, débit moyen 3 500 kb/s donné par l'étiquette BPS.
        let t1 = el(
            0xAE,
            &[
                u(0xD7, 1),
                u(0x73C5, 11),
                u(0x83, 2),
                el(0x86, b"A_EAC3"),
                el(
                    0xE1,
                    &[el(0xB5, &48000f64.to_be_bytes()), u(0x9F, 6)].concat(),
                ),
            ]
            .concat(),
        );
        let t2 = el(
            0xAE,
            &[
                u(0xD7, 2),
                u(0x73C5, 22),
                u(0x83, 2),
                el(0x86, b"A_TRUEHD"),
                el(
                    0xE1,
                    &[el(0xB5, &48000f64.to_be_bytes()), u(0x9F, 8), u(0x6264, 24)].concat(),
                ),
            ]
            .concat(),
        );
        let tags = el(
            0x1254C367,
            &el(
                0x7373,
                &[
                    el(0x63C0, &u(0x63C5, 22)),
                    el(
                        0x67C8,
                        &[el(0x45A3, b"BPS"), el(0x4487, b"3500000")].concat(),
                    ),
                ]
                .concat(),
            ),
        );
        let mut frame = vec![0u8; 2560];
        frame[0] = 0x0B;
        frame[1] = 0x77;
        frame[2] = (1279u16 >> 8) as u8;
        frame[3] = 1279u16 as u8;
        frame[4] = 0x30;
        frame[5] = 16 << 3;
        let block = [vec![0x81, 0, 0, 0x80], frame].concat();
        let cluster = el(0x1F43B675, &[u(0xE7, 0), el(0xA3, &block)].concat());
        let ebml = el(0x1A45DFA3, &el(0x4282, b"matroska"));
        let body = [el(0x1654AE6B, &[t1, t2].concat()), tags, cluster].concat();
        let m = inspect_bytes([ebml, el(0x18538067, &body)].concat()).unwrap();
        let a = &m.in_order[0];
        assert_eq!(a.codec, Codec::Eac3);
        assert_eq!(a.bitrate_kbps, Some(640));
        assert_eq!(a.rate_mode, Some(crate::model::RateMode::Cbr));
        assert_eq!(a.bit_depth, None);
        let b = &m.in_order[1];
        assert_eq!(b.bitrate_kbps, Some(3500));
        assert_eq!(b.rate_mode, Some(crate::model::RateMode::Vbr));
        assert_eq!(b.bit_depth, Some(24));
    }

    #[test]
    fn mkv_codec_ids() {
        assert_eq!(mkv::codec_from_id("A_TRUEHD"), Codec::TrueHd);
        assert_eq!(mkv::codec_from_id("A_AAC/MPEG4/LC"), Codec::Aac);
        assert_eq!(mkv::codec_from_id("A_PCM/INT/LIT"), Codec::Pcm);
        assert_eq!(mkv::codec_from_id("A_DTS"), Codec::Dts);
    }

    fn video_track(codec: &str, extra: &[Vec<u8>]) -> Vec<u8> {
        let entry = [
            u(0xD7, 2),
            u(0x83, 1),
            el(0x86, codec.as_bytes()),
            extra.concat(),
        ]
        .concat();
        el(0xAE, &entry)
    }

    fn mkv_video(video: Vec<u8>, frame: &[u8]) -> VideoHdr {
        // L'image arrive après un bloc audio, dans un BlockGroup.
        let audio_block = el(0xA3, &[0x81, 0, 0, 0x80, 1, 2, 3]);
        let block = [&[0x82, 0, 0, 0x80], frame].concat();
        let cluster = el(
            0x1F43B675,
            &[u(0xE7, 0), audio_block, el(0xA0, &el(0xA1, &block))].concat(),
        );
        let tracks = el(
            0x1654AE6B,
            &[video, track("A_AC3", 2, 48000.0, "eng", true)].concat(),
        );
        let ebml = el(0x1A45DFA3, &el(0x4282, b"matroska"));
        let file = [ebml, el(0x18538067, &[tracks, cluster].concat())].concat();
        let m = inspect_bytes(file).unwrap();
        assert_eq!(m.tracks.len(), 1);
        m.video
    }

    #[test]
    fn mkv_hdr_formats() {
        use crate::video::tests::{dv_rpu, hdr10plus_sei};
        const HEVC: &str = "V_MPEGH/ISO/HEVC";
        let colour = |t: u64| el(0xE0, &el(0x55B0, &u(0x55BA, t)));
        let dv = el(0x41E4, &el(0x41E7, b"dvvC"));
        assert!(mkv_video(video_track(HEVC, &[colour(1)]), &[])
            .labels()
            .is_empty());
        let v = |extra: &[Vec<u8>], f: &[u8]| mkv_video(video_track(HEVC, extra), f).labels();
        assert_eq!(v(&[colour(16)], &[]), ["HDR10"]);
        assert_eq!(v(&[colour(18)], &[]), ["HLG"]);
        assert_eq!(v(&[colour(16), dv], &[]), ["Dolby Vision"]);
        assert_eq!(v(&[colour(16)], &hdr10plus_sei()), ["HDR10+"]);
        // Dolby Vision sans configuration dans le conteneur.
        assert_eq!(
            v(&[], &[hdr10plus_sei(), dv_rpu()].concat()),
            ["HDR10+", "Dolby Vision"]
        );
    }

    #[test]
    fn mp4_hdr_formats() {
        use crate::video::tests::hdr10plus_sei;
        let trak = |handler: &[u8; 4], stbl: Vec<u8>| {
            let hdlr = [&[0u8; 8][..], handler, &[0u8; 12]].concat();
            let minf = bx(b"minf", &bx(b"stbl", &stbl));
            bx(b"trak", &bx(b"mdia", &[bx(b"hdlr", &hdlr), minf].concat()))
        };
        let stsd = |e: Vec<u8>| bx(b"stsd", &[vec![0, 0, 0, 0, 0, 0, 0, 1], e].concat());
        let run = |code: &[u8; 4], ext: Vec<u8>| {
            let sample = hdr10plus_sei();
            let ftyp = bx(b"ftyp", b"isom\0\0\0\0");
            let at = (ftyp.len() + 8) as u32;
            let video = [
                stsd(bx(code, &[vec![0u8; 78], ext].concat())),
                bx(
                    b"stsz",
                    &[[0u32, 0, 1, sample.len() as u32]
                        .map(u32::to_be_bytes)
                        .concat()]
                    .concat(),
                ),
                bx(b"stco", &[0u32, 1, at].map(u32::to_be_bytes).concat()),
            ]
            .concat();
            let moov = bx(
                b"moov",
                &[
                    trak(b"vide", video),
                    trak(b"soun", stsd(audio_entry(b"ac-3", 2, 48000, Vec::new()))),
                ]
                .concat(),
            );
            let m = inspect_bytes([ftyp, bx(b"mdat", &sample), moov].concat()).unwrap();
            m.video.labels()
        };
        let colr = bx(b"colr", &[&b"nclx"[..], &[0, 9, 0, 16, 0, 9, 0]].concat());
        let hvcc = bx(b"hvcC", &[&[0u8; 21][..], &[3, 0]].concat());
        assert_eq!(run(b"hvc1", colr.clone()), ["HDR10"]);
        assert_eq!(run(b"hvc1", [colr.clone(), hvcc].concat()), ["HDR10+"]);
        assert_eq!(run(b"dvh1", Vec::new()), ["Dolby Vision"]);
        assert_eq!(
            run(b"hvc1", [colr, bx(b"dvcC", &[1; 24])].concat()),
            ["Dolby Vision"]
        );
        assert!(run(b"avc1", Vec::new()).is_empty());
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
        assert_eq!(m.tracks[0].immersive, None);
        // Même piste avec flag_ec3_extension_type_a : Atmos.
        let atmos = [&dec3[..], &[0x01, 0x10]].concat();
        let m = inspect_bytes(mp4(audio_entry(b"ec-3", 2, 48000, bx(b"dec3", &atmos)))).unwrap();
        assert_eq!(m.tracks[0].immersive, Some(crate::model::Immersive::Atmos));
        assert_eq!(
            crate::model::format_name(&m.tracks[0].codec, m.tracks[0].immersive),
            "Dolby Digital Plus (E-AC3) + Atmos"
        );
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
