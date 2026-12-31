//! Configuration : `%APPDATA%\AudioPulseTray\config.toml`, créée au premier
//! lancement et relue automatiquement quand elle change.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub poll_interval_ms: u64,
    /// Installation réelle d'enceintes (« 5.1 », « 7.1.4 »…) ou « auto ».
    pub speakers: String,
    pub vlc: VlcConfig,
    pub mpc: MpcConfig,
    pub ui: UiConfig,
    pub analysis: AnalysisConfig,
    pub output: OutputConfig,
    pub upmix: UpmixConfig,
    pub update: UpdateConfig,
    /// Réglages appliqués tant qu'une appli tourne.
    pub rules: Vec<crate::rules::Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpmixConfig {
    /// "off" | "x2" | "x3".
    pub mode: String,
    pub x2_db: f32,
    pub x3_db: f32,
    pub lfe: bool,
    /// Vraie sortie pendant l'upmix (géré par AudioPulse).
    pub device: String,
}

impl Default for UpmixConfig {
    fn default() -> Self {
        UpmixConfig {
            mode: "off".into(),
            x2_db: -1.5,
            x3_db: -2.5,
            lfe: true,
            device: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OutputConfig {
    /// Flux de silence permanent sur une sortie numérique (S/PDIF, HDMI)
    /// pour que l'ampli ne coupe pas le début des sons.
    pub keep_awake: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisConfig {
    /// Écouter la sortie multicanale pour repérer les canaux recopiés
    /// (faux surround). Rien n'est enregistré.
    pub loopback: bool,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        AnalysisConfig { loopback: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Regarder sur GitHub (une fois par jour) si une nouvelle version existe.
    pub check: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        UpdateConfig { check: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MpcConfig {
    pub enabled: bool,
    pub url: String,
    pub timeout_ms: u64,
    /// Lire les en-têtes du fichier en cours pour connaître le codec.
    pub read_files: bool,
}

impl Default for MpcConfig {
    fn default() -> Self {
        MpcConfig {
            enabled: true,
            url: "http://127.0.0.1:13579".into(),
            timeout_ms: 250,
            read_files: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VlcConfig {
    pub enabled: bool,
    pub url: String,
    pub password: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SourcePriority {
    #[default]
    Auto,
    Vlc,
    Mpc,
    Windows,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub source_priority: SourcePriority,
    pub show_sample_rate: bool,
    pub show_device_name: bool,
    /// Secondes sans son avant de passer l'icône en « silence ».
    pub silence_after_s: u64,
    /// Notification Windows quand la sortie change ou que le format se dégrade.
    pub notifications: bool,
    /// Badges HDR, HDR10+, Dolby Vision en haut de la fenêtre de détail.
    pub show_hdr: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            poll_interval_ms: 1500,
            speakers: "auto".into(),
            vlc: VlcConfig::default(),
            mpc: MpcConfig::default(),
            ui: UiConfig::default(),
            analysis: AnalysisConfig::default(),
            output: OutputConfig::default(),
            upmix: UpmixConfig::default(),
            update: UpdateConfig::default(),
            rules: Vec::new(),
        }
    }
}

impl Default for VlcConfig {
    fn default() -> Self {
        VlcConfig {
            enabled: true,
            url: "http://127.0.0.1:8080".into(),
            password: String::new(),
            timeout_ms: 1000,
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            source_priority: SourcePriority::Auto,
            show_sample_rate: true,
            show_device_name: true,
            silence_after_s: 5,
            notifications: true,
            show_hdr: true,
        }
    }
}

impl Config {
    /// Bornes de sécurité : une valeur absurde ne doit ni figer ni saturer.
    pub fn sanitized(mut self) -> Self {
        self.poll_interval_ms = self.poll_interval_ms.clamp(250, 60_000);
        self.vlc.timeout_ms = self.vlc.timeout_ms.clamp(50, 2_000);
        self.mpc.timeout_ms = self.mpc.timeout_ms.clamp(50, 2_000);
        self.ui.silence_after_s = self.ui.silence_after_s.clamp(1, 600);
        let db = |v: f32| {
            if v.is_finite() {
                v.clamp(-12.0, 0.0)
            } else {
                0.0
            }
        };
        self.upmix.x2_db = db(self.upmix.x2_db);
        self.upmix.x3_db = db(self.upmix.x3_db);
        self.upmix.mode = crate::upmix::Mode::parse(&self.upmix.mode).key().into();
        self
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str::<Config>(text)
            .map(Config::sanitized)
            .map_err(|e| e.to_string())
    }

    /// Fichier commenté : on l'écrit nous-mêmes plutôt que via serde pour
    /// garder les explications à chaque sauvegarde.
    pub fn to_toml(&self) -> String {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let prio = match self.ui.source_priority {
            SourcePriority::Auto => "auto",
            SourcePriority::Vlc => "vlc",
            SourcePriority::Mpc => "mpc",
            SourcePriority::Windows => "windows",
        };
        let mut text = format!(
            r#"# AudioPulse Tray : configuration. Plus simple : clic droit sur l'icône › Options.
# Relue automatiquement à chaque enregistrement.

# Intervalle de mise à jour en millisecondes (250 à 60000).
poll_interval_ms = {poll}

# Ton installation réelle d'enceintes, pour repérer le son envoyé « dans le vide »
# (canaux qui portent du son sans enceinte derrière).
# "auto" = reprendre les enceintes cochées dans Windows (Panneau de configuration
# › Son › Configurer). Exemples : "2.0", "5.1", "7.1", "5.1.2", "7.1.4".
speakers = "{speakers}"

[vlc]
# Recommandé : clic droit sur l'icône › « Installer le module VLC ». Il donne la
# piste réellement choisie, sans réseau ni mot de passe.
# L'interface web de VLC reste possible en secours : elle n'est utilisée que si
# un mot de passe est renseigné ici (et ne dit pas quelle piste est active).
enabled = {vlc_enabled}
url = "{vlc_url}"
password = "{vlc_password}"
timeout_ms = {vlc_timeout}

[mpc]
# MPC-HC / MPC-BE : Options › Lecteur › Interface Web › « Écouter sur le port 13579 ».
# L'interface web ne donne pas le codec : il est lu dans l'en-tête du fichier
# (MKV, MP4), une seule fois par fichier. Ce réglage vaut aussi pour VLC
# (débit, CBR/VBR, résolution). read_files = false pour s'en passer.
enabled = {mpc_enabled}
url = "{mpc_url}"
timeout_ms = {mpc_timeout}
read_files = {mpc_read}

[ui]
# "auto" | "vlc" | "mpc" | "windows"
source_priority = "{prio}"
show_sample_rate = {show_sr}
show_device_name = {show_dev}
silence_after_s = {silence}
# Notification quand la sortie change, que des canaux sont fusionnés
# ou envoyés sans enceinte, ou que le format de sortie baisse.
notifications = {notif}
# Badges HDR, HDR10+, Dolby Vision en haut de la fenêtre de détail.
show_hdr = {show_hdr}

[analysis]
# Écoute la sortie Windows (capture « loopback », rien n'est enregistré) pour
# repérer un faux surround : des canaux qui ne sont que des copies d'autres
# canaux (stéréo recopiée dans les surround, 5.1 étalé sur 7.1).
# Ne tourne que quand du son sort sur plus de deux canaux.
loopback = {loopback}

[output]
# Garder la sortie numérique éveillée (S/PDIF optique ou coaxial, HDMI).
# Sans son, Windows coupe le signal numérique ; au son suivant, l'ampli ou le
# décodeur doit se recaler et reste muet un instant : le début des
# notifications est mangé. Avec true, AudioPulse envoie en continu du silence
# (des zéros, inaudibles) sur la sortie par défaut quand elle est numérique.
# Le flux est lâché après 10 min sans clavier ni souris pour laisser le PC se
# mettre en veille. Une appli en mode exclusif (bitstream) reste prioritaire.
keep_awake = {keep_awake}

[upmix]
# Stéréo X2 / X3 : la stéréo recopiée sur les enceintes arrière (X2, 5.1) ou
# sur les côtés et l'arrière (X3, 7.1). Le plus simple : menu « Upmix stéréo » ou Options.
# Nécessite une carte son virtuelle (VB-Cable) : pendant l'upmix, elle devient
# la sortie par défaut de Windows, AudioPulse la lit, recopie les canaux et
# envoie le résultat à la vraie sortie (environ 40 ms de délai).
# Une source déjà multicanale (film 5.1) passe telle quelle.
# "off" | "x2" | "x3"
mode = "{up_mode}"
# Baisse des enceintes principales pour compenser les enceintes en plus (dB).
x2_db = {x2_db:?}
x3_db = {x3_db:?}
# Envoie les graves de la stéréo (sous 120 Hz) au caisson.
lfe = {up_lfe}
# Vraie sortie pendant l'upmix, gérée par AudioPulse : ne pas modifier.
device = "{up_dev}"

[update]
# Regarde une fois par jour sur GitHub si une nouvelle version existe
# (une requête vers api.github.com, rien d'autre n'est envoyé).
# La mise à jour elle-même ne se fait que sur ton clic, depuis le menu.
check = {update_check}

# Règles par appli : tant que l'appli tourne, ces réglages remplacent les autres,
# puis tout revient comme avant. Le plus simple : Options › Règles.
# app : « jeu.exe », ou le chemin complet. Un réglage absent = ne pas changer.
# upmix : "off" | "x2" | "x3". hdr = true / false : HDR activé ou coupé sur les écrans compatibles.
"#,
            poll = self.poll_interval_ms,
            speakers = esc(&self.speakers),
            vlc_enabled = self.vlc.enabled,
            vlc_url = esc(&self.vlc.url),
            vlc_password = esc(&self.vlc.password),
            vlc_timeout = self.vlc.timeout_ms,
            mpc_enabled = self.mpc.enabled,
            mpc_url = esc(&self.mpc.url),
            mpc_timeout = self.mpc.timeout_ms,
            mpc_read = self.mpc.read_files,
            notif = self.ui.notifications,
            show_hdr = self.ui.show_hdr,
            show_sr = self.ui.show_sample_rate,
            show_dev = self.ui.show_device_name,
            silence = self.ui.silence_after_s,
            update_check = self.update.check,
            loopback = self.analysis.loopback,
            keep_awake = self.output.keep_awake,
            up_mode = esc(&self.upmix.mode),
            x2_db = self.upmix.x2_db,
            x3_db = self.upmix.x3_db,
            up_lfe = self.upmix.lfe,
            up_dev = esc(&self.upmix.device),
        );
        for r in &self.rules {
            text.push_str(&format!(
                "\n[[rules]]\napp = \"{}\"\nenabled = {}\n",
                esc(&r.app),
                r.enabled
            ));
            if !r.output.is_empty() {
                text.push_str(&format!(
                    "output = \"{}\"\noutput_name = \"{}\"\n",
                    esc(&r.output),
                    esc(&r.output_name)
                ));
            }
            if !r.upmix.is_empty() {
                text.push_str(&format!("upmix = \"{}\"\n", esc(&r.upmix)));
            }
            if let Some(k) = r.keep_awake {
                text.push_str(&format!("keep_awake = {k}\n"));
            }
            if let Some(on) = r.hdr {
                text.push_str(&format!("hdr = {on}\n"));
            }
            if !r.profiles.is_empty() {
                let list: Vec<String> = r
                    .profiles
                    .iter()
                    .map(|p| {
                        format!(
                            "{{ screen = \"{}\", profile = \"{}\" }}",
                            esc(&p.screen),
                            esc(&p.profile)
                        )
                    })
                    .collect();
                text.push_str(&format!("profiles = [{}]\n", list.join(", ")));
            }
        }
        text
    }
}

/// `%APPDATA%\AudioPulseTray\config.toml` (jamais à côté de l'exe : Program
/// Files n'est pas inscriptible).
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("AudioPulseTray").join("config.toml")
}

/// Charge la config ; la crée si elle n'existe pas. En cas d'erreur de
/// syntaxe, garde les valeurs par défaut et renvoie le message.
pub fn load_or_create(path: &Path) -> (Config, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::parse(&text) {
            Ok(c) => (c, None),
            Err(e) => (
                Config::default(),
                Some(format!("config.toml invalide : {e}")),
            ),
        },
        Err(_) => {
            let c = Config::default();
            let err = save(path, &c).err();
            (c, err)
        }
    }
}

pub fn save(path: &Path, c: &Config) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, c.to_toml()).map_err(|e| e.to_string())
}

/// Modifie la version sur disque et l'enregistre. Un fichier illisible est
/// d'abord mis de côté : repartir des valeurs par défaut l'effacerait.
pub fn edit(path: &Path, f: impl FnOnce(&mut Config)) -> Result<Config, String> {
    let (mut c, err) = load_or_create(path);
    if err.is_some() && path.exists() {
        std::fs::copy(path, path.with_extension("invalide.toml")).map_err(|e| e.to_string())?;
    }
    f(&mut c);
    save(path, &c)?;
    Ok(c)
}

pub fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_values() {
        let mut c = Config::default();
        c.speakers = "5.1.2".into();
        c.vlc.password = "pa\"ss".into();
        c.ui.source_priority = SourcePriority::Mpc;
        c.mpc.read_files = false;
        c.ui.notifications = false;
        c.analysis.loopback = false;
        c.output.keep_awake = true;
        c.upmix.mode = "x3".into();
        c.upmix.x2_db = -3.0;
        c.upmix.lfe = false;
        c.upmix.device = "{0.0.0.00000000}.{abc}".into();
        c.rules = vec![
            crate::rules::Rule {
                app: r"D:\Jeux\Jeu.exe".into(),
                output: "{0.0.0.00000000}.{def}".into(),
                output_name: "TV \"salon\" (HDMI)".into(),
                upmix: "x2".into(),
                keep_awake: Some(false),
                hdr: Some(true),
                profiles: vec![crate::rules::ScreenProfile {
                    screen: r"\\?\DISPLAY#LG#1".into(),
                    profile: "Cinéma P3.icm".into(),
                }],
                ..Default::default()
            },
            crate::rules::Rule {
                app: "vlc.exe".into(),
                enabled: false,
                hdr: Some(false),
                ..Default::default()
            },
        ];
        let back = Config::parse(&c.to_toml()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn partial_file_uses_defaults() {
        let c = Config::parse("speakers = \"7.1\"\n[vlc]\npassword = \"x\"\n").unwrap();
        assert_eq!(c.speakers, "7.1");
        assert_eq!(c.vlc.password, "x");
        assert_eq!(c.vlc.url, "http://127.0.0.1:8080");
        assert_eq!(c.poll_interval_ms, 1500);
    }

    #[test]
    fn values_are_clamped() {
        let c = Config::parse("poll_interval_ms = 1\n[vlc]\ntimeout_ms = 99999\n").unwrap();
        assert_eq!(c.poll_interval_ms, 250);
        assert_eq!(c.vlc.timeout_ms, 2000);
    }

    #[test]
    fn invalid_file_reports_error() {
        assert!(Config::parse("poll_interval_ms = \"vite\"").is_err());
    }

    #[test]
    fn edit_keeps_a_copy_of_a_broken_file() {
        let dir = std::env::temp_dir().join(format!("apt-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "speakers = \"5.1\"\noups").unwrap();
        edit(&path, |c| c.ui.notifications = false).unwrap();
        let (c, err) = load_or_create(&path);
        assert!(err.is_none() && !c.ui.notifications);
        let kept = std::fs::read_to_string(dir.join("config.invalide.toml")).unwrap();
        assert!(kept.contains("oups"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_file_when_missing() {
        let dir = std::env::temp_dir().join(format!("apt-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);
        let (c, err) = load_or_create(&path);
        assert!(err.is_none());
        assert_eq!(c, Config::default());
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
