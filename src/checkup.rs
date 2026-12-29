//! Bilan du PC : points à corriger et fiche de la machine.
use crate::disks::Level;
use crate::win::*;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::EventLog::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::*;

#[derive(Clone, Debug)]
pub struct Point {
    pub level: Level,
    pub title: String,
    pub advice: String,
    /// Non vide si l'utilisateur peut masquer ce conseil : c'est un choix, pas une panne.
    pub key: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub points: Vec<Point>,
    pub machine: Vec<(String, String)>,
}

/// Une RAM vendue pour 6000 n'y est pas toujours stable : ne pas pousser à l'activer à tout prix.
const STABLE: &str = "Un profil EXPO ou XMP peut l'accélérer. Si le PC plante avec, essayer un cran plus bas ou rester ainsi : la stabilité passe avant";

pub fn run() -> Report {
    let mut r = Report::default();
    let mut warn = |level, title: String, advice: &str, key| r.points.push(Point { level, title, advice: advice.into(), key });

    for v in volumes() {
        let pct = v.free * 100 / v.total;
        // Une clé USB pleine n'est pas un problème de santé.
        if pct < 10 && v.total > 64 << 30 {
            let level = if pct < 4 { Level::Bad } else { Level::Warn };
            warn(level, format!("{}: presque plein, {} libres ({pct} %)", v.letter, size(v.free)), "Voir ce qui prend la place dans Espace disque", "");
        }
    }

    // RAM
    let ram = modules();
    let mut mem = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut mem) };
    let mut ram_text = size(mem.ullTotalPhys);
    if let Some(m) = ram.first() {
        ram_text = format!("{} · {} × {} {}, {} MT/s", size(ram.iter().map(|m| m.size).sum()), ram.len(), size(m.size), m.kind, m.speed);
        // Vitesse de base de chaque génération : au-dessus, un profil XMP/EXPO est actif.
        let base = match m.kind {
            "DDR5" => 4800,
            "DDR4" => 2666,
            _ => 0,
        };
        if m.speed > 0 && m.speed < m.rated {
            warn(Level::Unknown, format!("RAM à {} MT/s, prévue pour {}", m.speed, m.rated), STABLE, "ram-vitesse");
        } else if !laptop() && m.speed > 0 && m.speed <= base {
            warn(Level::Unknown, format!("RAM à la vitesse de base ({} MT/s)", m.speed), STABLE, "ram-vitesse");
        }
        if ram.len() == 1 && !laptop() {
            warn(Level::Warn, "Une seule barrette de RAM détectée".into(), "Deux barrettes identiques donnent plus d'images par seconde en jeu", "ram-barrettes");
        }
    }
    if mem.dwMemoryLoad >= 90 {
        warn(Level::Warn, format!("RAM utilisée à {} %", mem.dwMemoryLoad), "Voir ce qui la consomme dans Ressources", "");
    }

    // Écrans
    let screens = screens();
    for s in &screens {
        if s.max > s.hz + 1 {
            warn(Level::Warn, format!("Écran {} réglé sur {} Hz alors qu'il monte à {} Hz", s.n, s.hz, s.max), "Paramètres Windows, Affichage, Affichage avancé", "ecran");
        }
    }

    unsafe {
        let mut guid = null_mut();
        if PowerGetActiveScheme(null_mut(), &mut guid) == 0 && !guid.is_null() {
            if (*guid).data1 == 0xa1841308 {
                warn(Level::Warn, "Mode d'alimentation « Économies d'énergie » actif".into(), "Passer sur Normal ou Performances élevées pour jouer", "alimentation");
            }
            windows_sys::Win32::Foundation::LocalFree(guid.cast());
        }
    }

    let days = unsafe { GetTickCount64() } / 86_400_000;
    if days >= 7 {
        warn(Level::Warn, format!("Windows n'a pas redémarré depuis {days} jours"), "Choisir Redémarrer : Arrêter ne remet pas tout à zéro", "redemarrage");
    }

    for (query, one, many, advice) in [
        ("Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41", "arrêt brutal en 30 jours", "arrêts brutaux en 30 jours", "Écran bleu, coupure ou bouton maintenu : vérifier alimentation, températures et RAM"),
        ("Provider[@Name='Microsoft-Windows-WHEA-Logger'] and (Level=1 or Level=2 or Level=3)", "erreur matérielle en 30 jours", "erreurs matérielles en 30 jours", "Souvent un overclocking instable : processeur, RAM ou carte graphique"),
        ("Provider[@Name='disk'] and (EventID=7 or EventID=51)", "erreur de disque en 30 jours", "erreurs de disque en 30 jours", "Sauvegarder les données et vérifier le câble du disque"),
    ] {
        let n = events(query);
        if n > 0 {
            let more = if n == EVENTS_MAX { "+" } else { "" };
            warn(Level::Warn, format!("{n}{more} {}", if n == 1 { one } else { many }), advice, "");
        }
    }
    r.points.sort_by_key(|p| std::cmp::Reverse(p.level));

    const CV: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let build = reg_str(HKEY_LOCAL_MACHINE, CV, "CurrentBuild").unwrap_or_default();
    let product = reg_str(HKEY_LOCAL_MACHINE, CV, "ProductName").unwrap_or_default();
    // Windows 11 se présente encore comme « Windows 10 » dans le registre.
    let product = if build.parse::<u32>().unwrap_or(0) >= 22000 { product.replace("Windows 10", "Windows 11") } else { product };
    let version = reg_str(HKEY_LOCAL_MACHINE, CV, "DisplayVersion").unwrap_or_default();
    let cpu = reg_str(HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString").unwrap_or_default();
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    const BIOS: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
    let bios = |n| reg_str(HKEY_LOCAL_MACHINE, BIOS, n).unwrap_or_default();
    r.machine = vec![("Processeur".into(), format!("{cpu} · {threads} fils")), ("Mémoire".into(), ram_text)];
    r.machine.extend(gpus().into_iter().map(|g| ("Carte graphique".into(), g)));
    r.machine.push(("Carte mère".into(), format!("{} {}", bios("BaseBoardManufacturer"), bios("BaseBoardProduct"))));
    r.machine.push(("BIOS".into(), format!("{} du {}", bios("BIOSVersion"), us_date(&bios("BIOSReleaseDate")))));
    r.machine.extend(screens.iter().map(|s| (format!("Écran {}", s.n), format!("{} × {} à {} Hz", s.w, s.h, s.hz))));
    r.machine.push(("Windows".into(), format!("{product} {version} ({build})")));
    r
}

/// « 08-21-2026 » ou « 08/21/2026 » → « 21/08/2026 »
fn us_date(s: &str) -> String {
    match s.split(['/', '-']).collect::<Vec<_>>()[..] {
        [m, d, y] => format!("{d:0>2}/{m:0>2}/{y}"),
        _ => s.into(),
    }
}

fn laptop() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    // 128 = pas de batterie, 255 = inconnu
    unsafe { GetSystemPowerStatus(&mut s) != 0 && s.BatteryFlag & 128 == 0 }
}

struct Module {
    size: u64,
    kind: &'static str,
    speed: u32,
    rated: u32,
}

/// Barrettes décrites par le BIOS (SMBIOS, type 17).
fn modules() -> Vec<Module> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    let n = unsafe { GetSystemFirmwareTable(RSMB, 0, null_mut(), 0) };
    let mut b = vec![0u8; n as usize];
    unsafe { GetSystemFirmwareTable(RSMB, 0, b.as_mut_ptr(), n) };
    parse_modules(b.get(8..).unwrap_or(&[]))
}

fn parse_modules(b: &[u8]) -> Vec<Module> {
    let mut out = vec![];
    let mut at = 0;
    while at + 4 <= b.len() {
        let (kind, len) = (b[at], b[at + 1] as usize);
        if len < 4 || at + len > b.len() {
            break;
        }
        let s = &b[at..at + len];
        let size = match u16_at(s, 0x0C) {
            0 | 0xFFFF => 0,
            0x7FFF => (u32_at(s, 0x1C) as u64) << 20,
            v if v & 0x8000 != 0 => ((v & 0x7FFF) as u64) << 10,
            v => (v as u64) << 20,
        };
        if kind == 17 && size > 0 {
            let rated = u16_at(s, 0x15) as u32;
            let speed = u16_at(s, 0x20) as u32;
            let kind = match s.get(0x12) {
                Some(24) => "DDR3",
                Some(26) => "DDR4",
                Some(30) => "LPDDR4",
                Some(34) => "DDR5",
                Some(35) => "LPDDR5",
                _ => "RAM",
            };
            out.push(Module { size, kind, speed: if speed == 0 { rated } else { speed }, rated });
        }
        // Textes de la structure, terminés par deux zéros.
        at += len;
        while at + 1 < b.len() && (b[at] != 0 || b[at + 1] != 0) {
            at += 1;
        }
        at += 2;
    }
    out
}

struct Screen {
    n: usize,
    w: u32,
    h: u32,
    hz: u32,
    max: u32,
}

fn screens() -> Vec<Screen> {
    let mut out = vec![];
    for i in 0.. {
        let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if unsafe { EnumDisplayDevicesW(null(), i, &mut d, 0) } == 0 {
            break;
        }
        let mode = |n| {
            let mut m = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            (unsafe { EnumDisplaySettingsW(d.DeviceName.as_ptr(), n, &mut m) } != 0).then_some((m.dmPelsWidth, m.dmPelsHeight, m.dmDisplayFrequency))
        };
        if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let Some((w, h, hz)) = mode(ENUM_CURRENT_SETTINGS) else { continue };
        let max = (0..).map_while(mode).filter(|m| (m.0, m.1) == (w, h)).map(|m| m.2).max().unwrap_or(hz);
        out.push(Screen { n: out.len() + 1, w, h, hz, max });
    }
    out
}

fn gpus() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in 0..16 {
        let key = format!(r"SYSTEM\CurrentControlSet\Control\Class\{{4d36e968-e325-11ce-bfc1-08002be10318}}\{i:04}");
        let Some(name) = reg_str(HKEY_LOCAL_MACHINE, &key, "DriverDesc") else { continue };
        // Écrans virtuels et pilote de secours : pas de vraie carte derrière.
        let hardware = reg_str(HKEY_LOCAL_MACHINE, &key, "MatchingDeviceId").is_some_and(|s| s.to_lowercase().starts_with("pci\\"));
        let date = us_date(&reg_str(HKEY_LOCAL_MACHINE, &key, "DriverDate").unwrap_or_default());
        let line = format!("{name} · pilote du {date}");
        if hardware && !out.contains(&line) {
            out.push(line);
        }
    }
    out
}

const EVENTS_MAX: u32 = 99;

/// Nombre d'événements du journal Système sur 30 jours.
fn events(filter: &str) -> u32 {
    let q = wide(format!("*[System[{filter} and TimeCreated[timediff(@SystemTime) <= 2592000000]]]"));
    unsafe {
        let h = EvtQuery(0, wide("System").as_ptr(), q.as_ptr(), EvtQueryChannelPath | EvtQueryReverseDirection);
        if h == 0 {
            return 0;
        }
        let mut total = 0;
        let mut batch = [0isize; 33];
        let mut n = 0;
        while total < EVENTS_MAX && EvtNext(h, 33, batch.as_mut_ptr(), 2000, 0, &mut n) != 0 {
            batch[..n as usize].iter().for_each(|&e| _ = EvtClose(e));
            total += n;
        }
        EvtClose(h);
        total.min(EVENTS_MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barrettes_smbios() {
        let mut s = vec![0u8; 0x28];
        (s[0], s[1], s[0x12]) = (17, 0x28, 34);
        s[0x0C..0x0E].copy_from_slice(&16384u16.to_le_bytes());
        s[0x15..0x17].copy_from_slice(&6000u16.to_le_bytes());
        s[0x20..0x22].copy_from_slice(&4800u16.to_le_bytes());
        let mut b = s.clone();
        b.extend(b"Corsair\0\0");
        b.extend([127, 4, 0, 0, 0, 0]);
        let m = parse_modules(&b);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].size, m[0].kind, m[0].speed, m[0].rated), (16 << 30, "DDR5", 4800, 6000));
        assert!(parse_modules(&b[..20]).is_empty());
    }

    #[test]
    fn date_americaine() {
        assert_eq!(us_date("8-21-2026"), "21/08/2026");
    }
}
