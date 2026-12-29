//! L'exe s'installe lui-même, pour le compte courant et sans droits administrateur.
use crate::win::*;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};
use windows_sys::Win32::System::Registry::*;

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Kiloctane";

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn target() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Programs\Kiloctane\Kiloctane.exe"))
}
fn shortcut() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs\Kiloctane.lnk"))
}

pub fn installed() -> bool {
    target().is_some_and(|t| t.exists())
}

/// Le widget s'ouvre-t-il avec Windows ?
pub fn autostart() -> bool {
    reg_str(HKEY_CURRENT_USER, RUN, "Kiloctane").is_some()
}
pub fn set_autostart(on: bool) -> bool {
    if !on {
        reg_delete(HKEY_CURRENT_USER, RUN, "Kiloctane");
        return !autostart();
    }
    target().filter(|t| t.exists()).is_some_and(|t| reg_set_str(HKEY_CURRENT_USER, RUN, "Kiloctane", &format!("\"{}\" --widget", t.display())))
}

pub fn install() -> Result<(), String> {
    let (exe, lnk) = target().zip(shortcut()).ok_or("profil Windows introuvable")?;
    let dir = exe.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me != exe {
        std::fs::copy(&me, &exe).map_err(|e| e.to_string())?;
    }
    unsafe {
        // Déjà initialisé par l'interface : un refus ici est sans conséquence.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        link.SetPath(&HSTRING::from(exe.as_os_str())).map_err(|e| e.to_string())?;
        let file: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        file.Save(&HSTRING::from(lnk.as_os_str()), true).map_err(|e| e.to_string())?;
    }
    let path = exe.display().to_string();
    let ok = [
        ("DisplayName", "Kiloctane"),
        ("DisplayVersion", env!("CARGO_PKG_VERSION")),
        ("DisplayIcon", &path),
        ("InstallLocation", &dir.display().to_string()),
        ("UninstallString", &format!("\"{path}\" --desinstaller")),
    ]
    .iter()
    .all(|(n, v)| reg_set_str(HKEY_CURRENT_USER, KEY, n, v));
    if ok { Ok(()) } else { Err("écriture du registre refusée".into()) }
}

/// Après une mise à jour, les Paramètres Windows affichent la bonne version.
pub fn refresh_version() {
    let now = env!("CARGO_PKG_VERSION");
    if std::env::current_exe().ok() == target() && reg_str(HKEY_CURRENT_USER, KEY, "DisplayVersion").is_some_and(|v| v != now) {
        reg_set_str(HKEY_CURRENT_USER, KEY, "DisplayVersion", now);
    }
}

pub fn uninstall() {
    let Some((exe, lnk)) = target().zip(shortcut()) else { return };
    let _ = std::fs::remove_file(lnk);
    if crate::probe::installed() {
        let _ = crate::probe::deactivate();
    }
    set_autostart(false);
    // La copie du réglage d'origine du fichier d'échange reste : elle seule permet de le remettre.
    ["Widget", "Masques", "Theme", "Accent", "Fond", "Visibilite", "Flou", "WidgetLignes", "WidgetOpacite", "Raccourci", "MajAuto", "MajVue"].iter().for_each(|n| reg_delete(HKEY_CURRENT_USER, SETTINGS, n));
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(KEY).as_ptr()) };
    // Un exe ne peut pas se supprimer pendant qu'il tourne : cmd s'en charge 2 s plus tard.
    // Le chemin passe par l'environnement pour ne pas être interprété.
    let _ = std::process::Command::new(system(r"System32\cmd.exe"))
        .raw_arg("/v:on /c \"ping -n 3 127.0.0.1 >nul & del \"!KILOCTANE!\\Kiloctane.exe*\" & rmdir \"!KILOCTANE!\"\"")
        .env("KILOCTANE", exe.parent().unwrap())
        .current_dir(system("System32"))
        .creation_flags(0x0800_0000) // sans fenêtre
        .spawn();
}
