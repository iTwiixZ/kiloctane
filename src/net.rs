//! Test de connexion : la box puis Internet, pour savoir d'où vient le lag.
use std::net::Ipv4Addr;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::NetworkManagement::IpHelper::*;

pub const INTERNET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

pub fn gateway() -> Option<Ipv4Addr> {
    let mut r = MIB_IPFORWARDROW::default();
    let ok = unsafe { GetBestRoute(u32::from_ne_bytes(INTERNET.octets()), 0, &mut r) } == 0;
    let ip = Ipv4Addr::from(r.dwForwardNextHop.to_ne_bytes());
    (ok && !ip.is_unspecified()).then_some(ip)
}

/// Temps de réponse en ms, None si perdu.
pub fn ping(ip: Ipv4Addr) -> Option<u32> {
    unsafe {
        let h = IcmpCreateFile();
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let data = [0u8; 32];
        let mut out = crate::win::Buf::new(256);
        let reply = out.bytes_mut().as_mut_ptr();
        let n = IcmpSendEcho(h, u32::from_ne_bytes(ip.octets()), data.as_ptr().cast(), 32, std::ptr::null(), reply.cast(), 256, 1000);
        IcmpCloseHandle(h);
        // ICMP_ECHO_REPLY : adresse, état, temps
        let b = out.bytes();
        (n > 0 && crate::win::u32_at(b, 4) == 0).then(|| crate::win::u32_at(b, 8))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub avg: f32,
    pub max: u32,
    /// Écart moyen entre deux réponses qui se suivent.
    pub jitter: f32,
    pub loss: f32,
}

pub fn stats(v: &[Option<u32>]) -> Stats {
    let ok: Vec<u32> = v.iter().flatten().copied().collect();
    if v.is_empty() {
        return Stats::default();
    }
    let gaps: Vec<u32> = ok.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
    let mean = |x: &[u32]| if x.is_empty() { 0.0 } else { x.iter().sum::<u32>() as f32 / x.len() as f32 };
    Stats { avg: mean(&ok), max: ok.iter().copied().max().unwrap_or(0), jitter: mean(&gaps), loss: 100.0 * (v.len() - ok.len()) as f32 / v.len() as f32 }
}

pub fn verdict(gateway: Option<Stats>, internet: Stats, n: usize) -> &'static str {
    let poor = |s: Stats, jitter| s.loss >= 2.0 || s.jitter >= jitter;
    if n < 20 {
        "Mesure en cours, laisser tourner au moins 20 secondes"
    } else if internet.loss >= 100.0 && gateway.is_none_or(|g| g.loss >= 100.0) {
        "Aucune réponse : connexion coupée ou ping bloqué"
    } else if gateway.is_some_and(|g| g.loss < 100.0 && poor(g, 8.0)) {
        "Le problème est entre ce PC et la box : essayer un câble Ethernet ou se rapprocher du Wi-Fi"
    } else if poor(internet, 12.0) {
        "Le réseau local va bien, l'instabilité vient de la ligne Internet ou du fournisseur"
    } else if internet.avg >= 80.0 {
        "Connexion stable mais lente à répondre : les jeux rapides en souffriront"
    } else {
        "Connexion stable, bonne pour jouer en ligne"
    }
}

#[test]
fn statistiques_reseau() {
    let s = stats(&[Some(10), Some(14), None, Some(10)]);
    assert_eq!((s.max, s.jitter, s.loss), (14, 4.0, 25.0));
    let good = Stats { avg: 12.0, max: 15, jitter: 1.0, loss: 0.0 };
    assert!(verdict(Some(good), good, 30).starts_with("Connexion stable"));
    assert!(verdict(Some(s), s, 30).contains("box"));
    assert!(verdict(Some(good), s, 30).contains("fournisseur"));
    assert_eq!(ping(Ipv4Addr::LOCALHOST), Some(0));
}
