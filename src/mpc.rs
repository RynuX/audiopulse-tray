//! Collecteur MPC-HC / MPC-BE : interface web, `GET /variables.html`.
//!
//! Cette page donne l'état de lecture et le chemin du fichier, mais pas le
//! codec ni la piste audio choisie. Le codec est donc lu dans le fichier
//! lui-même (`media.rs`), en tâche de fond et une seule fois par fichier.

use crate::model::PlayState;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct MpcVars {
    pub state: PlayState,
    pub file: Option<String>,
    pub filepath: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MpcError {
    NotListening,
    Timeout,
    BadResponse(String),
}

impl MpcError {
    pub fn message(&self) -> String {
        match self {
            MpcError::NotListening => "MPC lancé, interface web inactive".into(),
            MpcError::Timeout => "MPC ne répond pas à temps".into(),
            MpcError::BadResponse(e) => format!("réponse MPC illisible ({e})"),
        }
    }

    pub fn hint(&self) -> &'static str {
        match self {
            MpcError::NotListening => {
                "Dans MPC : Options › Lecteur › Interface Web › « Écouter sur le port 13579 »."
            }
            _ => "",
        }
    }
}

pub fn fetch(base_url: &str, timeout: Duration) -> Result<MpcVars, MpcError> {
    let url = format!("{}/variables.html", base_url.trim_end_matches('/'));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent.get(&url).call().map_err(|e| match e {
        ureq::Error::Timeout(_) => MpcError::Timeout,
        ureq::Error::Io(ref io) if io.kind() == std::io::ErrorKind::TimedOut => MpcError::Timeout,
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => {
            MpcError::NotListening
        }
        other => MpcError::BadResponse(other.to_string()),
    })?;
    if resp.status().as_u16() != 200 {
        return Err(MpcError::BadResponse(format!(
            "HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_string()
        .map_err(|e| MpcError::BadResponse(e.to_string()))?;
    Ok(parse_variables(&body))
}

/// Extrait les `<p id="...">valeur</p>` sans dépendre d'un parseur HTML.
pub fn parse_variables(html: &str) -> MpcVars {
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut rest = html;
    while let Some(i) = rest.find("id=\"") {
        rest = &rest[i + 4..];
        let Some(end_id) = rest.find('"') else { break };
        let id = rest[..end_id].to_string();
        rest = &rest[end_id..];
        let Some(gt) = rest.find('>') else { break };
        rest = &rest[gt + 1..];
        let Some(lt) = rest.find('<') else { break };
        vars.insert(id, decode_entities(rest[..lt].trim()));
        rest = &rest[lt..];
    }
    let non_empty = |k: &str| vars.get(k).filter(|v| !v.is_empty()).cloned();
    let state = match vars.get("state").and_then(|s| s.trim().parse::<i32>().ok()) {
        Some(2) => PlayState::Playing,
        Some(1) => PlayState::Paused,
        _ => PlayState::Stopped,
    };
    MpcVars {
        state,
        file: non_empty("file"),
        filepath: non_empty("filepath"),
        version: non_empty("version"),
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!DOCTYPE html><html><head><title>MPC-HC WebServer - Variables</title></head><body class="page-variables">
<p id="file">Film &amp; Co.mkv</p>
<p id="filepatharg">C:%5cFilms%5cFilm%20%26%20Co.mkv</p>
<p id="filepath">C:\Films\Film &amp; Co.mkv</p>
<p id="filedir">C:\Films</p>
<p id="state">2</p>
<p id="statestring">Lecture</p>
<p id="position">12345</p>
<p id="duration">7200000</p>
<p id="version">2.3.4</p>
</body></html>"#;

    #[test]
    fn parses_variables() {
        let v = parse_variables(PAGE);
        assert_eq!(v.state, PlayState::Playing);
        assert_eq!(v.file.as_deref(), Some("Film & Co.mkv"));
        assert_eq!(v.filepath.as_deref(), Some(r"C:\Films\Film & Co.mkv"));
        assert_eq!(v.version.as_deref(), Some("2.3.4"));
    }

    #[test]
    fn states() {
        assert_eq!(
            parse_variables(r#"<p id="state">1</p>"#).state,
            PlayState::Paused
        );
        assert_eq!(
            parse_variables(r#"<p id="state">-1</p>"#).state,
            PlayState::Stopped
        );
        assert_eq!(parse_variables("garbage").state, PlayState::Stopped);
        assert_eq!(parse_variables(r#"<p id="filepath"></p>"#).filepath, None);
    }

    #[test]
    fn closed_port_is_not_listening() {
        let r = fetch("http://127.0.0.1:9", Duration::from_millis(300));
        assert!(
            matches!(r, Err(MpcError::NotListening) | Err(MpcError::Timeout)),
            "{r:?}"
        );
    }
}
