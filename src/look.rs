//! Réglages d'apparence et image de fond.
use crate::win::*;
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::core::{HSTRING, Result, w};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// 0 comme Windows, 1 clair, 2 sombre
    pub theme: i32,
    pub accent: i32,
    pub image: Option<PathBuf>,
    /// Visibilité de l'image, en %.
    pub show: i32,
    pub soft: bool,
    /// Lignes de détail du widget, un bit chacune.
    pub lines: i32,
    /// Opacité du widget, en %.
    pub opacity: i32,
}

/// Au-delà, le texte devient difficile à lire.
pub const SHOW_MAX: i32 = 50;
pub const OPACITY_MIN: i32 = 40;

impl Look {
    pub fn load() -> Self {
        let n = |name, min, max, default| reg_str(HKEY_CURRENT_USER, SETTINGS, name).and_then(|s| s.parse::<i32>().ok()).unwrap_or(default).clamp(min, max);
        Look {
            theme: n("Theme", 0, 2, 0),
            accent: n("Accent", 0, 4, 0),
            image: reg_str(HKEY_CURRENT_USER, SETTINGS, "Fond").filter(|s| !s.is_empty()).map(PathBuf::from),
            show: n("Visibilite", 5, SHOW_MAX, 25),
            soft: n("Flou", 0, 1, 1) == 1,
            lines: n("WidgetLignes", 0, 7, 7),
            opacity: n("WidgetOpacite", OPACITY_MIN, 100, 100),
        }
    }
    pub fn save(&self) {
        let image = self.image.as_ref().map_or(String::new(), |p| p.display().to_string());
        for (name, v) in [
            ("Theme", self.theme.to_string()),
            ("Accent", self.accent.to_string()),
            ("Fond", image),
            ("Visibilite", self.show.to_string()),
            ("Flou", (self.soft as i32).to_string()),
            ("WidgetLignes", self.lines.to_string()),
            ("WidgetOpacite", self.opacity.to_string()),
        ] {
            reg_set_str(HKEY_CURRENT_USER, SETTINGS, name, &v);
        }
    }
}

/// Fenêtre de choix d'une image. None si annulé.
pub fn pick() -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let kinds = [Common::COMDLG_FILTERSPEC { pszName: w!("Images"), pszSpec: w!("*.jpg;*.jpeg;*.png;*.bmp;*.webp;*.gif;*.tif;*.tiff;*.heic") }];
        d.SetFileTypes(&kinds).ok()?;
        d.Show(None).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(name.0.cast()));
        path
    }
}

/// Fond d'écran actuel de Windows.
pub fn wallpaper() -> Option<PathBuf> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let mut b = [0u16; 1024];
    unsafe { SystemParametersInfoW(SPI_GETDESKWALLPAPER, 1024, b.as_mut_ptr().cast(), 0) };
    Some(PathBuf::from(unwide(&b))).filter(|p| p.is_file())
}

/// Lit l'image à une taille raisonnable, quelle que soit celle du fichier.
pub fn load_image(path: &Path, soft: bool) -> Result<SharedPixelBuffer<Rgb8Pixel>> {
    const WIDTH: u32 = 1600;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let frame = f.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let fit = |max: u32| {
            let k = (max as f64 / w.max(h).max(1) as f64).min(1.0);
            (((w as f64 * k) as u32).max(1), ((h as f64 * k) as u32).max(1))
        };
        let scale = |from: &IWICBitmapSource, (w, h): (u32, u32), mode| -> Result<IWICBitmapSource> {
            let s = f.CreateBitmapScaler()?;
            s.Initialize(from, w, h, mode)?;
            windows::core::Interface::cast(&s)
        };
        // Convertir d'abord : tous les formats ne savent pas être redimensionnés.
        let c = f.CreateFormatConverter()?;
        c.Initialize(&frame, &GUID_WICPixelFormat24bppRGB, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut img: IWICBitmapSource = windows::core::Interface::cast(&c)?;
        if soft {
            // Réduire fortement puis agrandir : un flou qui ne coûte rien.
            img = scale(&img, fit(48), WICBitmapInterpolationModeFant)?;
            img = f.CreateBitmapFromSource(&img, WICBitmapCacheOnLoad).and_then(|b| windows::core::Interface::cast(&b))?;
        }
        let (w, h) = fit(WIDTH);
        let img = scale(&img, (w, h), if soft { WICBitmapInterpolationModeCubic } else { WICBitmapInterpolationModeFant })?;
        let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
        img.CopyPixels(std::ptr::null(), w * 3, out.make_mut_bytes())?;
        Ok(out)
    }
}

/// Clarté moyenne de l'image, de 0 à 1.
pub fn brightness(i: &SharedPixelBuffer<Rgb8Pixel>) -> f32 {
    let b = i.as_bytes();
    b.iter().map(|&x| x as u64).sum::<u64>() as f32 / b.len().max(1) as f32 / 255.0
}

#[test]
fn image_de_fond() {
    // L'icône du projet sert d'image d'essai.
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/kiloctane.png");
    for soft in [false, true] {
        let i = load_image(&p, soft).unwrap();
        assert!(i.width() > 0 && brightness(&i) > 0.0 && brightness(&i) < 1.0);
    }
    assert!(load_image(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml").as_path(), false).is_err());
}
