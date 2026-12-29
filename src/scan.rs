//! Analyse de l'espace disque.
//! En administrateur sur NTFS : lecture directe de la table des fichiers (MFT).
//! Sinon : parcours des dossiers sur plusieurs fils.
use crate::kind;
use crate::win::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Ioctl::*;

/// Les fichiers plus petits sont comptés dans leur dossier sans être listés :
/// c'est ce qui garde la mémoire basse sur des millions de fichiers.
pub const SMALL: u64 = 1 << 20;
const NONE: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: u32,
    name_off: u32,
    name_len: u16,
    pub dir: bool,
    /// Nature du fichier, ou nature dominante du dossier.
    pub kind: u8,
    /// Dans un dossier de Windows, d'un programme ou d'un jeu.
    pub owned: bool,
    pub size: u64,
    pub files: u32,
    /// Petits fichiers directement dans ce dossier.
    pub small: u64,
    pub small_n: u32,
    first: u32,
    len: u32,
}

#[derive(Default)]
pub struct Tree {
    root: String,
    pub nodes: Vec<Node>,
    names: String,
    children: Vec<u32>,
    pub denied: u64,
    /// Pourquoi la table n'a pas été lue directement ; vide si elle l'a été.
    pub why: &'static str,
}

#[derive(Default)]
pub struct Progress {
    /// Avancement sur `total`, en octets.
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub files: AtomicU64,
    pub cancel: AtomicBool,
}

impl Tree {
    fn new(root: &str) -> Self {
        let mut t = Tree { root: root.into(), ..Default::default() };
        t.push(NONE, root, true, 0);
        t
    }
    fn push(&mut self, parent: u32, name: &str, dir: bool, size: u64) -> u32 {
        self.nodes.push(Node {
            parent,
            name_off: self.names.len() as u32,
            name_len: name.len() as u16,
            dir,
            kind: kind::OTHER,
            owned: false,
            size,
            files: !dir as u32,
            small: 0,
            small_n: 0,
            first: 0,
            len: 0,
        });
        self.names.push_str(name);
        self.nodes.len() as u32 - 1
    }
    pub fn name(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }
    pub fn path(&self, i: u32) -> PathBuf {
        let mut parts = vec![];
        let mut cur = i;
        while cur != 0 {
            parts.push(self.name(cur));
            cur = self.nodes[cur as usize].parent;
        }
        let mut p = PathBuf::from(&self.root);
        p.extend(parts.iter().rev());
        p
    }
    /// Enfants du plus gros au plus petit.
    pub fn children(&self, i: u32) -> &[u32] {
        let n = &self.nodes[i as usize];
        &self.children[n.first as usize..(n.first + n.len) as usize]
    }
    pub fn biggest_files(&self, n: usize) -> Vec<u32> {
        let mut v: Vec<u32> = (0..self.nodes.len() as u32).filter(|&i| !self.nodes[i as usize].dir && self.nodes[i as usize].size > 0).collect();
        v.sort_unstable_by_key(|&i| std::cmp::Reverse(self.nodes[i as usize].size));
        v.truncate(n);
        v
    }

    /// Donne sa nature à chaque fichier, puis à chaque dossier celle qui y pèse le plus.
    fn sort_by_kind(&mut self) {
        let mut sums = vec![[0f32; 8]; self.nodes.len()];
        for i in 1..self.nodes.len() {
            let n = &self.nodes[i];
            let p = &self.nodes[n.parent as usize];
            let from = p.owned.then_some(p.kind);
            let mine = if n.dir { kind::of_dir(self.name(i as u32), n.parent == 0) } else { None };
            // Un jeu dans Program Files reste un jeu ; dans Windows, tout est au système.
            let given = if from.is_some_and(|k| k != kind::PROGRAM) { from } else { mine.or(from) };
            let kind = given.unwrap_or(if n.dir { kind::OTHER } else { kind::of_file(self.name(i as u32)) });
            (self.nodes[i].kind, self.nodes[i].owned) = (kind, given.is_some());
        }
        for i in (0..self.nodes.len()).rev() {
            let n = &self.nodes[i];
            if n.dir {
                sums[i][n.kind as usize] += n.small as f32;
                if !n.owned {
                    self.nodes[i].kind = (0..8).max_by(|&a, &b| sums[i][a].total_cmp(&sums[i][b])).unwrap() as u8;
                }
            } else {
                sums[i][n.kind as usize] = n.size as f32;
            }
            if i > 0 {
                let (p, mine) = (self.nodes[i].parent as usize, sums[i]);
                (0..8).for_each(|k| sums[p][k] += mine[k]);
            }
        }
    }

    /// Taille par nature dans un dossier.
    pub fn by_kind(&self, i: u32) -> [u64; 8] {
        let mut out = [0; 8];
        let mut todo = vec![i];
        while let Some(i) = todo.pop() {
            let n = &self.nodes[i as usize];
            if n.dir {
                out[if n.owned { n.kind } else { kind::OTHER } as usize] += n.small;
                todo.extend_from_slice(self.children(i));
            } else {
                out[n.kind as usize] += n.size;
            }
        }
        out
    }

    /// Retire un élément supprimé du disque et met à jour les dossiers au-dessus.
    pub fn remove(&mut self, i: u32) {
        let (size, files) = (self.nodes[i as usize].size, self.nodes[i as usize].files);
        let mut below = vec![i];
        while let Some(n) = below.pop() {
            below.extend_from_slice(self.children(n));
            self.nodes[n as usize].size = 0; // sort aussi de la liste des plus gros fichiers
        }
        let mut child = i;
        while child != 0 {
            let p = self.nodes[child as usize].parent;
            self.nodes[p as usize].size -= size;
            self.nodes[p as usize].files -= files;
            let (first, len) = (self.nodes[p as usize].first as usize, self.nodes[p as usize].len as usize);
            let (nodes, kids) = (&self.nodes, &mut self.children[first..first + len]);
            // L'élément retiré passe en dernier, puis sort de la liste.
            kids.sort_by_key(|&c| (c == i, std::cmp::Reverse(nodes[c as usize].size)));
            if child == i {
                self.nodes[p as usize].len -= 1;
            }
            child = p;
        }
    }

    /// Additionne les tailles vers la racine puis range les enfants.
    /// Un parent a toujours un indice plus petit que ses enfants.
    fn finish(mut self) -> Self {
        for n in &mut self.nodes {
            n.size += n.small;
            n.files += n.small_n;
        }
        for i in (1..self.nodes.len()).rev() {
            let (size, files, p) = (self.nodes[i].size, self.nodes[i].files, self.nodes[i].parent as usize);
            self.nodes[p].size += size;
            self.nodes[p].files += files;
            self.nodes[p].len += 1;
        }
        let mut at = 0;
        for n in &mut self.nodes {
            n.first = at;
            at += n.len;
            n.len = 0;
        }
        self.children = vec![0; at as usize];
        for i in 1..self.nodes.len() {
            let p = self.nodes[i].parent as usize;
            let slot = self.nodes[p].first + self.nodes[p].len;
            self.children[slot as usize] = i as u32;
            self.nodes[p].len += 1;
        }
        let Tree { nodes, children, .. } = &mut self;
        for n in nodes.iter().filter(|n| n.len > 1) {
            children[n.first as usize..(n.first + n.len) as usize].sort_unstable_by_key(|&c| std::cmp::Reverse(nodes[c as usize].size));
        }
        self.sort_by_kind();
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
        self
    }
}

pub fn scan(vol: &Volume, p: &Progress) -> Option<Tree> {
    let tree = if vol.fs == "NTFS" { scan_mft(vol.letter, p) } else { Err("pas en NTFS") };
    if p.cancel.load(Relaxed) {
        return None;
    }
    let why = match tree {
        Ok(t) => return Some(t),
        Err(e) => e,
    };
    p.files.store(0, Relaxed);
    p.done.store(0, Relaxed);
    p.total.store(vol.total - vol.free, Relaxed);
    walk(&format!("{}:\\", vol.letter), p).map(|t| Tree { why, ..t })
}

// ---------- Parcours classique ----------

struct Queue {
    todo: Vec<(u32, PathBuf)>,
    busy: usize,
}

// shortcut: un fichier à plusieurs noms (WinSxS) est compté à chaque nom et la compression NTFS est ignorée ; la lecture directe n'a pas ce défaut.
fn walk(root: &str, p: &Progress) -> Option<Tree> {
    use std::os::windows::fs::MetadataExt;
    let tree = Mutex::new(Tree::new(root));
    let queue = Mutex::new(Queue { todo: vec![(0, PathBuf::from(root))], busy: 0 });
    let wake = Condvar::new();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);

    let worker = || {
        loop {
            let (id, dir) = {
                let mut q = queue.lock().unwrap();
                loop {
                    if p.cancel.load(Relaxed) {
                        wake.notify_all();
                        return;
                    }
                    if let Some(x) = q.todo.pop() {
                        q.busy += 1;
                        break x;
                    }
                    if q.busy == 0 {
                        wake.notify_all();
                        return;
                    }
                    q = wake.wait(q).unwrap();
                }
            };
            let (mut dirs, mut files, mut small, mut small_n, mut denied) = (vec![], vec![], 0u64, 0u32, 0u64);
            let mut bytes = 0;
            match std::fs::read_dir(&dir) {
                Err(_) => denied += 1,
                Ok(rd) => {
                    for e in rd.flatten() {
                        // Sous Windows ces métadonnées viennent du listage : aucun accès disque de plus.
                        let Ok(m) = e.metadata() else { continue };
                        let a = m.file_attributes();
                        if m.is_symlink() {
                            continue; // lien ou jonction : le contenu est compté à sa vraie place
                        }
                        let name = e.file_name().to_string_lossy().into_owned();
                        if m.is_dir() {
                            dirs.push(name);
                            continue;
                        }
                        // Fichier resté dans le cloud (OneDrive…) : il ne prend pas de place ici.
                        let s = if a & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE) != 0 { 0 } else { m.file_size() };
                        bytes += s;
                        if s < SMALL {
                            small += s;
                            small_n += 1;
                        } else {
                            files.push((name, s));
                        }
                    }
                }
            }
            p.files.fetch_add(files.len() as u64 + small_n as u64, Relaxed);
            p.done.fetch_add(bytes, Relaxed);
            let ids: Vec<u32> = {
                let mut t = tree.lock().unwrap();
                t.denied += denied;
                let n = &mut t.nodes[id as usize];
                n.small = small;
                n.small_n = small_n;
                for (name, s) in &files {
                    t.push(id, name, false, *s);
                }
                dirs.iter().map(|d| t.push(id, d, true, 0)).collect()
            };
            let mut q = queue.lock().unwrap();
            q.todo.extend(ids.into_iter().zip(dirs.iter().map(|d| dir.join(d))));
            q.busy -= 1;
            wake.notify_all();
        }
    };
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(worker);
        }
    });
    if p.cancel.load(Relaxed) {
        return None;
    }
    Some(tree.into_inner().unwrap().finish())
}

// ---------- Lecture de la MFT ----------

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Record {
    /// Enregistrement principal si celui-ci n'est qu'une extension, sinon 0.
    pub(crate) base: u64,
    pub(crate) dir: bool,
    /// (dossier parent, nom)
    pub(crate) name: Option<(u32, String)>,
    /// Place réellement occupée sur le disque.
    pub(crate) alloc: u64,
}

const ATTR_LIST: u32 = 0x20;
const ATTR_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;

/// Remet en place la fin de chaque secteur, remplacée par un numéro de contrôle.
fn fixup(r: &mut [u8]) -> bool {
    if r.len() < 48 || &r[..4] != b"FILE" {
        return false;
    }
    let (off, n) = (u16_at(r, 4) as usize, u16_at(r, 6) as usize);
    if n < 2 || off + n * 2 > r.len() || (n - 1) * 512 > r.len() {
        return false;
    }
    let check = [r[off], r[off + 1]];
    for i in 1..n {
        let end = i * 512 - 2;
        if r[end..end + 2] != check {
            return false; // écriture en cours ou enregistrement abîmé
        }
        r[end] = r[off + i * 2];
        r[end + 1] = r[off + i * 2 + 1];
    }
    true
}

/// (type, octets de l'attribut)
fn attributes(r: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut at = u16_at(r, 20) as usize;
    std::iter::from_fn(move || {
        let kind = u32_at(r, at);
        let len = u32_at(r, at + 4) as usize;
        if kind == 0 || kind == u32::MAX || len < 24 {
            return None;
        }
        let a = r.get(at..at.checked_add(len)?)?;
        at += len;
        Some((kind, a))
    })
}

fn resident(a: &[u8]) -> Option<&[u8]> {
    if a[8] != 0 {
        return None;
    }
    let off = u16_at(a, 20) as usize;
    a.get(off..off + u32_at(a, 16) as usize)
}

fn parse_record(r: &mut [u8]) -> Option<Record> {
    if !fixup(r) {
        return None;
    }
    read_record(r)
}

/// Enregistrement déjà remis en état.
fn read_record(r: &[u8]) -> Option<Record> {
    let flags = u16_at(r, 22);
    if flags & 1 == 0 {
        return None; // supprimé
    }
    let mut rec = Record { base: u64_at(r, 32) & 0xFFFF_FFFF_FFFF, dir: flags & 2 != 0, ..Default::default() };
    for (kind, a) in attributes(r) {
        match kind {
            ATTR_NAME if rec.name.is_none() => {
                let Some(v) = resident(a) else { continue };
                if v.len() < 66 || v[65] == 2 {
                    continue; // nom court DOS
                }
                let Some(raw) = v.get(66..66 + v[64] as usize * 2) else { continue };
                let w: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                rec.name = Some(((u64_at(v, 0) & 0xFFFF_FFFF_FFFF) as u32, String::from_utf16_lossy(&w)));
            }
            // Un flux découpé en morceaux ne porte sa taille que dans le premier.
            ATTR_DATA if a[8] != 0 && u64_at(a, 16) == 0 => {
                let compressed = u16_at(a, 12) & 0x8001 != 0 && a.len() >= 72;
                rec.alloc += u64_at(a, if compressed { 64 } else { 40 });
            }
            _ => {}
        }
    }
    Some(rec)
}

/// Morceaux (premier cluster, nombre) d'un attribut non résident.
fn runs(a: &[u8]) -> Vec<(u64, u64)> {
    let mut out = vec![];
    let mut at = u16_at(a, 32) as usize;
    let mut lcn = 0i64;
    while let Some(&h) = a.get(at) {
        let (l, o) = ((h & 15) as usize, (h >> 4) as usize);
        if h == 0 || l == 0 || l > 8 || o > 8 || at + 1 + l + o > a.len() {
            break;
        }
        let read = |from: usize, n: usize| (0..n).fold(0u64, |v, i| v | (a[from + i] as u64) << (8 * i));
        let len = read(at + 1, l);
        if o > 0 {
            let shift = 64 - 8 * o as u32;
            lcn = lcn.wrapping_add((read(at + 1 + l, o) << shift) as i64 >> shift);
            out.push((lcn as u64, len));
        }
        at += 1 + l + o;
    }
    out
}

fn read_at(h: &Handle, offset: u64, buf: &mut [u8]) -> bool {
    let mut n = 0u32;
    unsafe {
        SetFilePointerEx(h.0, offset as i64, std::ptr::null_mut(), FILE_BEGIN) != 0
            && ReadFile(h.0, buf.as_mut_ptr(), buf.len() as u32, &mut n, std::ptr::null_mut()) != 0
            && n as usize == buf.len()
    }
}

/// Emplacement de la MFT sur le disque.
fn mft_runs(h: &Handle, cluster: u64, rec_size: usize, start: u64, valid: u64) -> Result<Vec<(u64, u64)>, &'static str> {
    let mut first = vec![0u8; cluster as usize];
    if !read_at(h, start * cluster, &mut first) || !fixup(&mut first[..rec_size]) {
        return Err("début de table illisible");
    }
    // Morceaux de la MFT, indexés par leur position logique (une MFT très fragmentée
    // en range une partie dans des enregistrements d'extension).
    let mut parts: Vec<(u64, Vec<(u64, u64)>)> = vec![];
    let mut extensions = vec![];
    for (kind, a) in attributes(&first[..rec_size]) {
        if kind == ATTR_DATA && a[8] != 0 {
            parts.push((u64_at(a, 16), runs(a)));
        } else if kind == ATTR_LIST {
            let list = match resident(a) {
                Some(v) => v.to_vec(),
                None => {
                    let mut v = vec![];
                    for (lcn, len) in runs(a) {
                        let mut b = vec![0u8; (len.min(1024) * cluster) as usize];
                        if !read_at(h, lcn * cluster, &mut b) {
                            return Err("liste des morceaux illisible");
                        }
                        v.extend(b);
                    }
                    v.truncate(u64_at(a, 48) as usize);
                    v
                }
            };
            let mut at = 0;
            while at + 26 <= list.len() {
                let id = u64_at(&list, at + 16) & 0xFFFF_FFFF_FFFF;
                if u32_at(&list, at) == ATTR_DATA && id != 0 && !extensions.contains(&id) {
                    extensions.push(id);
                }
                at += (u16_at(&list, at + 4) as usize).max(26);
            }
        }
    }
    for id in extensions {
        let mut out = vec![0u8; rec_size + 16];
        ioctl(h, FSCTL_GET_NTFS_FILE_RECORD, &id.to_le_bytes(), &mut out).ok_or("extension de table refusée")?;
        if u64_at(&out, 0) & 0xFFFF_FFFF_FFFF != id {
            return Err("extension de table absente");
        }
        // Windows rend l'enregistrement déjà corrigé (12 octets d'en-tête).
        for (kind, a) in attributes(&out[12..12 + rec_size]) {
            if kind == ATTR_DATA && a[8] != 0 {
                parts.push((u64_at(a, 16), runs(a)));
            }
        }
    }
    parts.sort_by_key(|x| x.0);
    let runs: Vec<(u64, u64)> = parts.into_iter().flat_map(|x| x.1).collect();
    if runs.iter().map(|r| r.1).sum::<u64>() * cluster < valid {
        return Err("table incomplète");
    }
    Ok(runs)
}

/// Lit la MFT d'un volume NTFS enregistrement par enregistrement, dans l'ordre des numéros.
/// `f(numéro, enregistrement)` ; faux pour arrêter (trop de noms). Échoue si la lecture
/// directe n'est pas possible : l'appelant passe alors au parcours classique.
/// Partagée par l'analyse de l'espace et la recherche de fichiers.
pub(crate) fn mft(letter: char, p: &Progress, mut f: impl FnMut(usize, Option<Record>) -> bool) -> Result<usize, &'static str> {
    let h = open_device(&format!(r"\\.\{letter}:"), GENERIC_READ).ok_or("volume non ouvert")?;
    let mut info = [0u8; std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>()];
    ioctl(&h, FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut info).ok_or("pas de données NTFS")?;
    let cluster = u32_at(&info, 44) as u64;
    let rec_size = u32_at(&info, 48) as usize;
    let valid = u64_at(&info, 56);
    let start = u64_at(&info, 64);
    if rec_size < 1024 || cluster < rec_size as u64 {
        return Err("taille de cluster non gérée");
    }

    // Certains pilotes interdisent la lecture brute d'un volume. Windows rend alors les
    // enregistrements un par un : bien plus court que le parcours sur un disque dur
    // (27 s contre 211 mesurées), plus long sur un SSD (13 s contre 2).
    let runs = if read_at(&h, start * cluster, &mut vec![0u8; cluster as usize]) {
        Some(mft_runs(&h, cluster, rec_size, start, valid)?)
    } else if crate::disks::rotates(&h) == Some(true) {
        None
    } else {
        return Err("lecture brute bloquée par un pilote");
    };

    let total = (valid / rec_size as u64) as usize;
    if total >= NONE as usize {
        return Err("trop de fichiers");
    }
    p.total.store(valid, Relaxed);
    p.done.store(0, Relaxed);
    if let Some(runs) = runs {
        let mut buf = vec![0u8; (4 << 20) / cluster as usize * cluster as usize];
        let mut id = 0usize;
        'read: for (lcn, len) in runs {
            let (mut off, end) = (lcn * cluster, (lcn + len) * cluster);
            while off < end {
                if p.cancel.load(Relaxed) {
                    return Err("annulé");
                }
                let n = buf.len().min((end - off) as usize);
                if !read_at(&h, off, &mut buf[..n]) {
                    return Err("lecture interrompue");
                }
                for r in buf[..n].chunks_exact_mut(rec_size) {
                    if id >= total {
                        break 'read;
                    }
                    if !f(id, parse_record(r)) {
                        return Err("trop de noms");
                    }
                    id += 1;
                }
                off += n as u64;
                p.done.fetch_add(n as u64, Relaxed);
            }
        }
    } else {
        let mut out = vec![0u8; rec_size + 16];
        for id in 0..total {
            if id % 1024 == 0 {
                if p.cancel.load(Relaxed) {
                    return Err("annulé");
                }
                p.done.store((id * rec_size) as u64, Relaxed);
            }
            ioctl(&h, FSCTL_GET_NTFS_FILE_RECORD, &(id as u64).to_le_bytes(), &mut out).ok_or("enregistrement refusé")?;
            // Pour un numéro libre, Windows rend le précédent occupé : déjà compté.
            if u64_at(&out, 0) & 0xFFFF_FFFF_FFFF == id as u64 && !f(id, read_record(&out[12..12 + rec_size])) {
                return Err("trop de noms");
            }
        }
    }
    Ok(total)
}

/// Échoue dès qu'un doute existe : l'appelant passe alors au parcours classique.
fn scan_mft(letter: char, p: &Progress) -> Result<Tree, &'static str> {
    // Dimensionne les tableaux sur le nombre d'enregistrements annoncé par le volume.
    let total = {
        let h = open_device(&format!(r"\\.\{letter}:"), GENERIC_READ).ok_or("volume non ouvert")?;
        let mut info = [0u8; std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>()];
        ioctl(&h, FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut info).ok_or("pas de données NTFS")?;
        let rec_size = u32_at(&info, 48) as usize;
        if rec_size < 1024 {
            return Err("taille d'enregistrement non gérée");
        }
        (u64_at(&info, 56) / rec_size as u64) as usize
    };
    if total >= NONE as usize {
        return Err("trop de fichiers");
    }
    let mut parent = vec![NONE; total];
    let mut alloc = vec![0u64; total];
    let mut dir = vec![false; total];
    let mut name = vec![(0u32, 0u16); total];
    let mut names = String::new();
    mft(letter, p, |id, rec| {
        // 8 = $BadClus, dont la taille affichée est celle du disque entier.
        let Some(rec) = rec.filter(|_| id != 8) else { return true };
        let to = if rec.base == 0 { id } else { rec.base as usize };
        if to >= total {
            return true;
        }
        alloc[to] += rec.alloc;
        if rec.base == 0 {
            dir[to] = rec.dir;
            p.files.fetch_add(!rec.dir as u64, Relaxed);
        }
        if let (NONE, Some((par, s))) = (parent[to], rec.name) {
            if names.len() + s.len() >= NONE as usize {
                return false;
            }
            parent[to] = par;
            name[to] = (names.len() as u32, s.len() as u16);
            names.push_str(&s);
        }
        true
    })?;

    const ROOT: u32 = 5;
    if total <= ROOT as usize || !dir[ROOT as usize] {
        return Err("racine absente");
    }
    // Petits fichiers versés dans leur dossier ; les autres chaînés par parent.
    let mut small = std::collections::HashMap::<u32, (u64, u32)>::new();
    let mut head = vec![NONE; total];
    let mut next = vec![NONE; total];
    for i in 0..total {
        let par = parent[i];
        if i as u32 == ROOT || par as usize >= total || !dir[par as usize] {
            continue;
        }
        if !dir[i] && alloc[i] < SMALL {
            let s = small.entry(par).or_default();
            s.0 += alloc[i];
            s.1 += 1;
        } else {
            next[i] = head[par as usize];
            head[par as usize] = i as u32;
        }
    }
    // Parcours depuis la racine : parents avant enfants, orphelins écartés.
    let mut t = Tree::new(&format!("{letter}:\\"));
    let mut queue = std::collections::VecDeque::from([(ROOT, 0u32)]);
    while let Some((rec, node)) = queue.pop_front() {
        if let Some(&(s, n)) = small.get(&rec) {
            t.nodes[node as usize].small = s;
            t.nodes[node as usize].small_n = n;
        }
        let mut c = head[rec as usize];
        while c != NONE {
            let i = c as usize;
            let (o, l) = name[i];
            let new = t.push(node, &names[o as usize..o as usize + l as usize], dir[i], if dir[i] { 0 } else { alloc[i] });
            if dir[i] {
                queue.push_back((c, new));
            }
            c = next[i];
        }
    }
    Ok(t.finish())
}

// ---------- Carte ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Carte « squarified » : une case par taille, les plus carrées possible.
/// `sizes` doit être trié du plus grand au plus petit.
pub fn treemap(sizes: &[u64], area: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    let mut out = Vec::with_capacity(sizes.len());
    if total <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
        return out;
    }
    let k = area.w as f64 * area.h as f64 / total;
    let v: Vec<f64> = sizes.iter().map(|&s| s as f64 * k).collect();
    let (mut x, mut y, mut w, mut h) = (area.x as f64, area.y as f64, area.w as f64, area.h as f64);
    let mut i = 0;
    while i < v.len() && v[i] > 0.0 {
        let side = w.min(h).max(1e-6);
        let worst = |sum: f64, max: f64, min: f64| (side * side * max / (sum * sum)).max(sum * sum / (side * side * min));
        let (mut sum, mut j) = (v[i], i + 1);
        while j < v.len() && v[j] > 0.0 && worst(sum + v[j], v[i], v[j]) <= worst(sum, v[i], v[j - 1]) {
            sum += v[j];
            j += 1;
        }
        let thick = sum / side;
        let mut at = 0.0;
        for a in &v[i..j] {
            let l = a / thick;
            out.push(if w >= h {
                Rect { x: x as f32, y: (y + at) as f32, w: thick as f32, h: l as f32 }
            } else {
                Rect { x: (x + at) as f32, y: y as f32, w: l as f32, h: thick as f32 }
            });
            at += l;
        }
        if w >= h {
            x += thick;
            w = (w - thick).max(0.0);
        } else {
            y += thick;
            h = (h - thick).max(0.0);
        }
        i = j;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parcours_compte_et_trie() {
        let d = std::env::temp_dir().join(format!("kiloctane-test-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/gros.bin"), vec![1u8; 3 << 20]).unwrap();
        std::fs::write(d.join("a/petit.txt"), b"12345").unwrap();
        std::fs::write(d.join("moyen.bin"), vec![1u8; 2 << 20]).unwrap();
        let mut t = walk(d.to_str().unwrap(), &Progress::default()).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(t.nodes[0].size, (5 << 20) + 5);
        assert_eq!(t.nodes[0].files, 3);
        let kids: Vec<&str> = t.children(0).iter().map(|&c| t.name(c)).collect();
        assert_eq!(kids, ["a", "moyen.bin"]);
        let a = t.children(0)[0];
        assert_eq!((t.nodes[a as usize].small, t.nodes[a as usize].small_n), (5, 1));
        let big = t.biggest_files(1)[0];
        assert_eq!(t.path(big), d.join("a").join("b").join("gros.bin"));
        assert_eq!(t.by_kind(0).iter().sum::<u64>(), t.nodes[0].size);
        t.remove(big);
        assert_eq!(t.by_kind(0).iter().sum::<u64>(), t.nodes[0].size);
        assert_eq!((t.nodes[0].size, t.nodes[0].files), ((2 << 20) + 5, 2));
        // « a » ne pèse plus que 5 octets : il passe derrière.
        assert_eq!(t.name(t.children(0)[0]), "moyen.bin");
        t.remove(a);
        assert_eq!(t.children(0).len(), 1);
        assert_eq!((t.nodes[0].size, t.biggest_files(9).len()), (2 << 20, 1));
    }

    fn put(r: &mut [u8], at: usize, b: &[u8]) {
        r[at..at + b.len()].copy_from_slice(b);
    }

    /// Enregistrement MFT fabriqué : nom « été.bin », données de 8 Mo hors table.
    fn sample() -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &48u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 20, &56u16.to_le_bytes());
        put(&mut r, 22, &1u16.to_le_bytes());
        let name: Vec<u8> = "été.bin".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        put(&mut r, 56, &ATTR_NAME.to_le_bytes());
        put(&mut r, 60, &112u32.to_le_bytes());
        put(&mut r, 72, &(66 + name.len() as u32).to_le_bytes());
        put(&mut r, 76, &24u16.to_le_bytes());
        put(&mut r, 80, &(42u64 | 7 << 48).to_le_bytes());
        r[80 + 64] = 7;
        r[80 + 65] = 1;
        put(&mut r, 80 + 66, &name);
        put(&mut r, 168, &ATTR_DATA.to_le_bytes());
        put(&mut r, 172, &72u32.to_le_bytes());
        r[176] = 1;
        put(&mut r, 168 + 32, &64u16.to_le_bytes());
        put(&mut r, 168 + 40, &(8u64 << 20).to_le_bytes());
        put(&mut r, 168 + 64, &[0x21, 0x10, 0x00, 0x01, 0x11, 0x08, 0xF0, 0]);
        put(&mut r, 240, &u32::MAX.to_le_bytes());
        // fins de secteur protégées
        put(&mut r, 48, &[0xAA, 0xBB, 1, 2, 3, 4]);
        put(&mut r, 510, &[0xAA, 0xBB]);
        put(&mut r, 1022, &[0xAA, 0xBB]);
        r
    }

    #[test]
    fn enregistrement_mft() {
        let mut r = sample();
        let rec = parse_record(&mut r).unwrap();
        assert_eq!(rec, Record { base: 0, dir: false, name: Some((42, "été.bin".into())), alloc: 8 << 20 });
        assert_eq!(&r[510..512], &[1, 2]);
        let (_, data) = attributes(&r).find(|a| a.0 == ATTR_DATA).unwrap();
        assert_eq!(runs(data), [(256, 16), (240, 8)]); // second décalage négatif
        let mut torn = sample();
        torn[510] = 0;
        assert!(parse_record(&mut torn).is_none());
    }

    #[test]
    fn mft_abimee_ne_plante_pas() {
        let good = sample();
        for at in 0..256 {
            for v in [0u8, 1, 0x7F, 0xFF] {
                let mut r = good.clone();
                r[at] = v;
                parse_record(&mut r);
                attributes(&r).for_each(|(_, a)| drop(runs(a)));
            }
        }
    }

    #[test]
    fn carte_remplit_la_zone() {
        let area = Rect { x: 0.0, y: 0.0, w: 600.0, h: 400.0 };
        let r = treemap(&[60, 60, 40, 30, 20, 20, 10], area);
        assert_eq!(r.len(), 7);
        let sum: f32 = r.iter().map(|r| r.w * r.h).sum();
        assert!((sum - 240000.0).abs() < 10.0);
        assert!(r.iter().all(|r| r.x >= -0.1 && r.y >= -0.1 && r.x + r.w <= 600.1 && r.y + r.h <= 400.1));
        assert!(treemap(&[0, 0], area).is_empty());
    }
}
