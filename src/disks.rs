//! Santé des disques : journal NVMe et attributs SMART (SATA).
use crate::win::*;
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::System::Ioctl::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Unknown,
    Warn,
    Bad,
}

#[derive(Clone, Debug)]
pub struct Disk {
    pub model: String,
    pub kind: &'static str,
    pub size: u64,
    pub letters: String,
    pub level: Level,
    /// Phrase de verdict.
    pub verdict: String,
    /// Vie restante estimée en %, si le disque la donne.
    pub life: Option<u8>,
    pub temp: Option<i32>,
    pub hours: Option<u64>,
    pub details: Vec<(String, String)>,
}

pub fn all() -> Vec<Disk> {
    let letters: Vec<(u32, char)> = volumes()
        .iter()
        .filter_map(|v| {
            let h = open_device(&format!(r"\\.\{}:", v.letter), 0)?;
            let mut out = [0u8; 12];
            ioctl(&h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut out)?;
            // 7 = vrai disque ; un lecteur virtuel (Google Drive) répond autre chose.
            (u32_at(&out, 0) == 7).then(|| (u32_at(&out, 4), v.letter))
        })
        .collect();
    (0..32).filter_map(|n| read(n, &letters)).collect()
}

/// Faux pour un lecteur virtuel comme Google Drive.
pub fn physical(letter: char) -> bool {
    let mut out = [0u8; 12];
    open_device(&format!(r"\\.\{letter}:"), 0).and_then(|h| ioctl(&h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut out)).is_some() && u32_at(&out, 0) == 7
}

fn query(h: &Handle, property: i32, extra: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut q = vec![0u8; 8];
    q[..4].copy_from_slice(&property.to_le_bytes());
    q.extend_from_slice(extra);
    q.resize(q.len().max(12), 0);
    ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, &q, out)
}

/// Vrai pour un disque dur à plateaux ; accepte un disque ou un volume.
pub fn rotates(h: &Handle) -> Option<bool> {
    let mut seek = [0u8; 16];
    query(h, StorageDeviceSeekPenaltyProperty, &[], &mut seek).map(|_| seek[8] != 0)
}

fn text(b: &[u8], off: u32) -> String {
    if off == 0 {
        return String::new();
    }
    let s = b.get(off as usize..).unwrap_or(&[]);
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..n]).trim().to_string()
}

fn read(n: u32, letters: &[(u32, char)]) -> Option<Disk> {
    let path = format!(r"\\.\PhysicalDrive{n}");
    // Accès 0 : suffisant pour les questions générales, sans droits administrateur.
    let h = open_device(&path, 0)?;
    let mut d = [0u8; 1024];
    query(&h, StorageDeviceProperty, &[], &mut d)?;
    let bus = u32_at(&d, 28) as i32;
    let (vendor, product) = (text(&d, u32_at(&d, 12)), text(&d, u32_at(&d, 16)));
    let model = if vendor.is_empty() || vendor == "NVMe" || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };

    let mut geo = [0u8; 256];
    let size = ioctl(&h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut geo).map_or(0, |_| u64_at(&geo, 24));
    let rotates = rotates(&h);
    // 7 = USB, 17 = NVMe
    let kind = match (bus, rotates) {
        (17, _) => "SSD NVMe",
        (7, _) => "USB",
        (_, Some(true)) => "Disque dur",
        (_, Some(false)) => "SSD SATA",
        _ => "Disque",
    };
    let mut disk = Disk {
        model: if model.is_empty() { format!("Disque {n}") } else { model },
        kind,
        size,
        letters: letters.iter().filter(|l| l.0 == n).map(|l| format!("{}:", l.1)).collect::<Vec<_>>().join(" "),
        level: Level::Unknown,
        verdict: String::new(),
        life: None,
        temp: None,
        hours: None,
        details: vec![],
    };
    let serial = text(&d, u32_at(&d, 24));
    if !serial.is_empty() {
        disk.details.push(("Numéro de série".into(), serial));
    }
    let firmware = text(&d, u32_at(&d, 20));
    if !firmware.is_empty() {
        disk.details.push(("Micrologiciel".into(), firmware));
    }

    if bus == 17 {
        if let Some(log) = nvme_log(&h) {
            nvme(&mut disk, &log);
        }
    } else if let Some((data, limits, failing)) = ata(&h, &path) {
        smart(&mut disk, &data, &limits, failing, rotates == Some(true));
    }
    if disk.level == Level::Unknown {
        disk.verdict = if bus == 7 {
            "Le boîtier USB ne transmet pas l'état du disque".into()
        } else if is_admin() {
            "Ce disque ne communique pas son état".into()
        } else {
            "Relancer en administrateur pour lire son état".into()
        };
    }
    Some(disk)
}

fn nvme_log(h: &Handle) -> Option<Vec<u8>> {
    // STORAGE_PROTOCOL_SPECIFIC_DATA : NVMe, page de journal 2 (santé), 512 octets.
    let mut q = [0u8; 40];
    for (i, v) in [ProtocolTypeNvme as u32, NVMeDataTypeLogPage as u32, 2, 0, 40, 512].into_iter().enumerate() {
        q[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut out = vec![0u8; 8 + 40 + 512];
    // Windows utilise le même tampon en entrée et en sortie : même longueur des deux côtés.
    let mut input = q.to_vec();
    input.resize(40 + 512, 0);
    query(h, StorageDeviceProtocolSpecificProperty, &input, &mut out)?;
    let log = out[48..].to_vec();
    log.iter().any(|&b| b != 0).then_some(log)
}

fn nvme(d: &mut Disk, l: &[u8]) {
    let alert = l[0];
    let temp = u16_at(l, 1) as i32 - 273;
    let (spare, spare_min, used) = (l[3], l[4], l[5]);
    let (read, written) = (u64_at(l, 32).saturating_mul(512_000), u64_at(l, 48).saturating_mul(512_000));
    let errors = u64_at(l, 160);
    let life = 100u8.saturating_sub(used);
    d.life = Some(life);
    d.temp = (temp > -40 && temp < 150).then_some(temp);
    d.hours = Some(u64_at(l, 128));
    (d.level, d.verdict) = if alert & 0b1_1101 != 0 || spare < spare_min {
        (Level::Bad, "Le disque signale une panne : sauvegarder ses données maintenant".into())
    } else if used >= 90 {
        (Level::Warn, "Usure avancée : prévoir son remplacement".into())
    } else if errors > 0 {
        (Level::Warn, format!("{} erreurs de données enregistrées : surveiller et sauvegarder", count(errors)))
    } else if alert & 2 != 0 || temp >= 75 {
        (Level::Warn, "Trop chaud : vérifier l'aération".into())
    } else {
        (Level::Ok, "En bon état".into())
    };
    d.details.extend([
        ("Usure".into(), format!("{used} %")),
        ("Réserve de cellules".into(), format!("{spare} % (minimum {spare_min} %)")),
        ("Total écrit".into(), size(written)),
        ("Total lu".into(), size(read)),
        ("Démarrages".into(), count(u64_at(l, 112))),
        ("Arrêts brutaux".into(), count(u64_at(l, 144))),
        ("Erreurs de données".into(), count(errors)),
    ]);
}

/// (attributs, seuils, panne annoncée)
fn ata(h: &Handle, path: &str) -> Option<(Vec<u8>, Vec<u8>, bool)> {
    let mut p = [0u8; 516];
    let predict = ioctl(h, IOCTL_STORAGE_PREDICT_FAILURE, &[], &mut p).map(|_| u32_at(&p, 0) != 0);
    if let Some(rw) = open_device(path, GENERIC_READ | GENERIC_WRITE) {
        let ask = |feature: u8| {
            let mut q = [0u8; 33];
            q[..4].copy_from_slice(&512u32.to_le_bytes());
            q[4..11].copy_from_slice(&[feature, 1, 1, 0x4F, 0xC2, 0xA0, 0xB0]);
            let mut out = vec![0u8; 16 + 512];
            ioctl(&rw, SMART_RCV_DRIVE_DATA, &q, &mut out)?;
            Some(out[16..].to_vec())
        };
        if let Some(data) = ask(0xD0) {
            return Some((data, ask(0xD1).unwrap_or_default(), predict == Some(true)));
        }
    }
    // Sans droits administrateur, Windows joint souvent les attributs à sa prédiction de panne.
    predict.map(|bad| (p[4..].to_vec(), vec![], bad))
}

fn smart(d: &mut Disk, data: &[u8], limits: &[u8], failing: bool, rotates: bool) {
    // (numéro, valeur normalisée, brut)
    let attrs: Vec<(u8, u8, u64)> = data
        .get(2..362)
        .unwrap_or(&[])
        .chunks_exact(12)
        .filter(|a| a[0] != 0)
        .map(|a| (a[0], a[3], u64_at(a, 4) >> 8 & 0xFFFF_FFFF_FFFF))
        .collect();
    if attrs.is_empty() && !failing {
        return;
    }
    let raw = |id: u8| attrs.iter().find(|a| a.0 == id).map(|a| a.2);
    let norm = |id: u8| attrs.iter().find(|a| a.0 == id).map(|a| a.1);
    // Un attribut critique (bit 0 de ses indicateurs) passé sous son seuil = panne annoncée.
    let below = limits.get(2..362).unwrap_or(&[]).chunks_exact(12).any(|t| {
        let critical = data[2..362].chunks_exact(12).any(|a| a[0] == t[0] && a[1] & 1 != 0);
        t[0] != 0 && t[1] != 0 && critical && norm(t[0]).is_some_and(|v| v != 0 && v <= t[1])
    });
    let (moved, pending, lost) = (raw(5).map(|v| v & 0xFFFF_FFFF), raw(197).map(|v| v & 0xFFFF_FFFF), raw(198).map(|v| v & 0xFFFF_FFFF));
    let temp = raw(194).or(raw(190)).map(|v| (v & 0xFF) as i32).filter(|t| (1..120).contains(t));
    d.temp = temp;
    d.hours = raw(9).map(|v| v & 0xFFFF_FFFF);
    if !rotates {
        // shortcut: usure lue sur les attributs courants (Samsung, Crucial, Intel, SandForce) ; ajouter une table par marque si un SSD SATA affiche une valeur fausse.
        d.life = [231, 177, 202, 233, 169].into_iter().find_map(norm).filter(|v| (1..=100).contains(v));
    }
    let sectors = moved.unwrap_or(0) + pending.unwrap_or(0) + lost.unwrap_or(0);
    (d.level, d.verdict) = if failing || below {
        (Level::Bad, "Le disque annonce une panne : sauvegarder ses données maintenant".into())
    } else if pending.unwrap_or(0) + lost.unwrap_or(0) > 0 {
        (Level::Bad, "Des zones sont illisibles : sauvegarder puis remplacer ce disque".into())
    } else if sectors > 0 {
        (Level::Warn, format!("{} secteurs abîmés déjà remplacés : surveiller et sauvegarder", count(sectors)))
    } else if d.life.is_some_and(|l| l <= 10) {
        (Level::Warn, "Usure avancée : prévoir son remplacement".into())
    } else if temp.is_some_and(|t| t >= if rotates { 55 } else { 70 }) {
        (Level::Warn, "Trop chaud : vérifier l'aération".into())
    } else {
        (Level::Ok, "En bon état".into())
    };
    for (name, v) in [
        ("Secteurs remplacés", moved),
        ("Secteurs en attente", pending),
        ("Secteurs illisibles", lost),
        ("Démarrages", raw(12).map(|v| v & 0xFFFF_FFFF)),
        ("Erreurs de câble (CRC)", raw(199).map(|v| v & 0xFFFF_FFFF)),
    ] {
        if let Some(v) = v {
            d.details.push((name.into(), count(v)));
        }
    }
}

/// Températures des seuls SSD (numéro, nom, °C).
/// Les disques à plateaux et les types inconnus sont écartés AVANT toute lecture SMART :
/// lire un disque dur à plateaux le réveillerait inutilement.
pub fn ssd_temps() -> Vec<(u32, String, f32)> {
    let mut out = vec![];
    for n in 0..32u32 {
        let path = format!(r"\\.\PhysicalDrive{n}");
        let Some(h) = open_device(&path, 0) else { continue };
        let mut d = [0u8; 1024];
        if query(&h, StorageDeviceProperty, &[], &mut d).is_none() {
            continue;
        }
        let bus = u32_at(&d, 28) as i32;
        // 17 = NVMe : pas de disque à plateaux. Sinon il faut que Windows confirme un SSD (seek penalty absent).
        let ssd = bus == 17 || (bus != 7 && rotates(&h) == Some(false));
        if !ssd {
            continue;
        }
        let (vendor, product) = (text(&d, u32_at(&d, 12)), text(&d, u32_at(&d, 16)));
        let model = if vendor.is_empty() || vendor == "NVMe" || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };
        let mut disk = Disk {
            model: if model.is_empty() { format!("Disque {n}") } else { model },
            kind: "SSD",
            size: 0,
            letters: String::new(),
            level: Level::Unknown,
            verdict: String::new(),
            life: None,
            temp: None,
            hours: None,
            details: vec![],
        };
        let temp = if bus == 17 {
            nvme_log(&h).and_then(|log| {
                nvme(&mut disk, &log);
                disk.temp
            })
        } else {
            ata(&h, &path).and_then(|(data, limits, failing)| {
                smart(&mut disk, &data, &limits, failing, false);
                disk.temp
            })
        };
        if let Some(t) = temp {
            out.push((n, disk.model.clone(), t as f32));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> Disk {
        Disk { model: "x".into(), kind: "SSD NVMe", size: 0, letters: String::new(), level: Level::Unknown, verdict: String::new(), life: None, temp: None, hours: None, details: vec![] }
    }

    #[test]
    fn verdict_nvme() {
        let mut l = vec![0u8; 512];
        l[1..3].copy_from_slice(&313u16.to_le_bytes());
        (l[3], l[4], l[5]) = (100, 10, 12);
        let mut d = blank();
        nvme(&mut d, &l);
        assert_eq!((d.level, d.life, d.temp), (Level::Ok, Some(88), Some(40)));
        l[3] = 5;
        nvme(&mut d, &l);
        assert_eq!(d.level, Level::Bad);
    }

    #[test]
    fn verdict_sata() {
        let mut data = vec![0u8; 512];
        let set = |data: &mut Vec<u8>, slot: usize, id: u8, flags: u8, value: u8, raw: u8| {
            data[2 + slot * 12..2 + slot * 12 + 6].copy_from_slice(&[id, flags, 0, value, value, raw]);
        };
        set(&mut data, 0, 194, 0, 110, 37);
        set(&mut data, 1, 5, 1, 200, 0);
        let mut d = blank();
        smart(&mut d, &data, &[], false, true);
        assert_eq!((d.level, d.temp), (Level::Ok, Some(37)));
        set(&mut data, 1, 5, 1, 200, 8);
        smart(&mut d, &data, &[], false, true);
        assert_eq!(d.level, Level::Warn);
        let mut limits = vec![0u8; 512];
        limits[2..4].copy_from_slice(&[5, 210]);
        smart(&mut d, &data, &limits, false, true);
        assert_eq!(d.level, Level::Bad);
    }
}
