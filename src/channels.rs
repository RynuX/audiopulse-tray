//! Canaux audio : masques Windows (`dwChannelMask`), noms, dispositions
//! déclarées par l'utilisateur et carte source → Windows → enceinte.
//!
//! Tout ce module est pur (aucun appel Windows) pour être testé sur n'importe
//! quelle plateforme.

/// Bits de `WAVEFORMATEXTENSIBLE::dwChannelMask` (ksmedia.h), dans l'ordre
/// où Windows range les échantillons.
pub const SPEAKERS: &[(u32, &str, &str)] = &[
    (0x1, "FL", "Avant G"),
    (0x2, "FR", "Avant D"),
    (0x4, "C", "Centre"),
    (0x8, "LFE", "Caisson"),
    (0x10, "BL", "Arrière G"),
    (0x20, "BR", "Arrière D"),
    (0x40, "FLC", "Avant centre G"),
    (0x80, "FRC", "Avant centre D"),
    (0x100, "BC", "Arrière centre"),
    (0x200, "SL", "Surround G"),
    (0x400, "SR", "Surround D"),
    (0x800, "TC", "Plafond centre"),
    (0x1000, "TFL", "Hauteur avant G"),
    (0x2000, "TFC", "Hauteur avant C"),
    (0x4000, "TFR", "Hauteur avant D"),
    (0x8000, "TBL", "Hauteur arrière G"),
    (0x10000, "TBC", "Hauteur arrière C"),
    (0x20000, "TBR", "Hauteur arrière D"),
];

pub const FL: u32 = 0x1;
pub const FR: u32 = 0x2;
pub const FC: u32 = 0x4;
pub const LFE: u32 = 0x8;
pub const BL: u32 = 0x10;
pub const BR: u32 = 0x20;
pub const FLC: u32 = 0x40;
pub const FRC: u32 = 0x80;
pub const BC: u32 = 0x100;
pub const SL: u32 = 0x200;
pub const SR: u32 = 0x400;
pub const TOP_MASK: u32 = 0x3F800;
const SURROUND_MASK: u32 = BL | BR | BC | SL | SR;

pub const MASK_MONO: u32 = FC;
pub const MASK_STEREO: u32 = FL | FR;
pub const MASK_5_1: u32 = FL | FR | FC | LFE | SL | SR;
#[allow(dead_code)] // utilisé par les tests
pub const MASK_5_1_BACK: u32 = FL | FR | FC | LFE | BL | BR;
pub const MASK_7_1: u32 = FL | FR | FC | LFE | BL | BR | SL | SR;

/// Liste des positions présentes dans un masque, dans l'ordre Windows.
pub fn positions(mask: u32) -> Vec<u32> {
    SPEAKERS
        .iter()
        .map(|s| s.0)
        .filter(|b| mask & b != 0)
        .collect()
}

pub fn short_name(bit: u32) -> &'static str {
    SPEAKERS
        .iter()
        .find(|s| s.0 == bit)
        .map(|s| s.1)
        .unwrap_or("?")
}

pub fn long_name(bit: u32) -> &'static str {
    SPEAKERS
        .iter()
        .find(|s| s.0 == bit)
        .map(|s| s.2)
        .unwrap_or("?")
}

/// Masque par défaut quand Windows ne donne qu'un nombre de canaux
/// (WAVEFORMATEX simple, sans masque).
pub fn default_mask_for_count(n: u16) -> u32 {
    match n {
        1 => MASK_MONO,
        2 => MASK_STEREO,
        3 => FL | FR | FC,
        4 => FL | FR | BL | BR,
        5 => FL | FR | FC | BL | BR,
        6 => MASK_5_1,
        8 => MASK_7_1,
        _ => {
            // Remplit dans l'ordre Windows, faute de mieux.
            SPEAKERS.iter().take(n as usize).fold(0, |m, s| m | s.0)
        }
    }
}

/// Résumé d'une disposition : principaux (hors LFE et hauteur), LFE, hauteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub main: u8,
    pub lfe: u8,
    pub top: u8,
}

impl Layout {
    pub fn from_mask(mask: u32) -> Layout {
        let main = (mask & !LFE & !TOP_MASK).count_ones() as u8;
        let lfe = (mask & LFE).count_ones() as u8;
        let top = (mask & TOP_MASK).count_ones() as u8;
        Layout { main, lfe, top }
    }

    #[allow(dead_code)] // utilisé par les tests
    pub fn total(&self) -> u8 {
        self.main + self.lfe + self.top
    }

    /// « 2.0 », « 5.1 », « 7.1.2 ».
    pub fn label(&self) -> String {
        if self.top > 0 {
            format!("{}.{}.{}", self.main, self.lfe, self.top)
        } else {
            format!("{}.{}", self.main, self.lfe)
        }
    }

    /// Libellé court pour l'icône (pas de hauteur : elle est dessinée à part).
    pub fn badge(&self) -> String {
        format!("{}.{}", self.main, self.lfe)
    }

    /// Lit « 5.1 », « 7.1.4 », « 2.0 », « 2 ». Renvoie `None` pour « auto ».
    pub fn parse(s: &str) -> Option<Layout> {
        let s = s.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("auto") {
            return None;
        }
        let parts: Vec<&str> = s.split('.').collect();
        let num = |i: usize| -> Option<u8> {
            match parts.get(i) {
                Some(p) => p.trim().parse().ok(),
                None => Some(0),
            }
        };
        let l = Layout {
            main: num(0)?,
            lfe: num(1)?,
            top: num(2)?,
        };
        if l.main == 0 || l.main > 11 || l.lfe > 2 || l.top > 8 || parts.len() > 3 {
            return None;
        }
        Some(l)
    }
}

/// Statut d'un canal dans la carte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Arrive sur une enceinte réelle.
    Ok,
    /// Absent de la sortie : mélangé dans d'autres canaux (downmix).
    Merged(String),
    /// Porte du son mais aucune enceinte déclarée ne correspond.
    Void,
    /// Canal présent mais muet.
    Silent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapRow {
    /// Canal de la source (lecteur), s'il est connu.
    pub source: Option<u32>,
    /// Canal Windows qui le porte, ou `None` s'il a été fusionné.
    pub windows: Option<u32>,
    /// Enceinte réelle (libellé), si une installation est déclarée.
    pub speaker: Option<String>,
    pub route: Route,
}

/// Où part un canal source absent de la sortie lors d'un downmix.
fn merge_target(bit: u32, out: u32) -> String {
    let pick = |cands: &[u32]| -> Option<String> {
        let names: Vec<&str> = cands
            .iter()
            .filter(|c| out & **c != 0)
            .map(|c| short_name(*c))
            .collect();
        if names.is_empty() {
            None
        } else {
            Some(names.join("+"))
        }
    };
    let left = matches!(bit, BL | SL | FLC | 0x1000 | 0x8000);
    let right = matches!(bit, BR | SR | FRC | 0x4000 | 0x20000);
    let cands: &[u32] = if left {
        &[SL, BL, FL]
    } else if right {
        &[SR, BR, FR]
    } else if bit == FC || bit == BC || bit == 0x800 || bit == 0x2000 || bit == 0x10000 {
        &[FC, FL, FR]
    } else {
        &[FL, FR]
    };
    // Premier candidat présent, sauf pour le centre qui se répartit G+D.
    if (bit == FC || bit == 0x2000) && out & FC == 0 {
        return pick(&[FL, FR]).unwrap_or_else(|| "?".into());
    }
    for c in cands {
        if out & c != 0 && *c != bit {
            return short_name(*c).to_string();
        }
    }
    pick(&[FL, FR]).unwrap_or_else(|| "?".into())
}

/// Associe les canaux Windows aux enceintes déclarées. Renvoie, pour chaque
/// position Windows, le libellé de l'enceinte ou `None` (pas d'enceinte).
pub fn assign_speakers(out: u32, declared: Layout) -> Vec<(u32, Option<String>)> {
    let mut res = Vec::new();
    let out_pos = positions(out);

    // Avant : FL/FR toujours, centre si main est impair (3.x, 5.x, 7.x...).
    let has_center = declared.main % 2 == 1;
    let front_pairs = if declared.main >= 2 { 1 } else { 0 };
    // Surround : ce qui reste après l'avant (et le centre).
    let mut surround_left = declared.main as i32 - if has_center { 1 } else { 0 } - 2 * front_pairs;
    if surround_left < 0 {
        surround_left = 0;
    }
    let mut surround_left = surround_left as usize;

    // Ordre de préférence des surround : côtés d'abord s'ils existent.
    let mut surround_order: Vec<u32> = Vec::new();
    if out & (SL | SR) != 0 {
        surround_order.extend([SL, SR, BL, BR, BC]);
    } else {
        surround_order.extend([BL, BR, BC]);
    }
    let surround_assigned: Vec<u32> = surround_order
        .into_iter()
        .filter(|b| out & b != 0)
        .filter(|_| {
            if surround_left > 0 {
                surround_left -= 1;
                true
            } else {
                false
            }
        })
        .collect();

    let mut top_left = declared.top as usize;

    for bit in out_pos {
        let speaker = match bit {
            FL | FR if declared.main >= 2 => Some(long_name(bit).to_string()),
            FL if declared.main == 1 => Some("Centre".to_string()),
            FC if has_center && declared.main != 1 => Some(long_name(bit).to_string()),
            FC if declared.main == 1 => Some("Centre".to_string()),
            LFE if declared.lfe > 0 => Some(long_name(bit).to_string()),
            b if b & SURROUND_MASK != 0 && surround_assigned.contains(&b) => {
                // Une enceinte surround déclarée, quelle que soit sa position exacte.
                let lr = if b == BL || b == SL {
                    "Surround G"
                } else if b == BR || b == SR {
                    "Surround D"
                } else {
                    "Surround"
                };
                let back = matches!(b, BL | BR) && out & (SL | SR) != 0;
                Some(if back {
                    long_name(b).to_string()
                } else {
                    lr.to_string()
                })
            }
            b if b & TOP_MASK != 0 && top_left > 0 => {
                top_left -= 1;
                Some(long_name(b).to_string())
            }
            _ => None,
        };
        res.push((bit, speaker));
    }
    res
}

/// Construit la carte des canaux.
///
/// * `source` : masque des canaux du média (lecteur), si connu.
/// * `out` : masque du mixeur Windows.
/// * `active` : masque des canaux Windows qui portent du son.
/// * `declared` : installation réelle déclarée par l'utilisateur.
pub fn build_map(
    source: Option<u32>,
    out: u32,
    active: u32,
    declared: Option<Layout>,
) -> Vec<MapRow> {
    let mut rows = Vec::new();
    let speakers = declared.map(|d| assign_speakers(out, d));

    for bit in positions(out) {
        let speaker = speakers.as_ref().and_then(|s| {
            s.iter()
                .find(|(b, _)| *b == bit)
                .and_then(|(_, sp)| sp.clone())
        });
        let route = if active & bit == 0 {
            Route::Silent
        } else if declared.is_some() && speaker.is_none() {
            Route::Void
        } else {
            Route::Ok
        };
        let src = source.and_then(|s| {
            if s & bit != 0 {
                Some(bit)
            } else {
                equivalent_in(s, bit)
            }
        });
        rows.push(MapRow {
            source: src,
            windows: Some(bit),
            speaker,
            route,
        });
    }

    // Canaux de la source absents de la sortie : fusionnés.
    if let Some(src) = source {
        for bit in positions(src) {
            let covered = out & bit != 0 || rows.iter().any(|r| r.source == Some(bit));
            if !covered {
                rows.push(MapRow {
                    source: Some(bit),
                    windows: None,
                    speaker: None,
                    route: Route::Merged(merge_target(bit, out)),
                });
            }
        }
    }
    rows
}

/// Canal de `src` qui correspond à `bit` quand les noms diffèrent seulement
/// par la convention (5.1 « arrière » BL/BR contre 5.1 « côtés » SL/SR).
fn equivalent_in(src: u32, bit: u32) -> Option<u32> {
    let alt = match bit {
        SL => BL,
        SR => BR,
        BL => SL,
        BR => SR,
        _ => return None,
    };
    // Seulement si la source n'a pas les deux paires (sinon ce sont deux canaux distincts).
    let both = src & (SL | SR) != 0 && src & (BL | BR) != 0;
    if !both && src & alt != 0 {
        Some(alt)
    } else {
        None
    }
}

/// Nombre de canaux source réellement distincts qui ne trouvent pas de
/// canal en sortie (fusion / downmix).
#[allow(dead_code)] // utilisé par les tests
pub fn merged_count(map: &[MapRow]) -> usize {
    map.iter()
        .filter(|r| matches!(r.route, Route::Merged(_)))
        .count()
}

#[allow(dead_code)] // utilisé par les tests
pub fn void_count(map: &[MapRow]) -> usize {
    map.iter().filter(|r| r.route == Route::Void).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_labels() {
        assert_eq!(Layout::from_mask(MASK_5_1).label(), "5.1");
        assert_eq!(Layout::from_mask(MASK_7_1).label(), "7.1");
        assert_eq!(Layout::from_mask(MASK_STEREO).label(), "2.0");
        assert_eq!(
            Layout::from_mask(MASK_7_1 | 0x1000 | 0x4000).label(),
            "7.1.2"
        );
        assert_eq!(Layout::from_mask(MASK_7_1 | 0x1000 | 0x4000).badge(), "7.1");
    }

    #[test]
    fn layout_parse() {
        assert_eq!(
            Layout::parse("5.1"),
            Some(Layout {
                main: 5,
                lfe: 1,
                top: 0
            })
        );
        assert_eq!(
            Layout::parse("7.1.4"),
            Some(Layout {
                main: 7,
                lfe: 1,
                top: 4
            })
        );
        assert_eq!(
            Layout::parse("2"),
            Some(Layout {
                main: 2,
                lfe: 0,
                top: 0
            })
        );
        assert_eq!(Layout::parse("auto"), None);
        assert_eq!(Layout::parse("x.1"), None);
        assert_eq!(Layout::parse("5.1.2.3"), None);
    }

    #[test]
    fn source_7_1_into_5_1_is_merged() {
        let map = build_map(Some(MASK_7_1), MASK_5_1, MASK_5_1, None);
        assert_eq!(merged_count(&map), 2);
        let merged: Vec<_> = map
            .iter()
            .filter(|r| matches!(r.route, Route::Merged(_)))
            .collect();
        assert_eq!(merged[0].source, Some(BL));
        assert_eq!(merged[0].route, Route::Merged("SL".into()));
        assert_eq!(merged[1].route, Route::Merged("SR".into()));
    }

    #[test]
    fn source_5_1_back_into_5_1_side_is_not_merged() {
        let map = build_map(Some(MASK_5_1_BACK), MASK_5_1, MASK_5_1, None);
        assert_eq!(merged_count(&map), 0);
    }

    #[test]
    fn windows_7_1_on_declared_5_1_sends_back_into_void() {
        let declared = Layout::parse("5.1");
        let map = build_map(Some(MASK_7_1), MASK_7_1, MASK_7_1, declared);
        assert_eq!(void_count(&map), 2);
        let void: Vec<u32> = map
            .iter()
            .filter(|r| r.route == Route::Void)
            .filter_map(|r| r.windows)
            .collect();
        assert_eq!(void, vec![BL, BR]);
        assert_eq!(merged_count(&map), 0);
    }

    #[test]
    fn silent_extra_channels_are_not_void() {
        let declared = Layout::parse("5.1");
        // Windows en 7.1 mais seuls les 6 premiers canaux portent du son.
        let map = build_map(None, MASK_7_1, MASK_5_1, declared);
        assert_eq!(void_count(&map), 0);
    }

    #[test]
    fn stereo_declared_lfe_void() {
        let declared = Layout::parse("2.0");
        let map = build_map(None, MASK_5_1, FL | FR | LFE, declared);
        let void: Vec<u32> = map
            .iter()
            .filter(|r| r.route == Route::Void)
            .filter_map(|r| r.windows)
            .collect();
        assert_eq!(void, vec![LFE]);
    }

    #[test]
    fn centre_merged_into_front_pair() {
        let map = build_map(Some(MASK_5_1), MASK_STEREO, MASK_STEREO, None);
        let c = map.iter().find(|r| r.source == Some(FC)).unwrap();
        assert_eq!(c.route, Route::Merged("FL+FR".into()));
    }

    #[test]
    fn default_masks() {
        assert_eq!(default_mask_for_count(6), MASK_5_1);
        assert_eq!(default_mask_for_count(8), MASK_7_1);
        assert_eq!(Layout::from_mask(default_mask_for_count(10)).total(), 10);
    }
}
