//! Profils couleur ICC des écrans.
//!
//! Les fonctions `ColorProfile*Display*` de `mscms.dll` n'existent que dans
//! Windows 11 : elles sont cherchées à l'exécution, sinon AudioPulse ne se
//! lancerait plus sous Windows 10. Seuls les profils déjà associés à l'écran
//! dans Windows sont proposés, et rien n'est installé ni retiré.

use std::sync::OnceLock;
use windows::core::{s, w, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL, LUID};
use windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};
use windows::Win32::UI::ColorSystem::{
    COLORPROFILESUBTYPE, COLORPROFILETYPE, CPST_EXTENDED_DISPLAY_COLOR_MODE,
    CPST_STANDARD_DISPLAY_COLOR_MODE, CPT_ICC, WCS_PROFILE_MANAGEMENT_SCOPE,
    WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER,
};

type Scope = WCS_PROFILE_MANAGEMENT_SCOPE;
type GetScope = unsafe extern "system" fn(LUID, u32, *mut Scope) -> HRESULT;
type GetList = unsafe extern "system" fn(Scope, LUID, u32, *mut *mut PWSTR, *mut u32) -> HRESULT;
type GetDefault = unsafe extern "system" fn(
    Scope,
    LUID,
    u32,
    COLORPROFILETYPE,
    COLORPROFILESUBTYPE,
    *mut PWSTR,
) -> HRESULT;
type SetDefault = unsafe extern "system" fn(
    Scope,
    PCWSTR,
    COLORPROFILETYPE,
    COLORPROFILESUBTYPE,
    LUID,
    u32,
) -> HRESULT;

struct Api {
    scope: GetScope,
    list: GetList,
    get: GetDefault,
    set: SetDefault,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let m = LoadLibraryExW(w!("mscms.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        // Les signatures sont celles d'`icm.h`.
        Some(Api {
            scope: std::mem::transmute::<unsafe extern "system" fn() -> isize, GetScope>(
                GetProcAddress(m, s!("ColorProfileGetDisplayUserScope"))?,
            ),
            list: std::mem::transmute::<unsafe extern "system" fn() -> isize, GetList>(
                GetProcAddress(m, s!("ColorProfileGetDisplayList"))?,
            ),
            get: std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDefault>(
                GetProcAddress(m, s!("ColorProfileGetDisplayDefault"))?,
            ),
            set: std::mem::transmute::<unsafe extern "system" fn() -> isize, SetDefault>(
                GetProcAddress(m, s!("ColorProfileSetDisplayDefaultAssociation"))?,
            ),
        })
    })
    .as_ref()
}

/// Windows range à part les profils du mode SDR et ceux du mode HDR.
fn subtype(hdr: bool) -> COLORPROFILESUBTYPE {
    if hdr {
        CPST_EXTENDED_DISPLAY_COLOR_MODE
    } else {
        CPST_STANDARD_DISPLAY_COLOR_MODE
    }
}

/// L'écran suit-il les réglages de l'utilisateur ? Sinon ce sont ceux de la
/// machine, que seul un administrateur peut changer.
fn user_scope(api: &Api, a: LUID, source: u32) -> bool {
    let mut s = Scope::default();
    unsafe { (api.scope)(a, source, &mut s) }.is_ok()
        && s == WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER
}

/// Profils associés à cet écran dans Windows ; `None` si Windows ne permet
/// pas de les changer.
pub fn list(a: LUID, source: u32) -> Option<Vec<String>> {
    let api = api()?;
    if !user_scope(api, a, source) {
        return None;
    }
    let mut p: *mut PWSTR = std::ptr::null_mut();
    let mut n = 0u32;
    let user = WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER;
    unsafe {
        (api.list)(user, a, source, &mut p, &mut n).ok().ok()?;
        if p.is_null() {
            return Some(Vec::new());
        }
        let mut v: Vec<String> = Vec::new();
        for s in std::slice::from_raw_parts(p, n as usize) {
            let Some(name) = (!s.is_null()).then(|| s.to_string().ok()).flatten() else {
                continue;
            };
            if !v.contains(&name) {
                v.push(name);
            }
        }
        LocalFree(Some(HLOCAL(p as *mut _)));
        Some(v)
    }
}

/// Profil par défaut de l'écran, pour le mode SDR ou HDR.
pub fn current(a: LUID, source: u32, hdr: bool) -> Option<String> {
    let api = api()?;
    let mut p = PWSTR::null();
    let user = WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER;
    unsafe {
        (api.get)(user, a, source, CPT_ICC, subtype(hdr), &mut p)
            .ok()
            .ok()?;
        if p.is_null() {
            return None;
        }
        let name = p.to_string().ok();
        LocalFree(Some(HLOCAL(p.0 as *mut _)));
        name.filter(|n| !n.is_empty())
    }
}

pub fn set(a: LUID, source: u32, hdr: bool, name: &str) -> bool {
    let Some(api) = api() else { return false };
    let name = HSTRING::from(name);
    let user = WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER;
    unsafe {
        (api.set)(
            user,
            PCWSTR(name.as_ptr()),
            CPT_ICC,
            subtype(hdr),
            a,
            source,
        )
    }
    .is_ok()
}
