//! Programmes lancés avec Windows. Active et désactive comme le Gestionnaire des tâches.
use crate::win::*;
use windows_sys::Win32::System::Registry::*;

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub command: String,
    pub enabled: bool,
    /// Commune à tous les comptes : il faut être administrateur pour la changer.
    pub machine: bool,
    approved: &'static str,
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\";

fn root(machine: bool) -> HKEY {
    if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER }
}

pub fn list() -> Vec<Entry> {
    let mut out = vec![];
    let mut add = |name: String, command: String, machine, approved: &'static str| {
        // Premier octet impair = désactivé ; absent = actif.
        let enabled = reg_bin(root(machine), &format!("{APPROVED}{approved}"), &name).is_none_or(|b| b.first().is_none_or(|v| v & 1 == 0));
        out.push(Entry { name, command, enabled, machine, approved });
    };
    for (machine, key, approved) in [(false, RUN, "Run"), (true, RUN, "Run"), (true, RUN32, "Run32")] {
        for (name, command) in reg_values(root(machine), key) {
            if !name.is_empty() && !command.is_empty() {
                add(name, command, machine, approved);
            }
        }
    }
    for (machine, var) in [(false, "APPDATA"), (true, "ProgramData")] {
        let Some(base) = std::env::var_os(var) else { continue };
        let dir = std::path::Path::new(&base).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.eq_ignore_ascii_case("desktop.ini") {
                add(name, e.path().display().to_string(), machine, "StartupFolder");
            }
        }
    }
    out.sort_by_key(|e| (!e.enabled, e.name.to_lowercase()));
    out
}

pub fn set(e: &Entry, enabled: bool) -> bool {
    let mut v = [0u8; 12];
    v[0] = if enabled { 2 } else { 3 };
    reg_set(root(e.machine), &format!("{APPROVED}{}", e.approved), &e.name, REG_BINARY, &v)
}
