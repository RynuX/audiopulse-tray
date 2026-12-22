//! Contenu de la fenêtre d'options : pages, lignes, et effet de chaque réglage
//! sur `Config`. Module pur (aucun appel Windows), le dessin et la souris sont
//! dans `win/options.rs`.

use crate::channels::Layout;
use crate::config::{Config, SourcePriority};
use crate::upmix::Mode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    General,
    Speakers,
    Players,
    Upmix,
    Advanced,
}

impl Page {
    pub const ALL: [Page; 5] = [
        Page::General,
        Page::Speakers,
        Page::Players,
        Page::Upmix,
        Page::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::General => "Général",
            Page::Speakers => "Enceintes",
            Page::Players => "Lecteurs",
            Page::Upmix => "Upmix",
            Page::Advanced => "Avancé",
        }
    }
}

/// Ce que la fenêtre sait en dehors de `config.toml`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Env {
    pub autostart: bool,
    pub vlc_module: bool,
    pub cable: bool,
    pub can_x2: bool,
    pub can_x3: bool,
    pub upmix_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Autostart,
    Notifications,
    UpdateCheck,
    ShowRate,
    ShowDevice,
    KeepAwake,
    Loopback,
    ReadFiles,
    Vlc,
    Mpc,
    UpmixLfe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Poll,
    Silence,
    X2Db,
    X3Db,
    VlcTimeout,
    MpcTimeout,
}

/// Champs de texte (vrais contrôles EDIT de Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    VlcUrl,
    VlcPassword,
    MpcUrl,
}

impl Field {
    pub const ALL: [Field; 3] = [Field::VlcUrl, Field::VlcPassword, Field::MpcUrl];

    pub fn get(self, c: &Config) -> &str {
        match self {
            Field::VlcUrl => &c.vlc.url,
            Field::VlcPassword => &c.vlc.password,
            Field::MpcUrl => &c.mpc.url,
        }
    }

    /// Une adresse vidée reprend sa valeur par défaut.
    pub fn set(self, c: &mut Config, v: &str) {
        let d = Config::default();
        let url = |v: &str, default: String| {
            let v = v.trim();
            if v.is_empty() {
                default
            } else if v.contains("://") {
                v.to_string()
            } else {
                format!("http://{v}")
            }
        };
        match self {
            Field::VlcUrl => c.vlc.url = url(v, d.vlc.url),
            Field::VlcPassword => c.vlc.password = v.to_string(),
            Field::MpcUrl => c.mpc.url = url(v, d.mpc.url),
        }
    }
}

/// Ce que fait un clic.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Page(Page),
    Toggle(Toggle),
    Speakers(String),
    Priority(SourcePriority),
    /// Passe par une confirmation : la sortie par défaut de Windows change.
    Upmix(Mode),
    /// +1 ou -1 cran.
    Step(Step, i32),
    VlcModule,
    GetCable,
    OpenFile,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Switch(Toggle, bool),
    /// Choix exclusif : (libellé, choisi, effet).
    Choice(Vec<(String, bool, Action)>),
    Stepper(Step, String),
    Text(Field),
    Button(&'static str, Action),
    /// Simple information.
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: &'static str,
    pub help: String,
    pub control: Control,
}

fn row(label: &'static str, help: &str, control: Control) -> Row {
    Row {
        label,
        help: help.into(),
        control,
    }
}

pub const SPEAKERS: [&str; 9] = [
    "2.0", "2.1", "4.0", "5.1", "7.1", "5.1.2", "5.1.4", "7.1.2", "7.1.4",
];

pub fn rows(page: Page, c: &Config, env: &Env) -> Vec<Row> {
    let sw = |t: Toggle| Control::Switch(t, toggle_value(t, c, env));
    let st = |s: Step| Control::Stepper(s, step_label(s, c));
    match page {
        Page::General => vec![
            row("Lancer au démarrage", "", sw(Toggle::Autostart)),
            row(
                "Notifications",
                "Sortie changée, canaux fusionnés ou perdus.",
                sw(Toggle::Notifications),
            ),
            row(
                "Chercher les mises à jour",
                "Une fois par jour, sur GitHub.",
                sw(Toggle::UpdateCheck),
            ),
            row(
                "Fréquence dans l'infobulle",
                "Exemple : 48 kHz.",
                sw(Toggle::ShowRate),
            ),
            row(
                "Périphérique dans l'infobulle",
                "Le nom de la sortie audio.",
                sw(Toggle::ShowDevice),
            ),
        ],
        Page::Speakers => {
            // `Layout` et non le texte : « 5.1 » et « 5.1.0 » sont le même choix.
            let cur = Layout::parse(&c.speakers);
            let mut v = vec![(
                "Auto".to_string(),
                cur.is_none(),
                Action::Speakers("auto".into()),
            )];
            for s in SPEAKERS {
                let on = cur.is_some() && cur == Layout::parse(s);
                v.push((s.to_string(), on, Action::Speakers(s.into())));
            }
            // Valeur écrite à la main dans le fichier : elle reste visible.
            if let (Some(l), false) = (cur, v.iter().any(|(_, on, _)| *on)) {
                v.push((l.label(), true, Action::Speakers(c.speakers.clone())));
            }
            vec![
                row(
                    "Ton installation",
                    "Repère le son envoyé dans le vide. Auto : les enceintes cochées dans Windows.",
                    Control::Choice(v),
                ),
                row(
                    "Garder la sortie numérique éveillée",
                    "S/PDIF, HDMI : l'ampli ne coupe plus le début des sons.",
                    sw(Toggle::KeepAwake),
                ),
                row(
                    "Repérer le faux surround",
                    "Compare les canaux de la sortie. Rien n'est enregistré.",
                    sw(Toggle::Loopback),
                ),
            ]
        }
        Page::Players => {
            let p = |label: &str, p: SourcePriority| {
                (
                    label.to_string(),
                    c.ui.source_priority == p,
                    Action::Priority(p),
                )
            };
            vec![
                row(
                    "Source prioritaire",
                    "",
                    Control::Choice(vec![
                        p("Auto", SourcePriority::Auto),
                        p("VLC", SourcePriority::Vlc),
                        p("MPC", SourcePriority::Mpc),
                        p("Windows seulement", SourcePriority::Windows),
                    ]),
                ),
                row("Suivre VLC", "", sw(Toggle::Vlc)),
                row(
                    "Module VLC",
                    if env.vlc_module {
                        "Installé : la piste choisie est connue."
                    } else {
                        "Donne la piste réellement choisie."
                    },
                    Control::Button(
                        if env.vlc_module {
                            "Retirer"
                        } else {
                            "Installer"
                        },
                        Action::VlcModule,
                    ),
                ),
                row(
                    "Suivre MPC-HC / MPC-BE",
                    "Interface Web à activer dans les options de MPC.",
                    sw(Toggle::Mpc),
                ),
                row(
                    "Lire les fichiers",
                    "Codec, débit et pistes, lus dans l'en-tête du média.",
                    sw(Toggle::ReadFiles),
                ),
            ]
        }
        Page::Upmix => {
            let cur = Mode::parse(&c.upmix.mode);
            let m = |label: &str, m: Mode| (label.to_string(), cur == m, Action::Upmix(m));
            let x2 = env.can_x2 || cur == Mode::X2;
            let x3 = env.can_x3 || cur == Mode::X3;
            let mut v = Vec::new();
            if !x2 && !x3 {
                v.push(row(
                    "Stéréo X2 / X3",
                    "Il faut une sortie et des enceintes en 5.1 (X2) ou en 7.1 (X3).",
                    Control::None,
                ));
                return v;
            }
            let mut modes = vec![m("Désactivé", Mode::Off)];
            if x2 {
                modes.push(m("Stéréo X2", Mode::X2));
            }
            if x3 {
                modes.push(m("Stéréo X3", Mode::X3));
            }
            v.push(row(
                "Mode",
                match (cur, &env.upmix_error) {
                    (Mode::Off, _) | (_, None) => {
                        "X2 : avant recopié à l'arrière. X3 : aussi sur les côtés."
                    }
                    (_, Some(e)) => e.as_str(),
                },
                Control::Choice(modes),
            ));
            if !env.cable {
                v.push(row(
                    "VB-Cable",
                    "Carte son virtuelle gratuite, nécessaire à l'upmix.",
                    Control::Button("Télécharger", Action::GetCable),
                ));
            }
            if x2 {
                v.push(row(
                    "Volume en X2",
                    "Compense les enceintes en plus.",
                    st(Step::X2Db),
                ));
            }
            if x3 {
                v.push(row(
                    "Volume en X3",
                    "Compense les enceintes en plus.",
                    st(Step::X3Db),
                ));
            }
            v.push(row(
                "Graves au caisson",
                "Sous 120 Hz.",
                sw(Toggle::UpmixLfe),
            ));
            v
        }
        Page::Advanced => vec![
            row("Relevé toutes les", "", st(Step::Poll)),
            row("Silence après", "", st(Step::Silence)),
            row("Adresse web de VLC", "", Control::Text(Field::VlcUrl)),
            row(
                "Mot de passe VLC",
                "Vide : interface web ignorée.",
                Control::Text(Field::VlcPassword),
            ),
            row("Délai max. VLC", "", st(Step::VlcTimeout)),
            row("Adresse web de MPC", "", Control::Text(Field::MpcUrl)),
            row("Délai max. MPC", "", st(Step::MpcTimeout)),
            row(
                "Fichier config.toml",
                "",
                Control::Button("Ouvrir", Action::OpenFile),
            ),
        ],
    }
}

fn toggle_value(t: Toggle, c: &Config, env: &Env) -> bool {
    match t {
        Toggle::Autostart => env.autostart,
        Toggle::Notifications => c.ui.notifications,
        Toggle::UpdateCheck => c.update.check,
        Toggle::ShowRate => c.ui.show_sample_rate,
        Toggle::ShowDevice => c.ui.show_device_name,
        Toggle::KeepAwake => c.output.keep_awake,
        Toggle::Loopback => c.analysis.loopback,
        Toggle::ReadFiles => c.mpc.read_files,
        Toggle::Vlc => c.vlc.enabled,
        Toggle::Mpc => c.mpc.enabled,
        Toggle::UpmixLfe => c.upmix.lfe,
    }
}

fn step_label(s: Step, c: &Config) -> String {
    let db = |v: f32| {
        format!("{v:.1} dB")
            .replace('.', ",")
            .replace("-0,0", "0,0")
    };
    match s {
        Step::Poll => format!("{:.2} s", c.poll_interval_ms as f64 / 1000.0).replace('.', ","),
        Step::Silence => format!("{} s", c.ui.silence_after_s),
        Step::X2Db => db(c.upmix.x2_db),
        Step::X3Db => db(c.upmix.x3_db),
        Step::VlcTimeout => format!("{} ms", c.vlc.timeout_ms),
        Step::MpcTimeout => format!("{} ms", c.mpc.timeout_ms),
    }
}

/// Applique à `c` une action qui ne touche que la configuration. Renvoie
/// `false` pour celles que la fenêtre traite elle-même (registre, module…).
pub fn apply(a: &Action, c: &mut Config) -> bool {
    match a {
        Action::Toggle(t) => {
            let v = match t {
                Toggle::Autostart => return false,
                Toggle::Notifications => &mut c.ui.notifications,
                Toggle::UpdateCheck => &mut c.update.check,
                Toggle::ShowRate => &mut c.ui.show_sample_rate,
                Toggle::ShowDevice => &mut c.ui.show_device_name,
                Toggle::KeepAwake => &mut c.output.keep_awake,
                Toggle::Loopback => &mut c.analysis.loopback,
                Toggle::ReadFiles => &mut c.mpc.read_files,
                Toggle::Vlc => &mut c.vlc.enabled,
                Toggle::Mpc => &mut c.mpc.enabled,
                Toggle::UpmixLfe => &mut c.upmix.lfe,
            };
            *v = !*v;
        }
        Action::Speakers(s) => c.speakers = s.clone(),
        Action::Priority(p) => c.ui.source_priority = *p,
        Action::Step(s, dir) => {
            let up = |v: u64, by: u64| {
                if *dir > 0 {
                    // Cran suivant, même si la valeur du fichier est entre deux.
                    (v / by + 1) * by
                } else {
                    v.saturating_sub(1) / by * by
                }
            };
            let db = |v: f32| ((v * 2.0).round() + *dir as f32) / 2.0;
            match s {
                Step::Poll => c.poll_interval_ms = up(c.poll_interval_ms, 250),
                Step::Silence => c.ui.silence_after_s = up(c.ui.silence_after_s, 1),
                Step::X2Db => c.upmix.x2_db = db(c.upmix.x2_db),
                Step::X3Db => c.upmix.x3_db = db(c.upmix.x3_db),
                Step::VlcTimeout => c.vlc.timeout_ms = up(c.vlc.timeout_ms, 50),
                Step::MpcTimeout => c.mpc.timeout_ms = up(c.mpc.timeout_ms, 50),
            }
            // Les bornes du fichier valent aussi ici.
            *c = std::mem::take(c).sanitized();
        }
        Action::Page(_)
        | Action::Upmix(_)
        | Action::VlcModule
        | Action::GetCable
        | Action::OpenFile => return false,
    }
    true
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    fn chosen(r: &Row) -> Vec<String> {
        match &r.control {
            Control::Choice(v) => v.iter().filter(|x| x.1).map(|x| x.0.clone()).collect(),
            _ => panic!("pas un choix"),
        }
    }

    #[test]
    fn toggles_flip_and_survive_the_file() {
        let env = Env::default();
        for page in Page::ALL {
            for r in rows(page, &Config::default(), &env) {
                let Control::Switch(t, before) = r.control else {
                    continue;
                };
                let mut c = Config::default();
                if !apply(&Action::Toggle(t), &mut c) {
                    assert_eq!(t, Toggle::Autostart);
                    continue;
                }
                let back = Config::parse(&c.to_toml()).unwrap();
                assert_eq!(toggle_value(t, &back, &env), !before, "{t:?}");
            }
        }
    }

    #[test]
    fn speakers_always_show_one_choice() {
        let mut c = Config::default();
        for (value, label) in [
            ("auto", "Auto"),
            ("5.1", "5.1"),
            ("5.1.0", "5.1"),
            ("9.1.6", "9.1.6"),
            ("n'importe quoi", "Auto"),
        ] {
            c.speakers = value.into();
            let r = rows(Page::Speakers, &c, &Env::default());
            assert_eq!(chosen(&r[0]), [label], "{value}");
        }
    }

    #[test]
    fn steps_stay_in_bounds() {
        let mut c = Config::default();
        for _ in 0..50 {
            apply(&Action::Step(Step::X2Db, 1), &mut c);
            apply(&Action::Step(Step::Poll, -1), &mut c);
            apply(&Action::Step(Step::Silence, -1), &mut c);
        }
        assert_eq!(c.upmix.x2_db, 0.0);
        assert_eq!(c.poll_interval_ms, 250);
        assert_eq!(c.ui.silence_after_s, 1);
        c.poll_interval_ms = 1300;
        apply(&Action::Step(Step::Poll, 1), &mut c);
        assert_eq!(c.poll_interval_ms, 1500);
        c.poll_interval_ms = 1300;
        apply(&Action::Step(Step::Poll, -1), &mut c);
        assert_eq!(c.poll_interval_ms, 1250);
    }

    #[test]
    fn upmix_offers_only_what_the_output_allows() {
        let c = Config::default();
        let mut env = Env::default();
        assert_eq!(rows(Page::Upmix, &c, &env)[0].control, Control::None);
        env.can_x2 = true;
        let r = rows(Page::Upmix, &c, &env);
        assert_eq!(chosen(&r[0]), ["Désactivé"]);
        assert!(matches!(&r[0].control, Control::Choice(v) if v.len() == 2));
        assert!(r.iter().any(|r| r.label == "VB-Cable"));
        assert!(!r.iter().any(|r| r.label == "Volume en X3"));
    }

    #[test]
    fn text_fields() {
        let mut c = Config::default();
        Field::MpcUrl.set(&mut c, " 192.168.1.5:13579 ");
        assert_eq!(c.mpc.url, "http://192.168.1.5:13579");
        Field::MpcUrl.set(&mut c, "");
        assert_eq!(c.mpc.url, Config::default().mpc.url);
        Field::VlcPassword.set(&mut c, " a ");
        assert_eq!(Field::VlcPassword.get(&c), " a ");
    }
}
