//! Fichier d'échange (pagefile.sys). Windows le tient ouvert : on ne le supprime pas,
//! on change son réglage et Windows l'applique lui-même au redémarrage.
use crate::win::*;
use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Win32::System::ProcessStatus::*;
use windows_sys::Win32::System::Registry::*;

const KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
const MINE: &str = SETTINGS;
const BACKUP: &str = "PagingFilesAvant";
/// Laissé sur place : Windows en a besoin pour noter un écran bleu.
const KEPT_MB: u64 = 1024;

#[derive(Clone, Debug)]
pub struct File {
    pub letter: char,
    pub size: u64,
    pub peak: u64,
    /// Faux avec la raison si le réduire serait risqué.
    pub refusal: Option<&'static str>,
}

pub struct State {
    pub files: Vec<File>,
    pub wipe: bool,
    /// Un réglage d'avant existe et peut être remis.
    pub changed: bool,
}

/// (lettre, taille, plus forte utilisation) en octets
fn in_use(page: u64) -> Vec<(char, u64, u64)> {
    const SYSTEM_PAGE_FILE_INFORMATION: i32 = 18;
    let mut b = Buf::new(16 << 10);
    let mut n = 0;
    let len = b.bytes().len() as u32;
    if unsafe { NtQuerySystemInformation(SYSTEM_PAGE_FILE_INFORMATION, b.bytes_mut().as_mut_ptr().cast(), len, &mut n) } != 0 || n == 0 {
        return vec![];
    }
    let b = b.bytes();
    let mut out = vec![];
    let mut at = 0;
    loop {
        let e = &b[at..];
        let from = u64_at(e, 24).wrapping_sub(b.as_ptr() as u64) as usize;
        if let Some(t) = b.get(from..from.saturating_add(u16_at(e, 16) as usize)) {
            let name = String::from_utf16_lossy(&t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>());
            // « \??\C:\pagefile.sys »
            if let Some(c) = name.strip_prefix(r"\??\").and_then(|s| s.chars().next()).filter(|_| name.to_lowercase().ends_with(r":\pagefile.sys")) {
                out.push((c.to_ascii_uppercase(), u32_at(e, 4) as u64 * page, u32_at(e, 12) as u64 * page));
            }
        }
        match u32_at(e, 0) {
            0 => return out,
            n => at += n as usize,
        }
    }
}

pub fn state() -> State {
    let mut p = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
    unsafe { K32GetPerformanceInfo(&mut p, p.cb) };
    let page = p.PageSize as u64;
    let files = in_use(page);
    let list = reg_multi(HKEY_LOCAL_MACHINE, KEY, "PagingFiles").unwrap_or_default();
    State {
        files: files
            .iter()
            .map(|&(letter, size, peak)| File { letter, size, peak, refusal: refusal(&files, letter, p.PhysicalTotal as u64 * page, p.CommitPeak as u64 * page, &list) })
            .collect(),
        wipe: reg_dword(HKEY_LOCAL_MACHINE, KEY, "ClearPageFileAtShutdown") == Some(1),
        changed: reg_multi(HKEY_CURRENT_USER, MINE, BACKUP).is_some_and(|b| b != list),
    }
}

/// Réduire n'est permis que si le reste couvre largement le plus gros besoin constaté.
fn refusal(files: &[(char, u64, u64)], letter: char, ram: u64, peak: u64, list: &[String]) -> Option<&'static str> {
    let kept = KEPT_MB << 20;
    let me = files.iter().find(|f| f.0 == letter)?;
    // Un fichier déjà réduit garde sa taille jusqu'au redémarrage : compter ce qu'il deviendra.
    let after = |f: &(char, u64, u64)| if list.iter().any(|l| fixed(l, f.0)) { kept } else { f.1 };
    let others: u64 = files.iter().filter(|f| f.0 != letter).map(after).sum();
    if me.1 <= kept + (256 << 20) {
        Some("Déjà petit")
    } else if list.iter().any(|l| fixed(l, letter)) {
        Some("Réduit au prochain redémarrage")
    } else if others < ram.max(16 << 30) {
        // Le pic ne remonte qu'au dernier démarrage : un gros jeu ou une compilation peut demander bien plus.
        Some("À garder : réserve utile aux gros jeux et aux compilations")
    } else if ram + others + kept < peak + peak / 4 {
        Some("À garder : la mémoire a déjà été presque remplie")
    } else {
        None
    }
}

fn entry(letter: char) -> String {
    format!(r"{letter}:\pagefile.sys {KEPT_MB} {KEPT_MB}")
}
fn fixed(line: &str, letter: char) -> bool {
    line.eq_ignore_ascii_case(&entry(letter))
}

/// Liste de réglages où seul le fichier de `letter` change.
fn reduced(list: &[String], files: &[char], letter: char) -> Vec<String> {
    let of = |l: &str| l.chars().next().map(|c| c.to_ascii_uppercase());
    let mut out: Vec<String> = files
        .iter()
        .map(|&f| {
            if f == letter {
                entry(f)
            } else {
                // « 0 0 » : taille gérée par Windows
                list.iter().find(|l| of(l) == Some(f)).cloned().unwrap_or(format!(r"{f}:\pagefile.sys 0 0"))
            }
        })
        .collect();
    // Garder aussi un fichier prévu mais pas encore créé ; « ?: » laisserait Windows défaire la réduction.
    out.extend(list.iter().filter(|l| of(l).is_some_and(|c| c != '?' && !files.contains(&c))).cloned());
    out
}

pub fn reduce(letter: char) -> bool {
    let s = state();
    if s.files.iter().find(|f| f.letter == letter).is_none_or(|f| f.refusal.is_some()) {
        return false;
    }
    let Some(list) = reg_multi(HKEY_LOCAL_MACHINE, KEY, "PagingFiles") else { return false };
    // Sans copie du réglage d'origine, on ne touche à rien.
    if !s.changed && !reg_set_multi(HKEY_CURRENT_USER, MINE, BACKUP, &list) {
        return false;
    }
    let letters: Vec<char> = s.files.iter().map(|f| f.letter).collect();
    reg_set_multi(HKEY_LOCAL_MACHINE, KEY, "PagingFiles", &reduced(&list, &letters, letter))
}

pub fn restore() -> bool {
    reg_multi(HKEY_CURRENT_USER, MINE, BACKUP).is_some_and(|b| !b.is_empty() && reg_set_multi(HKEY_LOCAL_MACHINE, KEY, "PagingFiles", &b))
}

pub fn set_wipe(on: bool) -> bool {
    reg_set(HKEY_LOCAL_MACHINE, KEY, "ClearPageFileAtShutdown", REG_DWORD, &(on as u32).to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    const GB: u64 = 1 << 30;

    #[test]
    fn ne_reduit_que_sans_risque() {
        let f = [('C', 17 * GB, 0), ('E', 32 * GB, 0), ('D', 5 * GB, 0)];
        assert_eq!(refusal(&f, 'C', 32 * GB, 30 * GB, &[]), None);
        assert!(refusal(&f, 'C', 32 * GB, 60 * GB, &[]).is_some());
        assert!(refusal(&f, 'E', 32 * GB, 60 * GB, &[]).is_some());
        // C: déjà réduit mais pas encore redémarré : E: devient indispensable.
        let g = [('C', 32 * GB, 0), ('E', 32 * GB, 0)];
        assert_eq!(refusal(&g, 'E', 32 * GB, 30 * GB, &[]), None);
        assert!(refusal(&g, 'E', 32 * GB, 30 * GB, &[entry('C')]).is_some());
        // Peu utilisé depuis le démarrage, mais les autres ne couvrent pas la RAM.
        assert!(refusal(&f, 'E', 32 * GB, GB, &[]).is_some());
        assert!(refusal(&[('C', 17 * GB, 0), ('D', 12 * GB, 0)], 'C', 8 * GB, GB, &[]).is_some());
        assert!(refusal(&f[..1], 'C', 64 * GB, GB, &[]).is_some());
        assert!(refusal(&f, 'C', 32 * GB, 30 * GB, &[entry('C').to_lowercase()]).is_some());
    }

    #[test]
    fn ne_change_que_le_disque_vise() {
        let l: Vec<String> = [r"c:\pagefile.sys 0 0", r"e:\pagefile.sys 32768 49152", r"D:\pagefile.sys 0 0"].map(String::from).to_vec();
        assert_eq!(reduced(&l, &['C', 'E', 'D'], 'C'), [r"C:\pagefile.sys 1024 1024", r"e:\pagefile.sys 32768 49152", r"D:\pagefile.sys 0 0"]);
        assert_eq!(reduced(&[r"?:\pagefile.sys".into()], &['C', 'E'], 'C'), [r"C:\pagefile.sys 1024 1024", r"E:\pagefile.sys 0 0"]);
    }

    #[test]
    fn registre_aller_retour() {
        let v = vec!["un".to_string(), "deux é".to_string()];
        let name = format!("essai-{}", std::process::id());
        assert!(reg_set_multi(HKEY_CURRENT_USER, MINE, &name, &v));
        assert_eq!(reg_multi(HKEY_CURRENT_USER, MINE, &name), Some(v));
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(MINE).as_ptr(), wide(&name).as_ptr()) };
        assert_eq!(reg_multi(HKEY_CURRENT_USER, MINE, &name), None);
    }
}
