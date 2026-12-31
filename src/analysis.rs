//! Agrégateur : fusionne les lecteurs (VLC, MPC) et Windows en un `Snapshot` affichable,
//! et détecte fusion (downmix), son dans le vide, upmix, bitstream, silence.

use crate::channels::{self, Layout, Route};
use crate::config::{Config, SourcePriority};
use crate::model::*;
use std::time::Duration;

/// Seuil de « canal actif » : environ −60 dBFS.
pub const ACTIVE_THRESHOLD: f32 = 0.001;
/// Limite Windows de `NOTIFYICONDATAW::szTip` (128 avec le zéro final).
pub const TOOLTIP_MAX: usize = 127;

/// Résultat de l'interrogation d'un lecteur lancé.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerProbe {
    Ok(PlayerStatus),
    Err {
        player: String,
        message: String,
        hint: String,
    },
    /// Lecteur lancé dont on ne connaît pas la piste, sans que ce soit une
    /// panne (module non installé) : simple conseil, pas de point jaune.
    Unknown {
        player: String,
        hint: String,
    },
}

pub struct Inputs<'a> {
    pub cfg: &'a Config,
    /// Lecteurs lancés, par ordre de priorité.
    pub players: &'a [PlayerProbe],
    pub win: &'a WindowsAudio,
    /// Depuis combien de temps aucun canal ne dépasse le seuil.
    pub silent_for: Duration,
    /// Un écran est en HDR dans Windows (`None` : pas regardé).
    pub hdr_on: Option<bool>,
}

/// Source retenue côté lecteur.
struct Source<'a> {
    status: &'a PlayerStatus,
    codec: Codec,
    immersive: Option<Immersive>,
    mask: Option<u32>,
    sample_rate: Option<u32>,
    bitrate: Option<u32>,
    bitrate_estimated: bool,
    bit_depth: Option<u32>,
    rate_mode: Option<RateMode>,
    decoded_mask: Option<u32>,
}

pub fn khz(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else {
        let s = format!("{:.1}", hz as f64 / 1000.0);
        format!("{} kHz", s.replace('.', ","))
    }
}

fn names(bits: &[u32]) -> String {
    bits.iter()
        .map(|b| channels::short_name(*b))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Type de sortie : celui que déclare le pilote, sauf qu'un casque USB se
/// déclare souvent « enceintes » (son pilote 7.1 l'expose ainsi). Le nom
/// tranche alors.
fn output_kind(win: &WindowsAudio) -> Option<String> {
    let name = win.device_name.to_lowercase();
    let headset_name = [
        "casque",
        "headset",
        "headphone",
        "écouteur",
        "earbud",
        "buds",
    ]
    .iter()
    .any(|k| name.contains(k));
    match win.output_kind.as_deref() {
        None | Some("Enceintes") if headset_name => Some("Casque".into()),
        k => k.map(str::to_string),
    }
}

/// Libellé « via » de la sortie : la prise si on la connaît (« HDMI »,
/// « Casque · USB »), sinon le type déclaré par le pilote.
fn output_via(win: &WindowsAudio) -> String {
    let kind = output_kind(win);
    match (kind, win.port) {
        (Some(k), Some(p)) if k.contains("asque") => format!("{k} · {}", p.label()),
        (_, Some(p)) => p.label().to_string(),
        (Some(k), None) => k,
        (None, None) => "Périphérique".into(),
    }
}

/// Casque réglé en 5.1/7.1 dans Windows : il n'a presque toujours que deux
/// haut-parleurs, et son pilote (ou son logiciel) virtualise les canaux en
/// son spatial pour deux oreilles.
fn virtual_headset(win: &WindowsAudio, out_mask: u32) -> Option<String> {
    let kind = output_kind(win)?;
    if !kind.contains("asque") {
        return None;
    }
    let n = out_mask.count_ones();
    (n > 2 && win.spatial.is_none()).then(|| {
        format!(
            "Casque {} : {n} canaux virtualisés en 2",
            channels::Layout::from_mask(out_mask).label()
        )
    })
}

/// « HDR » : un écran de Windows est en HDR. Les autres décrivent le film, et
/// restent éteints quand Windows est en SDR (l'image est alors convertie).
fn hdr_badges(film: &[&'static str], hdr_on: Option<bool>) -> Vec<(&'static str, bool)> {
    let windows = (hdr_on == Some(true)).then_some(("HDR", true));
    let film = film.iter().map(|l| (*l, hdr_on != Some(false)));
    windows.into_iter().chain(film).collect()
}

pub fn analyze(inp: &Inputs) -> Snapshot {
    let cfg = inp.cfg;
    let win = inp.win;
    // Installation réelle : celle de la config, sinon les enceintes cochées
    // dans Windows. Pas avec l'audio spatial : il rend exprès plus de canaux
    // qu'il n'y a d'enceintes (casque).
    let cfg_declared = Layout::parse(&cfg.speakers);
    let declared = cfg_declared.or_else(|| {
        win.spatial
            .is_none()
            .then_some(win.physical_speakers)
            .flatten()
            .map(Layout::from_mask)
    });
    let declared_by_windows = cfg_declared.is_none() && declared.is_some();

    let Some(mix) = win.mix.as_ref() else {
        let msg = win
            .error
            .clone()
            .unwrap_or_else(|| "Aucun périphérique de sortie".into());
        let mut s = Snapshot::empty(&msg);
        s.badge = "?".into();
        return s;
    };
    let out_mask = if mix.channel_mask != 0 {
        mix.channel_mask
    } else {
        channels::default_mask_for_count(mix.channels)
    };
    let out_pos = channels::positions(out_mask);
    let out_layout = Layout::from_mask(out_mask);

    // Masque des canaux qui portent du son.
    let mut active_mask = 0u32;
    let mut meters = Vec::new();
    let global_recent = (win.recent.len() == out_pos.len()).then_some(win.recent.as_slice());
    for (i, bit) in out_pos.iter().enumerate() {
        let level = win.peaks.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let on = match global_recent {
            Some(r) => r[i],
            None => level > ACTIVE_THRESHOLD,
        };
        if on {
            active_mask |= bit;
        }
        meters.push(Meter {
            name: channels::short_name(*bit),
            level,
        });
    }

    // Source lecteur : celui qui joue, sinon celui en pause, dans l'ordre de priorité.
    let statuses: Vec<&PlayerStatus> = if cfg.ui.source_priority == SourcePriority::Windows {
        Vec::new()
    } else {
        inp.players
            .iter()
            .filter_map(|p| match p {
                PlayerProbe::Ok(s) if s.state != PlayState::Stopped && !s.audio.is_empty() => {
                    Some(s)
                }
                _ => None,
            })
            .collect()
    };
    let chosen = statuses
        .iter()
        .find(|s| s.state == PlayState::Playing)
        .or_else(|| statuses.first())
        .copied();
    let source: Option<Source> = chosen.and_then(|s| {
        let a = s.main_audio()?;
        Some(Source {
            status: s,
            codec: a.codec.clone(),
            immersive: a.immersive,
            mask: a.channel_mask,
            sample_rate: a.sample_rate,
            bitrate: a.bitrate_kbps,
            bitrate_estimated: a.bitrate_estimated,
            bit_depth: a.bit_depth,
            rate_mode: a.rate_mode,
            decoded_mask: a.decoded_mask,
        })
    });
    let playing = source
        .as_ref()
        .is_some_and(|s| s.status.state == PlayState::Playing);

    let player_prefix = source
        .as_ref()
        .map(|s| s.status.exe_prefix.to_lowercase())
        .unwrap_or_else(|| "\u{0}".into());
    let player_app_peak = win
        .apps
        .iter()
        .filter(|a| a.name.to_lowercase().starts_with(&player_prefix))
        .map(|a| a.peak)
        .fold(0.0f32, f32::max);
    let loudest = win.apps.iter().max_by(|a, b| a.peak.total_cmp(&b.peak));
    let player_is_loudest =
        loudest.is_none_or(|a| a.name.to_lowercase().starts_with(&player_prefix));

    // Appli suivie : le lecteur s'il est identifié, sinon la plus forte.
    let focus_app: Option<&AppActivity> = if source.is_some() {
        win.apps
            .iter()
            .filter(|a| a.name.to_lowercase().starts_with(&player_prefix))
            .max_by(|a, b| a.peak.total_cmp(&b.peak))
    } else {
        loudest.filter(|a| a.peak > ACTIVE_THRESHOLD)
    };
    // Niveaux par canal de cette appli seule (vumètre de sa session).
    let focus_levels: Option<&[f32]> = focus_app
        .filter(|a| a.channels.len() == out_pos.len())
        .map(|a| a.channels.as_slice());
    // Canaux utilisés par cette appli sur les dernières secondes (un caisson
    // muet pendant un dialogue reste compté), sinon ses niveaux du moment.
    let focus_recent: Option<&[bool]> = focus_app
        .filter(|a| a.recent.len() == out_pos.len())
        .map(|a| a.recent.as_slice());
    let app_mask = match (focus_recent, focus_levels) {
        (Some(r), _) => out_pos
            .iter()
            .zip(r)
            .filter(|(_, on)| **on)
            .fold(0u32, |m, (b, _)| m | b),
        (None, Some(l)) => out_pos
            .iter()
            .zip(l)
            .filter(|(_, v)| **v > ACTIVE_THRESHOLD)
            .fold(0u32, |m, (b, _)| m | b),
        (None, None) => active_mask,
    };

    // Lecteur qui joue, mixeur muet : il le contourne (mode exclusif).
    let bypass = playing && player_app_peak <= ACTIVE_THRESHOLD && active_mask == 0;
    let bitstreamable = source.as_ref().is_some_and(|s| s.codec.is_bitstreamable());
    // Windows dit si la sortie est prise en mode exclusif : s'il dit non, le
    // silence vient d'ailleurs (lecteur muet, autre sortie) et ce n'est pas
    // du bitstream.
    let bitstream = bypass && bitstreamable && win.exclusive != Some(false);
    let exclusive_seen = win.exclusive == Some(true);
    let bitstream_confirmed = bitstream && exclusive_seen;
    let muted_player = bypass && win.exclusive == Some(false);

    // Capture de la sortie : canaux recopiés. Elle mesure tout le mixage, on
    // ne l'attribue donc à l'appli suivie que si elle est seule à jouer.
    let sole_app = win
        .apps
        .iter()
        .filter(|a| a.peak > ACTIVE_THRESHOLD)
        .count()
        == 1;
    let copies: Vec<crate::surround::Copy> = match &win.surround {
        Some(r) if sole_app && !bitstream => r
            .copies
            .iter()
            .filter(|c| app_mask & c.bit != 0)
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let copied_mask = copies.iter().fold(0u32, |m, c| m | c.bit);
    let independent_surround = win
        .surround
        .as_ref()
        .filter(|_| sole_app)
        .map(|r| r.independent & app_mask)
        .unwrap_or(0);

    let source_mask = if bitstream {
        None
    } else {
        source.as_ref().and_then(|s| s.mask)
    };
    let map = if bitstream {
        Vec::new()
    } else {
        channels::build_map(source_mask, out_mask, active_mask, declared)
    };
    let merged: Vec<u32> = map
        .iter()
        .filter(|r| matches!(r.route, Route::Merged(_)))
        .filter_map(|r| r.source)
        .collect();
    let void: Vec<u32> = map
        .iter()
        .filter(|r| r.route == Route::Void)
        .filter_map(|r| r.windows)
        .collect();

    // Avec le vumètre de l'appli, l'upmix se juge sur ses seuls canaux ;
    // sans lui, seulement si le lecteur est l'appli la plus forte.
    let upmix_ok = playing && !bitstream && (focus_levels.is_some() || player_is_loudest);
    let upmix = match (source_mask, upmix_ok) {
        (Some(sm), true) => {
            let src_n = sm.count_ones();
            let act_n = app_mask.count_ones();
            (act_n > src_n).then(|| {
                (
                    Layout::from_mask(sm).label(),
                    Layout::from_mask(app_mask).label(),
                )
            })
        }
        // Source inconnue (jeu, navigateur) : la capture montre des canaux
        // recopiés, le contenu réel a moins de canaux que la sortie.
        (None, _) if copied_mask != 0 && app_mask & !copied_mask != 0 => Some((
            Layout::from_mask(app_mask & !copied_mask).label(),
            Layout::from_mask(app_mask).label(),
        )),
        _ => None,
    };
    // Comment l'upmix remplit les canaux ajoutés, quand la capture le montre.
    let upmix_how: Option<String> = upmix.as_ref().and_then(|_| {
        if copied_mask != 0 {
            Some(format!("par copie : {}", copies_text(&copies)))
        } else if independent_surround != 0 {
            Some("contenu propre dans les surround (matriçage ou spatialisation)".into())
        } else {
            None
        }
    });

    let silence = active_mask == 0
        && !bitstream
        && inp.silent_for >= Duration::from_secs(cfg.ui.silence_after_s);

    let situation = if !void.is_empty() {
        Situation::Void
    } else if !merged.is_empty() {
        Situation::Merged
    } else if bitstream {
        Situation::Bitstream
    } else if upmix.is_some() {
        Situation::Upmix
    } else if silence {
        Situation::Silence
    } else {
        Situation::Normal
    };

    let player_error: Option<(String, String, String)> = inp.players.iter().find_map(|p| match p {
        PlayerProbe::Err {
            player,
            message,
            hint,
        } => Some((player.clone(), message.clone(), hint.clone())),
        _ => None,
    });
    let partial = player_error.is_some();
    let player_hint: Option<String> = inp.players.iter().find_map(|p| match p {
        PlayerProbe::Unknown { hint, .. } => Some(hint.clone()),
        _ => None,
    });

    // ---- Badge -------------------------------------------------------------
    let (badge, heights) = if bitstream {
        match source.as_ref().and_then(|s| s.mask) {
            Some(m) => (Layout::from_mask(m).badge(), Layout::from_mask(m).top > 0),
            None => ("BS".into(), false),
        }
    } else if source_mask.is_some() {
        // Piste connue : les canaux de la source tels qu'ils arrivent en
        // sortie (stable, même si le caisson se tait), plus un éventuel upmix.
        let from_source = map
            .iter()
            .filter(|r| r.source.is_some())
            .filter_map(|r| r.windows)
            .fold(0u32, |m, b| m | b);
        let m = if upmix.is_some() {
            from_source | app_mask
        } else {
            from_source
        };
        let l = Layout::from_mask(if m != 0 { m } else { out_mask });
        (l.badge(), l.top > 0)
    } else if focus_app.is_some() && app_mask != 0 {
        // Ce qui sort vraiment : les canaux que l'appli remplit, pas le
        // format du mixeur (YouTube en stéréo sur un mixeur 5.1 → « 2.0 »).
        let l = Layout::from_mask(app_mask);
        (l.badge(), l.top > 0)
    } else {
        (out_layout.badge(), out_layout.top > 0)
    };

    // ---- Étapes ------------------------------------------------------------
    let mut stages = Vec::new();
    match &source {
        Some(s) => {
            let mut line = Vec::new();
            if let Some(m) = s.mask {
                line.push(format!("{} canaux", m.count_ones()));
            }
            if let Some(sr) = s.sample_rate {
                line.push(khz(sr));
            }
            let approx = if s.bitrate_estimated { "≈ " } else { "" };
            match (s.bitrate, s.rate_mode) {
                (Some(b), Some(m)) => line.push(format!("{approx}{b} kbps {}", m.label())),
                (Some(b), None) => line.push(format!("{approx}{b} kbps")),
                (None, Some(m)) => line.push(m.label().to_string()),
                (None, None) => {}
            }
            if let Some(d) = s.bit_depth {
                line.push(format!("{d} bits"));
            }
            let mut sub = Vec::new();
            // La piste jouée est dans « Pistes audio du média » : pas ici.
            if s.status.state == PlayState::Paused {
                sub.push("en pause".into());
            }
            if let Some(t) = &s.status.title {
                sub.push(t.clone());
            }
            // « 7.1 → 5.1 » quand la source ne tient pas dans le mixeur.
            let layout = s
                .mask
                .map(|m| {
                    let l = Layout::from_mask(m).label();
                    if !merged.is_empty() && !bitstream {
                        format!(" {l} → {}", out_layout.label())
                    } else {
                        format!(" {l}")
                    }
                })
                .unwrap_or_default();
            stages.push(Stage {
                step: "1 · Ce que joue l'app",
                via: s.status.player.clone(),
                codec_badge: Some(format_name(&s.codec, s.immersive).to_uppercase()),
                aside: String::new(),
                title: format!("{}{}", format_name(&s.codec, s.immersive), layout),
                line: line.join(" · "),
                sub: sub.join(" · "),
                arrow: None,
                labels: Vec::new(),
                icon: focus_app.map(|a| StageIcon::App(a.pid)).unwrap_or_default(),
            });
        }
        None => {
            let (title, line, mut sub) = match focus_app {
                Some(a) => {
                    let line = match focus_levels {
                        Some(_) if app_mask != 0 => {
                            let l = Layout::from_mask(app_mask).label();
                            let n = app_mask.count_ones();
                            if n <= 2 {
                                format!("Remplit {} : {l}", names(&channels::positions(app_mask)))
                            } else {
                                format!("Remplit {n} canaux : {l}")
                            }
                        }
                        _ => "Format d'origine inconnu : Windows ne le publie pas".to_string(),
                    };
                    (
                        crate::openfile::player_name(&a.name),
                        line,
                        "Appli la plus forte en ce moment".to_string(),
                    )
                }
                None if win.peaks.iter().any(|p| *p > ACTIVE_THRESHOLD) => (
                    "Appli non identifiée".to_string(),
                    "Du son sort, mais Windows ne l'attribue à aucune appli".to_string(),
                    String::new(),
                ),
                None => (
                    "Aucune appli n'émet de son".to_string(),
                    String::new(),
                    String::new(),
                ),
            };
            if let Some(h) = &player_hint {
                if !sub.is_empty() {
                    sub.push_str(" · ");
                }
                sub.push_str(h);
            }
            stages.push(Stage {
                step: "1 · Ce que joue l'app",
                via: if focus_levels.is_some() && focus_app.is_some() {
                    "canaux mesurés".into()
                } else {
                    "non exposé".into()
                },
                codec_badge: None,
                aside: String::new(),
                title,
                line,
                sub,
                arrow: None,
                labels: Vec::new(),
                icon: focus_app.map(|a| StageIcon::App(a.pid)).unwrap_or_default(),
            });
        }
    }

    // Flèche vers le mixeur.
    let mut arrow2: Vec<(String, Tone)> = Vec::new();
    if source.is_some() {
        if bitstream {
            arrow2.push((
                if bitstream_confirmed {
                    "Bitstream : le lecteur a pris la sortie en mode exclusif".into()
                } else {
                    "Bitstream probable : le lecteur contourne le mixeur".into()
                },
                Tone::Bitstream,
            ));
        } else {
            // En mode partagé, le mixeur n'accepte que son propre format :
            // c'est l'appli (VLC : sortie WASAPI de VLC 3) qui adapte canaux
            // et fréquence avant de lui confier le son.
            let by = source
                .as_ref()
                .map(|s| s.status.player.clone())
                .unwrap_or_else(|| "L'appli".into());
            let mut parts: Vec<String> = Vec::new();
            if !merged.is_empty() {
                let src_l = source_mask
                    .map(|m| Layout::from_mask(m).label())
                    .unwrap_or_default();
                parts.push(format!("downmix {src_l} → {}", out_layout.label()));
                for b in &merged {
                    let to = channels::merge_targets(*b, out_mask);
                    parts.push(format!("{} → {}", channels::short_name(*b), names(&to)));
                }
            }
            if let (Some(sm), Some(dm)) =
                (source_mask, source.as_ref().and_then(|s| s.decoded_mask))
            {
                if sm != dm && merged.is_empty() {
                    parts.push(format!(
                        "décode en {} au lieu de {}",
                        Layout::from_mask(dm).label(),
                        Layout::from_mask(sm).label()
                    ));
                }
            }
            if let Some(sr) = source.as_ref().and_then(|s| s.sample_rate) {
                if sr != mix.sample_rate {
                    parts.push(format!("{} → {}", khz(sr), khz(mix.sample_rate)));
                }
            }
            if !parts.is_empty() {
                arrow2.push((format!("{by} : {}", parts.join(" | ")), Tone::Warn));
            }
            if let Some((from, to)) = &upmix {
                let how = upmix_how
                    .as_ref()
                    .map(|h| format!(" ({h})"))
                    .unwrap_or_default();
                arrow2.push((format!("Upmix {from} → {to}{how}"), Tone::Info));
            }
            if arrow2.is_empty() {
                // 16 ou 24 bits entiers tiennent exactement dans un flottant
                // 32 bits (24 bits de mantisse) : pas de perte.
                let text = match (source.as_ref().and_then(|s| s.bit_depth), mix.float) {
                    (Some(b), true) if b <= 24 => format!(
                        "Décodé en PCM {b} bits → flottant {} bits | Sans perte | Canaux inchangés",
                        mix.bits
                    ),
                    _ => "Décodé en PCM | Canaux inchangés".to_string(),
                };
                arrow2.push((text, Tone::Ok));
            }
        }
    }
    // Source inconnue (navigateur, jeu) mais canaux de l'appli mesurés :
    // Windows place ses canaux tels quels dans le mixeur flottant (une
    // stéréo reste sur FL, FR d'un 5.1/7.1), sans perte, sauf upmix vu.
    if source.is_none() && !bitstream && focus_levels.is_some() && app_mask != 0 {
        if let Some((from, to)) = &upmix {
            let how = upmix_how
                .as_ref()
                .map(|h| format!(" ({h})"))
                .unwrap_or_default();
            arrow2.push((format!("Upmix {from} → {to}{how}"), Tone::Info));
        } else {
            let l = Layout::from_mask(app_mask).label();
            let pos = channels::positions(app_mask);
            let placed = if pos.len() <= 2 {
                format!("{l} → {}", names(&pos))
            } else {
                format!("{l} : canaux à leur place")
            };
            arrow2.push((format!("{placed} | Sans perte"), Tone::Ok));
        }
    }
    // Une étiquette par info : « VLC : downmix 7.1 → 5.1 », « SL → BL »…
    let labels2: Vec<(String, Tone)> = arrow2
        .iter()
        .flat_map(|(t, tone)| t.split(" | ").map(|p| (p.to_string(), *tone)))
        .collect();
    let arrow2 = if arrow2.is_empty() {
        None
    } else {
        let tone = arrow2
            .iter()
            .map(|a| a.1)
            .max_by_key(|t| tone_rank(*t))
            .unwrap_or(Tone::Ok);
        Some((
            arrow2
                .into_iter()
                .map(|a| a.0)
                .collect::<Vec<_>>()
                .join(" · "),
            tone,
        ))
    };

    if bitstream {
        stages.push(Stage {
            step: "2 · Mixeur Windows",
            via: "WASAPI".into(),
            codec_badge: None,
            aside: String::new(),
            title: if bitstream_confirmed {
                "Contourné : sortie en mode exclusif".into()
            } else {
                "Contourné (mode exclusif probable)".into()
            },
            line: if bitstream_confirmed {
                "Windows refuse tout flux partagé pendant la lecture".into()
            } else {
                "Aucun niveau mesuré pendant la lecture".into()
            },
            sub: format!(
                "Format du mixeur ignoré : {} · {}",
                out_layout.label(),
                khz(mix.sample_rate)
            ),
            arrow: arrow2,
            labels: labels2,
            icon: StageIcon::System,
        });
    } else {
        stages.push(Stage {
            step: "2 · Mixeur Windows",
            via: "WASAPI".into(),
            codec_badge: None,
            aside: if exclusive_seen {
                String::new()
            } else {
                "Mode partagé".into()
            },
            title: mix.describe(),
            line: format!(
                "{} canaux ({}) · {}",
                out_pos.len(),
                out_layout.label(),
                khz(mix.sample_rate)
            ),
            sub: if exclusive_seen {
                "Sortie prise en mode exclusif par une appli".into()
            } else {
                String::new()
            },
            arrow: arrow2,
            labels: labels2,
            icon: StageIcon::System,
        });
    }

    // Après le mixeur, Windows convertit vers le format du périphérique
    // (Paramètres son > Format par défaut).
    let dev = win.device_format.as_ref();
    let conversion = dev.and_then(|d| {
        if d.bits == mix.bits && d.float == mix.float && d.sample_rate == mix.sample_rate {
            return None;
        }
        // Une info par partie ; une source arrondie est une perte (orange).
        let mut parts: Vec<(String, Tone)> = Vec::new();
        if d.bits != mix.bits || d.float != mix.float {
            parts.push((
                format!(
                    "{} {} bits → {} {} bits",
                    if mix.float { "Flottant" } else { "Entier" },
                    mix.bits,
                    if d.float { "flottant" } else { "entier" },
                    d.bits
                ),
                Tone::Ok,
            ));
            let src_bits = source.as_ref().and_then(|s| s.bit_depth);
            if !d.float {
                match src_bits {
                    Some(b) if b <= d.bits as u32 => {
                        parts.push((format!("Sans perte pour une source {b} bits"), Tone::Ok))
                    }
                    Some(b) => parts.push((format!("Source {b} bits arrondie"), Tone::Warn)),
                    None => {}
                }
            }
        }
        if d.sample_rate != mix.sample_rate {
            parts.push((
                format!("{} → {}", khz(mix.sample_rate), khz(d.sample_rate)),
                Tone::Ok,
            ));
        }
        Some(parts)
    });
    let arrow3 = if bitstream {
        Some(("Décodé par l'ampli".to_string(), Tone::Bitstream))
    } else if !void.is_empty() {
        Some((format!("{} canaux sans enceinte", void.len()), Tone::Bad))
    } else if let Some(c) = conversion.as_ref().filter(|c| !c.is_empty()) {
        let tone = c
            .iter()
            .map(|p| p.1)
            .max_by_key(|t| tone_rank(*t))
            .unwrap_or(Tone::Ok);
        Some((
            c.iter()
                .map(|p| p.0.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
            tone,
        ))
    } else {
        Some(("Envoyé tel quel".to_string(), Tone::Ok))
    };
    // Une étiquette par conversion (bits, fréquence).
    let labels3: Vec<(String, Tone)> = match (&arrow3, &conversion) {
        (Some(_), Some(parts)) if !bitstream && void.is_empty() && !parts.is_empty() => {
            parts.clone()
        }
        (Some((t, tone)), _) => vec![(t.clone(), *tone)],
        _ => Vec::new(),
    };
    stages.push(Stage {
        step: "3 · Sortie",
        via: output_via(win),
        codec_badge: None,
        aside: String::new(),
        title: win.device_name.clone(),
        line: {
            let what = if declared_by_windows {
                "Enceintes cochées dans Windows"
            } else {
                "Installation déclarée"
            };
            match declared {
                Some(d) if void.is_empty() => format!("{what} : {} · conforme", d.label()),
                Some(d) => format!("{what} : {}", d.label()),
                None if win.spatial.is_some() => "Installation : rendu par l'audio spatial".into(),
                None => "Installation non déclarée (speakers = \"auto\")".into(),
            }
        },
        sub: {
            let mut sub: Vec<String> = Vec::new();
            if let Some(d) = dev.filter(|_| !bitstream) {
                sub.push(format!(
                    "Format envoyé au pilote : {} · {}",
                    d.describe(),
                    khz(d.sample_rate)
                ));
            }
            if let Some(sp) = &win.spatial {
                sub.push(format!("Audio spatial : {}", sp.name));
            }
            if let Some(n) = virtual_headset(win, out_mask) {
                sub.push(n);
            }
            sub.join(" · ")
        },
        arrow: arrow3,
        labels: labels3,
        icon: win.port.map(StageIcon::Port).unwrap_or_default(),
    });

    // ---- Alertes -----------------------------------------------------------
    let mut warnings = Vec::new();
    if !void.is_empty() {
        warnings.push((
            format!(
                "{} portent du son mais {} ({}) n'a pas d'enceinte pour eux. Selon l'ampli, ils sont redistribués ou perdus. Règle Windows sur ta vraie installation.",
                names(&void),
                if declared_by_windows {
                    "la liste d'enceintes cochées dans Windows"
                } else {
                    "ton installation"
                },
                declared.map(|d| d.label()).unwrap_or_default()
            ),
            Tone::Bad,
        ));
    }
    if !merged.is_empty() {
        // Dosage du mélange : celui de VLC 3 est connu (module « simple » :
        // 7.x → 5.x fait la moyenne latérale + arrière, ×0,5 chacune).
        let src_n = source_mask.map(u32::count_ones).unwrap_or(0);
        let vlc_7_to_5 = source.as_ref().is_some_and(|s| s.status.player == "VLC")
            && src_n >= 7
            && out_mask.count_ones() == 6;
        let dose = if vlc_7_to_5 {
            let into: Vec<u32> = merged
                .iter()
                .flat_map(|b| channels::merge_targets(*b, out_mask))
                .collect();
            format!(
                "VLC en fait la moyenne avec {} (×0,5 chacun, soit −6 dB)",
                names(&into)
            )
        } else {
            "le dosage (souvent −3 à −6 dB) dépend du logiciel qui mélange".to_string()
        };
        warnings.push((
            format!(
                "{} de la source sont mélangés dans d'autres canaux : {dose}. Normal si tu as moins d'enceintes ; sinon règle Windows en {}.",
                names(&merged),
                source_mask.map(|m| Layout::from_mask(m).label()).unwrap_or_default()
            ),
            Tone::Warn,
        ));
    }
    if bitstream_confirmed {
        warnings.push((
            "Constaté : pendant la lecture d'un format Dolby/DTS, une appli tient la sortie en mode exclusif. Le lecteur envoie presque sûrement le flux tel quel à l'ampli (un décodage en PCM exclusif donnerait le même signe). Pas de niveau par canal en bitstream.".into(),
            Tone::Bitstream,
        ));
    } else if bitstream {
        warnings.push((
            "Déduit : format Dolby/DTS en lecture et aucun son dans le mixeur. Pas de niveau par canal en bitstream.".into(),
            Tone::Bitstream,
        ));
    } else if exclusive_seen && playing {
        warnings.push((
            "La sortie est prise en mode exclusif : le lecteur contourne le mixeur Windows (sortie « bit-perfect »). AudioPulse ne voit pas ses niveaux.".into(),
            Tone::Info,
        ));
    } else if muted_player && source.is_some() {
        warnings.push((
            "Lecture en cours mais aucun son dans le mixeur, et la sortie n'est pas en mode exclusif : lecteur muet, volume à zéro ou son envoyé vers un autre périphérique.".into(),
            Tone::Info,
        ));
    }
    // Faux surround mesuré sur la sortie.
    if !copies.is_empty() {
        let in_source = source_mask.map(|sm| copied_mask & sm).unwrap_or(0);
        let mean = copies.iter().map(|c| c.corr).sum::<f32>() / copies.len() as f32;
        let corr = format!("{:.2}", mean).replace('.', ",");
        if in_source != 0 {
            warnings.push((
                format!(
                    "Faux surround dans la piste : {} (corrélation {corr}). Ces canaux existent dans le fichier mais ne font que recopier les autres.",
                    copies_text(&copies)
                ),
                Tone::Info,
            ));
        } else {
            let content = Layout::from_mask(app_mask & !copied_mask).label();
            warnings.push((
                format!(
                    "Faux surround : {} (corrélation {corr}). Le son a été produit en {content} puis recopié sur {} canaux, ce n'est pas un vrai mixage {}.",
                    copies_text(&copies),
                    app_mask.count_ones(),
                    Layout::from_mask(app_mask).label()
                ),
                Tone::Info,
            ));
        }
    }
    if let Some(sp) = &win.spatial {
        let text = match sp.render {
            SpatialRender::Virtual => format!(
                "{} est actif : Windows transforme le mixage en un rendu stéréo 3D (casque ou haut-parleurs intégrés). Les canaux affichés sont ceux du mixeur, pas ce qui arrive à tes oreilles.",
                sp.name
            ),
            SpatialRender::Encoded => format!(
                "{} est actif : Windows encode le mixage dans ce format pour l'ampli. Ce qui part vers le périphérique n'est plus du PCM multicanal.",
                sp.name
            ),
            SpatialRender::Unknown => "Un format d'audio spatial est actif sur cette sortie : Windows retraite le mixage avant le périphérique.".to_string(),
        };
        warnings.push((text, Tone::Info));
    }
    if let Some((_, message, hint)) = &player_error {
        let msg = if hint.is_empty() {
            format!("{message}.")
        } else {
            format!("{message}. {hint}")
        };
        warnings.push((msg, Tone::Warn));
    }
    if let Some(e) = &win.error {
        warnings.push((e.clone(), Tone::Warn));
    }

    // ---- Tooltip -----------------------------------------------------------
    let mut lines: Vec<String> = Vec::new();
    lines.push(match (&source, &player_error) {
        (Some(s), _) => {
            let mut l = format!(
                "{} ▶ {}",
                s.status.player,
                format_short(&s.codec, s.immersive)
            );
            if let Some(m) = s.mask {
                l.push(' ');
                l.push_str(&Layout::from_mask(m).label());
            }
            if cfg.ui.show_sample_rate {
                if let Some(sr) = s.sample_rate {
                    l.push_str(&format!(" · {}", khz(sr)));
                }
            }
            if bitstream {
                l.push_str(" (bitstream)");
            }
            l
        }
        (None, Some((player, message, _))) => format!("{player} : {message}"),
        (None, None) => match loudest.filter(|a| a.peak > ACTIVE_THRESHOLD) {
            Some(a) if app_mask != 0 && (focus_recent.is_some() || focus_levels.is_some()) => {
                format!("{} ▶ {}", a.name, Layout::from_mask(app_mask).label())
            }
            Some(a) => format!("{} ▶ son actif", a.name),
            None if silence => "Silence".to_string(),
            None => "Aucune appli n'émet de son".to_string(),
        },
    });
    lines.push(if bitstream {
        "Windows : mixeur contourné".to_string()
    } else if cfg.ui.show_sample_rate {
        format!(
            "Windows : {} canaux · {}",
            out_pos.len(),
            khz(mix.sample_rate)
        )
    } else {
        format!("Windows : {} canaux", out_pos.len())
    });
    if !void.is_empty() {
        lines.push(format!("✕ {} sans enceinte", names(&void)));
    } else if !merged.is_empty() {
        lines.push(format!("↓ {} fusionnés", names(&merged)));
    } else if let Some((from, to)) = &upmix {
        if source.is_none() && copied_mask != 0 {
            lines.push(format!("↑ Faux surround {from} → {to}"));
        } else {
            lines.push(format!("↑ Upmix {from} → {to}"));
        }
    }
    if let Some(sp) = &win.spatial {
        lines.push(format!("Spatial : {}", sp.name));
    }
    if cfg.ui.show_device_name {
        lines.push(format!("Sortie : {}", win.device_name));
    }
    let tooltip = fit_tooltip(lines.clone(), TOOLTIP_MAX);

    let menu_header = {
        let first = lines.first().cloned().unwrap_or_default();
        truncate(&format!("{first} → {}", win.device_name), 70)
    };

    let status_line = match situation {
        Situation::Void => format!("{} canaux sans enceinte", void.len()),
        Situation::Merged => format!("{} canaux fusionnés", merged.len()),
        Situation::Bitstream => "Bitstream".into(),
        Situation::Upmix if source.is_none() && copied_mask != 0 => "Faux surround".into(),
        Situation::Upmix => "Upmix".into(),
        Situation::Silence => "Silence".into(),
        Situation::Normal if playing => "Lecture".into(),
        Situation::Normal => "Actif".into(),
    };

    let mut summary = String::from("AudioPulse Tray\n");
    for st in &stages {
        if let Some((a, _)) = &st.arrow {
            summary.push_str(&format!("  ↓ {a}\n"));
        }
        summary.push_str(&format!("{} [{}] : {}", st.step, st.via, st.title));
        if !st.line.is_empty() {
            summary.push_str(&format!(" — {}", st.line));
        }
        summary.push('\n');
    }
    for (w, _) in &warnings {
        summary.push_str(&format!("! {w}\n"));
    }

    // ---- Badges HDR -----------------------------------------------------------
    let film = chosen
        .filter(|s| s.state != PlayState::Stopped)
        .map(|s| s.video.labels())
        .unwrap_or_default();
    if !film.is_empty() {
        let screen = match inp.hdr_on {
            Some(true) => " (Windows en HDR)",
            Some(false) => " (Windows en SDR)",
            None => "",
        };
        summary.push_str(&format!("Image : {}{screen}\n", film.join(", ")));
    }
    let hdr = if cfg.ui.show_hdr {
        hdr_badges(&film, inp.hdr_on)
    } else {
        Vec::new()
    };

    // ---- Pistes du média ------------------------------------------------------
    let tracks: Vec<TrackRow> = match &source {
        Some(src) if src.status.audio.len() > 1 || src.status.active.is_some() => {
            let st = src.status;
            st.audio
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let mut label = a.name.trim().to_string();
                    if label.is_empty()
                        || label.starts_with("Stream ")
                        || label.starts_with("Flux ")
                    {
                        label = match &a.language {
                            Some(l) => format!("Piste {} · {l}", i + 1),
                            None => format!("Piste {}", i + 1),
                        };
                    }
                    let mut d = format_name(&a.codec, a.immersive);
                    if let Some(m) = a.channel_mask {
                        d.push(' ');
                        d.push_str(&Layout::from_mask(m).label());
                    }
                    if let Some(sr) = a.sample_rate {
                        d.push_str(&format!(" · {}", khz(sr)));
                    }
                    if let Some(b) = a.bitrate_kbps {
                        let approx = if a.bitrate_estimated { "≈ " } else { "" };
                        d.push_str(&format!(" · {approx}{b} kbps"));
                    }
                    TrackRow {
                        label,
                        detail: d,
                        active: st.active == Some(i),
                        assumed: st.active.is_none() && i == 0,
                    }
                })
                .collect()
        }
        _ => Vec::new(),
    };

    // ---- Plan de la pièce -----------------------------------------------------
    let level_of = |bit: u32| -> f32 {
        let i = out_pos.iter().position(|b| *b == bit);
        match (i, focus_levels) {
            (Some(i), Some(l)) => l.get(i).copied().unwrap_or(0.0),
            (Some(i), None) => win.peaks.get(i).copied().unwrap_or(0.0),
            (None, _) => 0.0,
        }
        .clamp(0.0, 1.0)
    };
    let room: Vec<RoomTile> = if bitstream {
        Vec::new()
    } else {
        map.iter()
            .filter_map(|r| match (&r.route, r.windows, r.source) {
                (Route::Merged(_), _, Some(src)) => Some(RoomTile {
                    bit: src,
                    level: 0.0,
                    kind: TileKind::Merged(channels::merge_targets(src, out_mask)),
                }),
                (route, Some(w), _) => {
                    let level = level_of(w);
                    let on = if focus_recent.is_some() || focus_levels.is_some() {
                        app_mask & w != 0
                    } else {
                        level > ACTIVE_THRESHOLD
                    };
                    let kind = if !on {
                        TileKind::Off
                    } else if *route == Route::Void {
                        TileKind::Void
                    } else if (source_mask.is_some() && r.source.is_none())
                        || (source_mask.is_none() && copied_mask & w != 0)
                    {
                        TileKind::Upmix
                    } else {
                        TileKind::Active
                    };
                    Some(RoomTile {
                        bit: w,
                        level,
                        kind,
                    })
                }
                _ => None,
            })
            .collect()
    };
    let room_title = {
        let left = match (focus_app, focus_levels) {
            (Some(a), Some(_)) => format!("Canaux de {}", a.name),
            _ => "Canaux de la sortie Windows".to_string(),
        };
        let right = match source_mask {
            Some(m) => format!(
                "source {} → Windows {}",
                Layout::from_mask(m).label(),
                out_layout.label()
            ),
            None => format!("Windows {}", out_layout.label()),
        };
        (left, right)
    };

    let sig = Signature {
        source: lines.first().cloned().unwrap_or_default(),
        out_label: out_layout.label(),
        out_channels: out_layout.total(),
        device: win.device_name.clone(),
    };

    Snapshot {
        situation,
        partial,
        badge,
        heights,
        status_line,
        stages,
        map,
        tracks,
        room,
        room_title,
        declared_label: declared.map(|d| d.label()),
        meters: if bitstream {
            meters
                .into_iter()
                .map(|m| Meter { level: 0.0, ..m })
                .collect()
        } else {
            meters
        },
        warnings,
        apps: {
            let mut a: Vec<AppActivity> = win
                .apps
                .iter()
                .filter(|a| a.peak > ACTIVE_THRESHOLD)
                .cloned()
                .collect();
            a.sort_by(|x, y| y.peak.total_cmp(&x.peak));
            a.truncate(5);
            a
        },
        tooltip,
        summary,
        menu_header,
        history: Vec::new(),
        hdr,
        notify: None,
        notify_id: 0,
        sig,
    }
}

/// « SL ← FL, SR ← FR ».
fn copies_text(c: &[crate::surround::Copy]) -> String {
    c.iter()
        .map(|c| format!("{} ← {}", channels::short_name(c.bit), c.from))
        .collect::<Vec<_>>()
        .join(", ")
}

fn tone_rank(t: Tone) -> u8 {
    match t {
        Tone::Ok => 0,
        Tone::Info => 1,
        Tone::Bitstream => 2,
        Tone::Warn => 3,
        Tone::Bad => 4,
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Raccourcit la ligne la plus longue jusqu'à tenir dans `max` caractères
/// UTF-16 (l'unité de `szTip`), pour ne jamais être tronqué n'importe où.
pub fn fit_tooltip(mut lines: Vec<String>, max: usize) -> String {
    let len16 = |l: &Vec<String>| l.join("\n").encode_utf16().count();
    while len16(&lines) > max {
        let (idx, longest) = lines
            .iter()
            .enumerate()
            .map(|(i, l)| (i, l.chars().count()))
            .max_by_key(|x| x.1)
            .unwrap_or((0, 0));
        if longest <= 12 {
            lines.pop();
            continue;
        }
        let over = len16(&lines) - max;
        let keep = longest.saturating_sub(over + 1).max(10);
        lines[idx] = truncate(&lines[idx], keep);
    }
    lines.join("\n")
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::channels::{MASK_5_1, MASK_7_1, MASK_STEREO};

    fn win(mask: u32, peaks: &[f32], apps: &[(&str, f32)]) -> WindowsAudio {
        WindowsAudio {
            device_name: "Ampli AV (HDMI)".into(),
            device_id: "x".into(),
            mix: Some(SampleFormat {
                channel_mask: mask,
                channels: mask.count_ones() as u16,
                sample_rate: 48000,
                bits: 32,
                float: true,
            }),
            device_format: None,
            output_kind: None,
            port: None,
            peaks: peaks.to_vec(),
            recent: Vec::new(),
            apps: apps
                .iter()
                .enumerate()
                .map(|(i, (n, p))| AppActivity {
                    name: n.to_string(),
                    pid: i as u32,
                    peak: *p,
                    channels: Vec::new(),
                    recent: Vec::new(),
                })
                .collect(),
            error: None,
            ..Default::default()
        }
    }

    fn vlc(codec: Codec, mask: u32, sr: u32) -> Vec<PlayerProbe> {
        vec![PlayerProbe::Ok(PlayerStatus {
            player: "VLC".into(),
            exe_prefix: "vlc".into(),
            via: "HTTP".into(),
            track_note: None,
            active: None,
            file: None,
            video: Default::default(),
            state: PlayState::Playing,
            title: Some("film.mkv".into()),
            audio: vec![AudioStream {
                name: "Stream 1".into(),
                codec,
                channel_mask: Some(mask),
                sample_rate: Some(sr),
                bitrate_kbps: None,
                language: Some("French".into()),
                ..Default::default()
            }],
        })]
    }

    #[test]
    fn device_format_ends_the_story() {
        let cfg = Config::default();
        let mut v = vlc(Codec::DtsHdMa, MASK_5_1, 48000);
        if let PlayerProbe::Ok(st) = &mut v[0] {
            st.audio[0].bit_depth = Some(16);
        }
        let mut w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        w.device_format = Some(SampleFormat {
            channel_mask: MASK_5_1,
            channels: 6,
            sample_rate: 48000,
            bits: 24,
            float: false,
        });
        let s = run(&cfg, &v, &w);
        assert_eq!(
            s.stages[1].arrow.as_ref().unwrap().0,
            "Décodé en PCM 16 bits → flottant 32 bits | Sans perte | Canaux inchangés"
        );
        assert_eq!(
            s.stages[2].arrow.as_ref().unwrap().0,
            "Flottant 32 bits → entier 24 bits · Sans perte pour une source 16 bits"
        );
        assert_eq!(
            s.stages[2].sub,
            "Format envoyé au pilote : PCM entier 24 bits · 48 kHz"
        );
    }

    fn run(cfg: &Config, v: &[PlayerProbe], w: &WindowsAudio) -> Snapshot {
        analyze(&Inputs {
            cfg,
            players: v,
            win: w,
            silent_for: Duration::ZERO,
            hdr_on: None,
        })
    }

    #[test]
    fn normal_film() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &vlc(Codec::Eac3, MASK_5_1, 48000),
            &win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]),
        );
        assert_eq!(s.situation, Situation::Normal);
        assert_eq!(s.badge, "5.1");
        assert!(
            s.tooltip
                .starts_with("VLC ▶ Dolby Digital Plus 5.1 · 48 kHz"),
            "{}",
            s.tooltip
        );
        assert!(s.tooltip.encode_utf16().count() <= TOOLTIP_MAX);
    }

    #[test]
    fn seven_one_on_five_one_is_merged() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &vlc(Codec::Dts, MASK_7_1, 48000),
            &win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]),
        );
        assert_eq!(s.situation, Situation::Merged);
        assert!(s.tooltip.contains("↓ BL, BR fusionnés"), "{}", s.tooltip);
        let arrow = s.stages[1].arrow.as_ref().unwrap();
        assert_eq!(arrow.1, Tone::Warn);
        assert_eq!(arrow.0, "VLC : downmix 7.1 → 5.1 | BL → SL | BR → SR");
        // Une étiquette = une info.
        let labels: Vec<&str> = s.stages[1].labels.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(labels, ["VLC : downmix 7.1 → 5.1", "BL → SL", "BR → SR"]);
        assert!(s.stages[1].labels.iter().all(|l| l.1 == Tone::Warn));
        assert_eq!(s.stages[1].icon, StageIcon::System);
        assert_eq!(s.stages[0].title, "DTS 7.1 → 5.1");
        assert!(
            s.warnings.iter().any(|w| w
                .0
                .contains("VLC en fait la moyenne avec SL, SR (×0,5 chacun, soit −6 dB)")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn seven_one_mix_with_declared_five_one_is_void() {
        let mut cfg = Config::default();
        cfg.speakers = "5.1".into();
        let s = run(
            &cfg,
            &vlc(Codec::Dts, MASK_7_1, 48000),
            &win(MASK_7_1, &[0.5; 8], &[("vlc.exe", 0.5)]),
        );
        assert_eq!(s.situation, Situation::Void);
        assert!(
            s.tooltip.contains("✕ BL, BR sans enceinte"),
            "{}",
            s.tooltip
        );
    }

    #[test]
    fn bitstream_is_inferred() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &vlc(Codec::TrueHd, MASK_7_1, 48000),
            &win(MASK_5_1, &[0.0; 6], &[]),
        );
        assert_eq!(s.situation, Situation::Bitstream);
        assert_eq!(s.badge, "7.1");
        assert!(s.map.is_empty());
    }

    #[test]
    fn exclusive_confirms_bitstream() {
        let cfg = Config::default();
        let mut w = win(MASK_5_1, &[0.0; 6], &[]);
        w.exclusive = Some(true);
        let s = run(&cfg, &vlc(Codec::TrueHd, MASK_7_1, 48000), &w);
        assert_eq!(s.situation, Situation::Bitstream);
        assert_eq!(s.stages[1].title, "Contourné : sortie en mode exclusif");
        assert!(s.warnings.iter().any(|w| w.0.starts_with("Constaté")));
    }

    #[test]
    fn no_exclusive_means_no_bitstream() {
        let cfg = Config::default();
        let mut w = win(MASK_5_1, &[0.0; 6], &[]);
        w.exclusive = Some(false);
        let s = run(&cfg, &vlc(Codec::TrueHd, MASK_7_1, 48000), &w);
        assert_ne!(s.situation, Situation::Bitstream);
        assert!(s.warnings.iter().any(|w| w.0.contains("lecteur muet")));
    }

    #[test]
    fn exclusive_pcm_is_reported() {
        let cfg = Config::default();
        let mut w = win(MASK_STEREO, &[0.0; 2], &[]);
        w.exclusive = Some(true);
        let s = run(&cfg, &vlc(Codec::Flac, MASK_STEREO, 96000), &w);
        assert_ne!(s.situation, Situation::Bitstream);
        assert!(s.warnings.iter().any(|w| w.0.contains("bit-perfect")));
    }

    #[test]
    fn windows_speakers_replace_auto() {
        let cfg = Config::default();
        let mut w = win(MASK_7_1, &[0.5; 8], &[("game.exe", 0.5)]);
        w.physical_speakers = Some(MASK_5_1);
        let s = run(&cfg, &[], &w);
        assert_eq!(s.situation, Situation::Void);
        assert!(s.stages[2]
            .line
            .starts_with("Enceintes cochées dans Windows : 5.1"));
        // La config garde la main.
        let mut cfg = Config::default();
        cfg.speakers = "7.1".into();
        let s = run(&cfg, &[], &w);
        assert_ne!(s.situation, Situation::Void);
        // Audio spatial : pas de « vide » d'après les enceintes Windows.
        let mut w2 = w.clone();
        w2.spatial = Some(Spatial {
            name: "Windows Sonic for Headphones".into(),
            render: SpatialRender::Virtual,
        });
        w2.physical_speakers = Some(MASK_STEREO);
        let s = run(&Config::default(), &[], &w2);
        assert_ne!(s.situation, Situation::Void);
        assert!(s.warnings.iter().any(|w| w.0.starts_with("Windows Sonic")));
        assert_eq!(
            s.stages[2].sub,
            "Audio spatial : Windows Sonic for Headphones"
        );
        assert!(
            s.tooltip.contains("Spatial : Windows Sonic"),
            "{}",
            s.tooltip
        );
    }

    fn report(copies: &[(u32, &'static str)]) -> crate::surround::SurroundReport {
        crate::surround::SurroundReport {
            copies: copies
                .iter()
                .map(|(b, f)| crate::surround::Copy {
                    bit: *b,
                    from: f,
                    corr: 0.99,
                })
                .collect(),
            independent: 0,
            windows: 10,
        }
    }

    #[test]
    fn copied_surrounds_are_fake_surround() {
        use crate::channels::{FC, SL, SR};
        let cfg = Config::default();
        let mut w = win(MASK_5_1, &[0.5; 6], &[("game.exe", 0.5)]);
        w.surround = Some(report(&[(SL, "FL"), (SR, "FR"), (FC, "FL+FR")]));
        let s = run(&cfg, &[], &w);
        assert_eq!(s.situation, Situation::Upmix);
        assert_eq!(s.status_line, "Faux surround");
        assert!(
            s.tooltip.contains("↑ Faux surround 2.1 → 5.1"),
            "{}",
            s.tooltip
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.0.starts_with("Faux surround : SL ← FL")));
        let up: Vec<u32> = s
            .room
            .iter()
            .filter(|t| t.kind == TileKind::Upmix)
            .map(|t| t.bit)
            .collect();
        assert_eq!(up.len(), 3);
        // Deux applis en même temps : la capture ne dit pas laquelle copie.
        let mut w2 = win(
            MASK_5_1,
            &[0.5; 6],
            &[("game.exe", 0.5), ("discord.exe", 0.2)],
        );
        w2.surround = w.surround.clone();
        let s = run(&cfg, &[], &w2);
        assert_eq!(s.situation, Situation::Normal);
    }

    #[test]
    fn upmix_says_how() {
        use crate::channels::{SL, SR};
        let cfg = Config::default();
        let mut w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        w.surround = Some(report(&[(SL, "FL"), (SR, "FR")]));
        let s = run(&cfg, &vlc(Codec::Aac, MASK_STEREO, 48000), &w);
        let arrow = &s.stages[1].arrow.as_ref().unwrap().0;
        assert!(
            arrow.contains("Upmix 2.0 → 5.1 (par copie : SL ← FL, SR ← FR)"),
            "{arrow}"
        );
    }

    #[test]
    fn fake_channels_inside_track() {
        use crate::channels::{BL, BR};
        let cfg = Config::default();
        let mut w = win(MASK_7_1, &[0.5; 8], &[("vlc.exe", 0.5)]);
        w.surround = Some(report(&[(BL, "SL"), (BR, "SR")]));
        let s = run(&cfg, &vlc(Codec::DtsHdMa, MASK_7_1, 48000), &w);
        assert!(s
            .warnings
            .iter()
            .any(|w| w.0.starts_with("Faux surround dans la piste : BL ← SL")));
    }

    #[test]
    fn upmix_stereo_source() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &vlc(Codec::Aac, MASK_STEREO, 48000),
            &win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]),
        );
        assert_eq!(s.situation, Situation::Upmix);
        assert!(s.tooltip.contains("↑ Upmix 2.0 → 5.1"));
    }

    #[test]
    fn resampling_is_reported() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &vlc(Codec::Flac, MASK_STEREO, 44100),
            &win(MASK_STEREO, &[0.5; 2], &[("vlc.exe", 0.5)]),
        );
        assert!(s.stages[1]
            .arrow
            .as_ref()
            .unwrap()
            .0
            .contains("44,1 kHz → 48 kHz"));
    }

    #[test]
    fn hdr_badges_follow_film_and_screen() {
        let mut cfg = Config::default();
        let mut players = vlc(Codec::Eac3, MASK_5_1, 48000);
        let w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        let run = |cfg: &Config, players: &[PlayerProbe], hdr_on| {
            analyze(&Inputs {
                cfg,
                players,
                win: &w,
                silent_for: Duration::ZERO,
                hdr_on,
            })
        };
        assert!(run(&cfg, &players, Some(false)).hdr.is_empty());
        assert_eq!(run(&cfg, &players, Some(true)).hdr, [("HDR", true)]);
        if let PlayerProbe::Ok(s) = &mut players[0] {
            s.video.dolby_vision = true;
        }
        let s = run(&cfg, &players, Some(true));
        assert_eq!(s.hdr, [("HDR", true), ("Dolby Vision", true)]);
        let s = run(&cfg, &players, Some(false));
        assert_eq!(s.hdr, [("Dolby Vision", false)]);
        assert!(s.summary.contains("Image : Dolby Vision (Windows en SDR)"));
        cfg.ui.show_hdr = false;
        assert!(run(&cfg, &players, Some(true)).hdr.is_empty());
    }

    #[test]
    fn windows_only_and_silence() {
        let cfg = Config::default();
        let w = win(MASK_7_1, &[0.0; 8], &[]);
        let s = analyze(&Inputs {
            cfg: &cfg,
            players: &[],
            win: &w,
            silent_for: Duration::from_secs(10),
            hdr_on: None,
        });
        assert_eq!(s.situation, Situation::Silence);
        assert_eq!(s.badge, "7.1");
        let w = win(MASK_7_1, &[0.4; 8], &[("game.exe", 0.4)]);
        let s = run(&cfg, &[], &w);
        assert_eq!(s.situation, Situation::Normal);
        assert!(s.tooltip.starts_with("game.exe ▶ son actif"));
    }

    #[test]
    fn vlc_error_is_partial() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &[PlayerProbe::Err {
                player: "VLC".into(),
                message: "mot de passe VLC à renseigner".into(),
                hint: String::new(),
            }],
            &win(MASK_STEREO, &[0.3; 2], &[("vlc.exe", 0.3)]),
        );
        assert!(s.partial);
        assert!(s.tooltip.starts_with("VLC : mot de passe"));
    }

    #[test]
    fn tooltip_always_fits() {
        let long = "x".repeat(200);
        let t = fit_tooltip(
            vec![long.clone(), "Windows : 8 canaux".into(), long],
            TOOLTIP_MAX,
        );
        assert!(t.encode_utf16().count() <= TOOLTIP_MAX);
        assert!(t.contains("Windows : 8 canaux"));
    }

    fn with_channels(mut w: WindowsAudio, name: &str, ch: &[f32]) -> WindowsAudio {
        for a in &mut w.apps {
            if a.name == name {
                a.channels = ch.to_vec();
            }
        }
        w
    }

    #[test]
    fn app_channels_without_player() {
        let cfg = Config::default();
        // Le mixeur est en 5.1 mais l'appli ne remplit que l'avant.
        let w = with_channels(
            win(
                MASK_5_1,
                &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
                &[("vlc.exe", 0.5)],
            ),
            "vlc.exe",
            &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
        );
        let s = run(&cfg, &[], &w);
        assert_eq!(s.stages[0].line, "Remplit FL, FR : 2.0");
        assert_eq!(s.stages[0].via, "canaux mesurés");
        assert_eq!(s.room_title.0, "Canaux de vlc.exe");
        let on: Vec<u32> = s
            .room
            .iter()
            .filter(|t| t.kind == TileKind::Active)
            .map(|t| t.bit)
            .collect();
        assert_eq!(on, vec![channels::FL, channels::FR]);
    }

    #[test]
    fn room_shows_merge_arrows_7_1_into_5_1_back() {
        let cfg = Config::default();
        let back = channels::MASK_5_1_BACK;
        let w = with_channels(
            win(back, &[0.5; 6], &[("vlc.exe", 0.5)]),
            "vlc.exe",
            &[0.5; 6],
        );
        let s = run(&cfg, &vlc(Codec::Dts, MASK_7_1, 48000), &w);
        assert_eq!(s.situation, Situation::Merged);
        let merged: Vec<(u32, Vec<u32>)> = s
            .room
            .iter()
            .filter_map(|t| match &t.kind {
                TileKind::Merged(to) => Some((t.bit, to.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            merged,
            vec![
                (channels::SL, vec![channels::BL]),
                (channels::SR, vec![channels::BR])
            ]
        );
        assert_eq!(s.room_title.1, "source 7.1 → Windows 5.1");
    }

    #[test]
    fn upmix_judged_on_player_channels_only() {
        let cfg = Config::default();
        // Un jeu remplit tout le 5.1, VLC (stéréo) seulement l'avant : pas d'upmix.
        let w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.2), ("game.exe", 0.6)]);
        let w = with_channels(w, "vlc.exe", &[0.2, 0.2, 0.0, 0.0, 0.0, 0.0]);
        let w = with_channels(w, "game.exe", &[0.6; 6]);
        let s = run(&cfg, &vlc(Codec::Aac, MASK_STEREO, 48000), &w);
        assert_ne!(s.situation, Situation::Upmix);
        // VLC remplit les 6 canaux d'une source stéréo : upmix, tuiles en bleu.
        let w = with_channels(
            win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]),
            "vlc.exe",
            &[0.5; 6],
        );
        let s = run(&cfg, &vlc(Codec::Aac, MASK_STEREO, 48000), &w);
        assert_eq!(s.situation, Situation::Upmix);
        assert_eq!(
            s.room.iter().filter(|t| t.kind == TileKind::Upmix).count(),
            4
        );
    }

    #[test]
    fn unknown_player_is_a_hint_not_partial() {
        let cfg = Config::default();
        let s = run(
            &cfg,
            &[PlayerProbe::Unknown {
                player: "VLC".into(),
                hint: "Piste exacte : clic droit › Installer le module VLC".into(),
            }],
            &win(MASK_STEREO, &[0.3; 2], &[("vlc.exe", 0.3)]),
        );
        assert!(!s.partial);
        assert!(s.stages[0].sub.contains("Installer le module VLC"));
    }

    #[test]
    fn track_list_marks_played_track() {
        let cfg = Config::default();
        let mut v = vlc(Codec::Ac3, MASK_STEREO, 48000);
        if let PlayerProbe::Ok(st) = &mut v[0] {
            let mut vo = st.audio[0].clone();
            vo.codec = Codec::Dts;
            vo.channel_mask = Some(MASK_7_1);
            vo.name = "VO 7.1 - [Anglais]".into();
            st.audio.push(vo);
            st.active = Some(1);
        }
        let w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        let s = run(&cfg, &v, &w);
        assert_eq!(s.tracks.len(), 2);
        assert!(!s.tracks[0].active && s.tracks[1].active);
        assert_eq!(s.tracks[1].detail, "DTS 7.1 · 48 kHz");
        assert_eq!(s.tracks[0].label, "Piste 1 · French");
        // La piste jouée (7.1) pilote l'analyse : fusion vers le 5.1.
        assert_eq!(s.situation, Situation::Merged);
    }

    #[test]
    fn badge_follows_used_channels_not_mixer() {
        let cfg = Config::default();
        // YouTube en stéréo sur un mixeur 5.1 : l'icône dit 2.0.
        let w = with_channels(
            win(
                MASK_5_1,
                &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
                &[("firefox.exe", 0.5)],
            ),
            "firefox.exe",
            &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
        );
        let s = run(&cfg, &[], &w);
        assert_eq!(s.badge, "2.0");
        assert!(s.tooltip.starts_with("firefox.exe ▶ 2.0"), "{}", s.tooltip);
        // Film 5.1, caisson muet en ce moment mais actif il y a peu : 5.1.
        let mut w = with_channels(
            win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]),
            "vlc.exe",
            &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5],
        );
        w.apps[0].recent = vec![true; 6];
        let s = run(&cfg, &[], &w);
        assert_eq!(s.badge, "5.1");
        assert_eq!(s.stages[0].line, "Remplit 6 canaux : 5.1");
        // Rien ne joue : format du mixeur.
        let s = run(&cfg, &[], &win(MASK_5_1, &[0.0; 6], &[]));
        assert_eq!(s.badge, "5.1");
    }

    #[test]
    fn badge_follows_source_track_when_known() {
        let cfg = Config::default();
        // DD+ 5.1 : le caisson se tait, l'icône reste 5.1.
        let w = with_channels(
            win(
                MASK_5_1,
                &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5],
                &[("vlc.exe", 0.5)],
            ),
            "vlc.exe",
            &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5],
        );
        let mut v = vlc(Codec::Eac3, MASK_5_1, 48000);
        if let PlayerProbe::Ok(st) = &mut v[0] {
            st.audio[0].bitrate_kbps = Some(640);
            st.audio[0].rate_mode = Some(RateMode::Cbr);
        }
        let s = run(&cfg, &v, &w);
        assert_eq!(s.badge, "5.1");
        assert_eq!(s.stages[0].title, "Dolby Digital Plus (E-AC3) 5.1");
        assert_eq!(s.stages[0].line, "6 canaux · 48 kHz · 640 kbps CBR");
    }

    #[test]
    fn player_downmix_is_reported() {
        let cfg = Config::default();
        let mut v = vlc(Codec::Dts, MASK_7_1, 48000);
        if let PlayerProbe::Ok(st) = &mut v[0] {
            st.audio[0].decoded_mask = Some(MASK_STEREO);
        }
        let s = run(&cfg, &v, &win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]));
        let a = &s.stages[1].arrow.as_ref().unwrap().0;
        assert!(a.contains("VLC : downmix 7.1 → 5.1"), "{a}");
    }

    #[test]
    fn headset_71_is_virtualized() {
        let cfg = Config::default();
        let mut w = win(MASK_7_1, &[0.5; 8], &[("vlc.exe", 0.5)]);
        w.output_kind = Some("Casque".into());
        let s = run(&cfg, &[], &w);
        assert_eq!(s.stages.last().unwrap().via, "Casque");
        assert!(
            s.stages
                .last()
                .unwrap()
                .sub
                .contains("Casque 7.1 : 8 canaux virtualisés en 2"),
            "{}",
            s.stages.last().unwrap().sub
        );
        // Casque stéréo : rien à dire.
        let mut w = win(MASK_STEREO, &[0.5; 2], &[("vlc.exe", 0.5)]);
        w.output_kind = Some("Casque".into());
        let s = run(&cfg, &[], &w);
        assert!(!s.stages.last().unwrap().sub.contains("virtualisés"));
    }

    #[test]
    fn usb_headset_declared_as_speakers() {
        let cfg = Config::default();
        let mut w = win(MASK_7_1, &[0.5; 8], &[("vlc.exe", 0.5)]);
        w.output_kind = Some("Enceintes".into());
        w.device_name = "Casque JBL Quantum 400 (JBL Quantum 400 Game)".into();
        let s = run(&cfg, &[], &w);
        assert_eq!(s.stages.last().unwrap().via, "Casque");
        assert!(s
            .stages
            .last()
            .unwrap()
            .sub
            .contains("Casque 7.1 : 8 canaux"));
    }

    #[test]
    fn khz_format() {
        assert_eq!(khz(48000), "48 kHz");
        assert_eq!(khz(44100), "44,1 kHz");
        assert_eq!(khz(88200), "88,2 kHz");
    }

    #[test]
    fn device_conversion_labels_are_split() {
        let cfg = Config::default();
        let mut w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        w.device_format = Some(SampleFormat {
            channel_mask: MASK_5_1,
            channels: 6,
            sample_rate: 44100,
            bits: 24,
            float: false,
        });
        w.port = Some(Port::Hdmi);
        let s = run(&cfg, &vlc(Codec::Eac3, MASK_5_1, 48000), &w);
        let st = &s.stages[2];
        assert_eq!(st.labels.len(), 2, "{:?}", st.labels);
        assert!(st.labels[0]
            .0
            .starts_with("Flottant 32 bits → entier 24 bits"));
        assert_eq!(st.labels[1].0, "48 kHz → 44,1 kHz");
        assert_eq!(st.via, "HDMI");
        assert_eq!(st.icon, StageIcon::Port(Port::Hdmi));
    }

    #[test]
    fn rounded_source_is_a_loss_and_track_not_in_stage_one() {
        let cfg = Config::default();
        let mut v = vlc(Codec::DtsHdMa, MASK_5_1, 48000);
        if let PlayerProbe::Ok(st) = &mut v[0] {
            st.audio[0].bit_depth = Some(24);
            st.track_note = Some("piste 1 sur 5".into());
        }
        let mut w = win(MASK_5_1, &[0.5; 6], &[("vlc.exe", 0.5)]);
        w.device_format = Some(SampleFormat {
            channel_mask: MASK_5_1,
            channels: 6,
            sample_rate: 48000,
            bits: 16,
            float: false,
        });
        let s = run(&cfg, &v, &w);
        assert!(
            !s.stages[0].sub.contains("piste 1 sur 5"),
            "{}",
            s.stages[0].sub
        );
        let labels = &s.stages[2].labels;
        assert_eq!(labels.len(), 2, "{labels:?}");
        assert_eq!(
            labels[1],
            ("Source 24 bits arrondie".to_string(), Tone::Warn)
        );
        assert_eq!(s.stages[2].arrow.as_ref().unwrap().1, Tone::Warn);
        let l2: Vec<&str> = s.stages[1].labels.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(
            l2,
            [
                "Décodé en PCM 24 bits → flottant 32 bits",
                "Sans perte",
                "Canaux inchangés"
            ]
        );
    }

    #[test]
    fn browser_stereo_on_five_one_is_lossless() {
        let cfg = Config::default();
        let w = with_channels(
            win(
                MASK_5_1,
                &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
                &[("chrome.exe", 0.5)],
            ),
            "chrome.exe",
            &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
        );
        let s = run(&cfg, &[], &w);
        let (_, tone) = s.stages[1].arrow.as_ref().expect("trait 1 → 2");
        assert_eq!(*tone, Tone::Ok);
        let l: Vec<&str> = s.stages[1].labels.iter().map(|l| l.0.as_str()).collect();
        assert_eq!(l, ["2.0 → FL, FR", "Sans perte"]);
    }
}
