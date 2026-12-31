//! Lecteurs sans interface (Films & TV, Lecteur multimédia, mpv, PotPlayer…) :
//! on retrouve le fichier média qu'ils ont ouvert (côté Windows, par les
//! handles du processus) et on le lit comme MediaInfo. Ici, la partie
//! indépendante de Windows : choisir le bon fichier et nommer le lecteur.

use crate::media::MediaAudio;
use crate::model::{PlayState, PlayerStatus};

/// Extensions de fichiers audio/vidéo, par ordre de préférence : un
/// conteneur vidéo l'emporte sur un fichier audio seul ouvert à côté.
const MEDIA_EXT: [&str; 20] = [
    "mkv", "mp4", "m4v", "mov", "webm", "m2ts", "mts", "ts", "avi", "wmv", "mka", "m4a", "flac",
    "wav", "eac3", "ac3", "dts", "thd", "mp3", "ogg",
];

/// Rang du fichier parmi les médias (plus petit = préféré), ou `None` si ce
/// n'est pas un média qu'un lecteur jouerait.
pub fn media_rank(path: &str) -> Option<usize> {
    let lower = path.to_lowercase().replace('/', "\\");
    // Caches et bibliothèques des applis (miniatures, sons d'interface).
    for skip in [
        "\\windows\\",
        "\\appdata\\",
        "\\program files",
        "\\programdata\\",
    ] {
        if lower.contains(skip) {
            return None;
        }
    }
    let ext = lower.rsplit_once('.')?.1;
    MEDIA_EXT.iter().position(|e| *e == ext)
}

/// Le fichier média le plus probable parmi les fichiers ouverts.
pub fn pick<'a>(paths: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    paths
        .into_iter()
        .filter_map(|p| media_rank(p).map(|r| (r, p)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, p)| p)
}

/// Lecteurs connus (exécutable en minuscules, nom affiché).
const KNOWN: [(&str, &str); 13] = [
    ("video.ui.exe", "Films & TV"),
    ("microsoft.media.player.exe", "Lecteur multimédia"),
    ("wmplayer.exe", "Windows Media Player"),
    ("potplayermini64.exe", "PotPlayer"),
    ("potplayermini.exe", "PotPlayer"),
    ("mpv.exe", "mpv"),
    ("kodi.exe", "Kodi"),
    ("plex.exe", "Plex"),
    ("plex htpc.exe", "Plex HTPC"),
    ("kmplayer64x.exe", "KMPlayer"),
    ("gom64.exe", "GOM Player"),
    ("smplayer.exe", "SMPlayer"),
    ("vlc.exe", "VLC"),
];

/// Exécutables des lecteurs sans collecteur dédié, à chercher quand Windows
/// n'attribue le son à aucune appli.
pub fn known_players() -> impl Iterator<Item = &'static str> {
    KNOWN.iter().map(|(e, _)| *e).filter(|e| *e != "vlc.exe")
}

/// Nom lisible du lecteur d'après son exécutable.
pub fn player_name(exe: &str) -> String {
    let lower = exe.to_lowercase();
    KNOWN
        .iter()
        .find(|(e, _)| *e == lower)
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| exe.trim_end_matches(".exe").trim_end_matches(".EXE").into())
}

/// État d'un lecteur sans interface, d'après le fichier qu'il a ouvert.
pub fn status(exe: &str, path: &str, file: &MediaAudio) -> PlayerStatus {
    let player = player_name(exe);
    let track_note = (file.tracks.len() > 1).then(|| {
        format!(
            "{} pistes audio : celle par défaut du fichier est affichée ({player} ne dit pas laquelle il joue)",
            file.tracks.len()
        )
    });
    PlayerStatus {
        player,
        exe_prefix: exe.to_lowercase(),
        via: "fichier ouvert".into(),
        state: PlayState::Playing,
        title: path.rsplit(['\\', '/']).next().map(str::to_string),
        audio: file.tracks.clone(),
        track_note,
        active: None,
        file: Some(path.to_string()),
        video: file.video,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_video_not_app_assets() {
        let open = [
            r"C:\Windows\System32\en-US\mfc.dll.mui",
            r"C:\Users\p\AppData\Local\Packages\Microsoft.ZuneVideo\LocalState\click.wav",
            r"D:\Musique\bande-son.flac",
            r"D:\Films\Dune (2021).mkv",
        ];
        assert_eq!(pick(open), Some(r"D:\Films\Dune (2021).mkv"));
        assert_eq!(pick([r"C:\Windows\Media\ding.wav"]), None);
        assert_eq!(media_rank(r"D:\a.MKV"), Some(0));
        assert_eq!(media_rank(r"D:\a.txt"), None);
    }

    #[test]
    fn names_players() {
        assert_eq!(player_name("Video.UI.exe"), "Films & TV");
        assert_eq!(player_name("foo.exe"), "foo");
    }

    #[test]
    fn status_notes_default_track() {
        use crate::model::{AudioStream, Codec};
        let t = AudioStream {
            codec: Codec::Eac3,
            ..Default::default()
        };
        let m = MediaAudio {
            tracks: vec![t.clone(), t.clone()],
            in_order: vec![t.clone(), t],
            video: Default::default(),
        };
        let s = status("Video.UI.exe", r"D:\Films\x.mkv", &m);
        assert_eq!(s.player, "Films & TV");
        assert_eq!(s.exe_prefix, "video.ui.exe");
        assert_eq!(s.title.as_deref(), Some("x.mkv"));
        assert!(s.track_note.unwrap().contains("Films & TV ne dit pas"));
    }
}
