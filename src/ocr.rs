//! Copie du texte affiché à l'écran : capture d'un écran, OCR par Windows.Media.Ocr, presse-papiers.
use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::CoIncrementMTAUsage;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Format presse-papiers Unicode (CF_UNICODETEXT).
const CLIP_TEXT: u32 = 13;

/// Image d'un écran entier, en RGBA, avec sa position physique (peut être négative).
pub struct Shot {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// Une image DIB 32 bits (BGRA, haut en premier) et son pointeur de pixels.
struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Dib> {
        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return None;
            }
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(null_mut(), screen);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if dc.is_null() || bmp.is_null() || bits.is_null() {
                if !dc.is_null() {
                    DeleteDC(dc);
                }
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
                return None;
            }
            let old = SelectObject(dc, bmp);
            Some(Dib { dc, bmp, old, bits: bits.cast(), w, h })
        }
    }
    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// Capture l'écran où se trouve la souris.
pub fn capture() -> Option<Shot> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt) == 0 {
            return None;
        }
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        let (w, h) = (mi.rcMonitor.right - mi.rcMonitor.left, mi.rcMonitor.bottom - mi.rcMonitor.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dib = Dib::new(w, h)?;
        let screen = GetDC(null_mut());
        if screen.is_null() {
            return None;
        }
        let ok = BitBlt(dib.dc, 0, 0, w, h, screen, mi.rcMonitor.left, mi.rcMonitor.top, SRCCOPY);
        ReleaseDC(null_mut(), screen);
        if ok == 0 {
            return None;
        }
        // BGRA → RGBA, alpha opaque.
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        for (out, px) in rgba.chunks_exact_mut(4).zip(dib.pixels().chunks_exact(4)) {
            out[0] = px[2];
            out[1] = px[1];
            out[2] = px[0];
        }
        Some(Shot { x: mi.rcMonitor.left, y: mi.rcMonitor.top, w: w as u32, h: h as u32, rgba })
    }
}

/// Redimensionne (bilinéaire) une image RGBA.
fn resize(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![255u8; (dw * dh * 4) as usize];
    let (sx, sy) = ((sw as f32) / dw as f32, (sh as f32) / dh as f32);
    for y in 0..dh {
        for x in 0..dw {
            // Centre du pixel de destination ramené dans la source.
            let fx = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (sw - 1) as f32);
            let fy = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (sh - 1) as f32);
            let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            let at = |px: u32, py: u32, c: usize| src[((py * sw + px) * 4) as usize + c] as f32;
            let o = ((y * dw + x) * 4) as usize;
            for c in 0..3 {
                let top = at(x0, y0, c) * (1.0 - tx) + at(x1, y0, c) * tx;
                let bot = at(x0, y1, c) * (1.0 - tx) + at(x1, y1, c) * tx;
                out[o + c] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn recognize(img: &[u8], w: u32, h: u32) -> Result<String, String> {
    // OCR attend du BGRA.
    let mut bgra = vec![255u8; img.len()];
    for (out, px) in bgra.chunks_exact_mut(4).zip(img.chunks_exact(4)) {
        out[0] = px[2];
        out[1] = px[1];
        out[2] = px[0];
    }
    let buf = CryptographicBuffer::CreateFromByteArray(&bgra).map_err(|_| "Image trop grande pour la reconnaissance de texte.".to_string())?;
    let sb = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&buf, BitmapPixelFormat::Bgra8, w as i32, h as i32, BitmapAlphaMode::Ignore)
        .map_err(|_| "Image refusée par la reconnaissance de texte.".to_string())?;
    let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(e) => e,
        Err(_) => {
            let langs = OcrEngine::AvailableRecognizerLanguages().map_err(|_| "Reconnaissance de texte de Windows indisponible.".to_string())?;
            let first = langs.First().and_then(|it| it.Current()).map_err(|_| "Aucune langue de reconnaissance de texte n'est installée dans Windows.".to_string())?;
            OcrEngine::TryCreateFromLanguage(&first).map_err(|_| "Aucune langue de reconnaissance de texte n'est installée dans Windows.".to_string())?
        }
    };
    let result = engine.RecognizeAsync(&sb).and_then(|op| op.join()).map_err(|_| "La reconnaissance de texte a échoué.".to_string())?;
    let lines = result.Lines().map_err(|_| "Résultat de texte illisible.".to_string())?;
    let mut text = String::new();
    for line in &lines {
        if let Ok(t) = line.Text() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&t.to_string());
        }
    }
    let text = text.trim().to_string();
    if text.is_empty() { Err("Aucun texte reconnu dans cette zone.".to_string()) } else { Ok(text) }
}

/// Lit le texte d'une zone de l'image (bornée à l'image). Les petites zones sont agrandies.
pub fn read(s: &Shot, x: u32, y: u32, w: u32, h: u32) -> Result<String, String> {
    if s.rgba.len() < s.w as usize * s.h as usize * 4 {
        return Err("Image incomplète.".to_string());
    }
    if x >= s.w || y >= s.h {
        return Err("Zone vide.".to_string());
    }
    let (x, y, w, h) = (x, y, w.min(s.w - x), h.min(s.h - y));
    if w == 0 || h == 0 {
        return Err("Zone vide.".to_string());
    }
    // Recopie de la zone.
    let mut crop = Vec::with_capacity((w * h * 4) as usize);
    for row in 0..h {
        let start = (((y + row) * s.w + x) * 4) as usize;
        crop.extend_from_slice(&s.rgba[start..start + (w * 4) as usize]);
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).max(64);
    // Agrandit une petite zone (texte fin) sans dépasser la limite du moteur.
    let long = w.max(h);
    let mut k = if long < 900 { (900 / long.max(1)).clamp(1, 4) } else { 1 };
    while k > 1 && (w * k > max_dim || h * k > max_dim) {
        k -= 1;
    }
    let (nw, nh) = (w * k, h * k);
    let mut img = if k > 1 { resize(&crop, w, h, nw, nh) } else { crop };
    let (mut nw, mut nh) = (nw, nh);
    // Trop grande pour le moteur : réduit pour tenir dans la limite.
    if nw > max_dim || nh > max_dim {
        let f = (max_dim as f32 / nw.max(nh) as f32).min(1.0);
        let (rw, rh) = (((nw as f32 * f) as u32).max(1), ((nh as f32 * f) as u32).max(1));
        img = resize(&img, nw, nh, rw, rh);
        nw = rw;
        nh = rh;
    }

    keep_com();
    recognize(&img, nw, nh)
}

/// Garde COM actif jusqu'à la fin du programme. L'éteindre après chaque lecture déchargerait le moteur
/// de Windows alors que la caisse `windows` garde des pointeurs vers lui : la lecture suivante planterait.
fn keep_com() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let mut cookie = null_mut();
        CoIncrementMTAUsage(&mut cookie);
    });
}

/// Langue utilisée par la reconnaissance : celle du profil, sinon la première installée.
pub fn language() -> Option<String> {
    keep_com();
    let tag = |e: &OcrEngine| e.RecognizerLanguage().ok().and_then(|l| l.LanguageTag().ok()).map(|t| t.to_string());
    if let Ok(e) = OcrEngine::TryCreateFromUserProfileLanguages() {
        if let Some(t) = tag(&e) {
            return Some(t);
        }
    }
    let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
    let first = langs.First().ok()?.Current().ok()?;
    let tag = first.LanguageTag().ok()?.to_string();
    (!tag.is_empty()).then_some(tag)
}

/// Met `text` dans le presse-papiers (Unicode). Faux si Windows refuse.
pub fn copy(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut w: Vec<u16> = text.encode_utf16().collect();
    w.push(0);
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return false;
        }
        let ok = (|| {
            if EmptyClipboard() == 0 {
                return false;
            }
            let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
            if h.is_null() {
                return false;
            }
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            GlobalUnlock(h);
            if SetClipboardData(CLIP_TEXT, h).is_null() {
                return false;
            }
            true
        })();
        CloseClipboard();
        ok
    }
}

/// Raccourcis proposés, dans l'ordre des index de `hotkey`.
pub const KEYS: [&str; 3] = ["Win+Maj+O", "Ctrl+Maj+F2", "Ctrl+Maj+F9"];

/// Raccourci global enregistré ; rendu (et fil arrêté) à la destruction.
pub struct Hotkey {
    tid: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        // Le fil rend lui-même le raccourci. Si le message ne part pas, ne pas l'attendre pour toujours.
        let sent = unsafe { PostThreadMessageW(self.tid, WM_QUIT, 0, 0) } != 0;
        if let Some(t) = self.thread.take().filter(|_| sent) {
            let _ = t.join();
        }
    }
}

/// Enregistre un raccourci global. Renvoie None si Windows ou un autre programme l'a déjà pris.
pub fn hotkey(key: usize, f: impl Fn() + Send + 'static) -> Option<Hotkey> {
    let (mods, vk): (HOT_KEY_MODIFIERS, u32) = match key {
        0 => (MOD_WIN | MOD_SHIFT, VK_O as u32),
        1 => (MOD_CONTROL | MOD_SHIFT, VK_F2 as u32),
        2 => (MOD_CONTROL | MOD_SHIFT, VK_F9 as u32),
        _ => return None,
    };
    let id = 0x4B40 + key as i32;
    let (tx, rx) = std::sync::mpsc::channel::<Option<u32>>();
    let thread = std::thread::spawn(move || unsafe {
        let tid = GetCurrentThreadId();
        // Force la création de la file de messages avant l'envoi de WM_QUIT.
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        if RegisterHotKey(null_mut(), id, mods, vk) == 0 {
            let _ = tx.send(None);
            return;
        }
        let _ = tx.send(Some(tid));
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_HOTKEY && msg.wParam as i32 == id {
                f();
            }
        }
        UnregisterHotKey(null_mut(), id);
    });
    match rx.recv() {
        Ok(Some(tid)) => Some(Hotkey { tid, thread: Some(thread) }),
        _ => {
            let _ = thread.join();
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::RECT;

    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Fabrique une image RGBA avec du texte dessiné par GDI (comme une capture d'écran).
    fn shot_with_text(text: &str, w: u32, h: u32) -> Shot {
        let dib = Dib::new(w as i32, h as i32).unwrap();
        unsafe {
            let brush = CreateSolidBrush(0x00FF_FFFF);
            let old = SelectObject(dib.dc, brush);
            let r = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            FillRect(dib.dc, &r, brush);
            SelectObject(dib.dc, old);
            DeleteObject(brush);
            let font = CreateFontW(-48, 0, 0, 0, 700, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, 5, 0, wide_str("Segoe UI").as_ptr());
            let old = SelectObject(dib.dc, font);
            SetBkColor(dib.dc, 0x00FF_FFFF);
            SetTextColor(dib.dc, 0x0000_0000);
            let t: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT { left: 16, top: 16, right: (w as i32) - 16, bottom: (h as i32) - 16 };
            DrawTextW(dib.dc, t.as_ptr(), t.len() as i32, &mut rc, DT_LEFT | DT_TOP | DT_SINGLELINE);
            SelectObject(dib.dc, old);
            DeleteObject(font);
        }
        let mut rgba = vec![255u8; (w * h * 4) as usize];
        for (out, px) in rgba.chunks_exact_mut(4).zip(dib.pixels().chunks_exact(4)) {
            out[0] = px[2];
            out[1] = px[1];
            out[2] = px[0];
        }
        Shot { x: 0, y: 0, w, h, rgba }
    }

    /// Texte du presse-papiers (pour le test seulement).
    fn clip_text() -> Option<String> {
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return None;
            }
            let mut out = None;
            if IsClipboardFormatAvailable(CLIP_TEXT) != 0 {
                let h = GetClipboardData(CLIP_TEXT);
                if !h.is_null() {
                    let p = GlobalLock(h) as *const u16;
                    if !p.is_null() {
                        let mut n = 0;
                        while *p.add(n) != 0 {
                            n += 1;
                        }
                        out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                        GlobalUnlock(h);
                    }
                }
            }
            CloseClipboard();
            out
        }
    }

    #[test]
    fn lit_une_image_de_texte() {
        if language().is_none() {
            return; // aucune langue installée : rien à tester ici
        }
        let shot = shot_with_text("Kiloctane 2026", 640, 120);
        let t = std::time::Instant::now();
        let text = read(&shot, 0, 0, 640, 120).expect("texte reconnu");
        if std::env::var_os("KILO_MESURE").is_some() {
            println!("OCR 640x120 en {:?}, langue {:?}, texte lu : {text:?}", t.elapsed(), language());
        }
        assert!(text.contains("Kiloctane"), "texte lu : {text:?}");
        // Chaque lecture de l'application a son propre fil, terminé avant la suivante.
        for _ in 0..3 {
            let again = std::thread::spawn(move || read(&shot_with_text("Kiloctane 2026", 640, 120), 0, 0, 640, 120)).join().unwrap();
            assert!(again.unwrap().contains("Kiloctane"));
        }
        // Zone hors de l'image ou vide : erreur claire, pas de panique.
        assert!(read(&shot, 640, 0, 10, 10).is_err());
        assert!(read(&shot, 0, 0, 0, 0).is_err());
    }

    #[test]
    fn copie_et_remet_le_presse_papiers() {
        let before = clip_text();
        // Une image ou des fichiers copiés par l'utilisateur ne pourraient pas être remis : ne pas y toucher.
        if before.is_none() && unsafe { CountClipboardFormats() } != 0 {
            return;
        }
        assert!(copy("Kiloctane été 42"));
        assert_eq!(clip_text().as_deref(), Some("Kiloctane été 42"));
        // Remise dans l'état où l'utilisateur l'avait laissé.
        match before {
            Some(ref t) => assert!(copy(t)),
            None => unsafe {
                if OpenClipboard(null_mut()) != 0 {
                    EmptyClipboard();
                    CloseClipboard();
                }
            },
        }
        assert_eq!(clip_text(), before);
    }

    #[test]
    fn raccourci_pris_puis_rendu() {
        // Un raccourci déjà pris renvoie None.
        if let Some(h) = hotkey(2, || {}) {
            assert!(hotkey(2, || {}).is_none());
            drop(h);
            // Rendu : on peut le reprendre.
            drop(hotkey(2, || {}));
        }
    }
}
