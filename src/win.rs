//! Petits emballages communs autour de l'API Windows.
use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Registry::*;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Texte jusqu'au premier zéro.
pub fn unwide(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

pub fn u16_at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes(x.try_into().unwrap()))
}
pub fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()))
}
pub fn u64_at(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// Tampon aligné sur 8 octets : les structures Windows y sont relues par pointeur.
pub struct Buf(Vec<u64>);
impl Buf {
    pub fn new(bytes: usize) -> Self {
        Buf(vec![0; bytes.div_ceil(8)])
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 8) }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.0.len() * 8) }
    }
}

pub struct Handle(pub HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Rend transparente une fenêtre de ce programme, reconnue à son titre.
pub fn set_opacity(title: &str, percent: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let h = FindWindowW(null(), wide(title).as_ptr());
        let mut pid = 0;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == std::process::id() && percent < 100 {
            SetWindowLongPtrW(h, GWL_EXSTYLE, GetWindowLongPtrW(h, GWL_EXSTYLE) | WS_EX_LAYERED as isize);
            SetLayeredWindowAttributes(h, 0, (percent * 255 / 100) as u8, LWA_ALPHA);
        }
    }
}

pub fn path_of(pid: u32) -> String {
    use windows_sys::Win32::System::Threading::*;
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() { String::new() } else { process_path(&Handle(h)) }
}

/// Fichier d'un processus ouvert, vide si Windows refuse.
pub fn process_path(h: &Handle) -> String {
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    let ok = unsafe { windows_sys::Win32::System::Threading::QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut n) };
    if ok != 0 { unwide(&buf) } else { String::new() }
}

/// Ouvre un disque ou un volume (`\\.\C:`, `\\.\PhysicalDrive0`).
pub fn open_device(path: &str, access: u32) -> Option<Handle> {
    let h = unsafe {
        CreateFileW(wide(path).as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
    };
    (h != INVALID_HANDLE_VALUE).then_some(Handle(h))
}

pub fn ioctl(h: &Handle, code: u32, input: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut n = 0u32;
    let ok = unsafe {
        DeviceIoControl(h.0, code, input.as_ptr().cast(), input.len() as u32, out.as_mut_ptr().cast(), out.len() as u32, &mut n, null_mut())
    };
    (ok != 0).then_some(n as usize)
}

pub fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

/// `verb` : "open" ou "runas". Renvoie faux si Windows ou l'utilisateur refuse.
pub fn shell_execute(verb: &str, file: &OsStr, args: &str) -> bool {
    let r = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(null_mut(), wide(verb).as_ptr(), wide(file).as_ptr(), wide(args).as_ptr(), null(), 1)
    };
    r as isize > 32
}

/// Programme de Windows par son chemin complet : son seul nom pourrait désigner un faux posé à côté de Kiloctane.
pub fn system(name: &str) -> std::path::PathBuf {
    let mut b = [0u16; 260];
    unsafe { windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW(b.as_mut_ptr(), 260) };
    std::path::Path::new(&unwide(&b)).join(name)
}

/// Ouvre un fichier comme un double-clic, jamais avec les droits administrateur de Kiloctane.
pub fn open(path: &std::path::Path) -> bool {
    use std::os::windows::process::CommandExt;
    if !is_admin() {
        return shell_execute("open", path.as_os_str(), "");
    }
    // L'Explorateur déjà ouvert, lui sans droits, s'en charge.
    let mut arg = std::ffi::OsString::from("\"");
    arg.push(path);
    arg.push("\"");
    std::process::Command::new(system("explorer.exe")).raw_arg(arg).spawn().is_ok()
}

/// Montre un fichier ou dossier sélectionné dans l'Explorateur.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let mut arg = std::ffi::OsString::from("/select,\"");
    arg.push(path);
    arg.push("\"");
    let _ = std::process::Command::new(system("explorer.exe")).raw_arg(arg).spawn();
}

// ---------- Registre ----------

/// Réglages de Kiloctane, dans HKEY_CURRENT_USER.
pub const SETTINGS: &str = r"Software\Kiloctane";

fn reg_raw(root: HKEY, key: &str, name: &str, flags: u32) -> Option<Vec<u8>> {
    let (k, v) = (wide(key), wide(name));
    let mut len = 0u32;
    unsafe {
        if RegGetValueW(root, k.as_ptr(), v.as_ptr(), flags, null_mut(), null_mut(), &mut len) != 0 {
            return None;
        }
        let mut b = vec![0u8; len as usize];
        if RegGetValueW(root, k.as_ptr(), v.as_ptr(), flags, null_mut(), b.as_mut_ptr().cast::<c_void>(), &mut len) != 0 {
            return None;
        }
        b.truncate(len as usize);
        Some(b)
    }
}

pub fn reg_str(root: HKEY, key: &str, name: &str) -> Option<String> {
    let b = reg_raw(root, key, name, RRF_RT_REG_SZ)?;
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(unwide(&w).trim().to_string())
}
pub fn reg_bin(root: HKEY, key: &str, name: &str) -> Option<Vec<u8>> {
    reg_raw(root, key, name, RRF_RT_REG_BINARY)
}

pub fn reg_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    Some(u32_at(&reg_raw(root, key, name, RRF_RT_REG_DWORD)?, 0))
}
pub fn reg_multi(root: HKEY, key: &str, name: &str) -> Option<Vec<String>> {
    let b = reg_raw(root, key, name, RRF_RT_REG_MULTI_SZ)?;
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
}
pub fn reg_set_multi(root: HKEY, key: &str, name: &str, v: &[String]) -> bool {
    let b: Vec<u8> = v.iter().flat_map(wide).chain(Some(0)).flat_map(|c| c.to_le_bytes()).collect();
    reg_set(root, key, name, REG_MULTI_SZ, &b)
}

pub fn reg_set(root: HKEY, key: &str, name: &str, kind: u32, data: &[u8]) -> bool {
    unsafe { RegSetKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), kind, data.as_ptr().cast(), data.len() as u32) == 0 }
}
pub fn reg_set_str(root: HKEY, key: &str, name: &str, value: &str) -> bool {
    let b: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
    reg_set(root, key, name, REG_SZ, &b)
}

/// Noms des sous-clés.
pub fn reg_keys(root: HKEY, key: &str) -> Vec<String> {
    let mut out = vec![];
    unsafe {
        let mut h: HKEY = null_mut();
        if RegOpenKeyExW(root, wide(key).as_ptr(), 0, KEY_READ, &mut h) != 0 {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut n = 256;
            if RegEnumKeyExW(h, i, name.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) != 0 {
                break;
            }
            out.push(unwide(&name));
        }
        RegCloseKey(h);
    }
    out
}
pub fn reg_delete(root: HKEY, key: &str, name: &str) {
    unsafe { RegDeleteKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr()) };
}

/// Noms et textes des valeurs d'une clé.
pub fn reg_values(root: HKEY, key: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    unsafe {
        let mut h: HKEY = null_mut();
        if RegOpenKeyExW(root, wide(key).as_ptr(), 0, KEY_READ, &mut h) != 0 {
            return out;
        }
        for i in 0.. {
            let mut name = vec![0u16; 16384];
            let mut n = name.len() as u32;
            let r = RegEnumValueW(h, i, name.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut());
            if r != 0 {
                break;
            }
            let name = String::from_utf16_lossy(&name[..n as usize]);
            // RRF_RT_REG_SZ développe aussi les REG_EXPAND_SZ.
            if let Some(v) = reg_str(root, key, &name) {
                out.push((name, v));
            }
        }
        RegCloseKey(h);
    }
    out
}

// ---------- Volumes ----------

#[derive(Clone, Debug)]
pub struct Volume {
    pub letter: char,
    pub label: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
}

pub fn volumes() -> Vec<Volume> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = (b'A' + i) as char;
            let root = wide(format!("{letter}:\\"));
            unsafe {
                // 2 = amovible, 3 = fixe ; les lecteurs réseau et CD sont ignorés.
                if !matches!(GetDriveTypeW(root.as_ptr()), 2 | 3) {
                    return None;
                }
                let (mut total, mut free) = (0u64, 0u64);
                if GetDiskFreeSpaceExW(root.as_ptr(), null_mut(), &mut total, &mut free) == 0 || total == 0 {
                    return None;
                }
                let (mut label, mut fs) = ([0u16; 64], [0u16; 32]);
                GetVolumeInformationW(root.as_ptr(), label.as_mut_ptr(), 64, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), 32);
                Some(Volume { letter, label: unwide(&label), fs: unwide(&fs), total, free })
            }
        })
        .collect()
}

// ---------- Mise en forme ----------

/// Taille à la française, en unités binaires comme l'Explorateur.
pub fn size(b: u64) -> String {
    const U: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1000.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    let s = if i == 0 || v >= 100.0 { format!("{v:.0}") } else if v >= 10.0 { format!("{v:.1}") } else { format!("{v:.2}") };
    format!("{} {}", s.replace('.', ","), U[i])
}

/// Jour d'une date de fichier, à l'heure du PC : « 29/12/2026 ».
pub fn day(t: std::time::SystemTime) -> String {
    use windows_sys::Win32::System::Time::*;
    // Les dates de Windows comptent depuis 1601 par pas de 100 ns.
    let since = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64 / 100) + 116_444_736_000_000_000;
    let f = FILETIME { dwLowDateTime: since as u32, dwHighDateTime: (since >> 32) as u32 };
    let (mut utc, mut here) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&f, &mut utc);
        SystemTimeToTzSpecificLocalTime(null(), &utc, &mut here);
    }
    format!("{:02}/{:02}/{}", here.wDay, here.wMonth, here.wYear)
}

/// 1234567 → « 1 234 567 »
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

#[test]
fn mise_en_forme() {
    assert_eq!(size(0), "0 o");
    assert_eq!(size(1536), "1,50 Ko");
    assert_eq!(size(1000 * 1024 * 1024), "0,98 Go");
    assert_eq!(count(1234567), "1\u{a0}234\u{a0}567");
    assert_eq!(count(12), "12");
    // Midi UTC : le même jour partout en Europe.
    assert_eq!(day(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_767_009_600)), "29/12/2025");
}
