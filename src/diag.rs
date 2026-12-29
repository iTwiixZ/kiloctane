//! `kiloctane --diag rapport.txt [lettres]` : tout ce que lit l'outil, en texte.
use crate::*;
use std::io::Write;

/// Écrit au fil de l'eau : le rapport reste lisible si une étape bloque.
pub fn report(o: &mut impl Write, letters: &str) {
    let begin = std::time::Instant::now();
    let _ = writeln!(o, "Kiloctane {} · administrateur : {}", env!("CARGO_PKG_VERSION"), win::is_admin());
    for d in disks::all() {
        let _ = writeln!(o, "\n{} [{}] {} {} · {:?} · {}", d.model, d.letters, d.kind, win::size(d.size), d.level, d.verdict);
        let _ = writeln!(o, "  vie {:?} temp {:?} heures {:?}", d.life, d.temp, d.hours);
        for (k, v) in d.details.iter().filter(|x| x.0 != "Numéro de série") {
            let _ = writeln!(o, "  {k} : {v}");
        }
    }
    let _ = writeln!(o, "[{:.1} s] {}", begin.elapsed().as_secs_f32(), "disques");
    let r = checkup::run();
    let _ = writeln!(o, "[{:.1} s] {}", begin.elapsed().as_secs_f32(), "bilan");
    let _ = writeln!(o);
    for p in &r.points {
        let _ = writeln!(o, "{:?} {} -> {}", p.level, p.title, p.advice);
    }
    for (k, v) in &r.machine {
        let _ = writeln!(o, "{k} : {v}");
    }
    for v in win::volumes().iter().filter(|v| letters.contains(v.letter)) {
        let _ = writeln!(o, "\n{}: disque à plateaux : {:?}", v.letter, win::open_device(&format!(r"\\.\{}:", v.letter), 0).and_then(|h| disks::rotates(&h)));
        let start = std::time::Instant::now();
        let p = scan::Progress::default();
        let Some(t) = scan::scan(v, &p) else { continue };
        let n = &t.nodes[0];
        let _ = writeln!(
            o,
            "\n{}: {:.1} s, repli : « {} », trouvé {} sur {} utilisés, {} fichiers, {} éléments gardés, {} dossiers refusés",
            v.letter,
            start.elapsed().as_secs_f32(),
            t.why,
            win::size(n.size),
            win::size(v.total - v.free),
            win::count(n.files as u64),
            win::count(t.nodes.len() as u64),
            t.denied
        );
        for &c in t.children(0).iter().take(8) {
            let _ = writeln!(o, "  {} {}", win::size(t.nodes[c as usize].size), t.name(c));
        }
    }
    let _ = writeln!(o, "[{:.1} s] {}", begin.elapsed().as_secs_f32(), "espace");
    let mut l = live::Live::new();
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut s = l.sample(true);
    s.apps.sort_by_key(|a| std::cmp::Reverse(a.mem));
    let _ = writeln!(o, "\nCPU {:.0} % · RAM {} / {} · GPU {:?} % {:?} °C · VRAM {}", s.cpu, win::size(s.mem_used), win::size(s.mem_total), s.gpu, s.gpu_temp, win::size(s.vram));
    for a in s.apps.iter().take(5) {
        let _ = writeln!(o, "  {} x{} {:.1} % {}", a.name, a.pids.len(), a.cpu, win::size(a.mem));
    }
    let _ = writeln!(o, "[{:.1} s] {}", begin.elapsed().as_secs_f32(), "charge");
    let _ = writeln!(o, "Démarrage : {} entrées, {} actives", startup::list().len(), startup::list().iter().filter(|e| e.enabled).count());
    for t in clean::targets() {
        let _ = writeln!(o, "Nettoyage : {} {}", t.name, win::size(clean::measure(&t)));
    let _ = writeln!(o, "[{:.1} s] {}", begin.elapsed().as_secs_f32(), t.name);
    }
    let _ = writeln!(o, "Box {:?} · Internet {:?} ms", net::gateway().map(net::ping), net::ping(net::INTERNET));
}
