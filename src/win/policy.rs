//! Changer la sortie par défaut de Windows. Il n'existe pas d'API publique
//! pour ça : on passe par l'interface `IPolicyConfig` du Panneau de
//! configuration Son, non documentée mais stable depuis Windows 7 et utilisée
//! par EarTrumpet ou SoundSwitch.

// Noms et ordre des méthodes imposés par la table COM.
#![allow(non_snake_case, dead_code)]

use windows::core::{interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia, ERole};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, fmt: *mut *mut u8) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, fmt: *mut *mut u8) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *const u8, mix: *const u8) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, a: *mut i64, b: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *const i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut u8) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *const u8) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, fx: i32, key: *const u8, value: *mut u8) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, fx: i32, key: *const u8, value: *const u8) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
}

/// Fait de `device_id` la sortie par défaut, pour tous les usages
/// (multimédia, console, communications).
pub fn set_default_output(device_id: &str) -> windows::core::Result<()> {
    unsafe {
        let pc: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
        let id = HSTRING::from(device_id);
        for role in [eConsole, eMultimedia, eCommunications] {
            pc.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(())
    }
}
