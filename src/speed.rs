//! Test de débit vers les serveurs de mesure de Cloudflare, avec le ping pendant la charge.
use crate::win::wide;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinHttp::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    Down,
    Up,
}

/// Connexions en parallèle : une seule ne remplit pas une fibre.
const LINES: usize = 6;
/// Montée en vitesse, non comptée.
const WARM: Duration = Duration::from_secs(2);
const LENGTH: Duration = Duration::from_secs(8);
const DOWN: u32 = 50_000_000;
const UP: u32 = 20_000_000;

/// Poignée WinHTTP fermée automatiquement (partagée avec `update.rs`).
pub(crate) struct Http(pub(crate) *mut c_void);
impl Drop for Http {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}
impl Http {
    pub(crate) fn new(h: *mut c_void) -> Option<Self> {
        (!h.is_null()).then_some(Http(h))
    }
}

/// Une requête ; `None` si le serveur refuse ou si la connexion tombe.
fn transfer(connection: &Http, way: Way, bytes: &AtomicU64, stop: &dyn Fn() -> bool) -> Option<()> {
    let (verb, path) = match way {
        Way::Down => ("GET", format!("/__down?bytes={DOWN}")),
        Way::Up => ("POST", "/__up".into()),
    };
    let mut buf = vec![0u8; 64 << 10];
    unsafe {
        let r = Http::new(WinHttpOpenRequest(connection.0, wide(verb).as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE))?;
        let total = if way == Way::Up { UP } else { 0 };
        if WinHttpSendRequest(r.0, null(), 0, null(), 0, total, 0) == 0 {
            return None;
        }
        let mut n = 0u32;
        let mut sent = 0;
        while sent < total {
            if stop() {
                return Some(());
            }
            let part = (total - sent).min(buf.len() as u32);
            if WinHttpWriteData(r.0, buf.as_ptr().cast(), part, &mut n) == 0 || n == 0 {
                return None;
            }
            sent += n;
            bytes.fetch_add(n as u64, Relaxed);
        }
        if WinHttpReceiveResponse(r.0, null_mut()) == 0 {
            return None;
        }
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut len, null_mut());
        if status != 200 {
            return None;
        }
        while way == Way::Down && !stop() {
            if WinHttpReadData(r.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return None;
            }
            if n == 0 {
                break;
            }
            bytes.fetch_add(n as u64, Relaxed);
        }
    }
    Some(())
}

fn line(way: Way, bytes: &AtomicU64, stop: &dyn Fn() -> bool) -> Option<()> {
    unsafe {
        let session = Http::new(WinHttpOpen(wide("Mozilla/5.0").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        WinHttpSetTimeouts(session.0, 4000, 4000, 4000, 4000);
        let c = Http::new(WinHttpConnect(session.0, wide("speed.cloudflare.com").as_ptr(), 443, 0))?;
        while !stop() {
            transfer(&c, way, bytes, stop)?;
        }
    }
    Some(())
}

#[derive(Clone, Copy, Debug)]
pub struct Result {
    /// Mégabits par seconde.
    pub rate: f64,
    /// Ping moyen pendant que la ligne est remplie.
    pub ping: Option<f32>,
}

/// `live` reçoit le débit du moment. `None` : serveur injoignable ou test annulé.
pub fn measure(way: Way, cancel: &AtomicBool, live: impl Fn(f64)) -> Option<Result> {
    let begin = Instant::now();
    let bytes = AtomicU64::new(0);
    let stop = || cancel.load(Relaxed) || begin.elapsed() >= WARM + LENGTH;
    let mut pings = vec![];
    // (octets, durée) après la montée en vitesse, relevés avant la fermeture des connexions.
    let mut counted = (0, Duration::ZERO);
    std::thread::scope(|s| {
        for _ in 0..LINES {
            s.spawn(|| line(way, &bytes, &stop));
        }
        let mut last = (begin, 0);
        let mut start = None;
        while !stop() {
            std::thread::sleep(Duration::from_millis(250));
            let now = (Instant::now(), bytes.load(Relaxed));
            live(mbps(now.1 - last.1, now.0 - last.0));
            last = now;
            if begin.elapsed() >= WARM {
                let from: (Instant, u64) = *start.get_or_insert(now);
                counted = (now.1 - from.1, now.0 - from.0);
                pings.push(crate::net::ping(crate::net::INTERNET));
            }
        }
    });
    if cancel.load(Relaxed) || counted.0 == 0 {
        return None;
    }
    let s = crate::net::stats(&pings);
    Some(Result { rate: mbps(counted.0, counted.1), ping: (s.loss < 100.0).then_some(s.avg) })
}

fn mbps(bytes: u64, span: Duration) -> f64 {
    bytes as f64 * 8.0 / 1e6 / span.as_secs_f64().max(1e-3)
}

/// Ce que le débit change en pratique.
pub fn verdict(down: f64, idle: Option<f32>, loaded: Option<f32>) -> String {
    // 100 Go = 800 000 mégabits
    let minutes = (800_000.0 / down.max(0.01) / 60.0).round() as u64;
    let time = if minutes >= 120 { format!("{} h", minutes / 60) } else { format!("{} min", minutes.max(1)) };
    let mut s = format!("Un jeu de 100 Go se télécharge en {time} environ.");
    if let (Some(a), Some(b)) = (idle, loaded) {
        s += if b > a + 50.0 { " Le ping monte beaucoup quand la ligne est chargée : couper les téléchargements avant de jouer." } else { " Le ping reste correct même ligne chargée." };
    }
    s
}

/// Graduations du compteur, serrées en bas pour que 20 et 1000 Mb/s se lisent tous les deux.
pub const MARKS: [f64; 8] = [0.0, 10.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0];

/// Position de l'aiguille, de 0 à 1.
pub fn dial(v: f64) -> f32 {
    let i = MARKS.partition_point(|&m| m <= v).clamp(1, MARKS.len() - 1);
    let (a, b) = (MARKS[i - 1], MARKS[i]);
    ((i as f64 - 1.0 + ((v - a) / (b - a)).min(1.0)) / (MARKS.len() - 1) as f64) as f32
}

#[test]
fn aiguille_du_compteur() {
    assert_eq!((dial(0.0), dial(9999.0)), (0.0, 1.0));
    assert!((dial(100.0) - 3.0 / 7.0).abs() < 1e-6 && dial(200.0) > dial(100.0));
}

#[test]
fn verdict_debit() {
    assert_eq!(mbps(125_000_000, Duration::from_secs(10)), 100.0);
    assert!(verdict(500.0, Some(15.0), Some(20.0)).contains("27 min"));
    assert!(verdict(10.0, Some(15.0), Some(300.0)).contains("22 h environ. Le ping monte"));
}
