//! Faux surround : repère, dans la capture « loopback » de la sortie Windows,
//! les canaux qui ne sont que des copies d'autres canaux.
//!
//! Un jeu ou un logiciel qui « remplit » un 5.1 avec un son stéréo recopie
//! L et R dans les surround (et souvent L+R dans le centre). Les vumètres
//! voient alors six canaux actifs, comme pour un vrai mixage 5.1. Ici on
//! mesure, par fenêtre d'une demi-seconde, la corrélation sans décalage entre
//! chaque surround et le canal avant du même côté : proche de 1 (au gain
//! près, signe compris), le canal est une copie.
//!
//! Limite : un upmix qui retarde ou filtre les surround (décodeur matriciel
//! type Pro Logic II, FreeSurround) n'est pas repéré comme copie.

use crate::channels::{BL, BR, FC, FL, FR, SL, SR};
use std::collections::VecDeque;

/// Corrélation au-delà de laquelle un canal est une copie.
const COPY_CORR: f64 = 0.97;
/// Puissance moyenne minimale d'un canal « actif » (environ −50 dBFS).
const ACTIVE_POWER: f64 = 1e-5;
/// Fenêtres actives nécessaires avant de conclure (≈ 3 s).
const MIN_WINDOWS: usize = 6;
/// Fenêtres gardées (≈ 8 s).
const HISTORY: usize = 16;
/// Part des fenêtres actives où le canal doit être une copie.
const COPY_SHARE: f64 = 0.8;

/// Une paire comparée : un canal cible et la combinaison de canaux dont il
/// serait la copie.
#[derive(Debug, Clone)]
struct Pair {
    target_bit: u32,
    target: usize,
    source: Vec<usize>,
    label: &'static str,
}

#[derive(Debug, Clone, Default)]
struct Acc {
    tt: f64,
    ss: f64,
    ts: f64,
}

/// Résultat d'une fenêtre pour une paire : `None` si l'un des deux est muet.
type WindowCorr = Option<f64>;

#[derive(Debug, Clone, PartialEq)]
pub struct Copy {
    /// Canal copié (bit du masque Windows).
    pub bit: u32,
    /// D'où il vient : « FL », « FR », « SL », « FL+FR ».
    pub from: &'static str,
    /// Corrélation moyenne mesurée.
    pub corr: f32,
}

/// Verdict sur les dernières secondes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SurroundReport {
    /// Canaux qui ne font que recopier d'autres canaux.
    pub copies: Vec<Copy>,
    /// Canaux surround (ou centre) au contenu propre, mesuré.
    pub independent: u32,
    /// Fenêtres analysées (toutes, actives ou non).
    pub windows: usize,
}

impl SurroundReport {
    #[cfg(test)]
    pub fn copied_mask(&self) -> u32 {
        self.copies.iter().fold(0, |m, c| m | c.bit)
    }
}

pub struct SurroundAnalyzer {
    channels: usize,
    window: usize,
    filled: usize,
    pairs: Vec<Pair>,
    acc: Vec<Acc>,
    history: VecDeque<Vec<WindowCorr>>,
    windows: usize,
}

impl SurroundAnalyzer {
    /// `mask` : masque des canaux du mixeur (ordre des échantillons).
    pub fn new(mask: u32, sample_rate: u32) -> SurroundAnalyzer {
        let pos = crate::channels::positions(mask);
        let idx = |bit: u32| pos.iter().position(|b| *b == bit);
        let mut pairs = Vec::new();
        let mut add = |target: u32, src: &[u32], label: &'static str| {
            let Some(t) = idx(target) else { return };
            let s: Option<Vec<usize>> = src.iter().map(|b| idx(*b)).collect();
            if let Some(s) = s {
                pairs.push(Pair {
                    target_bit: target,
                    target: t,
                    source: s,
                    label,
                });
            }
        };
        // Arrières d'un 7.1 recopiés des côtés (5.1 étalé sur 7.1) : on teste
        // d'abord ce cas, plus précis que « copie de l'avant ».
        add(BL, &[SL], "SL");
        add(BR, &[SR], "SR");
        add(SL, &[FL], "FL");
        add(SR, &[FR], "FR");
        add(BL, &[FL], "FL");
        add(BR, &[FR], "FR");
        add(FC, &[FL, FR], "FL+FR");
        let n = pairs.len();
        SurroundAnalyzer {
            channels: pos.len(),
            window: (sample_rate as usize / 2).max(1),
            filled: 0,
            pairs,
            acc: vec![Acc::default(); n],
            history: VecDeque::new(),
            windows: 0,
        }
    }

    /// Ajoute des trames entrelacées (`frames × channels` échantillons).
    pub fn push(&mut self, samples: &[f32]) {
        if self.channels == 0 || self.pairs.is_empty() {
            return;
        }
        for frame in samples.chunks_exact(self.channels) {
            for (p, a) in self.pairs.iter().zip(self.acc.iter_mut()) {
                let t = frame[p.target] as f64;
                let s: f64 = p.source.iter().map(|i| frame[*i] as f64).sum();
                a.tt += t * t;
                a.ss += s * s;
                a.ts += t * s;
            }
            self.filled += 1;
            if self.filled >= self.window {
                self.close_window();
            }
        }
    }

    /// Ajoute `frames` trames de silence (paquet marqué silencieux).
    pub fn push_silence(&mut self, frames: usize) {
        if self.pairs.is_empty() {
            return;
        }
        let mut left = frames;
        while left > 0 {
            let n = left.min(self.window - self.filled);
            self.filled += n;
            left -= n;
            if self.filled >= self.window {
                self.close_window();
            }
        }
    }

    fn close_window(&mut self) {
        let w = self.window as f64;
        let res: Vec<WindowCorr> = self
            .pairs
            .iter()
            .zip(self.acc.iter())
            .map(|(p, a)| {
                // La source « FL+FR » additionne deux canaux : on compare
                // sa puissance moyenne par canal.
                let src_power = a.ss / w / p.source.len() as f64;
                if a.tt / w < ACTIVE_POWER || src_power < ACTIVE_POWER {
                    None
                } else {
                    Some(a.ts / (a.tt * a.ss).sqrt())
                }
            })
            .collect();
        self.history.push_back(res);
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
        self.windows += 1;
        self.filled = 0;
        self.acc.iter_mut().for_each(|a| *a = Acc::default());
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.filled = 0;
        self.windows = 0;
        self.acc.iter_mut().for_each(|a| *a = Acc::default());
    }

    pub fn report(&self) -> SurroundReport {
        let mut copies: Vec<Copy> = Vec::new();
        let mut independent = 0u32;
        let mut judged = 0u32;
        for (i, p) in self.pairs.iter().enumerate() {
            let vals: Vec<f64> = self.history.iter().filter_map(|w| w[i]).collect();
            if vals.len() < MIN_WINDOWS {
                continue;
            }
            let copy_n = vals.iter().filter(|r| r.abs() >= COPY_CORR).count();
            let mean = vals.iter().map(|r| r.abs()).sum::<f64>() / vals.len() as f64;
            if judged & p.target_bit != 0 {
                // Déjà jugé par une paire plus précise (BL copie de SL).
                continue;
            }
            if copy_n as f64 >= COPY_SHARE * vals.len() as f64 {
                copies.push(Copy {
                    bit: p.target_bit,
                    from: p.label,
                    corr: mean as f32,
                });
                judged |= p.target_bit;
            } else if mean < 0.8 {
                independent |= p.target_bit;
            }
        }
        // Un canal jugé copie par une paire n'est pas « indépendant » par une autre.
        independent &= !copies.iter().fold(0, |m, c| m | c.bit);
        SurroundReport {
            copies,
            independent,
            windows: self.windows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::LFE;

    const M51: u32 = FL | FR | FC | LFE | BL | BR;
    const M71: u32 = FL | FR | FC | LFE | BL | BR | SL | SR;

    /// Bruit pseudo-aléatoire reproductible.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
        }
    }

    /// `f(l, r, c, s1, s2)` → trame dans l'ordre des positions du masque.
    fn feed(
        a: &mut SurroundAnalyzer,
        mask: u32,
        secs: f32,
        f: impl Fn(f32, f32, f32, f32, f32) -> Vec<(u32, f32)>,
    ) {
        let pos = crate::channels::positions(mask);
        let mut rng = Rng(42);
        let n = (48_000.0 * secs) as usize;
        let mut buf = Vec::with_capacity(n * pos.len());
        for _ in 0..n {
            let (l, r, c, s1, s2) = (
                rng.next() * 0.3,
                rng.next() * 0.3,
                rng.next() * 0.3,
                rng.next() * 0.3,
                rng.next() * 0.3,
            );
            let vals = f(l, r, c, s1, s2);
            for b in &pos {
                buf.push(
                    vals.iter()
                        .find(|(k, _)| k == b)
                        .map(|v| v.1)
                        .unwrap_or(0.0),
                );
            }
        }
        a.push(&buf);
    }

    #[test]
    fn stereo_copied_to_surrounds_is_flagged() {
        let mut a = SurroundAnalyzer::new(M51, 48_000);
        feed(&mut a, M51, 5.0, |l, r, _, _, _| {
            vec![
                (FL, l),
                (FR, r),
                (FC, 0.5 * (l + r)),
                (BL, 0.7 * l),
                (BR, -0.7 * r),
            ]
        });
        let rep = a.report();
        assert_eq!(rep.copied_mask(), BL | BR | FC, "{rep:?}");
        assert_eq!(
            rep.copies.iter().find(|c| c.bit == FC).unwrap().from,
            "FL+FR"
        );
    }

    #[test]
    fn real_five_one_is_independent() {
        let mut a = SurroundAnalyzer::new(M51, 48_000);
        feed(&mut a, M51, 5.0, |l, r, c, s1, s2| {
            vec![(FL, l), (FR, r), (FC, c), (BL, s1), (BR, s2)]
        });
        let rep = a.report();
        assert!(rep.copies.is_empty(), "{rep:?}");
        assert_eq!(rep.independent, FC | BL | BR);
    }

    #[test]
    fn five_one_spread_on_seven_one_copies_sides() {
        let mut a = SurroundAnalyzer::new(M71, 48_000);
        feed(&mut a, M71, 5.0, |l, r, c, s1, s2| {
            vec![
                (FL, l),
                (FR, r),
                (FC, c),
                (SL, s1),
                (SR, s2),
                (BL, s1),
                (BR, s2),
            ]
        });
        let rep = a.report();
        assert_eq!(rep.copied_mask(), BL | BR, "{rep:?}");
        assert!(rep.copies.iter().all(|c| c.from.starts_with('S')));
        assert_eq!(rep.independent & (SL | SR), SL | SR);
    }

    #[test]
    fn silent_surrounds_are_not_judged() {
        let mut a = SurroundAnalyzer::new(M51, 48_000);
        feed(&mut a, M51, 5.0, |l, r, _, _, _| vec![(FL, l), (FR, r)]);
        let rep = a.report();
        assert!(rep.copies.is_empty());
        assert_eq!(rep.independent, 0);
    }

    #[test]
    fn too_short_gives_no_verdict() {
        let mut a = SurroundAnalyzer::new(M51, 48_000);
        feed(&mut a, M51, 1.0, |l, r, _, _, _| {
            vec![(FL, l), (FR, r), (BL, l), (BR, r)]
        });
        assert!(a.report().copies.is_empty());
        a.push_silence(48_000);
        assert_eq!(a.report().windows, 4);
    }

    #[test]
    fn stereo_mix_has_no_pairs() {
        let mut a = SurroundAnalyzer::new(FL | FR, 48_000);
        a.push(&[0.1, 0.2, 0.3, 0.4]);
        assert_eq!(a.report(), SurroundReport::default());
    }
}
