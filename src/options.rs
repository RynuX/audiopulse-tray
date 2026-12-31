//! Contenu de la fenêtre d'options : pages, lignes, et effet de chaque réglage
//! sur `Config`. Module pur (aucun appel Windows), le dessin et la souris sont
//! dans `win/options.rs`.

use crate::channels::Layout;
use crate::config::{Config, SourcePriority};
use crate::rules::{file_name, Rule, ScreenInfo, ScreenProfile};
use crate::upmix::Mode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    General,
    Speakers,
    Players,
    Upmix,
    Hdr,
    Rules,
    Advanced,
}

impl Page {
    pub const ALL: [Page; 7] = [
        Page::General,
        Page::Speakers,
        Page::Players,
        Page::Upmix,
        Page::Hdr,
        Page::Rules,
        Page::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::General => "Général",
            Page::Speakers => "Enceintes",
            Page::Players => "Lecteurs",
            Page::Upmix => "Upmix",
            Page::Hdr => "HDR",
            Page::Rules => "Règles",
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
    /// Sorties branchées : (ID, nom).
    pub outputs: Vec<(String, String)>,
    /// Applis entendues récemment, proposées pour une nouvelle règle.
    pub heard: Vec<String>,
    /// Applis dont la règle est en cours.
    pub running: Vec<String>,
    /// Titre lisible des applis connues : (« vlc.exe », « VLC media player »).
    pub titles: Vec<(String, String)>,
    /// Écrans allumés (`None` : pas encore regardé).
    pub screens: Option<Vec<ScreenInfo>>,
    pub hdr_failed: bool,
    pub profile_failed: bool,
    /// Mode d'upmix imposé en ce moment par une règle.
    pub rule_upmix: Option<Mode>,
    /// Règle ouverte dans la page « Règles » (nom de l'appli).
    pub open_rule: Option<String>,
}

impl Env {
    /// « VLC media player », sinon « vlc.exe ».
    fn title(&self, app: &str) -> String {
        let name = file_name(app);
        self.titles
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map_or(name, |(_, t)| t)
            .to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    Autostart,
    Notifications,
    UpdateCheck,
    ShowRate,
    ShowDevice,
    ShowHdr,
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
    /// Ouvre une règle, ou revient à la liste.
    OpenRule(Option<String>),
    AddRule(String),
    /// Choisit un exécutable sur le disque.
    BrowseRule,
    DeleteRule(String),
    /// Active ou coupe le HDR de cet écran, maintenant.
    ScreenHdr(String, bool),
    /// HDR tant que cette appli tourne : une règle, créée au besoin. `None` :
    /// ne pas changer.
    AppHdr(String, Option<bool>),
    /// Tous les réglages de cette appli, dans la page « Règles ».
    OpenApp(String),
    /// Choisit sur le disque une appli à passer en HDR.
    BrowseHdr,
    /// Page « Affichage » des paramètres de Windows.
    DisplaySettings,
    /// Modifie la règle de cette appli.
    Rule(String, RuleEdit),
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuleEdit {
    Enabled(bool),
    /// (ID, nom) ; `None` : ne pas changer, comme pour les suivants.
    Output(Option<(String, String)>),
    Upmix(Option<Mode>),
    KeepAwake(Option<bool>),
    Hdr(Option<bool>),
    /// (écran, profil) ; `None` : ne pas changer.
    Profile(String, Option<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Switch(Toggle, bool),
    /// Interrupteur qui porte son effet.
    Flag(bool, Action),
    /// Choix exclusif : (libellé, choisi, effet).
    Choice(Vec<(String, bool, Action)>),
    Stepper(Step, String),
    Text(Field),
    Button(&'static str, Action),
    /// Choix court à droite de la ligne, et bouton « … » pour la suite.
    Segment(Vec<(String, bool, Action)>, Action),
    /// Simple information.
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    pub help: String,
    pub control: Control,
    /// Appli dont l'icône précède le libellé.
    pub icon: Option<String>,
}

fn row(label: &str, help: &str, control: Control) -> Row {
    Row {
        label: label.into(),
        help: help.into(),
        control,
        icon: None,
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
            if let Some(m) = env.rule_upmix {
                let what = match m {
                    Mode::Off => "Désactivé",
                    Mode::X2 => "Stéréo X2",
                    Mode::X3 => "Stéréo X3",
                };
                v.push(row(
                    "Règle en cours",
                    &format!("{what} tant que l'appli tourne. Choisir un mode ici passe devant."),
                    Control::None,
                ));
            }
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
        Page::Hdr => hdr_rows(c, env),
        Page::Rules => {
            let open = env.open_rule.as_deref();
            match open.and_then(|a| c.rules.iter().find(|r| r.is_for(a))) {
                Some(r) => rule_rows(r, env),
                None => rule_list(c, env),
            }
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

fn hdr_rows(c: &Config, env: &Env) -> Vec<Row> {
    let mut v = Vec::new();
    let none = |help: &str| row("Écrans", help, Control::None);
    match env.screens.as_deref() {
        None => v.push(none("Recherche…")),
        Some(list) if !list.iter().any(|s| s.hdr) => {
            v.push(none("Aucun écran compatible HDR allumé."))
        }
        Some(list) => {
            for s in list.iter().filter(|s| s.hdr) {
                v.push(row(
                    &s.name,
                    if env.hdr_failed {
                        "Windows a refusé le dernier changement."
                    } else if s.on {
                        "Windows est en HDR sur cet écran."
                    } else {
                        "Windows est en SDR sur cet écran."
                    },
                    Control::Flag(s.on, Action::ScreenHdr(s.path.clone(), !s.on)),
                ));
            }
        }
    }

    v.push(row(
        "Par appli",
        "Tant qu'elle est ouverte. Auto : l'écran reste comme il est.",
        Control::Button("Ajouter…", Action::BrowseHdr),
    ));
    // Applis qui ont une règle, puis celles vues récemment.
    let mut apps: Vec<(String, Option<&Rule>)> =
        c.rules.iter().map(|r| (r.app.clone(), Some(r))).collect();
    for a in &env.heard {
        if !c
            .rules
            .iter()
            .any(|r| file_name(&r.app).eq_ignore_ascii_case(a))
        {
            apps.push((a.clone(), None));
        }
    }
    for (app, rule) in apps {
        let cur = rule.and_then(|r| r.hdr);
        let chip = |label: &str, v: Option<bool>| {
            let a = Action::AppHdr(app.clone(), v);
            (label.to_string(), cur == v, a)
        };
        let mut help = String::new();
        if let Some(r) = rule {
            help.push_str(state(r, env));
        }
        help.push_str(file_name(&app));
        if rule.is_some_and(|r| !r.profiles.is_empty()) {
            help.push_str(" · Profil couleur");
        }
        v.push(Row {
            icon: Some(app.clone()),
            ..row(
                &env.title(&app),
                &help,
                Control::Segment(
                    vec![
                        chip("Auto", None),
                        chip("ON", Some(true)),
                        chip("OFF", Some(false)),
                    ],
                    Action::OpenApp(app.clone()),
                ),
            )
        });
    }
    v.push(row(
        "Badges dans la fenêtre de détail",
        "HDR10, HDR10+, HLG et Dolby Vision du film, HDR de Windows.",
        Control::Switch(Toggle::ShowHdr, c.ui.show_hdr),
    ));
    v.push(row(
        "Paramètres d'affichage de Windows",
        "",
        Control::Button("Ouvrir", Action::DisplaySettings),
    ));
    v
}

fn state(r: &Rule, env: &Env) -> &'static str {
    if !r.enabled {
        "Suspendue · "
    } else if env.running.iter().any(|a| r.is_for(a)) {
        "En cours · "
    } else {
        ""
    }
}

/// Profil couleur de la règle, écran par écran.
fn profile_rows(r: &Rule, env: &Env) -> Vec<Row> {
    let screens = env.screens.as_deref().unwrap_or_default();
    let mut v = Vec::new();
    for s in screens {
        let chosen = r.profiles.iter().find(|p| p.screen == s.path);
        let mut names = s.profiles.clone().unwrap_or_default();
        // Profil retiré de l'écran depuis : le choix reste visible.
        if let Some(p) = chosen.filter(|p| !names.contains(&p.profile)) {
            names.push(p.profile.clone());
        }
        if names.is_empty() {
            continue;
        }
        let act =
            |p: Option<String>| Action::Rule(r.app.clone(), RuleEdit::Profile(s.path.clone(), p));
        let mut list = vec![("Ne pas changer".to_string(), chosen.is_none(), act(None))];
        for n in names {
            let on = chosen.is_some_and(|p| p.profile == n);
            let label = n
                .rsplit_once('.')
                .map_or(n.as_str(), |(a, _)| a)
                .to_string();
            list.push((label, on, act(Some(n))));
        }
        v.push(row(
            &format!("Profil couleur · {}", s.name),
            if env.profile_failed && chosen.is_some() {
                "Windows n'a pas accepté ce profil."
            } else {
                "Ceux associés à cet écran dans Windows."
            },
            Control::Choice(list),
        ));
    }
    if v.is_empty() && !screens.is_empty() {
        v.push(if screens.iter().any(|s| s.profiles.is_some()) {
            row(
                "Profil couleur",
                "Aucun profil associé à l'écran. Ajoute-le dans Affichage › Profil de couleur.",
                Control::Button("Ouvrir", Action::DisplaySettings),
            )
        } else {
            row(
                "Profil couleur",
                "Demande Windows 11, avec « Utiliser mes paramètres pour ce périphérique » \
                 coché dans Gestion des couleurs.",
                Control::None,
            )
        });
    }
    v
}

fn rule_list(c: &Config, env: &Env) -> Vec<Row> {
    let has = |app: &str| c.rules.iter().any(|r| r.is_for(app));
    let mut add: Vec<(String, bool, Action)> = env
        .heard
        .iter()
        .filter(|a| !has(a))
        .map(|a| (a.clone(), false, Action::AddRule(a.clone())))
        .collect();
    let help = if add.is_empty() {
        "Des réglages tant qu'une appli tourne, puis tout revient comme avant."
    } else {
        "Des réglages tant qu'une appli tourne, puis tout revient comme avant. \
         Applis entendues récemment :"
    };
    add.push(("Parcourir…".into(), false, Action::BrowseRule));
    let mut v = vec![row("Nouvelle règle", help, Control::Choice(add))];
    for r in &c.rules {
        v.push(Row {
            icon: Some(r.app.clone()),
            ..row(
                &env.title(&r.app),
                &format!("{}{}", state(r, env), r.summary()),
                Control::Button("Modifier", Action::OpenRule(Some(r.app.clone()))),
            )
        });
    }
    v
}

fn rule_rows(r: &Rule, env: &Env) -> Vec<Row> {
    let act = |e: RuleEdit| Action::Rule(r.app.clone(), e);
    let keep = "Ne pas changer".to_string();

    let mut outputs = vec![(
        keep.clone(),
        r.output.is_empty(),
        act(RuleEdit::Output(None)),
    )];
    for (id, name) in &env.outputs {
        outputs.push((
            name.clone(),
            *id == r.output,
            act(RuleEdit::Output(Some((id.clone(), name.clone())))),
        ));
    }
    let unplugged = !outputs.iter().any(|(_, on, _)| *on);
    if unplugged {
        let out = (r.output.clone(), r.output_name.clone());
        let name = if r.output_name.is_empty() {
            "Sortie choisie".to_string()
        } else {
            r.output_name.clone()
        };
        outputs.push((name, true, act(RuleEdit::Output(Some(out)))));
    }

    let cur = r.upmix_mode();
    let mut modes = vec![
        (keep.clone(), cur.is_none(), act(RuleEdit::Upmix(None))),
        (
            "Désactivé".to_string(),
            cur == Some(Mode::Off),
            act(RuleEdit::Upmix(Some(Mode::Off))),
        ),
    ];
    for (label, m) in [("Stéréo X2", Mode::X2), ("Stéréo X3", Mode::X3)] {
        if env.cable || cur == Some(m) {
            modes.push((label.into(), cur == Some(m), act(RuleEdit::Upmix(Some(m)))));
        }
    }

    let awake = |label: &str, k: Option<bool>| {
        (
            label.to_string(),
            r.keep_awake == k,
            act(RuleEdit::KeepAwake(k)),
        )
    };
    let hdr = |label: &str, v: Option<bool>| (label.to_string(), r.hdr == v, act(RuleEdit::Hdr(v)));
    let mut v = vec![
        Row {
            icon: Some(r.app.clone()),
            ..row(
                &env.title(&r.app),
                file_name(&r.app),
                Control::Button("Toutes les règles", Action::OpenRule(None)),
            )
        },
        row(
            "Règle active",
            "",
            Control::Flag(r.enabled, act(RuleEdit::Enabled(!r.enabled))),
        ),
        row(
            "Sortie",
            if unplugged {
                "Débranchée : la règle attend qu'elle revienne."
            } else {
                ""
            },
            Control::Choice(outputs),
        ),
        row(
            "Upmix",
            if env.cable {
                "Si la sortie le permet. Ajoute environ 40 ms de délai."
            } else {
                "X2 et X3 demandent VB-Cable (page Upmix)."
            },
            Control::Choice(modes),
        ),
        row(
            "HDR",
            match (env.screens.as_deref(), env.hdr_failed) {
                (Some(l), _) if !l.iter().any(|s| s.hdr) => "Aucun écran compatible détecté.",
                (_, true) => "Windows a refusé le dernier changement.",
                _ => "Sur tous les écrans compatibles.",
            },
            Control::Choice(vec![
                hdr("Ne pas changer", None),
                hdr("ON", Some(true)),
                hdr("OFF", Some(false)),
            ]),
        ),
    ];
    v.extend(profile_rows(r, env));
    v.extend([
        row(
            "Garder la sortie numérique éveillée",
            "",
            Control::Choice(vec![
                awake("Ne pas changer", None),
                awake("Oui", Some(true)),
                awake("Non", Some(false)),
            ]),
        ),
        row(
            "Supprimer cette règle",
            "",
            Control::Button("Supprimer", Action::DeleteRule(r.app.clone())),
        ),
    ]);
    v
}

fn toggle_value(t: Toggle, c: &Config, env: &Env) -> bool {
    match t {
        Toggle::Autostart => env.autostart,
        Toggle::Notifications => c.ui.notifications,
        Toggle::UpdateCheck => c.update.check,
        Toggle::ShowRate => c.ui.show_sample_rate,
        Toggle::ShowDevice => c.ui.show_device_name,
        Toggle::ShowHdr => c.ui.show_hdr,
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
                Toggle::ShowHdr => &mut c.ui.show_hdr,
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
        Action::AddRule(app) => {
            if !c.rules.iter().any(|r| r.is_for(app)) {
                c.rules.push(Rule {
                    app: app.clone(),
                    ..Default::default()
                });
            }
        }
        Action::AppHdr(app, on) => {
            apply(&Action::AddRule(app.clone()), c);
            apply(&Action::Rule(app.clone(), RuleEdit::Hdr(*on)), c);
            // Une règle qui ne fait plus rien n'encombre pas la liste.
            c.rules.retain(|r| {
                let idle = Rule {
                    app: r.app.clone(),
                    ..Default::default()
                };
                !r.is_for(app) || *r != idle
            });
        }
        Action::DeleteRule(app) => c.rules.retain(|r| !r.is_for(app)),
        Action::Rule(app, e) => {
            let Some(r) = c.rules.iter_mut().find(|r| r.is_for(app)) else {
                return true;
            };
            match e {
                RuleEdit::Enabled(on) => r.enabled = *on,
                RuleEdit::Output(o) => {
                    (r.output, r.output_name) = o.clone().unwrap_or_default();
                }
                RuleEdit::Upmix(m) => {
                    r.upmix = m.map(|m| m.key().to_string()).unwrap_or_default();
                }
                RuleEdit::KeepAwake(k) => r.keep_awake = *k,
                RuleEdit::Hdr(on) => r.hdr = *on,
                RuleEdit::Profile(screen, p) => {
                    r.profiles.retain(|x| x.screen != *screen);
                    if let Some(p) = p {
                        r.profiles.push(ScreenProfile {
                            screen: screen.clone(),
                            profile: p.clone(),
                        });
                    }
                }
            }
        }
        Action::Page(_)
        | Action::OpenRule(_)
        | Action::OpenApp(_)
        | Action::BrowseRule
        | Action::ScreenHdr(..)
        | Action::BrowseHdr
        | Action::DisplaySettings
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
    fn rules_are_added_edited_and_deleted() {
        let mut c = Config::default();
        let mut env = Env {
            heard: vec!["jeu.exe".into(), "vlc.exe".into()],
            outputs: vec![("id".into(), "TV".into())],
            ..Default::default()
        };
        let adds = |c: &Config, env: &Env| match &rows(Page::Rules, c, env)[0].control {
            Control::Choice(v) => v.len(),
            _ => 0,
        };
        assert_eq!(adds(&c, &env), 3);
        apply(&Action::AddRule("jeu.exe".into()), &mut c);
        apply(&Action::AddRule("JEU.exe".into()), &mut c);
        assert_eq!(c.rules.len(), 1);
        assert_eq!(adds(&c, &env), 2);

        env.open_rule = Some("jeu.exe".into());
        let by = |c: &Config, env: &Env, l: &str| {
            let v = rows(Page::Rules, c, env);
            v.into_iter().find(|r| r.label == l).unwrap()
        };
        for l in ["Sortie", "Upmix", "Garder la sortie numérique éveillée"] {
            assert_eq!(chosen(&by(&c, &env, l)), ["Ne pas changer"], "{l}");
        }
        // Choisit la dernière proposition de chaque ligne, puis relit le fichier.
        for l in ["Sortie", "Upmix", "Garder la sortie numérique éveillée"] {
            let Control::Choice(v) = by(&c, &env, l).control else {
                panic!()
            };
            apply(&v.last().unwrap().2, &mut c);
        }
        let Control::Choice(v) = by(&c, &env, "HDR").control else {
            panic!()
        };
        apply(&v[1].2, &mut c);
        let c2 = Config::parse(&c.to_toml()).unwrap();
        assert_eq!(c2, c);
        assert_eq!(
            c.rules[0].summary(),
            "TV · Sans upmix · Sortie non maintenue · HDR"
        );
        // Débranchée : le choix reste visible.
        env.outputs.clear();
        assert_eq!(chosen(&by(&c, &env, "Sortie")), ["TV"]);

        apply(&Action::DeleteRule("jeu.exe".into()), &mut c);
        assert!(c.rules.is_empty());
        // La règle ouverte n'existe plus : retour à la liste.
        assert_eq!(rows(Page::Rules, &c, &env)[0].label, "Nouvelle règle");
    }

    #[test]
    fn hdr_page_lists_screens_and_apps() {
        let mut c = Config::default();
        let mut env = Env {
            heard: vec!["jeu.exe".into()],
            ..Default::default()
        };
        let first = |env: &Env| rows(Page::Hdr, &Config::default(), env).remove(0);
        assert_eq!(first(&env).help, "Recherche…");
        env.screens = Some(Vec::new());
        assert_eq!(first(&env).control, Control::None);
        env.screens = Some(vec![ScreenInfo {
            path: "p".into(),
            name: "TV".into(),
            hdr: true,
            on: true,
            profiles: None,
        }]);
        assert_eq!(first(&env).label, "TV");
        assert_eq!(
            first(&env).control,
            Control::Flag(true, Action::ScreenHdr("p".into(), false))
        );

        env.titles = vec![("Jeu.exe".into(), "Mon jeu".into())];
        let click = |c: &mut Config, label: &str| {
            let list = rows(Page::Hdr, c, &env);
            let r = list.iter().find(|r| r.label == "Mon jeu").unwrap();
            assert_eq!(r.icon.as_deref(), Some("jeu.exe"));
            let Control::Segment(v, _) = &r.control else {
                panic!()
            };
            assert_eq!(v.iter().filter(|x| x.1).count(), 1);
            let a = v.iter().find(|x| x.0 == label).unwrap().2.clone();
            assert!(apply(&a, c));
        };
        click(&mut c, "ON");
        assert_eq!(c.rules[0].hdr, Some(true));
        click(&mut c, "OFF");
        assert_eq!(c.rules[0].hdr, Some(false));
        click(&mut c, "Auto");
        assert!(c.rules.is_empty());
        // Une règle qui sert à autre chose reste.
        c.rules.push(Rule {
            app: "jeu.exe".into(),
            upmix: "x2".into(),
            hdr: Some(true),
            ..Default::default()
        });
        click(&mut c, "Auto");
        assert_eq!(c.rules[0].summary(), "Stéréo X2");
    }

    #[test]
    fn color_profile_per_screen() {
        let screen = |profiles| ScreenInfo {
            path: "p".into(),
            name: "TV".into(),
            profiles,
            ..Default::default()
        };
        let mut c = Config::default();
        apply(&Action::AddRule("vlc.exe".into()), &mut c);
        let mut env = Env {
            open_rule: Some("vlc.exe".into()),
            screens: Some(vec![screen(Some(vec!["Ciné.P3.icm".into()]))]),
            ..Default::default()
        };
        let find = |c: &Config, env: &Env| {
            let v = rows(Page::Rules, c, env);
            v.into_iter()
                .find(|r| r.label.starts_with("Profil couleur"))
                .unwrap()
        };
        let r = find(&c, &env);
        assert_eq!(chosen(&r), ["Ne pas changer"]);
        let Control::Choice(v) = r.control else {
            panic!()
        };
        apply(&v[1].2, &mut c);
        assert_eq!(c.rules[0].profiles[0].profile, "Ciné.P3.icm");
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
        // Retiré de Windows depuis : le choix reste visible.
        env.screens = Some(vec![screen(Some(Vec::new()))]);
        assert_eq!(chosen(&find(&c, &env)), ["Ciné.P3"]);
        c.rules[0].profiles.clear();
        assert!(matches!(find(&c, &env).control, Control::Button(..)));
        env.screens = Some(vec![screen(None)]);
        assert_eq!(find(&c, &env).control, Control::None);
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
