//! Fichiers ouverts par un processus (comme l'onglet « Handles » de Process
//! Explorer) : sert à retrouver le média que joue un lecteur sans interface
//! (Films & TV, Lecteur multimédia, mpv…). Lecture seule : on copie chaque
//! handle de fichier dans notre processus pour en demander le chemin, puis on
//! le referme. Rien n'est injecté dans le lecteur.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, STATUS_INFO_LENGTH_MISMATCH,
};
use windows::Win32::Storage::FileSystem::{
    GetFileType, GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, FILE_TYPE_DISK,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

/// SystemExtendedHandleInformation : tous les handles du système, avec un
/// identifiant de processus sur 64 bits.
const SYSTEM_EXTENDED_HANDLE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(64);

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    access: u32,
    backtrace: u16,
    type_index: u16,
    attributes: u32,
    reserved: u32,
}

/// Table des handles du système (en-tête : nombre, réservé, puis les entrées).
fn handle_table() -> Option<Vec<HandleEntry>> {
    // Taille du dernier appel réussi : on évite de retâtonner à chaque fois.
    static LAST: AtomicUsize = AtomicUsize::new(1 << 20);
    let mut size = LAST.load(Ordering::Relaxed);
    loop {
        let mut buf = vec![0u8; size];
        let mut needed = 0u32;
        let st = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut needed,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            size = (needed as usize).max(size * 2) + (1 << 16);
            if size > 256 << 20 {
                return None;
            }
            continue;
        }
        if st.is_err() {
            return None;
        }
        LAST.store(size, Ordering::Relaxed);
        let head = 2 * std::mem::size_of::<usize>();
        let count = usize::from_ne_bytes(buf[..std::mem::size_of::<usize>()].try_into().ok()?);
        let esz = std::mem::size_of::<HandleEntry>();
        let count = count.min((buf.len() - head) / esz);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let p = unsafe { buf.as_ptr().add(head + i * esz) as *const HandleEntry };
            out.push(unsafe { p.read_unaligned() });
        }
        return Some(out);
    }
}

/// Index du type d'objet « File » : celui d'un fichier qu'on ouvre nous-mêmes.
fn file_type_index(table: &[HandleEntry], own: &std::fs::File) -> Option<u16> {
    use std::os::windows::io::AsRawHandle;
    let me = std::process::id() as usize;
    let h = own.as_raw_handle() as usize;
    table
        .iter()
        .find(|e| e.pid == me && e.handle == h)
        .map(|e| e.type_index)
}

fn final_path(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetFinalPathNameByHandleW(h, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(
        s.strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
            .unwrap_or(s),
    )
}

fn scan(pid: u32) -> Vec<String> {
    let Ok(own) = std::fs::File::open(std::env::current_exe().unwrap_or_default()) else {
        return Vec::new();
    };
    let Some(table) = handle_table() else {
        return Vec::new();
    };
    let Some(file_type) = file_type_index(&table, &own) else {
        return Vec::new();
    };
    let Ok(proc) = (unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }) else {
        return Vec::new();
    };
    let me = unsafe { GetCurrentProcess() };
    let mut paths = Vec::new();
    for e in table
        .iter()
        .filter(|e| e.pid == pid as usize && e.type_index == file_type)
    {
        let mut dup = HANDLE::default();
        let ok = unsafe {
            DuplicateHandle(
                proc,
                HANDLE(e.handle as *mut _),
                me,
                &mut dup,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok.is_err() {
            continue;
        }
        // Seulement les fichiers sur disque : demander le nom d'un tube
        // peut bloquer.
        if unsafe { GetFileType(dup) } == FILE_TYPE_DISK {
            if let Some(p) = final_path(dup) {
                paths.push(p);
            }
        }
        unsafe {
            let _ = CloseHandle(dup);
        }
    }
    unsafe {
        let _ = CloseHandle(proc);
    }
    paths
}

/// Chemins des fichiers ouverts par `pid`. Fait dans un fil à part, abandonné
/// après une seconde : un handle récalcitrant ne doit pas figer les relevés.
pub fn open_files(pid: u32) -> Vec<String> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("openfiles".into())
        .spawn(move || {
            let _ = tx.send(scan(pid));
        });
    if spawned.is_err() {
        return Vec::new();
    }
    rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
}
