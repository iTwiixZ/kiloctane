//! Température du processeur : par la sonde de Kiloctane, sinon par un logiciel de mesure ouvert.
use crate::win::*;
use windows_sys::Win32::System::Memory::*;

/// Copie d'une mémoire partagée, au plus `max` octets.
fn shared(name: &str, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let h = OpenFileMappingW(FILE_MAP_READ, 0, wide(name).as_ptr());
        if h.is_null() {
            return None;
        }
        let h = Handle(h);
        let view = MapViewOfFile(h.0, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            return None;
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        VirtualQuery(view.Value, &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
        let out = std::slice::from_raw_parts(view.Value.cast::<u8>(), info.RegionSize.min(max)).to_vec();
        UnmapViewOfFile(view);
        Some(out)
    }
}

fn f32_at(b: &[u8], o: usize) -> f32 {
    f32::from_bits(u32_at(b, o))
}

/// Structure CoreTempSharedDataEx : le cœur le plus chaud.
fn core_temp(b: &[u8]) -> Option<f32> {
    let (cores, cpus) = (u32_at(b, 1536) as usize, u32_at(b, 1540) as usize);
    let (fahrenheit, to_max) = (*b.get(2684)? != 0, *b.get(2685)? != 0);
    let max = (0..cores.saturating_mul(cpus).min(256))
        .map(|i| {
            let t = f32_at(b, 1544 + i * 4);
            // Certains processeurs donnent l'écart avant leur limite au lieu de la température.
            let t = if to_max { u32_at(b, 1024 + (i / cores).min(127) * 4) as f32 - t } else { t };
            if fahrenheit && !to_max { (t - 32.0) / 1.8 } else { t }
        })
        .fold(f32::MIN, f32::max);
    plausible(max)
}

/// Mémoire MAHM de MSI Afterburner : une entrée par capteur affiché.
fn afterburner(b: &[u8]) -> Option<f32> {
    const CPU_TEMPERATURE: u32 = 0x80;
    if u32_at(b, 0) != u32::from_be_bytes(*b"MAHM") {
        return None;
    }
    let (head, n, size) = (u32_at(b, 8) as usize, u32_at(b, 12) as usize, u32_at(b, 16) as usize);
    (0..n.min(1024)).filter_map(|i| b.get(head + i * size..)).find(|e| u32_at(e, 1320) == CPU_TEMPERATURE).and_then(|e| plausible(f32_at(e, 1300)))
}

fn plausible(t: f32) -> Option<f32> {
    (t > 5.0 && t < 125.0).then_some(t)
}

pub fn cpu_temp() -> Option<f32> {
    crate::probe::read().or_else(|| shared("CoreTempMappingObjectEx", 4096).and_then(|b| core_temp(&b))).or_else(|| shared("MAHMSharedMemory", 4 << 20).and_then(|b| afterburner(&b)))
}

#[test]
fn lit_les_logiciels_de_mesure() {
    let put = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let mut b = vec![0u8; 4096];
    put(&mut b, 1024, 100);
    put(&mut b, 1536, 2);
    put(&mut b, 1540, 1);
    put(&mut b, 1544, 50f32.to_bits());
    put(&mut b, 1548, 61f32.to_bits());
    assert_eq!(core_temp(&b), Some(61.0));
    b[2685] = 1;
    assert_eq!(core_temp(&b), Some(50.0));
    b[2685] = 0;
    b[2684] = 1;
    put(&mut b, 1548, 212f32.to_bits());
    assert_eq!(core_temp(&b), Some(100.0));
    assert_eq!(core_temp(&vec![0; 4096]), None);
    assert_eq!(core_temp(&[]), None);

    let mut b = vec![0u8; 32 + 2 * 1324];
    for (at, v) in [(0, u32::from_be_bytes(*b"MAHM")), (8, 32), (12, 2), (16, 1324), (32 + 1324 + 1300, 72f32.to_bits()), (32 + 1324 + 1320, 0x80)] {
        put(&mut b, at, v);
    }
    assert_eq!(afterburner(&b), Some(72.0));
    b.truncate(1400);
    assert_eq!(afterburner(&b), None);

    // Par une vraie mémoire partagée
    let name = format!("kiloctane-essai-{}", std::process::id());
    unsafe {
        let h = Handle(CreateFileMappingW(windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, 4096, wide(&name).as_ptr()));
        let v = MapViewOfFile(h.0, FILE_MAP_WRITE, 0, 0, 0);
        *v.Value.cast::<u8>() = 42;
        assert_eq!(shared(&name, 100).map(|b| (b.len(), b[0])), Some((100, 42)));
        UnmapViewOfFile(v);
    }
}
