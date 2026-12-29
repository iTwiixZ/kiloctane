//! Logiciels installés, comme dans les Paramètres Windows, triés par taille.
use crate::win::*;
use windows_sys::Win32::System::Registry::*;

#[derive(Clone, Debug)]
pub struct Software {
    pub name: String,
    pub publisher: String,
    pub size: Option<u64>,
    pub date: String,
    command: String,
}

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const KEY32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

pub fn list() -> Vec<Software> {
    let mut out: Vec<Software> = vec![];
    for (root, key) in [(HKEY_LOCAL_MACHINE, KEY), (HKEY_LOCAL_MACHINE, KEY32), (HKEY_CURRENT_USER, KEY)] {
        for id in reg_keys(root, key) {
            let k = format!("{key}\\{id}");
            let text = |n| reg_str(root, &k, n).unwrap_or_default();
            let (name, command) = (text("DisplayName"), text("UninstallString"));
            // Mêmes exclusions que Windows : composants et mises à jour d'un autre logiciel.
            let hidden = reg_dword(root, &k, "SystemComponent") == Some(1) || !text("ParentKeyName").is_empty() || id == "Kiloctane";
            if hidden || name.is_empty() || command.is_empty() || out.iter().any(|s| s.name == name && s.command == command) {
                continue;
            }
            let date = text("InstallDate");
            let date = if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) { format!("{}/{}/{}", &date[6..], &date[4..6], &date[..4]) } else { String::new() };
            out.push(Software { name, publisher: text("Publisher"), size: reg_dword(root, &k, "EstimatedSize").filter(|&n| n > 0).map(|n| (n as u64) << 10), date, command });
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Programme et arguments d'une commande de désinstallation.
pub fn split(command: &str) -> (String, String) {
    let c = command.trim();
    let (file, args) = if let Some(rest) = c.strip_prefix('"') {
        rest.split_once('"').unwrap_or((rest, ""))
    } else {
        // Sans guillemets, le chemin peut contenir des espaces : couper après « .exe ».
        let low = c.to_ascii_lowercase();
        let end = low.match_indices(".exe").map(|(i, _)| i + 4).find(|&i| low[i..].is_empty() || low[i..].starts_with(' ')).or(c.find(' ')).unwrap_or(c.len());
        c.split_at(end)
    };
    let msi = file.to_lowercase().trim_end_matches(".exe").ends_with("msiexec");
    // « /I » ouvre la réparation ; « /X » désinstalle.
    let args = if msi { args.replace("/I{", "/X{").replace("/i{", "/X{") } else { args.into() };
    (file.trim().into(), args.trim().into())
}

/// Ouvre le désinstalleur du logiciel, qui demande lui-même confirmation.
pub fn uninstall(s: &Software) -> bool {
    let (file, args) = split(&s.command);
    shell_execute("open", file.as_ref(), &args)
}

#[test]
fn commande_de_desinstallation() {
    let s = |c| split(c);
    assert_eq!(s(r#""C:\Mes jeux\un.exe" /S x"#), (r"C:\Mes jeux\un.exe".into(), "/S x".into()));
    assert_eq!(s(r"C:\Program Files\A.exe.d\un.exe /x"), (r"C:\Program Files\A.exe.d\un.exe".into(), "/x".into()));
    assert_eq!(s("MsiExec.exe /I{12}"), ("MsiExec.exe".into(), "/X{12}".into()));
}
