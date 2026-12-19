//! Mémoire de l'activité par canal : un canal compte comme « utilisé » dès
//! qu'il a porté du son, tant que l'appli joue sans interruption. Sans elle,
//! un caisson de basses muet pendant un dialogue ferait passer un 5.1 pour
//! du 5.0. Elle repart de zéro après un silence de l'appli (pause, fin de
//! vidéo) ou quand le lecteur change de fichier.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Silence de l'appli au-delà duquel on oublie les canaux vus.
pub const RESET_AFTER: Duration = Duration::from_secs(6);

#[derive(Default)]
struct Slot {
    seen: Vec<bool>,
    /// Dernier instant où au moins un canal portait du son.
    last_sound: Option<Instant>,
}

#[derive(Default)]
pub struct Memory {
    /// Par appli ("" = toute la sortie).
    slots: HashMap<String, Slot>,
}

impl Memory {
    /// Enregistre les niveaux récents d'une source et renvoie, pour chaque
    /// canal, s'il a été actif dans la fenêtre.
    pub fn observe(
        &mut self,
        key: &str,
        levels: &[f32],
        threshold: f32,
        now: Instant,
    ) -> Vec<bool> {
        let slot = self.slots.entry(key.to_string()).or_default();
        if slot.seen.len() != levels.len() {
            // Le format du mixeur a changé : on repart de zéro.
            *slot = Slot {
                seen: vec![false; levels.len()],
                last_sound: None,
            };
        }
        let sounding = levels.iter().any(|l| *l > threshold);
        if sounding {
            if slot
                .last_sound
                .is_some_and(|t| now.duration_since(t) > RESET_AFTER)
            {
                slot.seen.fill(false);
            }
            slot.last_sound = Some(now);
        }
        for (s, l) in slot.seen.iter_mut().zip(levels) {
            if *l > threshold {
                *s = true;
            }
        }
        slot.seen.clone()
    }

    /// Oublie les applis qui n'ont plus de session.
    pub fn retain(&mut self, keep: &[&str]) {
        self.slots
            .retain(|k, _| k.is_empty() || keep.iter().any(|n| n == k));
    }

    /// Oublie un lecteur (nouveau fichier) : toutes ses sessions « vlc*.exe ».
    pub fn forget_prefix(&mut self, prefix: &str) {
        let p = prefix.to_lowercase();
        self.slots
            .retain(|k, _| k.is_empty() || !k.to_lowercase().starts_with(&p));
    }
}

/// Navigateurs : leur titre de fenêtre (onglet, vidéo) sert de repère de
/// changement de média, faute de pouvoir lire l'URL sans extension.
pub fn is_browser(exe: &str) -> bool {
    const BROWSERS: [&str; 8] = [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "librewolf.exe",
        "waterfox.exe",
    ];
    let e = exe.to_lowercase();
    BROWSERS.contains(&e.as_str()) || e.starts_with("opera")
}

#[cfg(test)]
mod tests {
    #[test]
    fn browsers() {
        assert!(super::is_browser("Firefox.exe"));
        assert!(super::is_browser("opera_gx.exe"));
        assert!(!super::is_browser("vlc.exe"));
    }

    use super::*;

    const T: f32 = 0.001;

    #[test]
    fn quiet_lfe_stays_counted_while_playing() {
        let mut m = Memory::default();
        let t0 = Instant::now();
        let r = m.observe("vlc.exe", &[0.5, 0.5, 0.5, 0.4, 0.5, 0.5], T, t0);
        assert_eq!(r, vec![true; 6]);
        // Dialogue de 2 minutes : le caisson se tait, il reste compté.
        let mut t = t0;
        for _ in 0..80 {
            t += Duration::from_millis(1500);
            let r = m.observe("vlc.exe", &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5], T, t);
            assert!(r[3]);
        }
    }

    #[test]
    fn silence_or_new_file_resets() {
        let mut m = Memory::default();
        let t0 = Instant::now();
        m.observe("vlc.exe", &[0.5; 6], T, t0);
        // Pause de 10 s, puis une vidéo stéréo.
        m.observe("vlc.exe", &[0.0; 6], T, t0 + Duration::from_secs(5));
        let r = m.observe(
            "vlc.exe",
            &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
            T,
            t0 + Duration::from_secs(15),
        );
        assert_eq!(r, vec![true, true, false, false, false, false]);
        m.observe("vlc.exe", &[0.5; 6], T, t0 + Duration::from_secs(16));
        m.forget_prefix("vlc");
        let r = m.observe(
            "vlc.exe",
            &[0.5, 0.5, 0.0, 0.0, 0.0, 0.0],
            T,
            t0 + Duration::from_secs(17),
        );
        assert_eq!(r.iter().filter(|x| **x).count(), 2);
    }

    #[test]
    fn format_change_resets() {
        let mut m = Memory::default();
        let t0 = Instant::now();
        m.observe("x", &[0.5; 6], T, t0);
        let r = m.observe("x", &[0.5, 0.0], T, t0);
        assert_eq!(r, vec![true, false]);
    }
}
