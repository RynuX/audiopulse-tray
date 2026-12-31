//! Module VLC : un petit script Lua (interface « luaintf ») que VLC fait
//! tourner et qui écrit la piste audio réellement choisie dans un fichier
//! local. Remplace l'interface web : pas de port ouvert, pas de mot de passe.
//!
//! * `assets/audiopulse.lua` est copié dans `%APPDATA%\vlc\lua\intf\` ;
//! * `vlcrc` reçoit `extraintf=…:luaintf` et `lua-intf=audiopulse` ;
//! * le script écrit `%APPDATA%\AudioPulseTray\vlc-now.json` toutes les ~2 s.

use crate::model::{PlayState, PlayerStatus};
use crate::vlc;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const SCRIPT: &str = include_str!("../assets/audiopulse.lua");
const INTF_NAME: &str = "audiopulse";
/// Au-delà, le fichier est considéré comme abandonné (VLC fermé brutalement,
/// module retiré).
pub const STALE_AFTER: Duration = Duration::from_secs(8);

fn appdata() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

pub fn now_file() -> Option<PathBuf> {
    appdata().map(|a| a.join("AudioPulseTray").join("vlc-now.json"))
}

fn script_path() -> Option<PathBuf> {
    appdata().map(|a| {
        a.join("vlc")
            .join("lua")
            .join("intf")
            .join(format!("{INTF_NAME}.lua"))
    })
}

fn vlcrc_path() -> Option<PathBuf> {
    appdata().map(|a| a.join("vlc").join("vlcrc"))
}

/// Lit l'état écrit par le module, s'il est récent.
pub fn read_now() -> Option<Result<PlayerStatus, String>> {
    let path = now_file()?;
    let meta = std::fs::metadata(&path).ok()?;
    let age = meta
        .modified()
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .unwrap_or_default();
    if age > STALE_AFTER {
        return None;
    }
    let body = std::fs::read_to_string(&path).ok()?;
    Some(parse_now(&body))
}

/// Transforme le fichier du module en état de lecteur, avec la piste choisie.
pub fn parse_now(json: &str) -> Result<PlayerStatus, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return Err(format!("erreur du script : {e}"));
    }
    let mut st = vlc::parse_status(json)?;
    st.via = "module VLC".into();
    st.track_note = None;
    if st.state == PlayState::Stopped {
        st.audio.clear();
        return Ok(st);
    }
    let index = v
        .get("selected_index")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let es = v.get("audio_es").and_then(Value::as_i64).unwrap_or(0);
    let label = v
        .get("selected_label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let labels: Vec<String> = v
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| x.as_str().unwrap_or("").trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    st.file = v.get("uri").and_then(Value::as_str).and_then(uri_to_path);
    let total = st.audio.len();
    // Noms donnés par VLC (« Surround 7.1 - [Anglais] ») quand ils
    // correspondent un pour un aux pistes lues dans les infos du média.
    if labels.len() == total {
        for (a, l) in st.audio.iter_mut().zip(&labels) {
            if !l.is_empty() {
                a.name = l.clone();
            }
        }
    }
    if es < 0 {
        st.active = None;
        st.track_note = Some("Piste audio désactivée dans VLC".into());
        st.audio.clear();
        return Ok(st);
    }
    if index >= 0 && (index as usize) < total {
        let i = index as usize;
        if st.audio[i].language.is_none() && !label.is_empty() {
            st.audio[i].language = Some(label.clone());
        }
        st.active = Some(i);
        if total > 1 {
            st.track_note = Some(format!("piste {} sur {total} choisie dans VLC", i + 1));
        }
    } else if total > 1 {
        st.track_note = Some(format!(
            "{total} pistes audio, piste active non reconnue : la 1re est affichée"
        ));
    }
    Ok(st)
}

/// « file:///C:/Films/Le%20film.mkv » → « C:/Films/Le film.mkv » ;
/// « file://nas/films/x.mkv » → « \\nas/films/x.mkv ». Autres schémas : `None`.
pub fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let raw = match rest.strip_prefix('/') {
        Some(local) => local.to_string(),
        None => format!("\\\\{rest}"),
    };
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&raw[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok().filter(|p| !p.is_empty())
}

/// Complète les pistes données par VLC avec celles lues dans le fichier
/// (débit, mode, résolution, DTS-HD) : même ordre que le fichier.
pub fn enrich(st: &mut PlayerStatus, file: &crate::media::MediaAudio) {
    st.video = file.video;
    let mut used = vec![false; file.in_order.len()];
    let same_order = file.in_order.len() == st.audio.len();
    for (i, a) in st.audio.iter_mut().enumerate() {
        let j = if same_order {
            Some(i)
        } else {
            file.in_order.iter().enumerate().position(|(k, f)| {
                !used[k]
                    && family(&f.codec) == family(&a.codec)
                    && match (f.channel_mask, a.channel_mask) {
                        (Some(x), Some(y)) => x.count_ones() == y.count_ones(),
                        _ => true,
                    }
            })
        };
        let Some(j) = j else { continue };
        used[j] = true;
        let f = &file.in_order[j];
        if family(&f.codec) != family(&a.codec) {
            continue;
        }
        // Le fichier précise le DTS (cœur, HD, MA) que VLC nomme « dts ».
        if a.codec.is_dts() && f.codec.is_dts() && a.codec != f.codec {
            a.codec = f.codec.clone();
        }
        // Le fichier donne le débit nominal (CBR) ou moyen : plus fiable que
        // le débit de VLC, souvent absent pour un MKV.
        if f.bitrate_kbps.is_some() {
            a.bitrate_kbps = f.bitrate_kbps;
            a.bitrate_estimated = f.bitrate_estimated;
        }
        a.rate_mode = f.rate_mode.or(a.rate_mode);
        // Canaux d'origine de la piste (un 7.1 reste un 7.1 même si VLC
        // ne le dit pas) : c'est ce qui permet de voir la fusion.
        if let Some(fm) = f.channel_mask {
            if a.channel_mask
                .is_none_or(|m| m.count_ones() < fm.count_ones())
            {
                a.channel_mask = Some(fm);
            }
        }
        if a.decoded_mask == a.channel_mask {
            a.decoded_mask = None;
        }
        if a.sample_rate.is_none() {
            a.sample_rate = f.sample_rate;
        }
        if f.bit_depth.is_some() {
            a.bit_depth = f.bit_depth;
        }
        // VLC 3 ne signale ni Atmos ni DTS:X : seul le fichier le dit.
        a.immersive = f.immersive.or(a.immersive);
    }
    st.via = "module VLC + fichier".into();
}

fn family(c: &crate::model::Codec) -> u8 {
    use crate::model::Codec::*;
    match c {
        Ac3 | Eac3 => 1,
        Dts | DtsCore | DtsHd | DtsHdMa => 2,
        TrueHd => 3,
        Aac => 4,
        Flac => 5,
        Pcm => 6,
        Opus => 7,
        Vorbis => 8,
        Mp3 => 9,
        Alac => 10,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// Le module est-il en place (script présent et activé dans vlcrc) ?
pub fn installed() -> bool {
    let (Some(script), Some(rc)) = (script_path(), vlcrc_path()) else {
        return false;
    };
    script.exists()
        && std::fs::read(&rc)
            .map(|b| is_enabled(&String::from_utf8_lossy(&b)))
            .unwrap_or(false)
}

/// Met à jour le script déjà installé s'il vient d'une version précédente
/// d'AudioPulse (ne touche pas à vlcrc). Pris en compte au prochain
/// lancement de VLC.
pub fn refresh_script() {
    let Some(script) = script_path() else { return };
    match std::fs::read_to_string(&script) {
        Ok(cur) if cur != SCRIPT => {
            let _ = std::fs::write(&script, SCRIPT);
        }
        _ => {}
    }
}

pub fn install() -> Result<(), String> {
    let script = script_path().ok_or("APPDATA introuvable")?;
    let rc = vlcrc_path().ok_or("APPDATA introuvable")?;
    if let Some(dir) = script.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&script, SCRIPT).map_err(|e| format!("{}: {e}", script.display()))?;
    edit_vlcrc(&rc, true)
}

pub fn uninstall() -> Result<(), String> {
    let rc = vlcrc_path().ok_or("APPDATA introuvable")?;
    if rc.exists() {
        edit_vlcrc(&rc, false)?;
    }
    if let Some(script) = script_path() {
        let _ = std::fs::remove_file(script);
    }
    if let Some(f) = now_file() {
        let _ = std::fs::remove_file(f);
    }
    Ok(())
}

fn edit_vlcrc(rc: &Path, enable: bool) -> Result<(), String> {
    let old = match std::fs::read(rc) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", rc.display())),
    };
    let new = patch_vlcrc(&old, enable);
    if new == old {
        return Ok(());
    }
    if !old.is_empty() {
        // Copie de sécurité, une seule fois.
        let backup = rc.with_file_name("vlcrc.avant-audiopulse");
        if !backup.exists() {
            let _ = std::fs::write(&backup, old.as_bytes());
        }
    }
    if let Some(dir) = rc.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(rc, new).map_err(|e| format!("{}: {e}", rc.display()))
}

fn key_value(line: &str) -> Option<(&str, &str, bool)> {
    let t = line.trim_start_matches('\u{feff}').trim();
    let (commented, t) = match t.strip_prefix('#') {
        Some(r) => (true, r.trim_start()),
        None => (false, t),
    };
    let (k, v) = t.split_once('=')?;
    let k = k.trim();
    if k.is_empty() || k.contains(' ') {
        return None;
    }
    Some((k, v.trim(), commented))
}

pub fn is_enabled(rc: &str) -> bool {
    let mut extra = false;
    let mut intf = false;
    for line in rc.lines() {
        if let Some((k, v, false)) = key_value(line) {
            match k {
                "extraintf" => extra = v.split(':').any(|m| m.trim() == "luaintf"),
                "lua-intf" => intf = v == INTF_NAME,
                _ => {}
            }
        }
    }
    extra && intf
}

/// Active ou retire le module dans le texte de `vlcrc`. VLC ignore les
/// sections pour retrouver une option : on modifie la ligne existante
/// (commentée ou non) et on ajoute à la fin ce qui manque.
pub fn patch_vlcrc(rc: &str, enable: bool) -> String {
    let crlf = rc.contains("\r\n");
    let mut lines: Vec<String> = rc.lines().map(str::to_string).collect();
    let mut seen_extra = false;
    let mut seen_intf = false;
    for line in lines.iter_mut() {
        let bom = line.starts_with('\u{feff}');
        let Some((k, v, commented)) = key_value(line) else {
            continue;
        };
        let prefix = if bom { "\u{feff}" } else { "" };
        match k {
            "extraintf" => {
                if seen_extra {
                    if !commented {
                        *line = format!("#{}", line.trim_start_matches('\u{feff}'));
                    }
                    continue;
                }
                seen_extra = true;
                let mut mods: Vec<String> = if commented {
                    Vec::new()
                } else {
                    v.split(':')
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                        .collect()
                };
                mods.retain(|m| m != "luaintf");
                if enable {
                    mods.push("luaintf".into());
                }
                *line = if mods.is_empty() {
                    format!("{prefix}#extraintf=")
                } else {
                    format!("{prefix}extraintf={}", mods.join(":"))
                };
            }
            "lua-intf" => {
                if seen_intf {
                    if !commented {
                        *line = format!("#{}", line.trim_start_matches('\u{feff}'));
                    }
                    continue;
                }
                seen_intf = true;
                if enable {
                    *line = format!("{prefix}lua-intf={INTF_NAME}");
                } else if !commented && v == INTF_NAME {
                    *line = format!("{prefix}#lua-intf=dummy");
                }
            }
            _ => {}
        }
    }
    if enable {
        if !seen_extra {
            lines.push("extraintf=luaintf".into());
        }
        if !seen_intf {
            lines.push(format!("lua-intf={INTF_NAME}"));
        }
    }
    let nl = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(nl);
    if !out.is_empty() {
        out.push_str(nl);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{MASK_5_1, MASK_7_1, MASK_STEREO};
    use crate::model::Codec;

    const NOW: &str = r#"{"state":"playing","audio_es":3,"selected_index":1,"selected_label":"Piste 2 - [Anglais]","labels":["VF 2.0 - [Français]","VO 7.1 - [Anglais]","Commentaires - [Anglais]"],
      "information":{"category":{
        "meta":{"filename":"film.mkv"},
        "Flux 0":{"Type":"Vidéo","Codec":"H264 - MPEG-4 AVC (part 10) (h264)"},
        "Flux 1":{"Type":"Audio","Codec":"A52 Audio (aka AC3) (a52 )","Canaux":"Stéréo","Débit d'échantillonnage":"48000 Hz","Langue":"Français"},
        "Flux 2":{"Type":"Audio","Codec":"DTS Audio (dts )","Canaux":"3F2M2R/LFE","Débit d'échantillonnage":"48000 Hz","Langue":"Anglais"},
        "Flux 3":{"Type":"Audio","Codec":"A52 Audio (aka AC3) (a52 )","Canaux":"3F2R/LFE","Débit d'échantillonnage":"48000 Hz"}
      }}}"#;

    #[test]
    fn picks_selected_track_not_first() {
        let s = parse_now(NOW).unwrap();
        assert_eq!(s.via, "module VLC");
        assert_eq!(s.state, PlayState::Playing);
        assert_eq!(s.audio.len(), 3);
        assert_eq!(s.active, Some(1));
        let a = s.main_audio().unwrap();
        assert_eq!(a.codec, Codec::Dts);
        assert_eq!(
            a.channel_mask.map(|m| m.count_ones()),
            Some(MASK_7_1.count_ones())
        );
        assert_eq!(
            s.track_note.as_deref(),
            Some("piste 2 sur 3 choisie dans VLC")
        );
    }

    #[test]
    fn disabled_audio() {
        let j = NOW.replace("\"audio_es\":3", "\"audio_es\":-1");
        let s = parse_now(&j).unwrap();
        assert!(s.audio.is_empty());
    }

    #[test]
    fn script_error_is_reported() {
        let e = parse_now(r#"{"state":"error","error":"boom"}"#).unwrap_err();
        assert!(e.contains("boom"));
        // « starting » : VLC vient de lancer le module, rien ne joue encore.
        let s = parse_now(r#"{"state":"starting"}"#).unwrap();
        assert_eq!(s.state, PlayState::Stopped);
    }

    #[test]
    fn uri_paths() {
        assert_eq!(
            uri_to_path("file:///C:/Films/Le%20film%C3%A9.mkv").as_deref(),
            Some("C:/Films/Le filmé.mkv")
        );
        assert_eq!(
            uri_to_path("file://nas/films/x.mkv").as_deref(),
            Some("\\\\nas/films/x.mkv")
        );
        assert_eq!(uri_to_path("https://youtube.com/x"), None);
    }

    #[test]
    fn enrich_from_file() {
        let mut s = parse_now(NOW).unwrap();
        let file = crate::media::MediaAudio {
            video: Default::default(),
            tracks: Vec::new(),
            in_order: vec![
                crate::model::AudioStream {
                    codec: Codec::Ac3,
                    bitrate_kbps: Some(192),
                    ..Default::default()
                },
                crate::model::AudioStream {
                    codec: Codec::DtsHd,
                    rate_mode: Some(crate::model::RateMode::Vbr),
                    bit_depth: Some(24),
                    bitrate_kbps: Some(4200),
                    ..Default::default()
                },
                crate::model::AudioStream {
                    codec: Codec::Ac3,
                    bitrate_kbps: Some(448),
                    ..Default::default()
                },
            ],
        };
        enrich(&mut s, &file);
        let a = s.main_audio().unwrap();
        assert_eq!(a.codec, Codec::DtsHd);
        assert_eq!(a.bit_depth, Some(24));
        assert_eq!(a.bitrate_kbps, Some(4200));
        assert_eq!(s.audio[0].bitrate_kbps, Some(192));
    }

    #[test]
    fn enrich_fills_source_channels_and_atmos() {
        let mut s = parse_now(NOW).unwrap();
        for a in &mut s.audio {
            a.channel_mask = None;
        }
        let file = crate::media::MediaAudio {
            video: Default::default(),
            tracks: Vec::new(),
            in_order: vec![
                crate::model::AudioStream {
                    codec: Codec::Ac3,
                    channel_mask: Some(MASK_5_1),
                    ..Default::default()
                },
                crate::model::AudioStream {
                    codec: Codec::DtsHd,
                    channel_mask: Some(crate::channels::MASK_7_1),
                    immersive: Some(crate::model::Immersive::DtsX),
                    ..Default::default()
                },
                crate::model::AudioStream {
                    codec: Codec::Ac3,
                    ..Default::default()
                },
            ],
        };
        enrich(&mut s, &file);
        let a = s.main_audio().unwrap();
        assert_eq!(a.channel_mask, Some(crate::channels::MASK_7_1));
        assert_eq!(a.immersive, Some(crate::model::Immersive::DtsX));
    }

    #[test]
    fn stopped() {
        let s = parse_now(r#"{"state":"stopped"}"#).unwrap();
        assert_eq!(s.state, PlayState::Stopped);
        assert!(s.audio.is_empty());
        let _ = (MASK_5_1, MASK_STEREO);
    }

    #[test]
    fn patch_default_vlcrc() {
        let rc =
            "\u{feff}###\r\n[core]\r\n#extraintf=\r\n#volume=256\r\n[lua]\r\n#lua-intf=dummy\r\n";
        let p = patch_vlcrc(rc, true);
        assert!(p.contains("\r\nextraintf=luaintf\r\n"), "{p}");
        assert!(p.contains("\r\nlua-intf=audiopulse\r\n"), "{p}");
        assert!(p.starts_with('\u{feff}'));
        assert!(is_enabled(&p));
        let back = patch_vlcrc(&p, false);
        assert!(!is_enabled(&back));
        assert!(back.contains("#extraintf="));
        assert!(back.contains("#lua-intf=dummy"));
    }

    #[test]
    fn patch_keeps_other_interfaces() {
        let rc = "extraintf=http:luaintf\nlua-intf=dummy\n";
        let p = patch_vlcrc(rc, true);
        assert!(p.contains("extraintf=http:luaintf\n"), "{p}");
        assert!(p.contains("lua-intf=audiopulse"));
        let back = patch_vlcrc(&p, false);
        assert!(back.contains("extraintf=http\n"), "{back}");
    }

    #[test]
    fn patch_empty_file() {
        let p = patch_vlcrc("", true);
        assert_eq!(p, "extraintf=luaintf\nlua-intf=audiopulse\n");
        assert!(is_enabled(&p));
    }
}
