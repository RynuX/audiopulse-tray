//! Upmix « Stéréo X2 / X3 » : la stéréo recopiée sur les enceintes arrière
//! (X2, 5.1) ou sur les côtés et l'arrière (X3, 7.1), plus le caisson.
//!
//! Module pur (aucun appel Windows) : routage des canaux, filtre du caisson
//! et tampon qui rattrape la dérive d'horloge entre la carte virtuelle et la
//! vraie sortie. Le moteur Windows est dans `win/upmix_engine.rs`.

use crate::channels::{self, BL, BR, FC, FL, FR, LFE, SL, SR};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    /// Avant recopié à l'arrière (5.1).
    X2,
    /// Avant recopié sur les côtés et à l'arrière (7.1).
    X3,
}

impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s.trim().to_lowercase().as_str() {
            "x2" => Mode::X2,
            "x3" => Mode::X3,
            _ => Mode::Off,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::X2 => "x2",
            Mode::X3 => "x3",
        }
    }
}

/// Le mode est-il possible avec ce format de sortie (`out_mask`) et cette
/// installation (`speakers` : nombre d'enceintes principales, hors caisson) ?
/// X2 : une paire arrière ou côté et au moins 4 enceintes principales.
/// X3 : les deux paires (7.1) et au moins 6 enceintes principales.
pub fn supported(mode: Mode, out_mask: u32, speakers: u8) -> bool {
    let side = out_mask & (SL | SR) == SL | SR;
    let back = out_mask & (BL | BR) == BL | BR;
    let front = out_mask & (FL | FR) == FL | FR;
    match mode {
        Mode::Off => true,
        Mode::X2 => front && (side || back) && speakers >= 4,
        Mode::X3 => front && side && back && speakers >= 6,
    }
}

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Passe-bas d'ordre 2 (Butterworth), pour le caisson.
#[derive(Debug, Clone, Default)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn lowpass(freq: f32, rate: u32) -> Biquad {
        let w = 2.0 * std::f32::consts::PI * freq / rate.max(1) as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        Biquad {
            b0: (1.0 - c) / 2.0 / a0,
            b1: (1.0 - c) / a0,
            b2: (1.0 - c) / 2.0 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Forme transposée directe II.
    pub fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub mode: Mode,
    /// Gain des enceintes principales en X2 (dB, négatif).
    pub x2_db: f32,
    /// Gain des enceintes principales en X3 (dB, négatif).
    pub x3_db: f32,
    /// Envoyer les graves de la stéréo au caisson.
    pub lfe: bool,
}

/// Fréquence de coupure du caisson.
const LFE_CUTOFF_HZ: f32 = 120.0;
/// Niveau au-dessus duquel un canal autre que avant G/D porte du son :
/// la source est déjà multicanale, on la laisse passer telle quelle.
const NATIVE_THRESHOLD: f32 = 1e-4;

/// Route une trame d'entrée (format de la carte virtuelle) vers le format de
/// la vraie sortie.
pub struct Router {
    in_ch: usize,
    out_ch: usize,
    in_l: Option<usize>,
    in_r: Option<usize>,
    /// Canaux d'entrée autres que avant G/D (pour repérer une source multicanale).
    in_extra: Vec<usize>,
    /// Pour chaque canal de sortie : le canal d'entrée de même position.
    pass: Vec<Option<usize>>,
    /// Canaux de sortie qui reçoivent la gauche / la droite.
    to_l: Vec<usize>,
    to_r: Vec<usize>,
    lfe_out: Option<usize>,
    gain: f32,
    lfe: Option<Biquad>,
    /// Trames restantes pendant lesquelles on garde le passage direct.
    native_hold: usize,
    rate: u32,
}

impl Router {
    pub fn new(in_mask: u32, out_mask: u32, rate: u32, p: Params) -> Router {
        let ins = channels::positions(in_mask);
        let outs = channels::positions(out_mask);
        let idx_in = |bit: u32| ins.iter().position(|b| *b == bit);
        let idx_out = |bit: u32| outs.iter().position(|b| *b == bit);
        // Passage direct : même position, sinon côté ↔ arrière (un 5.1 « côté »
        // vers une sortie 5.1 « arrière » et inversement).
        let alt = |bit: u32| match bit {
            SL => BL,
            SR => BR,
            BL => SL,
            BR => SR,
            _ => 0,
        };
        let pass = outs
            .iter()
            .map(|b| {
                idx_in(*b).or_else(|| {
                    let a = alt(*b);
                    (a != 0 && out_mask & a == 0).then(|| idx_in(a)).flatten()
                })
            })
            .collect();
        let mut to_l = Vec::new();
        let mut to_r = Vec::new();
        let mut push = |l: u32, r: u32| {
            if let (Some(a), Some(b)) = (idx_out(l), idx_out(r)) {
                to_l.push(a);
                to_r.push(b);
            }
        };
        push(FL, FR);
        let gain = match p.mode {
            Mode::Off => 1.0,
            Mode::X2 => {
                if out_mask & (SL | SR) == SL | SR {
                    push(SL, SR);
                } else {
                    push(BL, BR);
                }
                db_to_gain(p.x2_db)
            }
            Mode::X3 => {
                push(SL, SR);
                push(BL, BR);
                db_to_gain(p.x3_db)
            }
        };
        let in_l = idx_in(FL).or_else(|| idx_in(FC));
        let in_r = idx_in(FR).or(in_l);
        let in_extra = ins
            .iter()
            .enumerate()
            .filter(|(_, b)| **b != FL && **b != FR)
            .map(|(i, _)| i)
            .collect();
        let lfe_out = idx_out(LFE);
        Router {
            in_ch: ins.len().max(1),
            out_ch: outs.len().max(1),
            in_l,
            in_r,
            in_extra,
            pass,
            to_l,
            to_r,
            lfe_out,
            gain,
            lfe: (p.lfe && lfe_out.is_some()).then(|| Biquad::lowpass(LFE_CUTOFF_HZ, rate)),
            native_hold: 0,
            rate,
        }
    }

    pub fn out_channels(&self) -> usize {
        self.out_ch
    }

    /// Vrai si la dernière trame est passée telle quelle (source multicanale).
    pub fn native(&self) -> bool {
        self.native_hold > 0
    }

    /// Traite un bloc entrelacé et l'ajoute à `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let frames = input.len() / self.in_ch;
        // Une source qui remplit déjà d'autres canaux (film 5.1) n'est pas
        // de la stéréo : on la laisse passer, et on garde ce choix une demi-
        // seconde pour ne pas basculer à chaque silence.
        let native = self.in_extra.iter().any(|&c| {
            input
                .iter()
                .skip(c)
                .step_by(self.in_ch)
                .any(|v| v.abs() > NATIVE_THRESHOLD)
        });
        if native {
            self.native_hold = self.rate as usize / 2;
        } else {
            self.native_hold = self.native_hold.saturating_sub(frames);
        }
        let start = out.len();
        out.resize(start + frames * self.out_ch, 0.0);
        let dst = &mut out[start..];
        for f in 0..frames {
            let src = &input[f * self.in_ch..(f + 1) * self.in_ch];
            let o = &mut dst[f * self.out_ch..(f + 1) * self.out_ch];
            if self.native_hold > 0 {
                for (k, p) in self.pass.iter().enumerate() {
                    o[k] = p.map(|i| src[i]).unwrap_or(0.0);
                }
                // Le filtre suit quand même, pour repartir sans clic.
                if let (Some(lp), Some(l), Some(r)) = (self.lfe.as_mut(), self.in_l, self.in_r) {
                    lp.run((src[l] + src[r]) * 0.5);
                }
                continue;
            }
            let l = self.in_l.map(|i| src[i]).unwrap_or(0.0);
            let r = self.in_r.map(|i| src[i]).unwrap_or(0.0);
            for &k in &self.to_l {
                o[k] = l * self.gain;
            }
            for &k in &self.to_r {
                o[k] = r * self.gain;
            }
            if let (Some(lp), Some(k)) = (self.lfe.as_mut(), self.lfe_out) {
                o[k] = lp.run((l + r) * 0.5);
            }
        }
    }
}

/// Tampon entre deux horloges (carte virtuelle → vraie sortie). Les deux ne
/// tournent jamais exactement à la même vitesse : on rééchantillonne très
/// légèrement (interpolation linéaire, ±0,5 % au plus) pour garder un
/// remplissage proche de la cible, sans craquement ni dérive du délai.
pub struct DriftBuffer {
    ch: usize,
    buf: VecDeque<f32>,
    /// Position de lecture fractionnaire dans la première trame.
    frac: f64,
    /// Rapport nominal (fréquence d'entrée / fréquence de sortie).
    base: f64,
    ratio: f64,
    target: f64,
    fill_avg: f64,
    primed: bool,
}

impl DriftBuffer {
    pub fn new(ch: usize, in_rate: u32, out_rate: u32, target_frames: usize) -> DriftBuffer {
        let base = in_rate.max(1) as f64 / out_rate.max(1) as f64;
        DriftBuffer {
            ch: ch.max(1),
            buf: VecDeque::new(),
            frac: 0.0,
            base,
            ratio: base,
            target: target_frames.max(1) as f64,
            fill_avg: target_frames as f64,
            primed: false,
        }
    }

    pub fn frames(&self) -> usize {
        self.buf.len() / self.ch
    }

    #[cfg(test)]
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    pub fn push(&mut self, data: &[f32]) {
        self.buf.extend(data.iter().copied());
        // Trop en avance (sortie bloquée un moment) : on jette l'excédent
        // plutôt que d'accumuler du délai.
        let max = (self.target * 4.0) as usize;
        let n = self.frames();
        if n > max {
            let drop = (n - self.target as usize) * self.ch;
            self.buf.drain(..drop);
        }
    }

    /// Remplit `out` (entrelacé) ; du silence tant que le tampon n'a pas
    /// atteint sa cible, ou après un trou.
    pub fn pull(&mut self, out: &mut [f32]) {
        let frames = out.len() / self.ch;
        if !self.primed {
            if (self.frames() as f64) < self.target {
                out.fill(0.0);
                return;
            }
            self.primed = true;
        }
        // Régulation douce sur le remplissage moyen.
        self.fill_avg += (self.frames() as f64 - self.fill_avg) * 0.02;
        let err = (self.fill_avg - self.target) / self.target;
        self.ratio = self.base * (1.0 + (err * 0.01).clamp(-0.005, 0.005));
        for f in 0..frames {
            if self.frames() < 2 {
                // Trou : on repart en attendant la cible.
                out[f * self.ch..].fill(0.0);
                self.primed = false;
                self.frac = 0.0;
                return;
            }
            let t = self.frac as f32;
            for c in 0..self.ch {
                let a = self.buf[c];
                let b = self.buf[self.ch + c];
                out[f * self.ch + c] = a + (b - a) * t;
            }
            self.frac += self.ratio;
            while self.frac >= 1.0 && self.frames() >= 2 {
                self.buf.drain(..self.ch);
                self.frac -= 1.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{MASK_5_1, MASK_5_1_BACK, MASK_7_1, MASK_STEREO};

    fn params(mode: Mode) -> Params {
        Params {
            mode,
            x2_db: -1.5,
            x3_db: -2.5,
            lfe: true,
        }
    }

    #[test]
    fn supported_needs_speakers_and_channels() {
        assert!(supported(Mode::X2, MASK_5_1, 5));
        assert!(supported(Mode::X2, MASK_5_1_BACK, 5));
        assert!(!supported(Mode::X2, MASK_STEREO, 2));
        assert!(!supported(Mode::X2, MASK_7_1, 2));
        assert!(!supported(Mode::X3, MASK_5_1, 5));
        assert!(supported(Mode::X3, MASK_7_1, 7));
        assert!(!supported(Mode::X3, MASK_7_1, 5));
    }

    #[test]
    fn x2_copies_front_to_back() {
        let mut r = Router::new(MASK_STEREO, MASK_5_1, 48_000, params(Mode::X2));
        let mut out = Vec::new();
        r.process(&[0.5, -0.25], &mut out);
        let g = db_to_gain(-1.5);
        // Ordre 5.1 « côté » : FL FR C LFE SL SR.
        assert!((out[0] - 0.5 * g).abs() < 1e-6);
        assert!((out[1] + 0.25 * g).abs() < 1e-6);
        assert_eq!(out[2], 0.0);
        assert!((out[4] - 0.5 * g).abs() < 1e-6);
        assert!((out[5] + 0.25 * g).abs() < 1e-6);
    }

    #[test]
    fn x3_fills_sides_and_back() {
        let mut r = Router::new(MASK_STEREO, MASK_7_1, 48_000, params(Mode::X3));
        let mut out = Vec::new();
        r.process(&[1.0, 0.0], &mut out);
        let g = db_to_gain(-2.5);
        // Ordre 7.1 : FL FR C LFE BL BR SL SR.
        for k in [0, 4, 6] {
            assert!((out[k] - g).abs() < 1e-6, "canal {k}");
        }
        for k in [1, 5, 7] {
            assert_eq!(out[k], 0.0);
        }
    }

    #[test]
    fn multichannel_source_passes_through() {
        let mut r = Router::new(MASK_7_1, MASK_7_1, 48_000, params(Mode::X3));
        let mut out = Vec::new();
        let frame = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        r.process(&frame, &mut out);
        assert!(r.native());
        assert_eq!(out, frame.to_vec());
    }

    #[test]
    fn stereo_in_multichannel_cable_is_upmixed() {
        let mut r = Router::new(MASK_7_1, MASK_5_1, 48_000, params(Mode::X2));
        let mut out = Vec::new();
        r.process(&[1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], &mut out);
        assert!(!r.native());
        assert!(out[4] > 0.5 && out[5] > 0.5);
    }

    #[test]
    fn lfe_gets_only_bass() {
        let rate = 48_000;
        let mut r = Router::new(MASK_STEREO, MASK_5_1, rate, params(Mode::X2));
        let tone = |hz: f32| -> f32 {
            let mut r2 = Router::new(MASK_STEREO, MASK_5_1, rate, params(Mode::X2));
            let mut input = Vec::new();
            for i in 0..rate as usize {
                let v = (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin();
                input.push(v);
                input.push(v);
            }
            let mut out = Vec::new();
            r2.process(&input, &mut out);
            out.chunks(6)
                .skip(rate as usize / 2)
                .map(|f| f[3].abs())
                .fold(0.0, f32::max)
        };
        assert!(tone(40.0) > 0.8);
        assert!(tone(2_000.0) < 0.01);
        let mut out = Vec::new();
        r.process(&[0.0, 0.0], &mut out);
        assert_eq!(out.len(), 6);
    }

    #[test]
    fn drift_buffer_keeps_target_fill() {
        // Entrée 0,1 % plus rapide que la sortie : le remplissage doit rester
        // borné au lieu de grossir indéfiniment.
        let mut d = DriftBuffer::new(2, 48_048, 48_000, 960);
        let mut out = vec![0.0; 480 * 2];
        let mut phase = 0u64;
        let mut before = 0;
        for i in 0..3000 {
            let n = 481; // ~48 048 / 100
            let mut block = Vec::with_capacity(n * 2);
            for _ in 0..n {
                let v = (phase as f32 * 0.01).sin();
                phase += 1;
                block.push(v);
                block.push(v);
            }
            d.push(&block);
            before = d.frames();
            d.pull(&mut out);
            if i > 100 {
                assert!(out.iter().any(|v| *v != 0.0), "trou au tour {i}");
            }
        }
        assert!((800..1500).contains(&before), "remplissage {before}");
        assert!(d.ratio() > 1.0);
    }

    #[test]
    fn drift_buffer_starts_silent_until_primed() {
        let mut d = DriftBuffer::new(1, 48_000, 48_000, 100);
        let mut out = vec![1.0; 10];
        d.push(&[0.5; 50]);
        d.pull(&mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        d.push(&[0.5; 100]);
        d.pull(&mut out);
        assert!(out.iter().all(|v| (*v - 0.5).abs() < 1e-6));
    }
}
