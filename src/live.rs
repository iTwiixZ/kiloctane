//! Charge en direct : processeur, mémoire, carte graphique, disques, réseau, programmes.
use crate::measures::Reading;
use crate::win::*;
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Wdk::Graphics::Direct3D::*;
use windows_sys::Wdk::System::SystemInformation::*;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Performance::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;

#[derive(Clone, Debug)]
pub struct App {
    pub name: String,
    pub cpu: f32,
    pub mem: u64,
    pub pids: Vec<u32>,
    /// Faux pour les processus dont l'arrêt ferait tomber Windows.
    pub can_stop: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub cpu_temp: Option<f32>,
    /// Fréquence moyenne du processeur en GHz.
    pub ghz: Option<f32>,
    /// Réseau, en Mb/s : reçu, envoyé.
    pub net: (f32, f32),
    pub vram: u64,
    pub apps: Vec<App>,
    /// Calcul et 3D par processus, en %.
    pub gpu_by_pid: HashMap<u32, f32>,
    /// Mesures détaillées de la page « Ressources » (et historique).
    pub more: Vec<Reading>,
}

pub struct Live {
    cpu: (u64, u64),
    times: HashMap<u32, u64>,
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    vram: PDH_HCOUNTER,
    speed: PDH_HCOUNTER,
    received: PDH_HCOUNTER,
    sent: PDH_HCOUNTER,
    cores: PDH_HCOUNTER,
    disk_time: PDH_HCOUNTER,
    disk_read: PDH_HCOUNTER,
    disk_write: PDH_HCOUNTER,
    /// Températures des SSD, relues au plus toutes les 30 s.
    disks_at: Option<Instant>,
    disk_temps: Vec<Reading>,
    /// Fréquence de base en MHz.
    base: f32,
}

const PROTECTED: &[&str] = &[
    "system", "registry", "memory compression", "secure system", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "lsaiso.exe",
    "svchost.exe", "dwm.exe", "explorer.exe", "fontdrvhost.exe", "sihost.exe", "ctfmon.exe", "audiodg.exe", "msmpeng.exe", "wudfhost.exe", "dllhost.exe", "conhost.exe",
    "runtimebroker.exe", "taskhostw.exe", "spoolsv.exe", "vmmem", "vmmemwsl",
];

fn protected(name: &str) -> bool {
    let n = name.to_lowercase();
    PROTECTED.contains(&n.as_str()) || std::env::current_exe().is_ok_and(|e| e.file_name().is_some_and(|f| f.to_string_lossy().to_lowercase() == n))
}

impl Live {
    pub fn new() -> Self {
        let mut l = Live {
            cpu: (0, 0),
            times: HashMap::new(),
            query: null_mut(),
            engines: null_mut(),
            vram: null_mut(),
            speed: null_mut(),
            received: null_mut(),
            sent: null_mut(),
            cores: null_mut(),
            disk_time: null_mut(),
            disk_read: null_mut(),
            disk_write: null_mut(),
            disks_at: None,
            disk_temps: vec![],
            base: 0.0,
        };
        l.base = reg_dword(windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "~MHz").unwrap_or(0) as f32;
        unsafe {
            if PdhOpenQueryW(null(), 0, &mut l.query) == 0 {
                PdhAddEnglishCounterW(l.query, wide(r"\GPU Engine(*)\Utilization Percentage").as_ptr(), 0, &mut l.engines);
                PdhAddEnglishCounterW(l.query, wide(r"\GPU Adapter Memory(*)\Dedicated Usage").as_ptr(), 0, &mut l.vram);
                for (path, c) in [
                    (r"\Processor Information(_Total)\% Processor Performance", &mut l.speed),
                    (r"\Network Interface(*)\Bytes Received/sec", &mut l.received),
                    (r"\Network Interface(*)\Bytes Sent/sec", &mut l.sent),
                    (r"\Processor(*)\% Processor Time", &mut l.cores),
                    (r"\PhysicalDisk(_Total)\% Disk Time", &mut l.disk_time),
                    (r"\PhysicalDisk(_Total)\Disk Read Bytes/sec", &mut l.disk_read),
                    (r"\PhysicalDisk(_Total)\Disk Write Bytes/sec", &mut l.disk_write),
                ] {
                    PdhAddEnglishCounterW(l.query, wide(path).as_ptr(), 0, c);
                }
                PdhCollectQueryData(l.query);
            }
        }
        l.sample(true); // point de départ des différences
        l
    }

    /// Le détail par programme coûte le plus : le widget s'en passe.
    pub fn sample(&mut self, apps: bool) -> Sample {
        let mut s = Sample::default();
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        // Le temps « kernel » comprend le temps d'inactivité.
        let (total, idle) = (t(kernel) + t(user), t(idle));
        let span = total.saturating_sub(self.cpu.0).max(1);
        s.cpu = 100.0 * (1.0 - idle.saturating_sub(self.cpu.1) as f32 / span as f32).clamp(0.0, 1.0);
        self.cpu = (total, idle);

        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut m) };
        (s.mem_total, s.mem_used) = (m.ullTotalPhys, m.ullTotalPhys - m.ullAvailPhys);

        if apps {
            s.apps = self.apps(span);
        }
        unsafe { PdhCollectQueryData(self.query) };
        let engines = counters(self.engines);
        let vrams = counters(self.vram);
        for (name, v) in &engines {
            // « pid_1234_luid_…_engtype_3D » (le nom revient en minuscules selon Windows).
            let low = name.to_ascii_lowercase();
            let work = ["engtype_3d", "engtype_compute", "engtype_cuda"].iter().any(|e| low.contains(e));
            if let (true, Some(pid)) = (work, name.split('_').nth(1).and_then(|p| p.parse().ok())) {
                *s.gpu_by_pid.entry(pid).or_default() += *v as f32;
            }
        }
        // Une seule carte, choisie par son LUID : charge, mémoire, température et le reste viennent d'elle.
        s.gpu_temp = None;
        let gpu = gpu_card(&engines, &vrams, &mut s);
        s.cpu_temp = crate::sensors::cpu_temp();
        // La fréquence réelle est donnée en % de la fréquence de base.
        s.ghz = counters(self.speed).first().map(|x| x.1 as f32 / 100.0 * self.base / 1000.0).filter(|&g| g > 0.1);
        // Un VPN compte le même trafic une deuxième fois : garder la carte la plus active.
        let rate = |c| counters(c).iter().map(|x| x.1).fold(0.0, f64::max) as f32 * 8.0 / 1e6;
        s.net = (rate(self.received), rate(self.sent));
        s.more = self.readings(&s, gpu);
        s
    }

    /// Toutes les mesures détaillées, dans un ordre stable.
    fn readings(&mut self, s: &Sample, gpu: Option<GpuReadings>) -> Vec<Reading> {
        let mut v: Vec<Reading> = vec![];
        // Processeur
        v.push(Reading { key: "cpu.charge".into(), group: "Processeur", name: "Charge".into(), unit: "%", value: s.cpu });
        if let Some(t) = s.cpu_temp {
            v.push(Reading { key: "cpu.temp".into(), group: "Processeur", name: "Température".into(), unit: "°C", value: t });
        }
        if let Some(g) = s.ghz {
            v.push(Reading { key: "cpu.freq".into(), group: "Processeur", name: "Fréquence".into(), unit: "GHz", value: g });
        }
        let mut cores: Vec<(u32, f32)> = counters(self.cores)
            .into_iter()
            .filter_map(|(name, val)| {
                let n: u32 = name.parse().ok()?;
                (val.is_finite() && val >= 0.0).then_some((n, (val as f32).clamp(0.0, 100.0)))
            })
            .collect();
        cores.sort_by_key(|c| c.0);
        for (n, val) in cores {
            v.push(Reading { key: format!("cpu.core.{n}"), group: "Processeur", name: format!("Cœur {}", n + 1), unit: "%", value: val });
        }
        // Mémoire
        if s.mem_total > 0 {
            let gib = 1024.0 * 1024.0 * 1024.0;
            v.push(Reading { key: "mem.used".into(), group: "Mémoire", name: "Utilisée".into(), unit: "Go", value: (s.mem_used as f64 / gib) as f32 });
            v.push(Reading { key: "mem.percent".into(), group: "Mémoire", name: "Charge".into(), unit: "%", value: (100.0 * s.mem_used as f64 / s.mem_total as f64) as f32 });
        }
        // Carte graphique
        if let Some(g) = gpu {
            if let Some(x) = g.load {
                v.push(Reading { key: "gpu.charge".into(), group: "Carte graphique", name: "Charge".into(), unit: "%", value: x });
            }
            if let Some(x) = g.temp {
                v.push(Reading { key: "gpu.temp".into(), group: "Carte graphique", name: "Température".into(), unit: "°C", value: x });
            }
            if let Some(x) = g.freq {
                v.push(Reading { key: "gpu.freq".into(), group: "Carte graphique", name: "Fréquence".into(), unit: "MHz", value: x });
            }
            if let Some(x) = g.vram {
                v.push(Reading { key: "gpu.vram".into(), group: "Carte graphique", name: "Mémoire vidéo".into(), unit: "Go", value: (x as f64 / (1024.0 * 1024.0 * 1024.0)) as f32 });
            }
            if let Some(x) = g.fan {
                v.push(Reading { key: "gpu.fan".into(), group: "Carte graphique", name: "Ventilateur".into(), unit: "tr/min", value: x });
            }
            if let Some(x) = g.power {
                v.push(Reading { key: "gpu.power".into(), group: "Carte graphique", name: "Puissance".into(), unit: "%", value: x });
            }
        }
        // Disques : activité et débits (PDH), température des SSD seulement (relue au plus toutes les 30 s)
        let one = |c| counters(c).into_iter().next().map(|x| x.1);
        if let Some(x) = one(self.disk_time).filter(|x| x.is_finite() && *x >= 0.0) {
            v.push(Reading { key: "disk.activity".into(), group: "Disques", name: "Activité".into(), unit: "%", value: x as f32 });
        }
        if let Some(x) = one(self.disk_read).filter(|x| x.is_finite() && *x >= 0.0) {
            v.push(Reading { key: "disk.read".into(), group: "Disques", name: "Lecture".into(), unit: "Mo/s", value: (x / 1e6) as f32 });
        }
        if let Some(x) = one(self.disk_write).filter(|x| x.is_finite() && *x >= 0.0) {
            v.push(Reading { key: "disk.write".into(), group: "Disques", name: "Écriture".into(), unit: "Mo/s", value: (x / 1e6) as f32 });
        }
        if self.disks_at.is_none_or(|t| t.elapsed().as_secs() >= 30) {
            self.disks_at = Some(Instant::now());
            self.disk_temps = crate::disks::ssd_temps()
                .into_iter()
                .map(|(n, name, t)| Reading { key: format!("disk.temp.{n}"), group: "Disques", name: name, unit: "°C", value: t })
                .collect();
        }
        v.extend(self.disk_temps.iter().cloned());
        // Réseau
        v.push(Reading { key: "net.down".into(), group: "Réseau", name: "Reçu".into(), unit: "Mb/s", value: s.net.0 });
        v.push(Reading { key: "net.up".into(), group: "Réseau", name: "Envoyé".into(), unit: "Mb/s", value: s.net.1 });
        v
    }

    /// Un seul appel système donne tous les processus, sans en ouvrir aucun.
    fn apps(&mut self, span: u64) -> Vec<App> {
        let mut buf = Buf::new(1 << 20);
        let mut need = 0u32;
        while unsafe { NtQuerySystemInformation(SystemProcessInformation, buf.bytes_mut().as_mut_ptr().cast(), buf.bytes().len() as u32, &mut need) } != 0 {
            if need as usize <= buf.bytes().len() || need > 256 << 20 {
                return vec![];
            }
            buf = Buf::new(need as usize + (64 << 10));
        }
        let b = buf.bytes();
        let base = b.as_ptr() as u64;
        let mut times = HashMap::new();
        let mut apps = HashMap::<String, App>::new();
        let mut at = 0;
        loop {
            let e = &b[at..];
            let pid = u64_at(e, 80) as u32;
            let (len, ptr) = (u16_at(e, 56) as usize, u64_at(e, 64));
            if pid != 0 {
                let from = ptr.wrapping_sub(base) as usize;
                let name = b.get(from..from.saturating_add(len)).map_or(String::new(), |n| {
                    String::from_utf16_lossy(&n.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
                });
                let time = u64_at(e, 40) + u64_at(e, 48);
                let used = self.times.get(&pid).map_or(0, |old| time.saturating_sub(*old));
                times.insert(pid, time);
                let a = apps.entry(name.clone()).or_insert_with(|| App { can_stop: !name.is_empty() && !protected(&name), name, cpu: 0.0, mem: 0, pids: vec![] });
                a.cpu += 100.0 * used as f32 / span as f32;
                a.mem += u64_at(e, 8); // mémoire privée, comme le Gestionnaire des tâches
                a.pids.push(pid);
            }
            match u32_at(e, 0) {
                0 => break,
                n => at += n as usize,
            }
        }
        self.times = times;
        apps.into_values().collect()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn counters(c: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let (mut len, mut n) = (0u32, 0u32);
    unsafe {
        PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut len, &mut n, null_mut());
        if len == 0 {
            return vec![];
        }
        let mut b = Buf::new(len as usize);
        let items = b.bytes_mut().as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut len, &mut n, items) != 0 {
            return vec![];
        }
        std::slice::from_raw_parts(items, n as usize)
            .iter()
            .filter(|i| i.FmtValue.CStatus <= 1)
            .map(|i| {
                let l = (0..).take_while(|&k| *i.szName.add(k) != 0).count();
                (String::from_utf16_lossy(std::slice::from_raw_parts(i.szName, l)), i.FmtValue.Anonymous.doubleValue)
            })
            .collect()
    }
}

/// Mesures d'une carte graphique, toutes prises sur la même carte (même LUID).
#[derive(Clone, Copy, Default)]
struct GpuReadings {
    load: Option<f32>,
    temp: Option<f32>,
    freq: Option<f32>,
    vram: Option<u64>,
    fan: Option<f32>,
    power: Option<f32>,
}

/// « …_luid_0x00000000_0x0001ACAD… » → « luid_0x00000000_0x0001acad ».
fn luid_key(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('_').collect();
    let i = parts.iter().position(|p| p.eq_ignore_ascii_case("luid"))?;
    (parts.len() >= i + 3).then(|| format!("{}_{}_{}", parts[i].to_ascii_lowercase(), parts[i + 1].to_ascii_lowercase(), parts[i + 2].to_ascii_lowercase()))
}

fn query_adapter<T: Default>(h: u32, kind: i32) -> Option<T> {
    let mut v = T::default();
    let mut q = D3DKMT_QUERYADAPTERINFO { hAdapter: h, Type: kind, pPrivateDriverData: (&raw mut v).cast(), PrivateDriverDataSize: size_of::<T>() as u32 };
    (unsafe { D3DKMTQueryAdapterInfo(&mut q) } == 0).then_some(v)
}

/// Choisit la carte qui a le plus de mémoire dédiée et prend toutes ses mesures sur elle.
/// Ne garde que des valeurs plausibles : une valeur absente ou absurde n'est pas affichée.
fn gpu_card(engines: &[(String, f64)], vrams: &[(String, f64)], s: &mut Sample) -> Option<GpuReadings> {
    let mut loads: HashMap<String, f64> = HashMap::new();
    for (name, v) in engines {
        let low = name.to_ascii_lowercase();
        if low.ends_with("engtype_3d") {
            if let Some(k) = luid_key(&low) {
                *loads.entry(k).or_default() += *v;
            }
        }
    }
    let mut mem: HashMap<String, u64> = HashMap::new();
    for (name, v) in vrams {
        if let Some(k) = luid_key(name) {
            *mem.entry(k).or_default() += *v as u64;
        }
    }
    let mut list = [D3DKMT_ADAPTERINFO::default(); 16];
    let mut e = D3DKMT_ENUMADAPTERS2 { NumAdapters: 16, pAdapters: list.as_mut_ptr() };
    if unsafe { D3DKMTEnumAdapters2(&mut e) } != 0 {
        return None;
    }
    let mut best: Option<(GpuReadings, u64)> = None;
    for a in &list[..e.NumAdapters as usize] {
        let key = format!("luid_0x{:08x}_0x{:08x}", a.AdapterLuid.HighPart, a.AdapterLuid.LowPart);
        let perf: Option<D3DKMT_ADAPTER_PERFDATA> = query_adapter(a.hAdapter, KMTQAITYPE_ADAPTERPERFDATA);
        let size = query_adapter::<D3DKMT_SEGMENTSIZEINFO>(a.hAdapter, KMTQAITYPE_GETSEGMENTSIZE).map_or(0, |m| m.DedicatedVideoMemorySize);
        // Fréquence : la plus élevée des unités de calcul (en MHz).
        let mut freq: Option<f32> = None;
        for node in 0..8u32 {
            let mut n = D3DKMT_NODE_PERFDATA::default();
            n.NodeOrdinal = node;
            n.PhysicalAdapterIndex = 0;
            let mut q = D3DKMT_QUERYADAPTERINFO {
                hAdapter: a.hAdapter,
                Type: KMTQAITYPE_NODEPERFDATA,
                pPrivateDriverData: (&raw mut n).cast(),
                PrivateDriverDataSize: size_of::<D3DKMT_NODE_PERFDATA>() as u32,
            };
            if unsafe { D3DKMTQueryAdapterInfo(&mut q) } != 0 {
                continue;
            }
            // Frequency est en hertz ; MaxFrequencyOC n'est pas fiable sur cette AMD, on prend le plus grand des deux maximums.
            let (f, max) = (n.Frequency, n.MaxFrequency.max(n.MaxFrequencyOC));
            if f >= 1_000_000 && f <= 20_000_000_000 && (max == 0 || f <= max + max / 2) {
                let mhz = f as f32 / 1e6;
                freq = Some(freq.map_or(mhz, |x| x.max(mhz)));
            }
        }
        unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: a.hAdapter }); }
        let g = GpuReadings {
            // Une carte sans compteur n'a pas de charge : ne pas inventer 0 %.
            load: loads.get(&key).map(|l| l.min(100.0) as f32),
            // Température en dixièmes de °C.
            temp: perf.and_then(|p| (p.Temperature > 0 && p.Temperature < 1500).then_some(p.Temperature as f32 / 10.0)),
            freq,
            vram: mem.get(&key).copied(),
            fan: perf.and_then(|p| (p.FanRPM > 0 && p.FanRPM < 60_000).then_some(p.FanRPM as f32)),
            // Power est en dixièmes de pourcentage de la limite (jamais des watts).
            power: perf.and_then(|p| (p.Power > 0 && p.Power <= 2000).then_some(p.Power as f32 / 10.0)),
        };
        // Celle qui a le plus de mémoire à elle : toujours la même, donc un historique qui ne mélange pas deux cartes.
        if best.as_ref().is_none_or(|(_, b)| size > *b) {
            best = Some((g, size));
        }
    }
    let (g, _) = best?;
    s.gpu = g.load;
    s.gpu_temp = g.temp;
    s.vram = g.vram.unwrap_or(0);
    Some(g)
}

/// Arrête les processus d'un programme. Renvoie combien l'ont vraiment été.
pub fn stop(app: &App) -> usize {
    if !app.can_stop {
        return 0;
    }
    app.pids.iter().filter(|&&pid| kill(pid, |path| path.rsplit('\\').next().is_some_and(|f| f.eq_ignore_ascii_case(&app.name)))).count()
}

/// Le numéro a pu être réattribué depuis l'affichage : `same` confirme que c'est bien le bon fichier.
pub fn kill(pid: u32, same: impl Fn(&str) -> bool) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let h = Handle(h);
        let path = process_path(&h);
        !path.is_empty() && same(&path) && TerminateProcess(h.0, 1) != 0
    }
}

#[test]
fn mesure_et_arret() {
    let mut l = Live::new();
    let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let s = l.sample(true);
    assert!(s.mem_used > 0 && s.mem_used < s.mem_total && (0.0..=100.0).contains(&s.cpu));
    let app = s.apps.iter().find(|a| a.pids.contains(&child.id())).expect("processus lancé visible");
    assert_eq!(app.name.to_lowercase(), "ping.exe");
    // N'arrêter que le nôtre, pas un autre ping de la machine.
    let wrong = App { name: "autre.exe".into(), pids: vec![child.id()], ..app.clone() };
    assert_eq!(stop(&wrong), 0);
    assert_eq!(stop(&App { pids: vec![child.id()], ..app.clone() }), 1);
    child.wait().unwrap();
    assert!(!s.apps.iter().any(|a| a.name == "svchost.exe" && a.can_stop));
}

/// Affiche les mesures réellement lues (et une courbe de 2 s après 1 s) si KILO_MESURE est défini.
#[test]
fn montre_les_mesures_si_demande() {
    if std::env::var_os("KILO_MESURE").is_none() {
        return;
    }
    let mut l = Live::new();
    l.sample(false);
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let s = l.sample(false);
    for r in &s.more {
        println!("{:16} {:20} {:12} {:>10.2} {}", r.group, r.key, r.name, r.value, r.unit);
    }
    let mut h = crate::measures::History::default();
    h.push(&s);
    std::thread::sleep(std::time::Duration::from_millis(1000));
    h.push(&l.sample(false));
    println!("lignes {} ; courbe gpu.charge {:?} ; courbe cpu.charge {:?}", h.rows().len(), h.curve("gpu.charge", 4), h.curve("cpu.charge", 4));
}
