//! Mise à jour intégrée : regarde la dernière release GitHub, télécharge le
//! nouvel exe et le met à la place de l'ancien.
//!
//! Windows autorise à renommer un exe en cours d'exécution (pas à l'écraser) :
//! l'exe actuel devient `audiopulse-tray.exe.old`, le nouveau prend son nom,
//! puis il est lancé et prend la relève de l'instance actuelle. Le `.old` est
//! supprimé au démarrage suivant.

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LATEST_URL: &str = "https://api.github.com/repos/RynuX/audiopulse-tray/releases/latest";
const ASSET_NAME: &str = "audiopulse-tray.exe";
/// Garde-fou : l'exe fait ~1 Mo, rien ne justifie plus de 50 Mo.
const MAX_EXE: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: (u32, u32, u32),
    pub tag: String,
    pub exe_url: String,
    pub page_url: String,
}

impl Release {
    pub fn label(&self) -> String {
        let (a, b, c) = self.version;
        format!("v{a}.{b}.{c}")
    }
}

pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().unwrap_or("0").parse().ok()?;
    let c = it.next().unwrap_or("0").parse().ok()?;
    Some((a, b, c))
}

pub fn current() -> (u32, u32, u32) {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

/// Lit la réponse de `releases/latest`.
pub fn parse_latest(json: &str) -> Option<Release> {
    let v: Value = serde_json::from_str(json).ok()?;
    if v.get("draft").and_then(Value::as_bool) == Some(true)
        || v.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let tag = v.get("tag_name")?.as_str()?.to_string();
    let version = parse_version(&tag)?;
    let exe_url = v
        .get("assets")?
        .as_array()?
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(ASSET_NAME))?
        .get("browser_download_url")?
        .as_str()?
        .to_string();
    // On ne télécharge que depuis GitHub.
    if !exe_url.starts_with("https://github.com/RynuX/audiopulse-tray/releases/download/") {
        return None;
    }
    let page_url = v
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("https://github.com/RynuX/audiopulse-tray/releases/latest")
        .to_string();
    Some(Release {
        version,
        tag,
        exe_url,
        page_url,
    })
}

fn agent(timeout: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn user_agent() -> String {
    format!("AudioPulseTray/{}", env!("CARGO_PKG_VERSION"))
}

/// Dernière release publiée, si elle est plus récente que cette version.
pub fn check() -> Result<Option<Release>, String> {
    let mut resp = agent(Duration::from_secs(10))
        .get(LATEST_URL)
        .header("User-Agent", &user_agent())
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let body = resp
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    Ok(parse_latest(&body).filter(|r| r.version > current()))
}

/// Un exe Windows commence par « MZ » ; on vérifie aussi la taille.
pub fn looks_like_exe(bytes: &[u8]) -> bool {
    bytes.len() > 100 * 1024 && bytes.starts_with(b"MZ")
}

fn old_path(exe: &Path) -> PathBuf {
    let mut p = exe.as_os_str().to_owned();
    p.push(".old");
    PathBuf::from(p)
}

/// Télécharge la release et remplace l'exe en cours. Renvoie le chemin de
/// l'exe à lancer.
pub fn install(rel: &Release) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut resp = agent(Duration::from_secs(120))
        .get(&rel.exe_url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| format!("téléchargement : {e}"))?;
    let mut bytes = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_EXE)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("téléchargement : {e}"))?;
    if !looks_like_exe(&bytes) {
        return Err("le fichier téléchargé n'est pas un exe valide".into());
    }

    let mut new = exe.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    std::fs::write(&new, &bytes).map_err(|e| {
        format!(
            "impossible d'écrire à côté de l'exe ({e}). Place audiopulse-tray.exe dans un dossier à toi (pas Program Files)"
        )
    })?;
    let old = old_path(&exe);
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(format!("impossible de renommer l'exe actuel : {e}"));
    }
    if let Err(e) = std::fs::rename(&new, &exe) {
        // On remet l'ancien en place.
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&new);
        return Err(format!("impossible de mettre le nouvel exe en place : {e}"));
    }
    Ok(exe)
}

/// Supprime l'exe de la version précédente (au démarrage, une fois l'ancienne
/// instance fermée).
pub fn cleanup_old() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_path(&exe);
        for _ in 0..10 {
            if !old.exists() || std::fs::remove_file(&old).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("v2.0.1-beta"), Some((2, 0, 1)));
        assert_eq!(parse_version("abc"), None);
        assert!((0, 10, 0) > (0, 9, 9));
    }

    const LATEST: &str = r#"{"tag_name":"v9.1.0","draft":false,"prerelease":false,
        "html_url":"https://github.com/RynuX/audiopulse-tray/releases/tag/v9.1.0",
        "assets":[{"name":"notes.txt","browser_download_url":"https://github.com/RynuX/audiopulse-tray/releases/download/v9.1.0/notes.txt"},
                  {"name":"audiopulse-tray.exe","browser_download_url":"https://github.com/RynuX/audiopulse-tray/releases/download/v9.1.0/audiopulse-tray.exe"}]}"#;

    #[test]
    fn latest_release() {
        let r = parse_latest(LATEST).unwrap();
        assert_eq!(r.version, (9, 1, 0));
        assert_eq!(r.label(), "v9.1.0");
        assert!(r.exe_url.ends_with("/v9.1.0/audiopulse-tray.exe"));
        assert!(r.version > current());
    }

    #[test]
    fn rejects_foreign_url_and_prerelease() {
        let foreign = LATEST.replace(
            "https://github.com/RynuX/audiopulse-tray/releases/download/v9.1.0/audiopulse-tray.exe",
            "https://evil.example/audiopulse-tray.exe",
        );
        assert!(parse_latest(&foreign).is_none());
        let pre = LATEST.replace("\"prerelease\":false", "\"prerelease\":true");
        assert!(parse_latest(&pre).is_none());
    }

    #[test]
    fn exe_check() {
        let mut b = b"MZ".to_vec();
        b.resize(200 * 1024, 0);
        assert!(looks_like_exe(&b));
        assert!(!looks_like_exe(b"<html>"));
    }
}
