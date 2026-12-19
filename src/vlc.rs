//! Collecteur VLC : interface web Lua, `GET /requests/status.json`.
//!
//! Pièges connus :
//! * depuis 2020, VLC refuse de démarrer son interface HTTP sans mot de passe ;
//! * les clés de `information.category` sont traduites (« Stream 1 » /
//!   « Flux 1 », « Channels » / « Canaux »…). Le parseur ne s'appuie donc pas
//!   sur les noms de clés mais sur la forme des valeurs : code FourCC entre
//!   parenthèses, « 48000 Hz », « 3F2R/LFE »…

use crate::channels::{self, BL, BR, FC, FL, FLC, FR, FRC, LFE, SL, SR};
use crate::model::{AudioStream, Codec, PlayState, PlayerStatus};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum VlcError {
    /// Rien n'écoute sur le port : interface web désactivée.
    NotListening,
    /// 401 : mot de passe absent ou faux.
    Unauthorized,
    Timeout,
    BadResponse(String),
    /// Mot de passe vide dans la config : VLC n'acceptera jamais.
    NoPassword,
}

impl VlcError {
    pub fn hint(&self) -> &'static str {
        match self {
            VlcError::NoPassword | VlcError::Unauthorized => {
                "Renseigne [vlc] password dans Paramètres."
            }
            VlcError::NotListening => "Active l'interface « Web » dans les préférences de VLC.",
            _ => "",
        }
    }

    pub fn message(&self) -> String {
        match self {
            VlcError::NotListening => "VLC lancé, interface web inactive".into(),
            VlcError::Unauthorized => "VLC refuse le mot de passe".into(),
            VlcError::Timeout => "VLC ne répond pas à temps".into(),
            VlcError::BadResponse(e) => format!("réponse VLC illisible ({e})"),
            VlcError::NoPassword => "mot de passe VLC à renseigner".into(),
        }
    }
}

/// Interroge VLC. Bloquant, mais borné par `timeout` : à appeler depuis le
/// thread de collecte, jamais depuis le thread de l'interface.
pub fn fetch(base_url: &str, password: &str, timeout: Duration) -> Result<PlayerStatus, VlcError> {
    if password.is_empty() {
        return Err(VlcError::NoPassword);
    }
    let url = format!("{}/requests/status.json", base_url.trim_end_matches('/'));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into();
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!(":{password}"));
    let mut resp = agent
        .get(&url)
        .header("Authorization", &format!("Basic {auth}"))
        .call()
        .map_err(|e| match e {
            ureq::Error::Timeout(_) => VlcError::Timeout,
            ureq::Error::Io(ref io) if io.kind() == std::io::ErrorKind::TimedOut => {
                VlcError::Timeout
            }
            ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => {
                VlcError::NotListening
            }
            other => VlcError::BadResponse(other.to_string()),
        })?;
    match resp.status().as_u16() {
        200 => {}
        401 | 403 => return Err(VlcError::Unauthorized),
        s => return Err(VlcError::BadResponse(format!("HTTP {s}"))),
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| VlcError::BadResponse(e.to_string()))?;
    parse_status(&body).map_err(VlcError::BadResponse)
}

pub fn parse_status(json: &str) -> Result<PlayerStatus, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let state = match v.get("state").and_then(Value::as_str).unwrap_or("stopped") {
        "playing" => PlayState::Playing,
        "paused" => PlayState::Paused,
        _ => PlayState::Stopped,
    };

    let categories = v
        .get("information")
        .and_then(|i| i.get("category"))
        .and_then(Value::as_object);
    let title = categories
        .and_then(|c| c.get("meta"))
        .and_then(|m| m.get("title").or_else(|| m.get("filename")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut audio = Vec::new();
    if let Some(cats) = categories {
        // Trie par numéro de flux pour un ordre stable (« Stream 10 » après « Stream 2 »).
        let mut entries: Vec<(&String, &Value)> =
            cats.iter().filter(|(k, _)| k.as_str() != "meta").collect();
        entries.sort_by_key(|(k, _)| trailing_number(k).unwrap_or(u32::MAX));
        for (name, fields) in entries {
            let Some(obj) = fields.as_object() else {
                continue;
            };
            let fields: Vec<(&str, &str)> = obj
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.as_str(), v)))
                .collect();
            if let Some(stream) = parse_stream(name, &fields) {
                audio.push(stream);
            }
        }
    }
    let track_note = (audio.len() > 1).then(|| {
        format!(
            "{} pistes audio, la 1re est affichée (VLC ne dit pas laquelle est active)",
            audio.len()
        )
    });
    Ok(PlayerStatus {
        player: "VLC".into(),
        exe_prefix: "vlc".into(),
        via: "HTTP".into(),
        state,
        title,
        audio,
        track_note,
        active: None,
        file: None,
    })
}

fn trailing_number(s: &str) -> Option<u32> {
    let digits: String = s.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    digits.chars().rev().collect::<String>().parse().ok()
}

/// Clé « décodée » (« Decoded format », « Format décodé », « Dekodiertes
/// Format »…) : ce que le décodeur de VLC produit, pas la source.
fn is_decoded_key(k: &str) -> bool {
    let k = k.to_lowercase();
    k.contains("decod") || k.contains("décod") || k.contains("dekod") || k.contains("descod")
}

/// Reconnaît un flux audio à partir de ses valeurs (les clés sont traduites ;
/// on ne s'en sert que pour écarter les champs « décodés »).
fn parse_stream(name: &str, fields: &[(&str, &str)]) -> Option<AudioStream> {
    let mut codec: Option<Codec> = None;
    let mut is_audio_type = false;
    let mut is_other_type = false;
    let mut sample_rate = None;
    let mut channel_mask = None;
    let mut bitrate = None;
    let mut language = None;
    let mut bit_depth = None;
    let mut decoded_mask = None;
    let mut decoded_rate = None;

    for (key, raw) in fields {
        let v = raw.trim();
        let lower = v.to_lowercase();
        if is_decoded_key(key) {
            // VLC 3 ajoute « Format décodé : Float 32 LE (f32l) », « Canaux
            // décodés », « Fréquence décodée » : jamais le codec d'origine.
            if let Some(m) = parse_vlc_channels(v) {
                decoded_mask = Some(m);
            } else if let Some(hz) = parse_hz(v) {
                decoded_rate = Some(hz);
            }
            continue;
        }
        // Champ « Type » : « Audio » dans presque toutes les langues.
        if lower == "audio" {
            is_audio_type = true;
            continue;
        }
        if matches!(
            lower.as_str(),
            "video" | "vidéo" | "vídeo" | "subtitle" | "sous-titres" | "subtitles" | "untertitel"
        ) {
            is_other_type = true;
            continue;
        }
        if let Some(fourcc) = fourcc_in(v) {
            let c = Codec::from_vlc_fourcc(&fourcc);
            if c.is_audio() {
                // Un format compressé l'emporte toujours sur du PCM.
                let keep = matches!(&codec, Some(prev) if *prev != Codec::Pcm && c == Codec::Pcm);
                if !keep {
                    codec = Some(c);
                }
            } else if codec.is_none() {
                is_other_type = true;
            }
            continue;
        }
        if let Some(hz) = parse_hz(v) {
            sample_rate = Some(hz);
            continue;
        }
        if let Some(kb) = parse_kbps(v) {
            bitrate = Some(kb);
            continue;
        }
        if let Some(mask) = parse_vlc_channels(v) {
            channel_mask = Some(mask);
            continue;
        }
        // « Bits par échantillon : 24 » (PCM, FLAC, TrueHD…).
        if key.to_lowercase().contains("bit") {
            if let Ok(b) = v.parse::<u32>() {
                if (8..=64).contains(&b) {
                    bit_depth = Some(b);
                }
                continue;
            }
        }
        if looks_like_language(v) && language.is_none() {
            language = Some(v.to_string());
        }
    }

    // Un « Type » explicite (sous-titres, vidéo) l'emporte : un codec de
    // sous-titres inconnu (« bdpg ») ne doit pas passer pour de l'audio.
    let audio = (codec.is_some() || is_audio_type || sample_rate.is_some())
        && !(is_other_type && (codec.is_none() || !is_audio_type));
    if !audio {
        return None;
    }
    // VLC 3 n'écrit souvent que les canaux décodés (le démuxeur MKV ne
    // remplit pas ceux de la source) : à défaut, ce sont les meilleurs.
    let channel_mask = channel_mask.or(decoded_mask);
    Some(AudioStream {
        name: name.to_string(),
        codec: codec.unwrap_or(Codec::Unknown(String::new())),
        channel_mask,
        sample_rate,
        bitrate_kbps: bitrate.filter(|b| *b > 0),
        language,
        bit_depth,
        decoded_mask: decoded_mask.filter(|m| Some(*m) != channel_mask),
        decoded_rate: decoded_rate.filter(|r| Some(*r) != sample_rate),
        ..Default::default()
    })
}

/// Dernier code entre parenthèses, de 4 caractères (« (a52 ) », « (eac3) »).
fn fourcc_in(v: &str) -> Option<String> {
    let close = v.rfind(')')?;
    let open = v[..close].rfind('(')?;
    let inner = &v[open + 1..close];
    if inner.chars().count() == 4
        && inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_')
    {
        Some(inner.trim().to_lowercase())
    } else {
        None
    }
}

fn parse_hz(v: &str) -> Option<u32> {
    let n = v.strip_suffix("Hz")?.trim();
    let n: String = n
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{a0}' && *c != '\u{202f}')
        .collect();
    let hz: u32 = n.parse().ok()?;
    (4000..=768_000).contains(&hz).then_some(hz)
}

fn parse_kbps(v: &str) -> Option<u32> {
    let lower = v.to_lowercase();
    let n = lower
        .strip_suffix("kb/s")
        .or_else(|| lower.strip_suffix("kbit/s"))?
        .trim()
        .to_string();
    n.parse().ok()
}

/// Canaux au format VLC : « Mono », « Stereo », « 3F2R/LFE », « 3F2M2R/LFE »…
pub fn parse_vlc_channels(v: &str) -> Option<u32> {
    let lower = v.trim().to_lowercase();
    match lower.as_str() {
        "mono" => return Some(channels::MASK_MONO),
        "stereo" | "stéréo" | "estéreo" | "estereo" | "stereofonico" | "stereofonia"
        | "dual-mono" | "dual mono" | "dolby surround" => return Some(channels::MASK_STEREO),
        _ => {}
    }
    // Forme xF[yM][zR][/LFE]
    let up = v.trim().to_uppercase();
    let (body, lfe) = match up.strip_suffix("/LFE") {
        Some(b) => (b, true),
        None => (up.as_str(), false),
    };
    let bytes = body.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }
    let (mut f, mut m, mut r) = (0u8, 0u8, 0u8);
    let mut i = 0;
    let mut seen_f = false;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() || i + 1 >= bytes.len() {
            return None;
        }
        let n = bytes[i] - b'0';
        match bytes[i + 1] {
            b'F' => {
                f = n;
                seen_f = true;
            }
            b'M' => m = n,
            b'R' => r = n,
            _ => return None,
        }
        i += 2;
    }
    if !seen_f {
        return None;
    }
    let mut mask = match f {
        1 => FC,
        2 => FL | FR,
        3 => FL | FR | FC,
        4 => FL | FR | FLC | FRC,
        5 => FL | FR | FC | FLC | FRC,
        _ => return None,
    };
    // M = canaux « milieu » (côtés) ; R = arrière.
    match (m, r) {
        (0, 0) => {}
        (0, 1) => mask |= channels::BC,
        // Sans canaux « milieu », VLC appelle « R » la paire surround du 5.1.
        (0, 2) => mask |= SL | SR,
        (0, 3) => mask |= SL | SR | channels::BC,
        (2, 0) => mask |= SL | SR,
        (2, 1) => mask |= SL | SR | channels::BC,
        (2, 2) => mask |= SL | SR | BL | BR,
        _ => return None,
    }
    if lfe {
        mask |= LFE;
    }
    Some(mask)
}

fn looks_like_language(v: &str) -> bool {
    let n = v.chars().count();
    (2..=24).contains(&n)
        && v.chars().all(|c| c.is_alphabetic() || c == ' ' || c == '-')
        && v.chars().next().is_some_and(char::is_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{Layout, MASK_5_1, MASK_7_1, MASK_STEREO};

    const STATUS_EN: &str = r#"{
      "state": "playing", "volume": 256,
      "information": { "category": {
        "meta": { "filename": "film.mkv", "title": "Mon film" },
        "Stream 0": { "Type": "Video", "Codec": "H264 - MPEG-4 AVC (part 10) (h264)", "Video resolution": "1920x1080" },
        "Stream 1": { "Type": "Audio", "Codec": "A52 Audio (aka AC3) (a52 )", "Channels": "3F2R/LFE",
                      "Sample rate": "48000 Hz", "Bitrate": "448 kb/s", "Language": "French" },
        "Stream 2": { "Type": "Subtitle", "Codec": "Text subtitles with various tags (subt)", "Language": "French" }
      } }
    }"#;

    const STATUS_FR: &str = r#"{
      "state": "playing",
      "information": { "category": {
        "meta": { "filename": "concert.mkv" },
        "Flux 0": { "Type": "Vidéo", "Codec": "H264 - MPEG-4 AVC (part 10) (avc1)" },
        "Flux 1": { "Type": "Audio", "Codec": "DTS Audio (dts )", "Canaux": "3F2M2R/LFE",
                    "Taux d'échantillonnage": "48000 Hz", "Bits par échantillon": "32", "Langue": "Anglais" },
        "Flux 2": { "Type": "Audio", "Codec": "A52 Audio (aka AC3) (a52 )", "Canaux": "Stéréo",
                    "Taux d'échantillonnage": "48000 Hz", "Langue": "Français" }
      } }
    }"#;

    #[test]
    fn subtitles_are_not_audio() {
        let pgs = [
            ("Type", "Sous-titres"),
            ("Codec", "Sous-titres PGS (bdpg)"),
            ("Langue", "Français"),
        ];
        assert!(parse_stream("Flux 3", &pgs).is_none());
        // Seuls les canaux décodés sont connus : ils servent de canaux source.
        let a = parse_stream(
            "Flux 1",
            &[
                ("Type", "Audio"),
                ("Codec", "TrueHD Audio (mlp )"),
                ("Canaux décodés", "3F2M2R/LFE"),
            ],
        )
        .unwrap();
        assert_eq!(a.channel_mask, Some(channels::MASK_7_1));
        assert_eq!(a.decoded_mask, None);
    }

    #[test]
    fn parses_english_status() {
        let s = parse_status(STATUS_EN).unwrap();
        assert_eq!(s.state, PlayState::Playing);
        assert_eq!(s.title.as_deref(), Some("Mon film"));
        assert_eq!(s.audio.len(), 1);
        let a = &s.audio[0];
        assert_eq!(a.codec, Codec::Ac3);
        assert_eq!(a.channel_mask, Some(MASK_5_1));
        assert_eq!(a.sample_rate, Some(48000));
        assert_eq!(a.bitrate_kbps, Some(448));
        assert_eq!(a.language.as_deref(), Some("French"));
    }

    #[test]
    fn parses_french_status_by_value_shape() {
        let s = parse_status(STATUS_FR).unwrap();
        assert_eq!(s.audio.len(), 2);
        assert_eq!(s.audio[0].codec, Codec::Dts);
        assert_eq!(s.audio[0].channel_mask, Some(MASK_7_1));
        assert_eq!(
            Layout::from_mask(s.audio[0].channel_mask.unwrap()).label(),
            "7.1"
        );
        assert_eq!(s.audio[1].channel_mask, Some(MASK_STEREO));
        assert_eq!(s.main_audio().unwrap().name, "Flux 1");
    }

    #[test]
    fn stopped_and_empty() {
        let s = parse_status(r#"{"state":"stopped","information":null}"#).unwrap();
        assert_eq!(s.state, PlayState::Stopped);
        assert!(s.audio.is_empty());
        assert!(parse_status("<html>").is_err());
    }

    #[test]
    fn channel_strings() {
        assert_eq!(parse_vlc_channels("Mono"), Some(channels::MASK_MONO));
        assert_eq!(parse_vlc_channels("2F2R"), Some(FL | FR | SL | SR));
        assert_eq!(parse_vlc_channels("3F2R/LFE"), Some(MASK_5_1));
        assert_eq!(parse_vlc_channels("3F2M2R/LFE"), Some(MASK_7_1));
        assert_eq!(parse_vlc_channels("3F"), Some(FL | FR | FC));
        assert_eq!(parse_vlc_channels("French"), None);
        assert_eq!(parse_vlc_channels("32"), None);
    }

    #[test]
    fn fourcc_extraction() {
        assert_eq!(
            fourcc_in("A52 Audio (aka AC3) (a52 )").as_deref(),
            Some("a52")
        );
        assert_eq!(fourcc_in("E-AC3 Audio (eac3)").as_deref(), Some("eac3"));
        assert_eq!(fourcc_in("no code here"), None);
    }

    #[test]
    fn hz_with_spaces() {
        assert_eq!(parse_hz("44100 Hz"), Some(44100));
        assert_eq!(parse_hz("48\u{a0}000 Hz"), Some(48000));
        assert_eq!(parse_hz("12 Hz"), None);
    }

    #[test]
    fn no_password_short_circuits() {
        assert_eq!(
            fetch("http://127.0.0.1:1", "", Duration::from_millis(50)),
            Err(VlcError::NoPassword)
        );
    }

    #[test]
    fn closed_port_is_not_listening() {
        // Port 9 (discard) n'écoute presque jamais en local.
        let r = fetch("http://127.0.0.1:9", "x", Duration::from_millis(300));
        assert!(
            matches!(r, Err(VlcError::NotListening) | Err(VlcError::Timeout)),
            "{r:?}"
        );
    }

    #[test]
    fn decoded_format_is_not_the_codec() {
        // VLC 3 en français, piste E-AC3 décodée en float par VLC (capture de Pierre).
        let json = r#"{"state":"playing","information":{"category":{
          "Flux 1":{"Type":"Audio","Codec":"Dolby Digital Plus (E-AC3) (eac3)",
            "Langue":"Anglais","Canaux":"3F2R/LFE","Débit d'échantillonnage":"48000 Hz",
            "Format décodé":"Float 32 LE (f32l)","Canaux décodés":"Stéréo"}}}}"#;
        let s = parse_status(json).unwrap();
        let a = &s.audio[0];
        assert_eq!(a.codec, Codec::Eac3);
        assert_eq!(a.channel_mask, Some(channels::MASK_5_1));
        assert_eq!(a.decoded_mask, Some(channels::MASK_STEREO));
        assert_eq!(a.sample_rate, Some(48000));
    }
}
