//! Règles par application : tant que l'appli tourne, AudioPulse choisit la
//! sortie, l'upmix, le maintien en éveil et le HDR, puis remet l'état d'avant.
//! Module pur (aucun appel Windows) ; le thread qui applique les décisions est
//! dans `win/rules.rs`.

use crate::upmix::Mode;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Une appli absente moins longtemps que ça est considérée comme toujours
/// ouverte : lanceurs et jeux se ferment souvent pour se rouvrir aussitôt.
pub const GRACE: Duration = Duration::from_secs(4);

/// Un réglage vide (ou absent du fichier) veut dire « ne pas changer ».
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    /// « jeu.exe », ou un chemin complet pour départager deux exécutables de
    /// même nom.
    pub app: String,
    pub enabled: bool,
    /// Identifiant Windows de la sortie.
    pub output: String,
    /// Son nom, pour l'afficher même débranchée.
    pub output_name: String,
    /// "" | "off" | "x2" | "x3".
    pub upmix: String,
    pub keep_awake: Option<bool>,
    pub hdr: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Rule {
            app: String::new(),
            enabled: true,
            output: String::new(),
            output_name: String::new(),
            upmix: String::new(),
            keep_awake: None,
            hdr: false,
        }
    }
}

impl Rule {
    pub fn upmix_mode(&self) -> Option<Mode> {
        (!self.upmix.trim().is_empty()).then(|| Mode::parse(&self.upmix))
    }

    /// La règle demande-t-elle un chemin complet, et pas seulement un nom ?
    pub fn wants_path(&self) -> bool {
        self.app.contains(['\\', '/'])
    }

    /// « jeu.exe », en minuscules.
    pub fn exe(&self) -> String {
        file_name(&self.app).to_lowercase()
    }

    pub fn is_for(&self, app: &str) -> bool {
        self.app.to_lowercase() == app.to_lowercase()
    }

    /// Résumé affiché dans la liste des règles.
    pub fn summary(&self) -> String {
        let mut v: Vec<String> = Vec::new();
        if !self.output.is_empty() {
            v.push(if self.output_name.is_empty() {
                "Sortie choisie".into()
            } else {
                self.output_name.clone()
            });
        }
        match self.upmix_mode() {
            Some(Mode::Off) => v.push("Sans upmix".into()),
            Some(Mode::X2) => v.push("Stéréo X2".into()),
            Some(Mode::X3) => v.push("Stéréo X3".into()),
            None => {}
        }
        match self.keep_awake {
            Some(true) => v.push("Sortie éveillée".into()),
            Some(false) => v.push("Sortie non maintenue".into()),
            None => {}
        }
        if self.hdr {
            v.push("HDR".into());
        }
        if v.is_empty() {
            "Aucun réglage choisi".into()
        } else {
            v.join(" · ")
        }
    }
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Écran compatible HDR.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScreenInfo {
    /// Chemin Windows de l'écran.
    pub path: String,
    /// « LG TV SSCR2 », ou « Écran 1 » s'il ne dit pas son nom.
    pub name: String,
    pub on: bool,
}

/// Ce que demandent, ensemble, les règles des applis ouvertes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Wanted {
    /// Applis dont la règle est en cours, la plus récente d'abord.
    pub apps: Vec<String>,
    pub output: Option<String>,
    pub upmix: Option<Mode>,
    pub keep_awake: Option<bool>,
    pub hdr: bool,
}

/// Retient l'ordre d'ouverture des applis qui ont une règle.
#[derive(Debug, Default)]
pub struct Tracker {
    /// (appli, vue pour la dernière fois), la plus ancienne d'abord.
    open: Vec<(String, Instant)>,
}

impl Tracker {
    /// Chaque réglage vient de l'appli ouverte le plus récemment parmi celles
    /// qui le choisissent.
    pub fn update(
        &mut self,
        rules: &[Rule],
        running: impl Fn(&Rule) -> bool,
        now: Instant,
    ) -> Wanted {
        for r in rules.iter().filter(|r| r.enabled && !r.app.is_empty()) {
            let key = r.app.to_lowercase();
            let known = self.open.iter_mut().find(|(k, _)| *k == key);
            if running(r) {
                match known {
                    Some((_, seen)) => *seen = now,
                    None => self.open.push((key, now)),
                }
            }
        }
        self.open
            .retain(|(_, seen)| now.duration_since(*seen) < GRACE);
        let mut w = Wanted::default();
        for (key, _) in self.open.iter().rev() {
            // Règle supprimée ou suspendue : effet immédiat.
            let Some(r) = rules.iter().find(|r| r.enabled && r.is_for(key)) else {
                continue;
            };
            w.apps.push(r.app.clone());
            if w.output.is_none() && !r.output.is_empty() {
                w.output = Some(r.output.clone());
            }
            w.upmix = w.upmix.or(r.upmix_mode());
            w.keep_awake = w.keep_awake.or(r.keep_awake);
            w.hdr |= r.hdr;
        }
        w
    }
}

/// Sortie remplacée par une règle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputMark {
    pub before: String,
    pub set: String,
}

/// Ce qu'il faudra remettre. Gardé sur disque : si AudioPulse s'arrête
/// brutalement, le lancement suivant s'en charge.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub output: Option<OutputMark>,
    /// Le HDR a été demandé par une règle.
    pub hdr: bool,
    /// Écrans dont AudioPulse a activé le HDR (ceux déjà en HDR n'y sont pas).
    pub hdr_screens: Vec<String>,
}

impl Saved {
    /// Décide du changement de sortie. `current` : vraie sortie actuelle ;
    /// `present` : la sortie demandée est branchée. La sortie n'est imposée
    /// qu'une fois : un choix fait à la main ensuite est respecté.
    pub fn plan_output(
        &mut self,
        wanted: Option<&str>,
        present: bool,
        current: Option<&str>,
    ) -> Option<String> {
        let current = current?;
        match wanted {
            Some(w) => {
                if !present || self.output.as_ref().is_some_and(|m| m.set == w) {
                    return None;
                }
                let before = match self.output.take() {
                    // `current` peut avoir un temps de retard sur la demande
                    // précédente : il vaut alors encore `before`.
                    Some(m) if current == m.set || current == m.before => m.before,
                    _ => current.to_string(),
                };
                self.output = Some(OutputMark {
                    before,
                    set: w.to_string(),
                });
                Some(w.to_string())
            }
            None => {
                let m = self.output.take()?;
                (current == m.set || current == m.before).then_some(m.before)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(app: &str) -> Rule {
        Rule {
            app: app.into(),
            ..Default::default()
        }
    }

    #[test]
    fn latest_app_wins_field_by_field() {
        let mut music = rule("Spotify.exe");
        music.output = "casque".into();
        music.upmix = "x2".into();
        let mut game = rule("jeu.exe");
        game.upmix = "off".into();
        game.hdr = true;
        let rules = [game, music];
        let mut t = Tracker::default();
        let t0 = Instant::now();
        let w = t.update(&rules, |r| r.app == "Spotify.exe", t0);
        assert_eq!(w.upmix, Some(Mode::X2));
        assert!(!w.hdr);
        // Le jeu démarre ensuite : son upmix gagne, la sortie reste.
        let t1 = t0 + Duration::from_secs(1);
        let w = t.update(&rules, |_| true, t1);
        assert_eq!(w.apps, ["jeu.exe", "Spotify.exe"]);
        assert_eq!(w.output.as_deref(), Some("casque"));
        assert_eq!(w.upmix, Some(Mode::Off));
        assert!(w.hdr);
        // Le jeu se ferme : retour à la règle précédente.
        let only_music = |r: &Rule| r.app == "Spotify.exe";
        let w = t.update(&rules, only_music, t1 + Duration::from_secs(1));
        assert!(w.hdr, "encore dans le délai de grâce");
        // La musique, elle, tourne toujours.
        let w = t.update(&rules, only_music, t1 + GRACE);
        assert_eq!(w.upmix, Some(Mode::X2));
        assert!(!w.hdr);
    }

    #[test]
    fn restart_within_grace_and_suspended_rule() {
        let mut rules = vec![rule("jeu.exe")];
        rules[0].hdr = true;
        let mut t = Tracker::default();
        let t0 = Instant::now();
        assert!(t.update(&rules, |_| true, t0).hdr);
        let s = Duration::from_secs;
        assert!(t.update(&rules, |_| false, t0 + s(2)).hdr);
        assert!(t.update(&rules, |_| true, t0 + s(3)).hdr);
        assert!(t.update(&rules, |_| false, t0 + s(6)).hdr);
        rules[0].enabled = false;
        assert_eq!(t.update(&rules, |_| true, t0 + s(6)), Wanted::default());
    }

    #[test]
    fn output_is_set_once_then_restored() {
        let mut s = Saved::default();
        assert_eq!(
            s.plan_output(Some("B"), true, Some("A")).as_deref(),
            Some("B")
        );
        // Windows n'a pas encore basculé, puis si.
        assert_eq!(s.plan_output(Some("B"), true, Some("A")), None);
        assert_eq!(s.plan_output(Some("B"), true, Some("B")), None);
        // Une deuxième règle prend la main : l'état d'origine est gardé.
        assert_eq!(
            s.plan_output(Some("C"), true, Some("B")).as_deref(),
            Some("C")
        );
        assert_eq!(s.plan_output(None, true, Some("C")).as_deref(), Some("A"));
        assert_eq!(s.output, None);
        assert_eq!(s.plan_output(None, true, Some("A")), None);
    }

    #[test]
    fn manual_choice_is_respected() {
        let mut s = Saved::default();
        s.plan_output(Some("B"), true, Some("A"));
        assert_eq!(s.plan_output(Some("B"), true, Some("D")), None);
        assert_eq!(s.plan_output(None, true, Some("D")), None);
        assert_eq!(s.output, None);
    }

    #[test]
    fn unplugged_output_waits() {
        let mut s = Saved::default();
        assert_eq!(s.plan_output(Some("B"), false, Some("A")), None);
        assert_eq!(s.output, None);
        assert!(s.plan_output(Some("B"), true, Some("A")).is_some());
        // Un écran HDMI disparaît un instant quand le HDR change.
        assert_eq!(s.plan_output(Some("B"), false, Some("A")), None);
        assert_eq!(s.plan_output(None, false, Some("B")).as_deref(), Some("A"));
        // Aucune sortie connue pour l'instant : on garde de quoi restaurer.
        s.plan_output(Some("B"), true, Some("A"));
        assert_eq!(s.plan_output(None, false, None), None);
        assert!(s.output.is_some());
    }

    #[test]
    fn names_and_summary() {
        let mut r = rule(r"D:\Jeux\Jeu.exe");
        assert!(r.wants_path());
        assert_eq!(r.exe(), "jeu.exe");
        assert_eq!(r.summary(), "Aucun réglage choisi");
        r.output = "id".into();
        r.output_name = "TV (HDMI)".into();
        r.upmix = "x3".into();
        r.hdr = true;
        assert_eq!(r.summary(), "TV (HDMI) · Stéréo X3 · HDR");
    }
}
