//! Doublons parmi les fichiers personnels d'un disque déjà analysé.
//! Limité aux photos, vidéos, sons, archives et documents : la copie d'une DLL ou d'une
//! donnée de jeu est presque toujours voulue, la jeter casserait le programme.
use crate::scan::Tree;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::Hasher;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::Storage::FileSystem::*;

pub struct Candidate {
    pub id: u32,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// Faux pendant le premier tri, vrai pendant la lecture complète.
    pub reading: AtomicBool,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn part(&self) -> f32 {
        let p = (self.done.load(Relaxed) as f32 / self.total.load(Relaxed).max(1) as f32).min(1.0);
        if self.reading.load(Relaxed) { 0.3 + 0.69 * p } else { 0.3 * p }
    }
}

/// Fichiers personnels dont la taille existe au moins deux fois.
pub fn candidates(t: &Tree) -> Vec<Candidate> {
    let personal = |i: &u32| {
        let n = &t.nodes[*i as usize];
        !n.dir && n.size > 0 && !n.owned && (1..=4).contains(&n.kind)
    };
    let mut seen = HashMap::<u64, u32>::new();
    (0..t.nodes.len() as u32).filter(personal).for_each(|i| *seen.entry(t.nodes[i as usize].size).or_default() += 1);
    (0..t.nodes.len() as u32)
        .filter(personal)
        .filter(|&i| seen[&t.nodes[i as usize].size] > 1)
        .map(|id| Candidate { id, path: t.path(id), size: t.nodes[id as usize].size })
        .collect()
}

/// Ouvre un vrai fichier présent sur le disque. Lire un fichier OneDrive en ligne le téléchargerait.
fn open(p: &Path) -> Option<File> {
    const AWAY: u32 = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    (std::fs::symlink_metadata(p).ok()?.file_attributes() & AWAY == 0).then(|| File::open(p).ok())?
}

/// Deux noms du même fichier (lien physique) ne prennent la place qu'une fois.
fn identity(f: &File) -> Option<(u32, u64)> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    (unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } != 0).then_some((i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64))
}

const ENDS: u64 = 64 << 10;

/// Début et fin seulement : écarte presque tous les faux doublons sans tout lire.
fn ends(f: &mut File, size: u64) -> Option<u64> {
    let mut h = std::hash::DefaultHasher::new();
    let mut b = vec![0u8; ENDS.min(size) as usize];
    f.read_exact(&mut b).ok()?;
    h.write(&b);
    f.seek(SeekFrom::Start(size - b.len() as u64)).ok()?;
    f.read_exact(&mut b).ok()?;
    h.write(&b);
    Some(h.finish())
}

fn whole(f: &mut File, p: &Progress) -> Option<u64> {
    let mut h = std::hash::DefaultHasher::new();
    let mut b = vec![0u8; 1 << 20];
    f.seek(SeekFrom::Start(0)).ok()?;
    loop {
        if p.cancel.load(Relaxed) {
            return None;
        }
        match f.read(&mut b).ok()? {
            0 => return Some(h.finish()),
            n => {
                h.write(&b[..n]);
                p.done.fetch_add(n as u64, Relaxed);
            }
        }
    }
}

/// Groupes de fichiers identiques, les plus gros gains d'abord. `None` si annulé.
pub fn find(all: Vec<Candidate>, p: &Progress) -> Option<Vec<Vec<Candidate>>> {
    let mut near = HashMap::<(u64, u64), Vec<Candidate>>::new();
    let mut known = HashSet::new();
    p.total.store(all.len() as u64, Relaxed);
    for c in all {
        p.done.fetch_add(1, Relaxed);
        if p.cancel.load(Relaxed) {
            return None;
        }
        let Some(mut f) = open(&c.path) else { continue };
        if f.metadata().is_ok_and(|m| m.len() == c.size) && identity(&f).is_some_and(|i| known.insert(i)) && let Some(h) = ends(&mut f, c.size) {
            near.entry((c.size, h)).or_default().push(c);
        }
    }
    near.retain(|_, v| v.len() > 1);
    p.total.store(near.iter().map(|(k, v)| k.0 * v.len() as u64).sum(), Relaxed);
    p.done.store(0, Relaxed);
    p.reading.store(true, Relaxed);
    let mut same = HashMap::<(u64, u64), Vec<Candidate>>::new();
    for c in near.into_values().flatten() {
        if let Some(h) = open(&c.path).and_then(|mut f| whole(&mut f, p)) {
            same.entry((c.size, h)).or_default().push(c);
        }
        if p.cancel.load(Relaxed) {
            return None;
        }
    }
    let mut out: Vec<_> = same.into_values().filter(|v| v.len() > 1).collect();
    out.sort_by_key(|v| std::cmp::Reverse(v[0].size * (v.len() as u64 - 1)));
    out.iter_mut().for_each(|v| v.sort_by(|a, b| a.path.cmp(&b.path)));
    Some(out)
}

/// Compare octet par octet, juste avant de jeter une copie : c'est ce qui protège les données.
pub fn identical(a: &Path, b: &Path) -> bool {
    let (Some(mut f), Some(mut g)) = (open(a), open(b)) else { return false };
    let len = |f: &File| f.metadata().ok().map(|m| m.len());
    if len(&f).is_none() || len(&f) != len(&g) || identity(&f).is_none() || identity(&f) == identity(&g) {
        return false;
    }
    let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        match f.read(&mut x) {
            Ok(0) => return true,
            Ok(n) if g.read_exact(&mut y[..n]).is_ok() && x[..n] == y[..n] => {}
            _ => return false,
        }
    }
}

#[test]
fn trouve_les_vrais_doublons() {
    let d = std::env::temp_dir().join(format!("kiloctane-dup-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let mut data = vec![7u8; 2 << 20];
    for f in ["a.bin", "b.bin"] {
        std::fs::write(d.join(f), &data).unwrap();
    }
    data[1 << 20] = 8; // même début, même fin, milieu différent
    std::fs::write(d.join("c.bin"), &data).unwrap();
    std::fs::hard_link(d.join("a.bin"), d.join("lien.bin")).unwrap();
    let all = ["a.bin", "b.bin", "c.bin", "lien.bin"].iter().enumerate().map(|(i, f)| Candidate { id: i as u32, path: d.join(f), size: 2 << 20 }).collect();
    let g = find(all, &Progress::default()).unwrap();
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].iter().map(|c| c.id).collect::<Vec<_>>(), [0, 1]);
    assert!(identical(&d.join("a.bin"), &d.join("b.bin")));
    assert!(!identical(&d.join("a.bin"), &d.join("c.bin")));
    assert!(!identical(&d.join("a.bin"), &d.join("lien.bin")));
    assert!(!identical(&d.join("a.bin"), &d.join("a.bin")));
    std::fs::remove_dir_all(&d).unwrap();
}
