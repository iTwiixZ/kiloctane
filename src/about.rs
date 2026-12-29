//! Nom lisible et éditeur d'un programme, écrits dans son fichier.
use crate::win::*;
use windows_sys::Win32::Storage::FileSystem::*;

pub fn about(path: &str) -> Option<(String, String)> {
    let p = wide(path);
    unsafe {
        let n = GetFileVersionInfoSizeW(p.as_ptr(), std::ptr::null_mut());
        if n == 0 {
            return None;
        }
        let mut b = Buf::new(n as usize);
        if GetFileVersionInfoW(p.as_ptr(), 0, n, b.bytes_mut().as_mut_ptr().cast()) == 0 {
            return None;
        }
        let find = |key: &str| {
            let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
            let ok = VerQueryValueW(b.bytes().as_ptr().cast(), wide(key).as_ptr(), &mut at, &mut len);
            (ok != 0 && len > 0).then_some((at, len as usize))
        };
        let (lang, _) = find(r"\VarFileInfo\Translation").filter(|x| x.1 >= 4)?;
        let (lang, page) = (*lang.cast::<u16>(), *lang.cast::<u16>().add(1));
        let text = |name: &str| {
            find(&format!(r"\StringFileInfo\{lang:04x}{page:04x}\{name}")).map_or(String::new(), |(at, len)| unwide(std::slice::from_raw_parts(at.cast::<u16>(), len)).trim().to_string())
        };
        Some((text("FileDescription"), text("CompanyName"))).filter(|x| !x.0.is_empty() || !x.1.is_empty())
    }
}

/// Rôle des programmes de Windows qui intriguent le plus : leur fichier n'est pas lisible sans être administrateur.
pub fn system(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "svchost.exe" => "Services de Windows",
        "msmpeng.exe" => "Antivirus Microsoft Defender",
        "memory compression" => "RAM compressée par Windows, normal",
        "dwm.exe" => "Affichage des fenêtres",
        "system" => "Cœur de Windows et pilotes",
        "registry" => "Registre de Windows",
        "csrss.exe" | "wininit.exe" | "winlogon.exe" | "services.exe" => "Indispensable à Windows",
        "lsass.exe" => "Connexion et sécurité de Windows",
        "srtasks.exe" => "Points de restauration Windows",
        "searchindexer.exe" => "Recherche Windows",
        "tiworker.exe" | "trustedinstaller.exe" => "Mises à jour Windows",
        _ => return None,
    })
}

#[test]
fn description_d_un_programme() {
    let (name, company) = about(r"C:\Windows\System32\cmd.exe").unwrap();
    assert!(!name.is_empty() && company.contains("Microsoft"));
    assert!(about(r"C:\absent.exe").is_none());
}
