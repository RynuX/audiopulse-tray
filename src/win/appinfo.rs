//! Icône et nom lisible d'une appli, lus dans son exécutable et gardés pour
//! la session.

use super::util::wide;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::{w, PCWSTR};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::HICON;

thread_local! {
    static ICONS: RefCell<HashMap<String, Option<HICON>>> = RefCell::new(HashMap::new());
    static TITLES: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
}

/// Grande icône (32 px), réduite au dessin.
pub fn icon(path: &str) -> Option<HICON> {
    ICONS.with(|m| {
        *m.borrow_mut().entry(path.to_string()).or_insert_with(|| {
            let w = wide(path);
            let mut large = HICON::default();
            let n = unsafe { ExtractIconExW(PCWSTR(w.as_ptr()), 0, Some(&mut large), None, 1) };
            (n > 0 && !large.is_invalid()).then_some(large)
        })
    })
}

/// « VLC media player », d'après les propriétés du fichier.
pub fn title(path: &str) -> Option<String> {
    TITLES.with(|m| {
        m.borrow_mut()
            .entry(path.to_string())
            .or_insert_with(|| read_title(path))
            .clone()
    })
}

fn read_title(path: &str) -> Option<String> {
    let file = wide(path);
    let file = PCWSTR(file.as_ptr());
    unsafe {
        let size = GetFileVersionInfoSizeW(file, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(file, None, size, data.as_mut_ptr() as *mut _).ok()?;
        let query = |key: PCWSTR| {
            let mut p = std::ptr::null_mut();
            let mut n = 0u32;
            VerQueryValueW(data.as_ptr() as *const _, key, &mut p, &mut n)
                .as_bool()
                .then_some((p, n as usize))
                .filter(|(p, n)| !p.is_null() && *n > 0)
        };
        // Première langue du fichier.
        let (p, n) = query(w!("\\VarFileInfo\\Translation"))?;
        if n < 4 {
            return None;
        }
        let lang = std::slice::from_raw_parts(p as *const u16, 2);
        let key = wide(&format!(
            "\\StringFileInfo\\{:04x}{:04x}\\FileDescription",
            lang[0], lang[1]
        ));
        let (p, n) = query(PCWSTR(key.as_ptr()))?;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, n));
        let text = text.trim_end_matches('\0').trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}
