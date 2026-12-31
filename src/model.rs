//! Structures communes : ce que les collecteurs rapportent et ce que
//! l'interface affiche.

use crate::channels::MapRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Playing,
    Paused,
    Stopped,
}

/// Un flux audio du média en cours, tel que le lecteur ou le fichier le décrit.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioStream {
    pub name: String,
    pub codec: Codec,
    pub channel_mask: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    /// Débit estimé sur quelques secondes de blocs (pas d'étiquette BPS).
    pub bitrate_estimated: bool,
    pub language: Option<String>,
    /// Résolution (bits par échantillon) : seulement pour les formats sans
    /// perte ou PCM ; un format avec perte (AC3, AAC…) n'en a pas.
    pub bit_depth: Option<u32>,
    pub rate_mode: Option<RateMode>,
    /// Canaux en sortie du décodeur du lecteur, s'ils diffèrent de la source
    /// (le lecteur a fait lui-même un downmix ou un upmix).
    pub decoded_mask: Option<u32>,
    pub decoded_rate: Option<u32>,
    /// Son « objet » porté par le flux (Atmos, DTS:X), lu dans le fichier.
    pub immersive: Option<Immersive>,
}

/// Couche immersive (objets et canaux en hauteur) d'un flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Immersive {
    /// Dolby Atmos, sur base Dolby Digital Plus (JOC) ou TrueHD.
    Atmos,
    DtsX,
    /// DTS:X version IMAX Enhanced.
    DtsXImax,
}

/// Nom complet du format, couche immersive comprise.
pub fn format_name(codec: &Codec, imm: Option<Immersive>) -> String {
    match imm {
        Some(Immersive::Atmos) => format!("{} + Atmos", codec.display()),
        Some(Immersive::DtsX) => "DTS:X (DTS-HD MA)".into(),
        Some(Immersive::DtsXImax) => "DTS:X IMAX Enhanced (DTS-HD MA)".into(),
        None => codec.display(),
    }
}

/// Nom court du format pour le tooltip.
pub fn format_short(codec: &Codec, imm: Option<Immersive>) -> String {
    match imm {
        Some(Immersive::Atmos) => format!("{} Atmos", codec.short()),
        Some(Immersive::DtsX) => "DTS:X".into(),
        Some(Immersive::DtsXImax) => "DTS:X IMAX".into(),
        None => codec.short(),
    }
}

/// Débit constant ou variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateMode {
    Cbr,
    Vbr,
}

impl RateMode {
    pub fn label(self) -> &'static str {
        match self {
            RateMode::Cbr => "CBR",
            RateMode::Vbr => "VBR",
        }
    }
}

/// Lecteur compatible et ce qu'il joue.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerStatus {
    /// « VLC », « MPC-HC », « MPC-BE ».
    pub player: String,
    /// Préfixe du nom d'exécutable, pour retrouver sa session audio.
    pub exe_prefix: String,
    /// Comment les infos ont été obtenues (« HTTP », « HTTP + fichier »).
    pub via: String,
    pub state: PlayState,
    pub title: Option<String>,
    pub audio: Vec<AudioStream>,
    /// Remarque sur la piste retenue quand le lecteur ne dit pas laquelle est active.
    pub track_note: Option<String>,
    /// Index dans `audio` de la piste réellement jouée, si le lecteur le dit.
    pub active: Option<usize>,
    /// Fichier local en lecture, pour en lire les détails (débit, résolution).
    pub file: Option<String>,
    /// Format HDR de l'image, lu dans ce fichier.
    pub video: crate::video::VideoHdr,
}

impl PlayerStatus {
    /// Piste jouée, sinon la première (piste par défaut du fichier).
    pub fn main_audio(&self) -> Option<&AudioStream> {
        self.active
            .and_then(|i| self.audio.get(i))
            .or_else(|| self.audio.first())
    }
}

/// Une piste audio du média, pour la liste de la fenêtre de détail.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackRow {
    /// « Anglais », « Surround 7.1 - [Anglais] », « Piste 2 ».
    pub label: String,
    /// « DTS-HD 7.1 · 48 kHz ».
    pub detail: String,
    /// Piste jouée (confirmée par le lecteur).
    pub active: bool,
    /// Piste supposée faute d'info du lecteur (piste par défaut).
    pub assumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Codec {
    Ac3,
    Eac3,
    Dts,
    /// Cœur DTS d'une piste DTS-HD (1509 kb/s), sans ses extensions.
    DtsCore,
    DtsHd,
    /// DTS-HD avec extension sans perte (XLL).
    DtsHdMa,
    TrueHd,
    Aac,
    Flac,
    Mp3,
    Opus,
    Vorbis,
    Alac,
    Pcm,
    Unknown(String),
    /// Code reconnu comme non audio (vidéo, sous-titres).
    NotAudio,
}

impl Default for Codec {
    fn default() -> Self {
        Codec::Unknown(String::new())
    }
}

impl Codec {
    pub fn from_vlc_fourcc(f: &str) -> Codec {
        match f.trim().to_lowercase().as_str() {
            "a52" | "a52b" | "ac3" | "ac-3" => Codec::Ac3,
            "eac3" | "ec-3" | "ec3" => Codec::Eac3,
            "dts" | "dtsh" | "dtsl" | "dtse" => Codec::Dts,
            "dtsx" => Codec::DtsHd,
            "mlp" | "trhd" | "mlpa" => Codec::TrueHd,
            "mp4a" | "aac" | "aacp" => Codec::Aac,
            "flac" => Codec::Flac,
            "mpga" | "mp3" | "mpa" | ".mp3" => Codec::Mp3,
            "opus" => Codec::Opus,
            "vorb" => Codec::Vorbis,
            "alac" => Codec::Alac,
            "araw" | "lpcm" | "s16l" | "s16b" | "s24l" | "s24b" | "s32l" | "f32l" | "f64l"
            | "u8" | "pcm" | "twos" | "sowt" | "fl32" => Codec::Pcm,
            "h264" | "avc1" | "hevc" | "h265" | "hev1" | "hvc1" | "vp9" | "vp90" | "av01"
            | "mpgv" | "mp4v" | "wvc1" | "subt" | "ssa" | "tx3g" | "spu" | "dvbs" | "pgs"
            | "vc1" | "bdpg" | "dvbt" | "webv" | "wvtt" | "ttml" | "c608" | "c708" | "scte" => {
                Codec::NotAudio
            }
            other => Codec::Unknown(other.to_string()),
        }
    }

    pub fn is_dts(&self) -> bool {
        matches!(
            self,
            Codec::Dts | Codec::DtsCore | Codec::DtsHd | Codec::DtsHdMa
        )
    }

    pub fn is_audio(&self) -> bool {
        !matches!(self, Codec::NotAudio)
    }

    /// Format compressé qu'un ampli sait décoder (candidat au bitstream).
    pub fn is_bitstreamable(&self) -> bool {
        matches!(
            self,
            Codec::Ac3
                | Codec::Eac3
                | Codec::Dts
                | Codec::DtsCore
                | Codec::DtsHd
                | Codec::DtsHdMa
                | Codec::TrueHd
        )
    }

    /// Nom complet, en texte : les logos Dolby et DTS sont réservés aux
    /// produits sous licence, on se contente de nommer le format.
    pub fn display(&self) -> String {
        match self {
            Codec::Ac3 => "Dolby Digital (AC3)".into(),
            Codec::Eac3 => "Dolby Digital Plus (E-AC3)".into(),
            Codec::Dts => "DTS".into(),
            Codec::DtsCore => "DTS Core".into(),
            Codec::DtsHd => "DTS-HD".into(),
            Codec::DtsHdMa => "DTS-HD Master Audio".into(),
            Codec::TrueHd => "Dolby TrueHD".into(),
            Codec::Aac => "AAC".into(),
            Codec::Flac => "FLAC".into(),
            Codec::Mp3 => "MP3".into(),
            Codec::Opus => "Opus".into(),
            Codec::Vorbis => "Vorbis".into(),
            Codec::Alac => "ALAC".into(),
            Codec::Pcm => "PCM".into(),
            Codec::Unknown(s) if s.is_empty() => "Codec inconnu".into(),
            Codec::Unknown(s) => s.to_uppercase(),
            Codec::NotAudio => "—".into(),
        }
    }

    /// Nom court pour le tooltip (127 caractères au total).
    pub fn short(&self) -> String {
        match self {
            Codec::Ac3 => "Dolby Digital".into(),
            Codec::Eac3 => "Dolby Digital Plus".into(),
            Codec::TrueHd => "Dolby TrueHD".into(),
            Codec::DtsHdMa => "DTS-HD MA".into(),
            other => other.display(),
        }
    }
}

/// Situation résumée, par ordre de gravité décroissante pour l'icône.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Situation {
    /// Des canaux portent du son sans enceinte déclarée.
    Void,
    /// La source a plus de canaux que la sortie : mélangés (downmix).
    Merged,
    /// Flux compressé envoyé tel quel à l'ampli (probable).
    Bitstream,
    /// Plus de canaux actifs que la source n'en contient.
    Upmix,
    /// Aucun son depuis quelques secondes.
    Silence,
    Normal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SampleFormat {
    pub channel_mask: u32,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub float: bool,
}

impl SampleFormat {
    pub fn describe(&self) -> String {
        let kind = if self.float { "float" } else { "entier" };
        format!("PCM {} {} bits", kind, self.bits)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppActivity {
    pub name: String,
    pub pid: u32,
    /// Pic récent, 0..1.
    pub peak: f32,
    /// Pic récent par canal du mixeur (ordre du masque Windows) : ce que
    /// cette appli remplit réellement. Vide si Windows ne le donne pas.
    pub channels: Vec<f32>,
    /// Canaux actifs dans les ~20 dernières secondes (même ordre).
    pub recent: Vec<bool>,
}

/// Ce que Windows rapporte (collecteur WASAPI).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WindowsAudio {
    pub device_name: String,
    pub device_id: String,
    pub mix: Option<SampleFormat>,
    /// Format envoyé au pilote après le mixeur.
    pub device_format: Option<SampleFormat>,
    /// Type de sortie déclaré par le pilote (« Casque », « Enceintes »…).
    pub output_kind: Option<String>,
    /// Prise utilisée (HDMI, USB, S/PDIF…), si le pilote le dit.
    pub port: Option<Port>,
    /// Pic récent par canal du mixeur, dans l'ordre du masque.
    pub peaks: Vec<f32>,
    /// Canaux de sortie actifs dans les ~20 dernières secondes.
    pub recent: Vec<bool>,
    pub apps: Vec<AppActivity>,
    pub error: Option<String>,
    /// Une appli tient la sortie en mode exclusif (le mixeur est contourné).
    /// `None` : pas vérifié (il y a du son dans le mixeur) ou vérification impossible.
    pub exclusive: Option<bool>,
    /// Enceintes cochées dans l'assistant « Configurer » de Windows
    /// (`PKEY_AudioEndpoint_PhysicalSpeakers`), si Windows les publie.
    pub physical_speakers: Option<u32>,
    /// Audio spatial actif sur la sortie (Windows Sonic, Dolby Atmos…).
    pub spatial: Option<Spatial>,
    /// Analyse de la capture de la sortie (copies entre canaux).
    pub surround: Option<crate::surround::SurroundReport>,
}

/// Format d'audio spatial choisi dans Windows pour la sortie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spatial {
    /// « Windows Sonic for Headphones », « Dolby Atmos for Home Theater »…
    pub name: String,
    /// Comment Windows rend ce format.
    pub render: SpatialRender,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialRender {
    /// Virtualisé en stéréo (casque, haut-parleurs intégrés).
    Virtual,
    /// Encodé pour un ampli (Dolby Atmos / DTS:X for Home Theater).
    Encoded,
    /// Format que cette version ne connaît pas.
    Unknown,
}

/// Une étape du trajet du son.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stage {
    pub step: &'static str,
    pub via: String,
    /// Nom du format en majuscules (badge typographique), si connu.
    pub codec_badge: Option<String>,
    pub title: String,
    /// Mention courte alignée à droite du titre (« Mode partagé »).
    pub aside: String,
    pub line: String,
    pub sub: String,
    /// Texte de la flèche qui mène à cette étape, et son ton.
    pub arrow: Option<(String, Tone)>,
    /// La même flèche en étiquettes : une étiquette = une info.
    pub labels: Vec<(String, Tone)>,
    /// Icône à côté de `via` (appli, Windows, prise).
    pub icon: StageIcon,
}

/// Icône d'une étape, à côté de son libellé « via ».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StageIcon {
    #[default]
    None,
    /// Icône de l'exécutable de ce processus.
    App(u32),
    /// Icône système de Windows (mélangeur de volume).
    System,
    /// Pictogramme de la prise de sortie.
    Port(Port),
}

/// Type de prise de la sortie, d'après son pilote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    Hdmi,
    Dp,
    Usb,
    Spdif,
    Jack,
    Bluetooth,
}

impl Port {
    pub fn label(self) -> &'static str {
        match self {
            Port::Hdmi => "HDMI",
            Port::Dp => "DisplayPort",
            Port::Usb => "USB",
            Port::Spdif => "S/PDIF",
            Port::Jack => "Jack",
            Port::Bluetooth => "Bluetooth",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Ok,
    Warn,
    Bad,
    Bitstream,
    Info,
}

/// État d'un canal sur le plan de la pièce.
#[derive(Debug, Clone, PartialEq)]
pub enum TileKind {
    /// Canal présent et qui porte du son.
    Active,
    /// Présent dans la sortie mais muet pour cette appli.
    Off,
    /// Actif alors que la source ne l'a pas : upmix.
    Upmix,
    /// Canal de la source sans canal de sortie : mélangé dans ces canaux.
    Merged(Vec<u32>),
    /// Porte du son mais aucune enceinte déclarée ne lui correspond.
    Void,
}

/// Un canal dessiné sur le plan de la pièce.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomTile {
    /// Position (bit `dwChannelMask`).
    pub bit: u32,
    /// Niveau récent 0..1 (0 pour un canal fusionné).
    pub level: f32,
    pub kind: TileKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Meter {
    pub name: &'static str,
    pub level: f32,
}

/// Tout ce que l'interface affiche, calculé par l'agrégateur.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub situation: Situation,
    /// Une source configurée ne répond pas (point jaune sur l'icône).
    pub partial: bool,
    /// Texte de l'icône : « 5.1 », « 7.1 ».
    pub badge: String,
    /// Des canaux de hauteur sont présents (deux points sur l'icône).
    pub heights: bool,
    pub status_line: String,
    pub stages: Vec<Stage>,
    pub map: Vec<MapRow>,
    /// Toutes les pistes audio du média en cours, la jouée marquée.
    pub tracks: Vec<TrackRow>,
    /// Plan de la pièce : les canaux de l'appli suivie, fusions et upmix compris.
    pub room: Vec<RoomTile>,
    /// Titre du plan (« Canaux de vlc.exe ») et légende à droite (« source 7.1 → Windows 5.1 »).
    pub room_title: (String, String),
    pub declared_label: Option<String>,
    pub meters: Vec<Meter>,
    pub warnings: Vec<(String, Tone)>,
    pub apps: Vec<AppActivity>,
    pub tooltip: String,
    /// Résumé multi-ligne pour « Copier le résumé ».
    pub summary: String,
    /// Ligne d'état en tête du menu contextuel.
    pub menu_header: String,
    /// Derniers changements de format (heure, description), du plus récent au plus ancien.
    pub history: Vec<(String, String)>,
    /// Badges HDR de l'en-tête : (nom, allumé).
    pub hdr: Vec<(&'static str, bool)>,
    /// Notification à afficher (titre, texte), calculée par le collecteur.
    pub notify: Option<(String, String)>,
    /// Numéro de la notification, pour ne l'afficher qu'une fois.
    pub notify_id: u64,
    /// Résumé comparable d'un instantané à l'autre (historique, notifications).
    pub sig: Signature,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Signature {
    /// « VLC ▶ DTS-HD 7.1 », ou l'appli la plus forte.
    pub source: String,
    /// Disposition de sortie Windows (« 5.1 »).
    pub out_label: String,
    pub out_channels: u8,
    pub device: String,
}

impl Snapshot {
    pub fn empty(msg: &str) -> Snapshot {
        Snapshot {
            situation: Situation::Silence,
            partial: false,
            badge: "…".into(),
            heights: false,
            status_line: msg.into(),
            stages: Vec::new(),
            map: Vec::new(),
            tracks: Vec::new(),
            room: Vec::new(),
            room_title: (String::new(), String::new()),
            declared_label: None,
            meters: Vec::new(),
            warnings: Vec::new(),
            apps: Vec::new(),
            tooltip: format!("AudioPulse\n{msg}"),
            summary: msg.into(),
            menu_header: msg.into(),
            history: Vec::new(),
            hdr: Vec::new(),
            notify: None,
            notify_id: 0,
            sig: Signature::default(),
        }
    }
}
