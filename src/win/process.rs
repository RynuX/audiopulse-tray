//! Processus : présence des lecteurs, nom d'exécutable d'un PID.

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Un processus dont le nom commence par `prefix` (insensible à la casse) tourne-t-il ?
pub fn is_running(prefix: &str) -> bool {
    running_name(&[prefix]).is_some()
}

/// Nom du premier processus dont le nom commence par l'un des préfixes.
pub fn running_name(prefixes: &[&str]) -> Option<String> {
    running(prefixes).map(|(n, _)| n)
}

/// Nom (en minuscules) et PID du premier processus dont le nom commence par
/// l'un des préfixes.
pub fn running(prefixes: &[&str]) -> Option<(String, u32)> {
    let prefixes: Vec<String> = prefixes.iter().map(|p| p.to_lowercase()).collect();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return None;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                if prefixes.iter().any(|p| name.starts_with(p)) {
                    found = Some((name, entry.th32ProcessID));
                    break;
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Chemin complet de l'exécutable d'un PID, ou `None` si inaccessible.
pub fn exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// « vlc.exe » pour un PID, ou `None` si inaccessible.
pub fn exe_name(pid: u32) -> Option<String> {
    exe_path(pid).and_then(|p| p.rsplit(['\\', '/']).next().map(str::to_string))
}

/// Titres des fenêtres visibles de chaque exécutable demandé (noms en
/// minuscules), triés et joints : change quand l'onglet ou la vidéo change.
pub fn window_titles(exes: &[String]) -> Vec<(String, String)> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(u32, String)>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let n = GetWindowTextLengthW(hwnd);
        if n <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if got > 0 && pid != 0 {
            out.push((pid, String::from_utf16_lossy(&buf[..got as usize])));
        }
        BOOL(1)
    }

    if exes.is_empty() {
        return Vec::new();
    }
    let mut wins: Vec<(u32, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut wins as *mut _ as isize));
    }
    let mut names: Vec<(u32, Option<String>)> = Vec::new();
    let mut out: Vec<(String, Vec<String>)> =
        exes.iter().map(|e| (e.clone(), Vec::new())).collect();
    for (pid, title) in wins {
        let name = match names.iter().find(|(p, _)| *p == pid) {
            Some((_, n)) => n.clone(),
            None => {
                let n = exe_name(pid).map(|s| s.to_lowercase());
                names.push((pid, n.clone()));
                n
            }
        };
        if let Some(n) = name {
            if let Some((_, t)) = out.iter_mut().find(|(e, _)| *e == n) {
                t.push(title);
            }
        }
    }
    out.into_iter()
        .map(|(e, mut t)| {
            t.sort();
            (e, t.join("\n"))
        })
        .collect()
}
