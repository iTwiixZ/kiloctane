//! Nettoyage : uniquement des emplacements jetables, jamais de fichiers personnels.
use crate::win::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows_sys::Win32::UI::Shell::*;

pub struct Target {
    pub name: &'static str,
    pub note: &'static str,
    pub what: &'static str,
    pub after: &'static str,
    /// Aucune conséquence visible ; sinon, c'est un choix à faire.
    pub safe: bool,
    pub admin: bool,
    pub default: bool,
    place: Place,
}

enum Place {
    Bin,
    /// Contenu de ces dossiers (ou ces fichiers), si rien n'y a bougé depuis `age` jours.
    Dirs { paths: Vec<PathBuf>, age: u64 },
}

pub fn targets() -> Vec<Target> {
    let var = |v: &str| PathBuf::from(std::env::var_os(v).unwrap_or_default());
    let (win, local) = (var("SystemRoot"), var("LOCALAPPDATA"));
    let drive = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap_or("C:".into())));
    let dirs = |paths, age| Place::Dirs { paths, age };
    let t = |name, note, what, after, safe, admin, default, place| Target { name, note, what, after, safe, admin, default, place };
    vec![
        t(
            "Fichiers temporaires",
            "Restes laissés par les programmes et les installations",
            "Les programmes y posent des fichiers de travail et oublient souvent de les retirer. Seul ce qui n'a pas bougé depuis 2 jours est compté.",
            "Rien ne change. Un fichier encore ouvert est laissé en place.",
            true, false, true,
            dirs(vec![std::env::temp_dir()], 2),
        ),
        t(
            "Fichiers temporaires de Windows",
            "La même chose, pour Windows et ses services",
            "Dossier de travail de Windows, des pilotes et des installations. Seul ce qui n'a pas bougé depuis 2 jours est compté.",
            "Rien ne change. Un fichier encore ouvert est laissé en place.",
            true, true, true,
            dirs(vec![win.join("Temp")], 2),
        ),
        t(
            "Mises à jour déjà téléchargées",
            "Fichiers d'installation gardés par Windows Update",
            "Windows garde les paquets des mises à jour après les avoir installées. Les mises à jour déjà en place ne sont pas retirées.",
            "Si une mise à jour attend d'être installée, Windows la télécharge à nouveau.",
            true, true, true,
            dirs(vec![win.join(r"SoftwareDistribution\Download")], 2),
        ),
        t(
            "Corbeille",
            "Ce que vous avez supprimé, sur tous les disques",
            "Les fichiers mis à la corbeille occupent toujours leur place tant qu'elle n'est pas vidée.",
            "Ces fichiers ne peuvent plus être récupérés : y jeter un œil avant.",
            false, false, false,
            Place::Bin,
        ),
        t(
            "Cache de shaders",
            "Calculs graphiques gardés par le pilote pour les jeux",
            "La carte graphique garde ici les effets déjà préparés pour chaque jeu. Utile à vider après un changement de pilote, ou si un jeu affiche des défauts.",
            "Le cache se recrée tout seul, mais les jeux saccadent et chargent plus longtemps au premier lancement.",
            false, false, false,
            dirs([r"AMD\DxcCache", r"AMD\DxCache", r"AMD\VkCache", r"NVIDIA\DXCache", r"NVIDIA\GLCache", "D3DSCache"].map(|d| local.join(d)).to_vec(), 0),
        ),
        t(
            "Installateurs de pilotes extraits",
            "Copies laissées par l'installation des pilotes graphiques",
            "AMD et NVIDIA déballent leur installateur à la racine du disque et ne le retirent pas. Le pilote installé est ailleurs.",
            "Le pilote continue de marcher. Pour le réinstaller, il faudra le télécharger.",
            true, true, false,
            dirs(vec![drive.join("AMD"), drive.join("NVIDIA")], 2),
        ),
        t(
            "Rapports de plantage",
            "Photos de la mémoire prises lors d'un plantage",
            "Quand un programme ou Windows plante, il enregistre ce qu'il faisait. Ces fichiers servent à trouver la cause d'un écran bleu.",
            "Rien ne change, mais les anciens plantages ne pourront plus être analysés.",
            false, true, false,
            dirs(vec![local.join("CrashDumps"), win.join("Minidump"), win.join("MEMORY.DMP")], 0),
        ),
    ]
}

/// Taille et date de dernier changement d'une entrée, sans suivre les liens.
fn weigh(p: &Path) -> (u64, SystemTime) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return (0, SystemTime::now()) };
    let mut r = (if m.is_file() { m.len() } else { 0 }, m.modified().unwrap_or(SystemTime::now()));
    if m.is_dir() {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let (s, t) = weigh(&e.path());
                    r = (r.0 + s, r.1.max(t));
                }
            }
            Err(_) => r.1 = SystemTime::now(), // illisible : ne pas y toucher
        }
    }
    r
}

/// Entrées assez anciennes avec leur taille.
fn stale(paths: &[PathBuf], age: u64) -> Vec<(PathBuf, u64)> {
    let limit = SystemTime::now() - Duration::from_secs(age * 86400);
    let mut out = vec![];
    for p in paths {
        // Une variable d'environnement absente donnerait un chemin relatif ; un lien mènerait ailleurs.
        let Ok(m) = std::fs::symlink_metadata(p) else { continue };
        if !p.is_absolute() || p.parent().is_none() || m.is_symlink() {
            continue;
        }
        let entries = if m.is_dir() { std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect() } else { vec![p.clone()] };
        for e in entries {
            let (size, changed) = weigh(&e);
            if changed <= limit {
                out.push((e, size));
            }
        }
    }
    out
}

pub fn measure(t: &Target) -> u64 {
    parts(t).iter().map(|x| x.1).sum()
}

/// Taille à chaque endroit concerné.
pub fn parts(t: &Target) -> Vec<(String, u64)> {
    match &t.place {
        Place::Bin => {
            let mut q = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
            unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut q) };
            vec![("Tous les disques".into(), q.i64Size.max(0) as u64)]
        }
        Place::Dirs { paths, age } => paths.iter().map(|p| (p.display().to_string(), stale(std::slice::from_ref(p), *age).iter().map(|x| x.1).sum())).collect(),
    }
}

/// Supprime et renvoie les octets réellement libérés (un fichier en cours d'usage reste en place).
pub fn clean(t: &Target) -> u64 {
    if t.admin && !is_admin() {
        return 0;
    }
    let before = measure(t);
    match &t.place {
        Place::Bin => {
            unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) };
        }
        Place::Dirs { paths, age } => {
            for (p, _) in stale(paths, *age) {
                // remove_dir_all ne suit pas les liens et résiste à un échange de dossier en cours de route.
                let dir = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
                let _ = if dir { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
    }
    before.saturating_sub(measure(t))
}

#[test]
fn ne_supprime_que_l_ancien() {
    let d = std::env::temp_dir().join(format!("kiloctane-clean-{}", std::process::id()));
    std::fs::create_dir_all(d.join("vieux")).unwrap();
    std::fs::create_dir_all(d.join("actif")).unwrap();
    for f in ["vieux/a.tmp", "actif/a.tmp", "actif/b.tmp"] {
        std::fs::write(d.join(f), [0u8; 100]).unwrap();
    }
    let old = SystemTime::now() - Duration::from_secs(5 * 86400);
    let age = |p: &str| {
        use std::os::windows::fs::OpenOptionsExt;
        // 0x02000000 : nécessaire pour ouvrir un dossier
        let f = std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(d.join(p)).unwrap();
        f.set_modified(old).unwrap();
    };
    ["vieux/a.tmp", "vieux", "actif/a.tmp", "actif"].iter().for_each(|p| age(p));
    let t = Target { name: "", note: "", what: "", after: "", safe: true, admin: false, default: true, place: Place::Dirs { paths: vec![d.clone()], age: 2 } };
    assert_eq!(measure(&t), 100);
    assert_eq!(clean(&t), 100);
    assert!(!d.join("vieux").exists());
    assert!(d.join("actif/a.tmp").exists() && d.join("actif/b.tmp").exists());
    std::fs::remove_dir_all(&d).unwrap();
}
