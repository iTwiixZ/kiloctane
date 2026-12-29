//! Repère les mineurs de cryptomonnaie qui tournent, par faisceau d'indices.
//! Ce n'est pas un antivirus : un mineur arrêté ou caché par un rootkit n'est pas vu.
use crate::disks::Level;
use crate::live::Live;
use crate::win::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_ALL};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug, Default)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    pub path: String,
    command: String,
    /// Plus faible charge vue pendant l'observation, en % du PC entier.
    cpu: f32,
    gpu: f32,
    window: bool,
    pool: bool,
}

#[derive(Clone, Debug)]
pub struct Suspect {
    pub level: Level,
    pub process: Process,
    pub reasons: Vec<String>,
}

const KNOWN: &[&str] = &[
    "xmrig", "xmr-stak", "xmrminer", "nbminer", "t-rex", "trex", "lolminer", "phoenixminer", "teamredminer", "ethminer", "cpuminer", "minerd", "ccminer", "cgminer",
    "bfgminer", "nanominer", "srbminer", "srbminer-multi", "wildrig", "wildrig-multi", "bzminer", "rigel", "onezerominer", "gminer", "claymore", "nicehashminer",
    "nicehashquickminer", "excavator", "kryptex", "minergate", "cudominer", "honeyminer", "sgminer", "z-enemy", "miniz",
];
/// Programmes de Windows dont un mineur emprunte volontiers le nom.
const IMITATED: &[&str] = &["svchost.exe", "csrss.exe", "lsass.exe", "services.exe", "winlogon.exe", "wininit.exe", "smss.exe", "dwm.exe", "sihost.exe", "taskhostw.exe", "runtimebroker.exe", "spoolsv.exe"];
const POOL_PORTS: &[u16] = &[3333, 3334, 4444, 5555, 7777, 9999, 10128, 14433, 14444, 20128, 45560, 45700];

fn judge(p: &Process, windows: &str) -> Option<(Level, Vec<String>)> {
    let (name, path, windows) = (p.name.to_lowercase(), p.path.to_lowercase(), windows.to_lowercase());
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    let mut sure = vec![];
    let mut maybe = vec![];
    if KNOWN.contains(&stem) || stem.starts_with("xmrig") {
        sure.push("Nom d'un logiciel de minage connu".to_string());
    }
    let command = p.command.to_lowercase();
    if command.split([' ', '"', '=', '\'']).any(|a| a.starts_with("stratum+") || a.starts_with("stratum2+") || a == "--donate-level" || a == "--randomx-mode") {
        sure.push("Lancé avec des réglages de minage (adresse de pool)".into());
    }
    let in_system = ["system32\\", "syswow64\\", "winsxs\\"].iter().any(|d| path.starts_with(&format!("{windows}\\{d}")));
    if IMITATED.contains(&name.as_str()) && !path.is_empty() && !in_system {
        sure.push("Porte le nom d'un programme Windows mais n'est pas dans le dossier de Windows".into());
    }
    let busy = p.cpu >= 25.0 || p.gpu >= 40.0;
    if p.pool && (p.cpu >= 5.0 || p.gpu >= 5.0) {
        maybe.push("Connecté à un port courant des pools de minage".to_string());
    }
    let usual = in_system || path.contains(":\\program files\\") || path.contains(":\\program files (x86)\\") || path.contains("\\steamapps\\");
    if busy && !p.window && !usual && !path.is_empty() {
        maybe.push(format!("Charge le PC en continu sans fenêtre (processeur {:.0} %, carte graphique {:.0} %)", p.cpu, p.gpu));
    }
    if !sure.is_empty() {
        sure.extend(maybe);
        return Some((Level::Bad, sure));
    }
    (!maybe.is_empty()).then_some((Level::Warn, maybe))
}

/// Observe le PC une dizaine de secondes. Renvoie les suspects, le nombre de programmes
/// examinés et ceux que Windows n'a pas laissé lire.
pub fn search() -> (Vec<Suspect>, usize, usize) {
    let mut live = Live::new();
    let mut load: HashMap<String, (f32, f32)> = HashMap::new();
    let mut pids = HashMap::new();
    for turn in 0..5 {
        std::thread::sleep(Duration::from_secs(2));
        let s = live.sample(true);
        let mut now = HashMap::new();
        pids.clear();
        for a in &s.apps {
            let gpu = a.pids.iter().filter_map(|p| s.gpu_by_pid.get(p)).sum::<f32>().min(100.0);
            now.insert(a.name.clone(), (a.cpu, gpu));
            pids.extend(a.pids.iter().map(|&p| (p, a.name.clone())));
        }
        // Un mineur charge sans relâche : ne garder que le minimum observé.
        if turn == 0 {
            load = now;
        } else {
            load.retain(|n, l| now.get(n).inspect(|v| *l = (l.0.min(v.0), l.1.min(v.1))).is_some());
        }
    }
    let windows = std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into());
    let (visible, pools) = (visible_windows(), pool_clients());
    let shown: HashSet<&String> = pids.iter().filter(|(p, _)| visible.contains(p)).map(|x| x.1).collect();
    let mut hidden = 0;
    let me = std::process::id();
    let mut out: Vec<Suspect> = pids
        .iter()
        .filter(|(p, n)| **p != me && !n.is_empty())
        .filter_map(|(&pid, name)| {
            let (path, command) = details(pid);
            hidden += path.is_empty() as usize;
            let (cpu, gpu) = load.get(name).copied().unwrap_or_default();
            let p = Process { pid, name: name.clone(), path, command, cpu, gpu, window: shown.contains(name), pool: pools.contains(&pid) };
            judge(&p, &windows).map(|(level, reasons)| Suspect { level, process: p, reasons })
        })
        .collect();
    out.sort_by(|a, b| b.level.cmp(&a.level).then_with(|| a.process.path.cmp(&b.process.path)));
    // Plusieurs processus du même fichier pour les mêmes raisons : une ligne suffit.
    out.dedup_by(|a, b| a.process.path == b.process.path && !a.process.path.is_empty() && a.reasons == b.reasons);
    (out, pids.len(), hidden)
}

fn details(pid: u32) -> (String, String) {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return Default::default();
        }
        let h = Handle(h);
        let mut b = Buf::new(16 + 65536);
        let mut n = 0;
        let len = b.bytes().len() as u32;
        let command = if NtQueryInformationProcess(h.0, ProcessCommandLineInformation, b.bytes_mut().as_mut_ptr().cast(), len, &mut n) == 0 {
            // UNICODE_STRING suivie de son texte
            let b = b.bytes();
            let from = u64_at(b, 8).wrapping_sub(b.as_ptr() as u64) as usize;
            b.get(from..from.saturating_add(u16_at(b, 0) as usize))
                .map_or(String::new(), |t| String::from_utf16_lossy(&t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()))
        } else {
            String::new()
        };
        (process_path(&h), command)
    }
}

fn visible_windows() -> HashSet<u32> {
    unsafe extern "system" fn each(w: HWND, out: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(w) != 0 {
                let mut pid = 0;
                GetWindowThreadProcessId(w, &mut pid);
                (*(out as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut out = HashSet::new();
    unsafe { EnumWindows(Some(each), (&raw mut out) as LPARAM) };
    out
}

/// Processus reliés à un port de pool. shortcut: IPv4 seulement, ajouter la table IPv6 si des pools en IPv6 apparaissent.
fn pool_clients() -> HashSet<u32> {
    let mut len = 0u32;
    unsafe {
        GetExtendedTcpTable(std::ptr::null_mut(), &mut len, 0, 2, TCP_TABLE_OWNER_PID_ALL, 0);
        let mut b = Buf::new(len as usize + 4096);
        len = b.bytes().len() as u32;
        if GetExtendedTcpTable(b.bytes_mut().as_mut_ptr().cast(), &mut len, 0, 2, TCP_TABLE_OWNER_PID_ALL, 0) != 0 {
            return HashSet::new();
        }
        let b = b.bytes();
        // Nombre de lignes, puis : état, adresse et port locaux, adresse et port distants, processus
        (0..u32_at(b, 0) as usize)
            .map(|i| &b[4 + i * 24..])
            .filter(|r| {
                let ip = std::net::Ipv4Addr::from(u32_at(r, 12).to_ne_bytes());
                u32_at(r, 0) == 5 && !ip.is_loopback() && !ip.is_private() && POOL_PORTS.contains(&u16::from_be(u32_at(r, 16) as u16))
            })
            .map(|r| u32_at(r, 20))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str, path: &str) -> Process {
        Process { name: name.into(), path: path.into(), ..Default::default() }
    }
    fn level(p: &Process) -> Option<Level> {
        judge(p, r"C:\Windows").map(|x| x.0)
    }

    #[test]
    fn indices_de_minage() {
        assert_eq!(level(&p("XMRig.exe", r"D:\x\xmrig.exe")), Some(Level::Bad));
        assert_eq!(level(&p("svchost.exe", r"C:\Users\a\AppData\svchost.exe")), Some(Level::Bad));
        assert_eq!(level(&p("svchost.exe", r"C:\WINDOWS\System32\svchost.exe")), None);
        assert_eq!(level(&p("svchost.exe", "")), None); // illisible : ne pas accuser
        let mut a = p("update.exe", r"C:\Users\a\AppData\Local\Temp\update.exe");
        assert_eq!(level(&a), None);
        a.command = r#""update.exe" -o stratum+tcp://pool.example:3333 -u x"#.into();
        assert_eq!(level(&a), Some(Level::Bad));
        a.command = "notes sur stratum".into();
        a.cpu = 60.0;
        assert_eq!(level(&a), Some(Level::Warn));
        a.window = true;
        assert_eq!(level(&a), None);
        a.pool = true;
        assert_eq!(level(&a), Some(Level::Warn));
        let mut game = p("jeu.exe", r"D:\Steam\steamapps\common\jeu.exe");
        game.gpu = 98.0;
        assert_eq!(level(&game), None);
    }
}
