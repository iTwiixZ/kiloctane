//! Recherche instantanée de fichiers : un index des noms en mémoire seulement, jamais écrit sur disque.
use crate::scan;
use crate::win::*;
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

const NONE: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Default)]
pub struct Results {
    pub hits: Vec<Found>,
    pub total: usize,
}

struct Entry {
    parent: u32,
    name_off: u32,
    norm_off: u32,
    name_len: u16,
    norm_len: u16,
    dir: bool,
}

/// Noms d'un volume ; l'entrée 0 est sa racine.
#[derive(Default)]
struct Part {
    entries: Vec<Entry>,
    /// Nom replié (minuscules, sans accents) de chaque entrée, puis nom exact s'il est différent.
    text: String,
    denied: u64,
}

/// Un index par volume : chacun sert dès qu'il est lu.
#[derive(Clone, Default)]
pub struct Index(Vec<Arc<Part>>);

/// Minuscules et sans accents (français et quelques lettres voisines).
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let r = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => "a",
            'ç' => "c",
            'è' | 'é' | 'ê' | 'ë' => "e",
            'ì' | 'í' | 'î' | 'ï' => "i",
            'ñ' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
            'ù' | 'ú' | 'û' | 'ü' => "u",
            'ý' | 'ÿ' => "y",
            'œ' => "oe",
            'æ' => "ae",
            _ => {
                out.push(c);
                continue;
            }
        };
        out.push_str(r);
    }
    out
}

impl Part {
    fn new(root: &str) -> Self {
        let mut p = Part::default();
        p.add(NONE, root, true);
        p
    }

    // shortcut: 4 Go de noms par volume au plus ; au-delà les noms suivants sont ignorés.
    fn add(&mut self, parent: u32, name: &str, dir: bool) -> Option<u32> {
        let norm = fold(name);
        if self.text.len() + norm.len() + name.len() >= NONE as usize {
            return None;
        }
        let norm_off = self.text.len() as u32;
        self.text.push_str(&norm);
        let name_off = if norm == name { norm_off } else { self.text.len() as u32 };
        if norm != name {
            self.text.push_str(name);
        }
        self.entries.push(Entry { parent, name_off, norm_off, name_len: name.len() as u16, norm_len: norm.len() as u16, dir });
        Some(self.entries.len() as u32 - 1)
    }

    fn name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        &self.text[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }

    fn norm_name(&self, i: u32) -> &str {
        let e = &self.entries[i as usize];
        &self.text[e.norm_off as usize..e.norm_off as usize + e.norm_len as usize]
    }

    /// Chemin complet, dans l'ordre des ancêtres.
    fn path(&self, i: u32) -> PathBuf {
        let mut parts: Vec<&str> = vec![];
        let mut j = i;
        loop {
            let e = &self.entries[j as usize];
            if e.parent == NONE {
                let mut s = self.name(j).to_string();
                for p in parts.iter().rev() {
                    s.push_str(p);
                    s.push('\\');
                }
                s.pop();
                return PathBuf::from(s);
            }
            parts.push(self.name(j));
            j = e.parent;
        }
    }

    /// Chemin complet replié (minuscules, sans accents), pour les mots qui contiennent `\`.
    fn norm_path(&self, i: u32) -> String {
        let mut parts: Vec<&str> = vec![];
        let mut j = i;
        loop {
            let e = &self.entries[j as usize];
            if e.parent == NONE {
                let mut s = self.norm_name(j).to_string();
                for p in parts.iter().rev() {
                    s.push_str(p);
                    s.push('\\');
                }
                s.pop();
                return s;
            }
            parts.push(self.norm_name(j));
            j = e.parent;
        }
    }

    /// Les `max` meilleurs de `range`, et combien conviennent. None si annulé.
    fn search(&self, range: std::ops::Range<u32>, q: &Query, max: usize, cancel: &AtomicBool) -> Option<(Vec<Key>, usize)> {
        // Le plus mauvais en tête, pour l'écarter dès qu'un meilleur arrive.
        let mut heap = BinaryHeap::new();
        let mut total = 0;
        for i in range {
            if i & 0x3FFF == 0 && cancel.load(Relaxed) {
                return None;
            }
            let name = self.norm_name(i);
            if i == 0 || !q.plain.iter().all(|w| name.contains(w)) || !q.exts.iter().all(|e| name.len() > e.len() && name.ends_with(e.as_str())) {
                continue;
            }
            if !q.paths.is_empty() {
                let p = self.norm_path(i);
                if !q.paths.iter().all(|w| p.contains(w)) {
                    continue;
                }
            }
            total += 1;
            let key = (q.rank(name), name.len(), i);
            if heap.len() < max {
                heap.push(key);
            } else if heap.peek().is_some_and(|worst| key < *worst) {
                heap.pop();
                heap.push(key);
            }
        }
        Some((heap.into_vec(), total))
    }
}

/// (rang, longueur du nom, numéro)
type Key = (u8, usize, u32);

struct Query<'a> {
    whole: &'a str,
    plain: Vec<&'a str>,
    paths: Vec<&'a str>,
    exts: Vec<String>,
}

impl<'a> Query<'a> {
    /// `whole` : requête déjà repliée.
    fn new(whole: &'a str) -> Self {
        let mut q = Query { whole, plain: vec![], paths: vec![], exts: vec![] };
        for w in whole.split_whitespace() {
            match w.strip_prefix("*.").or_else(|| w.strip_prefix('.')) {
                Some(e) if !e.is_empty() => q.exts.push(format!(".{e}")),
                _ if w.contains('\\') => q.paths.push(w),
                _ => q.plain.push(w),
            }
        }
        q
    }

    /// 0 nom exact, 1 début du nom, 2 début d'un mot, 3 le reste.
    fn rank(&self, name: &str) -> u8 {
        let word = self.plain.first().copied().unwrap_or(self.whole);
        if name == self.whole {
            0
        } else if name.starts_with(self.whole) {
            1
        } else if name.match_indices(word).any(|(at, _)| !name[..at].chars().next_back().is_some_and(char::is_alphanumeric)) {
            2
        } else {
            3
        }
    }
}

impl Index {
    /// Nombre de fichiers et dossiers, sans les racines des volumes.
    pub fn count(&self) -> usize {
        self.0.iter().map(|p| p.entries.len() - 1).sum()
    }

    /// Dossiers qui n'ont pas pu être lus.
    pub fn denied(&self) -> u64 {
        self.0.iter().map(|p| p.denied).sum()
    }

    /// Cherche `query` ; None si annulé. Tailles et dates ne sont lues que pour les résultats rendus.
    pub fn find(&self, query: &str, max: usize, cancel: &AtomicBool) -> Option<Results> {
        let whole = fold(query.trim());
        if whole.is_empty() || max == 0 {
            return Some(Results::default());
        }
        let q = Query::new(&whole);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        let found: Vec<_> = std::thread::scope(|s| {
            let mut jobs = vec![];
            for (n, part) in self.0.iter().enumerate() {
                let len = part.entries.len();
                for t in 0..threads {
                    let (q, range) = (&q, (len * t / threads) as u32..(len * (t + 1) / threads) as u32);
                    jobs.push((n, s.spawn(move || part.search(range, q, max, cancel))));
                }
            }
            jobs.into_iter().map(|(n, j)| j.join().ok().flatten().map(|r| (n, r))).collect::<Option<_>>()
        })?;
        let total = found.iter().map(|(_, r)| r.1).sum();
        let mut keys: Vec<(Key, usize)> = found.into_iter().flat_map(|(n, r)| r.0.into_iter().map(move |k| (k, n))).collect();
        keys.sort_unstable();
        keys.truncate(max);
        let mut hits = vec![];
        for ((_, _, i), n) in keys {
            // Une frappe de plus rend ces lectures inutiles.
            if cancel.load(Relaxed) {
                return None;
            }
            let (part, path) = (&self.0[n], self.0[n].path(i));
            // Disparu depuis la lecture des noms. Sans suivre les liens : l'élément lui-même.
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            let dir = part.entries[i as usize].dir;
            hits.push(Found { name: part.name(i).into(), dir, size: if dir { 0 } else { m.len() }, modified: m.modified().ok(), path });
        }
        Some(Results { hits, total })
    }
}

/// Lit les noms de tous les vrais disques, chacun de son côté ; les lecteurs en ligne sont ignorés.
/// `ready` reçoit l'index dès qu'un disque de plus est lu. None si annulé.
pub fn build(vols: &[Volume], p: &scan::Progress, ready: impl Fn(Index) + Sync) -> Option<Index> {
    let done = Mutex::new(Index::default());
    std::thread::scope(|s| {
        for v in vols.iter().filter(|v| crate::disks::physical(v.letter)) {
            let (done, ready) = (&done, &ready);
            s.spawn(move || {
                let Some(part) = read(v, p) else { return };
                let mut all = done.lock().unwrap();
                all.0.push(Arc::new(part));
                ready(all.clone());
            });
        }
    });
    if p.cancel.load(Relaxed) { None } else { Some(done.into_inner().unwrap()) }
}

/// En administrateur sur NTFS : la table des fichiers. Sinon, ou si elle échoue : les dossiers.
fn read(v: &Volume, p: &scan::Progress) -> Option<Part> {
    let root = format!("{}:\\", v.letter);
    if v.fs == "NTFS" {
        let mut part = Part::new(&root);
        if read_mft(v.letter, &mut part, p).is_ok() {
            part.entries.shrink_to_fit();
            part.text.shrink_to_fit();
            return Some(part);
        }
    }
    walk(&root, p)
}

/// Ajoute les noms de la table des fichiers d'un volume NTFS.
fn read_mft(letter: char, idx: &mut Part, p: &scan::Progress) -> Result<(), &'static str> {
    let mut parent: Vec<u32> = vec![];
    let mut dir: Vec<bool> = vec![];
    let mut name_at: Vec<(u32, u16)> = vec![];
    let mut names = String::new();
    scan::mft(letter, p, |id, rec| {
        // 8 = $BadClus, sans intérêt ici.
        let Some(rec) = rec.filter(|_| id != 8) else { return true };
        // Le nom d'un fichier très morcelé peut être rangé dans un enregistrement d'extension.
        let to = if rec.base == 0 { id } else { rec.base as usize };
        if to >= NONE as usize {
            return false;
        }
        if to >= parent.len() {
            parent.resize(to + 1, NONE);
            dir.resize(to + 1, false);
            name_at.resize(to + 1, (0, 0));
        }
        if rec.base == 0 {
            dir[to] = rec.dir;
        }
        // shortcut: un fichier à plusieurs noms (WinSxS) n'apparaît que sous le premier ; les lire tous si cela manque.
        if let (NONE, Some((par, s))) = (parent[to], rec.name) {
            if names.len() + s.len() >= NONE as usize {
                return false;
            }
            name_at[to] = (names.len() as u32, s.len() as u16);
            names.push_str(&s);
            parent[to] = par;
            p.files.fetch_add(1, Relaxed);
        }
        true
    })?;
    const ROOT: usize = 5;
    if parent.len() <= ROOT || !dir[ROOT] {
        return Err("racine absente");
    }
    // Enfants chaînés par parent, puis parcours depuis la racine (orphelins écartés).
    let mut head = vec![NONE; parent.len()];
    let mut next = vec![NONE; parent.len()];
    for i in 0..parent.len() {
        let par = parent[i];
        if i == ROOT || par == NONE || par as usize >= parent.len() || !dir[par as usize] {
            continue;
        }
        next[i] = head[par as usize];
        head[par as usize] = i as u32;
    }
    let mut local = vec![NONE; parent.len()];
    local[ROOT] = 0;
    let mut queue = std::collections::VecDeque::from([ROOT as u32]);
    while let Some(rec) = queue.pop_front() {
        let lp = local[rec as usize];
        let mut c = head[rec as usize];
        while c != NONE {
            let i = c as usize;
            let (o, l) = name_at[i];
            let global = idx.add(lp, &names[o as usize..o as usize + l as usize], dir[i]).ok_or("trop de noms")?;
            local[i] = global;
            if dir[i] {
                queue.push_back(c);
            }
            c = next[i];
        }
    }
    Ok(())
}

struct Queue {
    todo: Vec<(u32, PathBuf)>,
    busy: usize,
}

/// Parcours des dossiers sur plusieurs fils. Liens et jonctions ne sont pas suivis.
fn walk(root: &str, p: &scan::Progress) -> Option<Part> {
    let part = Mutex::new(Part::new(root));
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
            let list = std::fs::read_dir(&dir).map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let t = e.file_type().ok().filter(|t| !t.is_symlink())?;
                        Some((e.file_name().to_string_lossy().into_owned(), t.is_dir()))
                    })
                    .collect::<Vec<_>>()
            });
            let mut kids = vec![];
            {
                // Un seul verrou par dossier : par fichier, les fils passeraient leur temps à s'attendre.
                let mut part = part.lock().unwrap();
                match list {
                    Err(_) => part.denied += 1,
                    Ok(list) => {
                        p.files.fetch_add(list.len() as u64, Relaxed);
                        for (name, is_dir) in list {
                            if let (Some(new), true) = (part.add(id, &name, is_dir), is_dir) {
                                kids.push((new, dir.join(name)));
                            }
                        }
                    }
                }
            }
            let mut q = queue.lock().unwrap();
            q.todo.extend(kids);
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
    let mut part = part.into_inner().unwrap();
    part.entries.shrink_to_fit();
    part.text.shrink_to_fit();
    Some(part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiloctane-recherche-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn index_dir(d: &Path) -> Index {
        Index(vec![Arc::new(walk(&format!("{}\\", d.display()), &scan::Progress::default()).unwrap())])
    }

    fn names(r: &Results) -> Vec<&str> {
        r.hits.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn trouve_accents_majuscules_et_extensions() {
        let d = temp_dir("accents");
        let photos = d.join("Photos");
        std::fs::create_dir_all(&photos).unwrap();
        for f in ["Rapport Été.TXT", "rapport ete.pdf", "autre.txt", "lire moi.md"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        std::fs::write(photos.join("Été_2026.JPG"), b"x").unwrap();
        let idx = index_dir(&d);
        assert_eq!(idx.count(), 6, "4 fichiers à la racine + 1 dossier + 1 fichier dedans");
        let c = AtomicBool::new(false);

        // Accents et majuscules ignorés ; tous les mots dans n'importe quel ordre.
        let r = idx.find("ETE", 50, &c).unwrap();
        assert_eq!(r.total, 3);
        let r = idx.find("rapport txt", 50, &c).unwrap();
        assert_eq!(names(&r), ["Rapport Été.TXT"]);
        // Extension exacte, avec ou sans étoile.
        let r = idx.find(".txt", 50, &c).unwrap();
        assert_eq!(names(&r), ["autre.txt", "Rapport Été.TXT"]);
        let r = idx.find("*.pdf", 50, &c).unwrap();
        assert_eq!(names(&r), ["rapport ete.pdf"]);
        // Un dossier aussi.
        let r = idx.find("photo", 50, &c).unwrap();
        assert!(r.hits.iter().any(|f| f.name == "Photos" && f.dir && f.size == 0));
        // Un mot avec \ se cherche dans le chemin.
        let r = idx.find("photos\\ete", 50, &c).unwrap();
        assert_eq!(names(&r), ["Été_2026.JPG"]);
        // Requête vide : rien.
        assert_eq!(idx.find("   ", 50, &c).unwrap().total, 0);
        // Taille et date lues pour les résultats rendus.
        let r = idx.find("lire", 50, &c).unwrap();
        assert_eq!(r.hits[0].size, 1);
        assert!(r.hits[0].modified.is_some());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn ordre_des_resultats() {
        let d = temp_dir("ordre");
        for f in ["xrapport.txt", "mon rapport.txt", "rapport ete.pdf", "rapport.txt", "rapport"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let idx = index_dir(&d);
        let c = AtomicBool::new(false);
        let r = idx.find("rapport", 50, &c).unwrap();
        // Nom exact, nom qui commence par la requête (le plus court d'abord), début de mot, le reste.
        assert_eq!(names(&r), ["rapport", "rapport.txt", "rapport ete.pdf", "mon rapport.txt", "xrapport.txt"]);
        // Limite du nombre rendu, total complet.
        let r = idx.find("rapport", 2, &c).unwrap();
        assert_eq!((r.hits.len(), r.total), (2, 5));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn disparu_et_annulation() {
        let d = temp_dir("disparu");
        std::fs::write(d.join("fantome.txt"), b"x").unwrap();
        std::fs::write(d.join("reste.txt"), b"x").unwrap();
        let idx = index_dir(&d);
        std::fs::remove_file(d.join("fantome.txt")).unwrap();
        let c = AtomicBool::new(false);
        let r = idx.find("txt", 50, &c).unwrap();
        assert_eq!(names(&r), ["reste.txt"]);
        assert_eq!(r.total, 2, "le total compte l'index, pas les disparus");
        // Annulation.
        c.store(true, Relaxed);
        assert!(idx.find("txt", 50, &c).is_none());
        // Annulation pendant la construction.
        let p = scan::Progress::default();
        p.cancel.store(true, Relaxed);
        assert!(build(&[], &p, |_| ()).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Mesure réelle sur les disques de la machine, seulement si KILO_MESURE est défini.
    #[test]
    fn mesure_disques_si_demandee() {
        if std::env::var_os("KILO_MESURE").is_none() {
            return;
        }
        use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mem = || unsafe {
            let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
            (m.WorkingSetSize, m.PeakWorkingSetSize)
        };
        let vols: Vec<Volume> = volumes();
        println!("volumes: {:?}", vols.iter().map(|v| format!("{}: {} {}", v.letter, v.fs, size(v.total))).collect::<Vec<_>>());
        let p = scan::Progress::default();
        let c = AtomicBool::new(false);
        let (ws0, peak0) = mem();
        let t = std::time::Instant::now();
        let idx = build(&vols, &p, |i| println!("prêt : {} noms après {:?}", i.count(), t.elapsed())).expect("index construit");
        let duree = t.elapsed();
        let (ws1, peak1) = mem();
        println!(
            "index: {} noms, {} dossiers refusés, construit en {:?}, mémoire active {} → {} (delta {}), pic {} (delta pic {})",
            idx.count(),
            idx.denied(),
            duree,
            size(ws0 as u64),
            size(ws1 as u64),
            size(ws1.saturating_sub(ws0) as u64),
            size(peak1 as u64),
            size(peak1.saturating_sub(peak0) as u64)
        );
        for q in ["e", "a", "rapport", "zorglub", "*.jpg", "windows\\system32"] {
            let t = std::time::Instant::now();
            let r = idx.find(q, 200, &c).expect("non annulé");
            println!("recherche {q:?}: {} ms, {} résultats affichés sur {}", t.elapsed().as_millis(), r.hits.len(), r.total);
        }
        // Lecture des dates : différence entre rendre 1 résultat et en rendre 1000.
        let t1 = std::time::Instant::now();
        let r1 = idx.find("e", 1, &c).unwrap();
        let d1 = t1.elapsed();
        let t2 = std::time::Instant::now();
        let r2 = idx.find("e", 1000, &c).unwrap();
        let d2 = t2.elapsed();
        println!("dates: {} résultat {:?}, {} résultats {:?}", r1.hits.len(), d1, r2.hits.len(), d2);
    }
}
