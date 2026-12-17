//! Historique des changements de format et notifications.
//!
//! Un changement n'est retenu qu'une fois stable (vu sur deux relevés de
//! suite), pour ne pas noter les flottements d'un début de lecture. Les
//! périodes de silence ne comptent pas comme un changement.

use crate::model::{Situation, Snapshot};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const MAX_ENTRIES: usize = 10;
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq)]
struct Stable {
    key: String,
    snap_sig: crate::model::Signature,
    situation: Situation,
    alert: Option<String>,
}

#[derive(Default)]
pub struct Tracker {
    entries: VecDeque<(String, String)>,
    stable: Option<Stable>,
    candidate: Option<(String, u8)>,
    last_notify: Option<Instant>,
}

fn situation_label(s: Situation) -> &'static str {
    match s {
        Situation::Void => " · canaux sans enceinte",
        Situation::Merged => " · canaux fusionnés",
        Situation::Bitstream => " · bitstream",
        Situation::Upmix => " · upmix",
        Situation::Silence | Situation::Normal => "",
    }
}

impl Tracker {
    /// Observe un instantané, met à jour l'historique et renvoie une
    /// notification éventuelle. `stamp` = heure locale (« 21:42:05 »).
    pub fn observe(
        &mut self,
        snap: &Snapshot,
        stamp: &str,
        now: Instant,
        notify_enabled: bool,
    ) -> Option<(String, String)> {
        if snap.situation == Situation::Silence || snap.sig.device.is_empty() {
            self.candidate = None;
            return None;
        }
        let sig = &snap.sig;
        let key = format!(
            "{}|{}|{}|{:?}",
            sig.source, sig.out_label, sig.device, snap.situation
        );
        if self.stable.as_ref().is_some_and(|s| s.key == key) {
            self.candidate = None;
            return None;
        }
        // Stabilité : deux relevés identiques de suite.
        match &mut self.candidate {
            Some((k, n)) if *k == key => *n += 1,
            _ => self.candidate = Some((key.clone(), 1)),
        }
        if self.candidate.as_ref().map(|c| c.1).unwrap_or(0) < 2 {
            return None;
        }
        self.candidate = None;

        let text = format!(
            "{} → Windows {}{} → {}",
            sig.source,
            sig.out_label,
            situation_label(snap.situation),
            sig.device
        );
        self.entries.push_front((stamp.to_string(), text));
        self.entries.truncate(MAX_ENTRIES);

        let new = Stable {
            key,
            snap_sig: sig.clone(),
            situation: snap.situation,
            alert: snap.warnings.first().map(|w| w.0.clone()),
        };
        let old = self.stable.replace(new.clone());
        let old = old?; // premier état : rien à notifier

        let note = if old.snap_sig.device != new.snap_sig.device {
            Some((
                "Sortie audio changée".to_string(),
                format!("{} → {}", old.snap_sig.device, new.snap_sig.device),
            ))
        } else if new.situation == Situation::Void && old.situation != Situation::Void {
            Some((
                "Son envoyé sans enceinte".to_string(),
                new.alert.clone().unwrap_or_default(),
            ))
        } else if new.situation == Situation::Merged && old.situation != Situation::Merged {
            Some((
                "Canaux fusionnés".to_string(),
                new.alert.clone().unwrap_or_default(),
            ))
        } else if new.snap_sig.out_channels < old.snap_sig.out_channels {
            Some((
                "Format de sortie réduit".to_string(),
                format!(
                    "Windows : {} → {}",
                    old.snap_sig.out_label, new.snap_sig.out_label
                ),
            ))
        } else {
            None
        };
        let note = note?;
        if !notify_enabled
            || self
                .last_notify
                .is_some_and(|t| now.duration_since(t) < NOTIFY_COOLDOWN)
        {
            return None;
        }
        self.last_notify = Some(now);
        Some(note)
    }

    pub fn entries(&self) -> Vec<(String, String)> {
        self.entries.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Signature;

    fn snap(source: &str, out: &str, ch: u8, dev: &str, sit: Situation) -> Snapshot {
        let mut s = Snapshot::empty("x");
        s.situation = sit;
        s.sig = Signature {
            source: source.into(),
            out_label: out.into(),
            out_channels: ch,
            device: dev.into(),
        };
        if sit == Situation::Merged {
            s.warnings.push((
                "BL, BR de la source sont mélangés".into(),
                crate::model::Tone::Warn,
            ));
        }
        s
    }

    #[test]
    fn records_only_stable_changes() {
        let mut t = Tracker::default();
        let now = Instant::now();
        let a = snap("VLC ▶ DTS 5.1", "5.1", 6, "Ampli", Situation::Normal);
        assert_eq!(t.observe(&a, "20:00:00", now, true), None);
        assert!(t.entries().is_empty(), "un seul relevé ne suffit pas");
        t.observe(&a, "20:00:01", now, true);
        assert_eq!(t.entries().len(), 1);
        // Un relevé isolé différent puis retour : rien de nouveau.
        let b = snap(
            "Spotify.exe ▶ son actif",
            "5.1",
            6,
            "Ampli",
            Situation::Normal,
        );
        t.observe(&b, "20:00:02", now, true);
        t.observe(&a, "20:00:03", now, true);
        assert_eq!(t.entries().len(), 1);
        // Le silence ne compte pas.
        let s = snap("Silence", "5.1", 6, "Ampli", Situation::Silence);
        t.observe(&s, "20:00:04", now, true);
        t.observe(&s, "20:00:05", now, true);
        assert_eq!(t.entries().len(), 1);
    }

    #[test]
    fn notifies_merge_and_device_change_with_cooldown() {
        let mut t = Tracker::default();
        let now = Instant::now();
        let a = snap("VLC ▶ DTS 7.1", "7.1", 8, "Ampli", Situation::Normal);
        t.observe(&a, "1", now, true);
        t.observe(&a, "2", now, true);
        let m = snap("VLC ▶ DTS 7.1", "5.1", 6, "Ampli", Situation::Merged);
        assert_eq!(t.observe(&m, "3", now, true), None);
        let n = t.observe(&m, "4", now, true).expect("notification");
        assert_eq!(n.0, "Canaux fusionnés");
        assert!(t.entries()[0].1.contains("canaux fusionnés"));
        // Changement de sortie juste après : bloqué par le délai.
        let d = snap("VLC ▶ DTS 7.1", "2.0", 2, "Casque", Situation::Normal);
        t.observe(&d, "5", now, true);
        assert_eq!(t.observe(&d, "6", now + Duration::from_secs(5), true), None);
        let d2 = snap("VLC ▶ DTS 7.1", "2.0", 2, "TV", Situation::Normal);
        t.observe(&d2, "7", now + Duration::from_secs(30), true);
        let n = t
            .observe(&d2, "8", now + Duration::from_secs(30), true)
            .expect("notification");
        assert_eq!(
            n,
            (
                "Sortie audio changée".to_string(),
                "Casque → TV".to_string()
            )
        );
    }

    #[test]
    fn downgrade_and_disabled() {
        let mut t = Tracker::default();
        let now = Instant::now();
        let a = snap("Jeu", "7.1", 8, "Ampli", Situation::Normal);
        t.observe(&a, "1", now, false);
        t.observe(&a, "2", now, false);
        let b = snap("Jeu", "2.0", 2, "Ampli", Situation::Normal);
        t.observe(&b, "3", now, false);
        assert_eq!(
            t.observe(&b, "4", now, false),
            None,
            "notifications désactivées"
        );
        assert_eq!(t.entries().len(), 2);

        let mut t = Tracker::default();
        t.observe(&a, "1", now, true);
        t.observe(&a, "2", now, true);
        t.observe(&b, "3", now, true);
        assert_eq!(
            t.observe(&b, "4", now, true).unwrap().0,
            "Format de sortie réduit"
        );
    }

    #[test]
    fn keeps_last_ten() {
        let mut t = Tracker::default();
        let now = Instant::now();
        for i in 0..15 {
            let s = snap(&format!("src {i}"), "5.1", 6, "Ampli", Situation::Normal);
            t.observe(&s, "a", now, false);
            t.observe(&s, "b", now, false);
        }
        assert_eq!(t.entries().len(), MAX_ENTRIES);
        assert!(t.entries()[0].1.starts_with("src 14"));
    }
}
