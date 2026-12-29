//! Suppression depuis la page Espace disque, avec refus de tout ce qui casserait Windows.
use crate::win::*;
use std::path::{Path, PathBuf};
use windows_sys::Win32::UI::Shell::*;

/// Emplacements intouchables : (chemin, contenu protégé aussi).
fn guarded() -> Vec<(PathBuf, bool)> {
    let var = |v: &str| std::env::var_os(v).map(PathBuf::from).filter(|p| p.is_absolute());
    let mut out = vec![];
    for (v, inside) in [("SystemRoot", true), ("ProgramFiles", false), ("ProgramFiles(x86)", false), ("ProgramW6432", false), ("ProgramData", false), ("PUBLIC", false), ("LOCALAPPDATA", false), ("APPDATA", false)] {
        out.extend(var(v).map(|p| (p, inside)));
    }
    if let Some(d) = var("ProgramData") {
        out.push((d.join("Microsoft"), true));
    }
    if let Some(home) = var("USERPROFILE") {
        out.extend(home.parent().map(|p| (p.to_path_buf(), false)));
        out.push((home.join(r"AppData\LocalLow"), false));
        for d in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos", "OneDrive"] {
            out.push((home.join(d), false));
        }
        out.push((home, false));
    }
    out
}

fn parts(p: &Path) -> Vec<String> {
    p.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase().split('\\').filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Pourquoi ce chemin ne doit pas être supprimé.
fn refusal(path: &Path, guarded: &[(PathBuf, bool)]) -> Option<&'static str> {
    const SYSTEM: &str = "Windows en a besoin : suppression refusée";
    let p = parts(path);
    if p.len() < 2 || !p[0].ends_with(':') || p.iter().any(|x| x == "." || x == "..") {
        return Some("Un disque entier ne se supprime pas d'ici");
    }
    // Fichiers et dossiers réservés, à la racine de n'importe quel disque
    const ROOT: &[&str] = &["pagefile.sys", "swapfile.sys", "hiberfil.sys", "bootmgr", "boot", "efi", "recovery", "system volume information", "$recycle.bin", "windowsapps", "dumpstack.log.tmp"];
    if p[1] == "pagefile.sys" {
        return Some("Le fichier d'échange se réduit depuis la page Nettoyage");
    }
    if ROOT.contains(&p[1].as_str()) || p[1].starts_with('$') || p.get(2).is_some_and(|x| x == "windowsapps") {
        return Some(SYSTEM);
    }
    guarded
        .iter()
        .any(|(g, inside)| {
            let g = parts(g);
            g.starts_with(&p) || (*inside && p.starts_with(&g))
        })
        .then_some(SYSTEM)
}

pub fn check(path: &Path) -> Result<(), &'static str> {
    let g = guarded();
    if let Some(r) = refusal(path, &g) {
        return Err(r);
    }
    // Le dossier a pu devenir un lien depuis l'analyse : contrôler aussi l'endroit réel.
    let real = path.parent().and_then(|p| p.canonicalize().ok()).zip(path.file_name()).map(|(p, n)| p.join(n)).ok_or("Introuvable : refaire l'analyse")?;
    match refusal(&real, &g) {
        Some(r) => Err(r),
        None if std::fs::symlink_metadata(path).is_err() => Err("Introuvable : refaire l'analyse"),
        None => Ok(()),
    }
}

/// Supprime vraiment ou met à la corbeille. Ok seulement si plus rien ne reste en place.
pub fn remove(path: &Path, bin: bool) -> Result<(), String> {
    check(path)?;
    let error = if bin {
        // Double zéro final : la fonction attend une liste de chemins.
        let mut from = wide(path);
        from.push(0);
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: from.as_ptr(),
            // Si l'élément est trop gros pour la corbeille, Windows prévient avant de l'effacer.
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_NOERRORUI | FOF_SILENT) as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        (code != 0 || op.fAnyOperationsAborted != 0).then(|| "La corbeille n'a pas accepté cet élément".to_string())
    } else {
        // Ni l'un ni l'autre ne suit les liens.
        let dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        let r = if dir { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        r.err().map(|e| match e.raw_os_error() {
            Some(5) if !is_admin() => "Accès refusé : relancer en administrateur".into(),
            Some(5) => "Accès refusé par Windows, ou fichier en cours d'usage".into(),
            Some(32) => "Fichier ouvert dans un programme : le fermer puis réessayer".into(),
            _ => e.to_string(),
        })
    };
    match error {
        Some(e) => Err(e),
        None if std::fs::symlink_metadata(path).is_ok() => Err("Une partie n'a pas pu être supprimée".into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_ce_qui_casse_windows() {
        let g = [(r"C:\Windows", true), (r"C:\Program Files", false), (r"C:\Users\moi", false), (r"C:\Users\moi\AppData\Local", false)].map(|(p, i)| (PathBuf::from(p), i));
        let no = |p: &str| refusal(Path::new(p), &g).is_some();
        for p in [r"C:\", r"c:\windows", r"C:\WINDOWS\Temp\x", r"\\?\C:\Windows\System32", r"C:\Program Files", r"C:\Users", r"C:\Users\moi", r"C:\Users\moi\AppData", r"C:\pagefile.sys", r"D:\$Extend", r"D:\System Volume Information\x", r"C:\Program Files\WindowsApps\x", r"C:\Jeux\..\Windows", "relatif"] {
            assert!(no(p), "{p}");
        }
        for p in [r"C:\Windows.old", r"C:\Program Files\Vieux jeu", r"C:\Users\moi\AppData\Local\Temp\x", r"D:\Jeux", r"C:\Users\moi\film.mkv"] {
            assert!(!no(p), "{p}");
        }
        // Les vrais emplacements de cette machine
        for v in ["SystemRoot", "ProgramData", "USERPROFILE", "LOCALAPPDATA"] {
            assert!(check(Path::new(&std::env::var_os(v).unwrap())).is_err(), "{v}");
        }
    }

    #[test]
    fn supprime_sans_suivre_les_liens() {
        let d = std::env::temp_dir().join(format!("kiloctane-remove-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::create_dir_all(d.join("garde")).unwrap();
        std::fs::write(d.join("garde/important.txt"), b"x").unwrap();
        std::fs::write(d.join("a/b/f.bin"), b"x").unwrap();
        let ro = d.join("a/lecture seule.txt");
        std::fs::write(&ro, b"x").unwrap();
        let mut perm = std::fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro, perm).unwrap();
        let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/j"]).arg(d.join("a").join("lien")).arg(d.join("garde")).output().unwrap();
        assert!(ok.status.success());
        // À travers le lien, le contrôle doit voir le vrai dossier.
        assert_eq!(remove(&d.join("a"), false), Ok(()));
        assert!(d.join("garde/important.txt").exists());
        // Fichier tenu ouvert : échec annoncé, rien de perdu.
        use std::os::windows::fs::OpenOptionsExt;
        let f = d.join("ouvert.txt");
        let held = std::fs::OpenOptions::new().write(true).create(true).share_mode(0).open(&f).unwrap();
        assert!(remove(&f, false).is_err());
        assert!(f.exists());
        drop(held);
        assert_eq!(remove(&f, false), Ok(()));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
