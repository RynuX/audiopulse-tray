//! Mémoire courte de l'activité par canal : un canal compte comme « utilisé »
//! s'il a porté du son dans les dernières secondes. Sans elle, un caisson de
//! basses muet pendant un dialogue ferait passer un 5.1 pour du 5.0.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Durée pendant laquelle un canal reste « utilisé » après son dernier son.
pub const WINDOW: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct Memory {
    /// Dernier instant actif de chaque canal, par appli ("" = toute la sortie).
    last: HashMap<String, Vec<Option<Instant>>>,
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
        let slot = self.last.entry(key.to_string()).or_default();
        if slot.len() != levels.len() {
            // Le format du mixeur a changé : on repart de zéro.
            *slot = vec![None; levels.len()];
        }
        for (s, l) in slot.iter_mut().zip(levels) {
            if *l > threshold {
                *s = Some(now);
            }
        }
        slot.iter()
            .map(|s| s.is_some_and(|t| now.duration_since(t) <= WINDOW))
            .collect()
    }

    /// Oublie les applis qui n'ont plus de session.
    pub fn retain(&mut self, keep: &[&str]) {
        self.last
            .retain(|k, _| k.is_empty() || keep.iter().any(|n| n == k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_lfe_still_counts_within_window() {
        let mut m = Memory::default();
        let t0 = Instant::now();
        let r = m.observe("vlc.exe", &[0.5, 0.5, 0.5, 0.4, 0.5, 0.5], 0.001, t0);
        assert_eq!(r, vec![true; 6]);
        // Dialogue : le caisson se tait 10 s, il reste compté.
        let r = m.observe(
            "vlc.exe",
            &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5],
            0.001,
            t0 + Duration::from_secs(10),
        );
        assert!(r[3]);
        // Au-delà de la fenêtre, il ne l'est plus.
        let r = m.observe(
            "vlc.exe",
            &[0.5, 0.5, 0.5, 0.0, 0.5, 0.5],
            0.001,
            t0 + Duration::from_secs(25),
        );
        assert!(!r[3]);
    }

    #[test]
    fn format_change_resets() {
        let mut m = Memory::default();
        let t0 = Instant::now();
        m.observe("x", &[0.5; 6], 0.001, t0);
        let r = m.observe("x", &[0.5, 0.0], 0.001, t0);
        assert_eq!(r, vec![true, false]);
    }
}
