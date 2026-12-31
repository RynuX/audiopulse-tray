//! HDR de Windows, écran par écran.
//!
//! Windows 11 24H2 a séparé le HDR de la gestion automatique des couleurs et
//! ajouté deux requêtes (15 et 16) que la crate `windows` 0.62 ne connaît pas :
//! elles sont déclarées ici d'après `wingdi.h`. Les versions précédentes les
//! refusent, on utilise alors les requêtes « Advanced Color » (9 et 10).

use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
    QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};

const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const SET_HDR_STATE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(16);

/// `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` (champs de bits dans `flags`).
#[repr(C)]
#[derive(Default)]
struct ColorInfo {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: i32,
    bits: u32,
}

/// `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2`.
#[repr(C)]
#[derive(Default)]
struct ColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: i32,
    bits: u32,
    mode: i32,
}

/// `DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE` et `DISPLAYCONFIG_SET_HDR_STATE`
/// ont la même forme : bit 0 = activer.
#[repr(C)]
#[derive(Default)]
struct SetState {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    enable: u32,
}

pub struct Screen {
    /// Chemin Windows de l'écran, stable d'un lancement à l'autre.
    pub path: String,
    /// Nom donné par l'écran (« LG TV SSCR2 »), parfois vide.
    pub name: String,
    /// Accepte le HDR.
    pub capable: bool,
    pub on: bool,
    /// Désignent l'écran pour les profils couleur.
    pub source: (LUID, u32),
    adapter: LUID,
    target: u32,
    /// Requêtes de Windows 11 24H2.
    recent: bool,
}

fn header<T>(
    kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    a: LUID,
    id: u32,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: std::mem::size_of::<T>() as u32,
        adapterId: a,
        id,
    }
}

/// (compatible, activé) avec les requêtes de Windows 11 24H2.
fn state_recent(a: LUID, id: u32) -> Option<(bool, bool)> {
    let mut i = ColorInfo2 {
        header: header::<ColorInfo2>(GET_ADVANCED_COLOR_INFO_2, a, id),
        ..Default::default()
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut i.header) };
    (r == 0).then(|| decode_recent(i.flags))
}

fn state_classic(a: LUID, id: u32) -> Option<(bool, bool)> {
    let mut i = ColorInfo {
        header: header::<ColorInfo>(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, a, id),
        ..Default::default()
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut i.header) };
    (r == 0).then(|| decode_classic(i.flags))
}

/// Bits : 3 interdit par une stratégie, 4 HDR possible, 5 HDR activé.
fn decode_recent(f: u32) -> (bool, bool) {
    (f & 0x10 != 0 && f & 0x08 == 0, f & 0x20 != 0)
}

/// Bits : 0 possible, 1 activé, 2 gamme étendue imposée (gestion automatique
/// des couleurs, pas du HDR), 3 désactivé de force.
fn decode_classic(f: u32) -> (bool, bool) {
    (
        f & 0x01 != 0 && f & 0x08 == 0,
        f & 0x02 != 0 && f & 0x04 == 0,
    )
}

fn active_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    // La configuration peut changer entre les deux appels : quelques essais.
    for _ in 0..3 {
        let (mut np, mut nm) = (0u32, 0u32);
        unsafe {
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS
            {
                return Vec::new();
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                None,
            );
            if r == ERROR_SUCCESS {
                paths.truncate(np as usize);
                return paths;
            }
            if r != ERROR_INSUFFICIENT_BUFFER {
                return Vec::new();
            }
        }
    }
    Vec::new()
}

/// (chemin, nom) de l'écran.
fn device_name(a: LUID, id: u32) -> Option<(String, String)> {
    let mut n = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            a,
            id,
        ),
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } != 0 {
        return None;
    }
    let text = |p: &[u16]| {
        let len = p.iter().position(|c| *c == 0).unwrap_or(p.len());
        String::from_utf16_lossy(&p[..len])
    };
    let path = text(&n.monitorDevicePath);
    (!path.is_empty()).then(|| (path, text(&n.monitorFriendlyDeviceName)))
}

/// Écrans allumés.
pub fn screens() -> Vec<Screen> {
    let mut v: Vec<Screen> = Vec::new();
    for p in active_paths() {
        let (a, id) = (p.targetInfo.adapterId, p.targetInfo.id);
        let recent = state_recent(a, id);
        let (capable, on) = recent.or_else(|| state_classic(a, id)).unwrap_or_default();
        let Some((path, name)) = device_name(a, id) else {
            continue;
        };
        if !v.iter().any(|s| s.path == path) {
            v.push(Screen {
                path,
                name,
                capable,
                on: capable && on,
                source: (p.sourceInfo.adapterId, p.sourceInfo.id),
                adapter: a,
                target: id,
                recent: recent.is_some(),
            });
        }
    }
    v
}

pub fn set(s: &Screen, on: bool) -> bool {
    let kind = if s.recent {
        SET_HDR_STATE
    } else {
        DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE
    };
    let q = SetState {
        header: header::<SetState>(kind, s.adapter, s.target),
        enable: on as u32,
    };
    unsafe { DisplayConfigSetDeviceInfo(&q.header) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_wingdi() {
        assert_eq!(std::mem::size_of::<ColorInfo>(), 32);
        assert_eq!(std::mem::size_of::<ColorInfo2>(), 36);
        assert_eq!(std::mem::size_of::<SetState>(), 24);
    }

    #[test]
    fn wide_gamut_is_not_hdr() {
        assert_eq!(decode_classic(0b0011), (true, true));
        assert_eq!(decode_classic(0b0111), (true, false));
        assert_eq!(decode_classic(0b1001), (false, false));
        // Gamme étendue active (bits 0, 1, 6, 7), HDR possible mais éteint.
        assert_eq!(decode_recent(0b1101_0011), (true, false));
        assert_eq!(decode_recent(0b0011_0011), (true, true));
        assert_eq!(decode_recent(0b0001_1000), (false, false));
    }
}
