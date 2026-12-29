//! Sonde de température du processeur : un service Windows qui lit ce seul nombre par le pilote signé
//! PawnIO et le publie. Lui seul a les droits élevés ; l'application et le widget n'en ont pas besoin.
use crate::win::*;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::*;
use windows_sys::core::{HRESULT, PCSTR, PWSTR};

const NAME: &str = "KiloctaneSonde";
/// Clé en mémoire seulement : rien n'est écrit sur le disque.
const KEY: &str = r"SOFTWARE\KiloctaneSonde";
const PERIOD: Duration = Duration::from_millis(1500);

// ---------- Côté application ----------

/// Dernière température publiée, si elle est récente.
pub fn read() -> Option<f32> {
    decode(&reg_bin(HKEY_LOCAL_MACHINE, KEY, "Valeur")?, unsafe { GetTickCount64() } as u32)
}

fn decode(b: &[u8], now: u32) -> Option<f32> {
    (b.len() == 8 && now.wrapping_sub(u32_at(b, 4)) < 6000).then(|| f32::from_bits(u32_at(b, 0)))
}

/// Raison du dernier échec de lecture, en code Windows.
pub fn error() -> Option<u32> {
    reg_dword(HKEY_LOCAL_MACHINE, KEY, "Erreur").filter(|&e| e != 0)
}

pub fn driver() -> bool {
    library().is_some_and(|p| p.exists())
}

pub fn installed() -> bool {
    target().is_some_and(|p| p.exists())
}

/// Lu dans le registre de la machine : l'environnement, lui, peut être modifié sans être administrateur.
fn program_files() -> Option<PathBuf> {
    reg_str(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion", "ProgramFilesDir").map(PathBuf::from)
}
fn library() -> Option<PathBuf> {
    Some(program_files()?.join(r"PawnIO\PawnIOLib.dll"))
}
/// Dans Program Files : un service aux droits élevés ne doit pas pouvoir être remplacé par n'importe qui.
fn target() -> Option<PathBuf> {
    Some(program_files()?.join(r"Kiloctane\sonde.exe"))
}

/// Demande les droits administrateur, installe la sonde (et le pilote s'il manque), attend la première mesure.
pub fn activate() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if !driver() {
        // winget vérifie l'empreinte de l'installeur officiel et demande lui-même les droits.
        let _ = std::process::Command::new("winget")
            .args(["install", "--id", "namazso.PawnIO", "--exact", "--silent", "--disable-interactivity", "--accept-package-agreements", "--accept-source-agreements"])
            .creation_flags(0x0800_0000)
            .status();
        if !driver() {
            return Err("Le pilote PawnIO n'a pas pu être installé. Il se télécharge sur pawnio.eu ; réessayer ensuite.".into());
        }
    }
    elevated("--installer-sonde")?;
    for _ in 0..40 {
        if read().is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(error().map_or("La sonde n'a pas démarré.".into(), |e| format!("La sonde tourne mais ce processeur n'a pas pu être lu (code {e:08X}).")))
}

pub fn deactivate() -> Result<(), String> {
    elevated("--retirer-sonde")?;
    for _ in 0..40 {
        if !installed() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("La sonde n'a pas pu être retirée.".into())
}

fn elevated(arg: &str) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if shell_execute("runas", me.as_os_str(), arg) { Ok(()) } else { Err("Autorisation administrateur refusée.".into()) }
}

// ---------- Installation, en administrateur ----------

struct Service(SC_HANDLE);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager() -> Service {
    Service(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_ALL_ACCESS) })
}

fn stop(m: &Service) -> Option<Service> {
    let s = Service(unsafe { OpenServiceW(m.0, wide(NAME).as_ptr(), SERVICE_ALL_ACCESS) });
    if s.0.is_null() {
        return None;
    }
    let mut st = SERVICE_STATUS::default();
    unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut st) };
    for _ in 0..50 {
        if unsafe { QueryServiceStatus(s.0, &mut st) } == 0 || st.dwCurrentState == SERVICE_STOPPED {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(s)
}

/// L'exe d'un service arrêté reste verrouillé un court instant.
fn retry<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..20 {
        if let Ok(x) = f() {
            return Ok(x);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

pub fn install() -> bool {
    let (Some(exe), Ok(me)) = (target(), std::env::current_exe()) else { return false };
    let m = manager();
    if m.0.is_null() {
        return false;
    }
    let old = stop(&m);
    if std::fs::create_dir_all(exe.parent().unwrap()).is_err() || retry(|| std::fs::copy(&me, &exe)).is_err() {
        return false;
    }
    let command = wide(format!("\"{}\" --sonde", exe.display()));
    unsafe {
        let s = old.unwrap_or_else(|| {
            Service(CreateServiceW(
                m.0,
                wide(NAME).as_ptr(),
                wide("Kiloctane : température du processeur").as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_IGNORE,
                command.as_ptr(),
                null(),
                null_mut(),
                wide("PawnIO\0").as_ptr(),
                null(),
                null(),
            ))
        });
        !s.0.is_null() && StartServiceW(s.0, 0, null()) != 0
    }
}

pub fn remove() {
    let m = manager();
    if m.0.is_null() {
        return;
    }
    if let Some(s) = stop(&m) {
        unsafe { DeleteService(s.0) };
    }
    unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, wide(KEY).as_ptr()) };
    if let Some(exe) = target() {
        let _ = retry(|| std::fs::remove_file(&exe));
        let _ = std::fs::remove_dir(exe.parent().unwrap());
    }
}

// ---------- Service ----------

static STOP: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub fn serve() {
    let mut name = wide(NAME);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
}

unsafe extern "system" fn control(code: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    if matches!(code, SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN) {
        *STOP.0.lock().unwrap() = true;
        STOP.1.notify_all();
    }
    NO_ERROR
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let h = unsafe { RegisterServiceCtrlHandlerExW(wide(NAME).as_ptr(), Some(control), null()) };
    let state = |s| {
        let st = SERVICE_STATUS { dwServiceType: SERVICE_WIN32_OWN_PROCESS, dwCurrentState: s, dwControlsAccepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN, ..Default::default() };
        unsafe { SetServiceStatus(h, &st) };
    };
    state(SERVICE_RUNNING);
    unsafe {
        let mut k: HKEY = null_mut();
        if RegCreateKeyExW(HKEY_LOCAL_MACHINE, wide(KEY).as_ptr(), 0, null(), REG_OPTION_VOLATILE, KEY_WRITE, null(), &mut k, null_mut()) == 0 {
            RegCloseKey(k);
        }
    }
    let mut probe = None;
    loop {
        let r = match &probe {
            Some(p) => Probe::temp(p),
            None => Probe::open().and_then(|p| {
                let t = p.temp();
                probe = Some(p);
                t
            }),
        };
        match r {
            Ok(t) => {
                let b: Vec<u8> = t.to_bits().to_le_bytes().into_iter().chain((unsafe { GetTickCount64() } as u32).to_le_bytes()).collect();
                reg_set(HKEY_LOCAL_MACHINE, KEY, "Valeur", REG_BINARY, &b);
            }
            Err(e) => {
                probe = None;
                reg_set(HKEY_LOCAL_MACHINE, KEY, "Erreur", REG_DWORD, &(e as u32).to_le_bytes());
            }
        }
        let g = STOP.0.lock().unwrap();
        if *STOP.1.wait_timeout_while(g, PERIOD, |stop| !*stop).unwrap().0 {
            break;
        }
    }
    state(SERVICE_STOPPED);
}

// ---------- Lecture par PawnIO ----------

type Open = unsafe extern "system" fn(*mut HANDLE) -> HRESULT;
type Load = unsafe extern "system" fn(HANDLE, *const u8, usize) -> HRESULT;
type Execute = unsafe extern "system" fn(HANDLE, PCSTR, *const u64, usize, *mut u64, usize, *mut usize) -> HRESULT;
type Close = unsafe extern "system" fn(HANDLE) -> HRESULT;

struct Probe {
    handle: HANDLE,
    execute: Execute,
    close: Close,
    amd: bool,
}

impl Drop for Probe {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle) };
    }
}

fn check(r: HRESULT) -> Result<(), i32> {
    if r < 0 { Err(r) } else { Ok(()) }
}

impl Probe {
    fn open() -> Result<Self, i32> {
        let path = library().ok_or(E_FAIL)?;
        unsafe {
            // Jamais libérée : une seule bibliothèque pour la vie du service.
            let lib = LoadLibraryExW(wide(&path).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return Err(GetLastError() as i32);
            }
            let find = |n: PCSTR| GetProcAddress(lib, n).ok_or(E_NOINTERFACE);
            let (open, load) = (find(c"pawnio_open".as_ptr().cast())?, find(c"pawnio_load".as_ptr().cast())?);
            let (execute, close) = (find(c"pawnio_execute".as_ptr().cast())?, find(c"pawnio_close".as_ptr().cast())?);
            let (open, load) = (std::mem::transmute::<_, Open>(open), std::mem::transmute::<_, Load>(load));
            let mut handle = null_mut();
            check(open(&mut handle))?;
            let amd = is_amd();
            let p = Probe { handle, execute: std::mem::transmute::<_, Execute>(execute), close: std::mem::transmute::<_, Close>(close), amd };
            let module: &[u8] = if amd { include_bytes!("../assets/pawnio/AMDFamily17.bin") } else { include_bytes!("../assets/pawnio/IntelMSR.bin") };
            check(load(p.handle, module.as_ptr(), module.len()))?;
            Ok(p)
        }
    }

    fn call(&self, name: &std::ffi::CStr, arg: u64) -> Result<u64, i32> {
        let (mut out, mut n) = (0u64, 0usize);
        check(unsafe { (self.execute)(self.handle, name.as_ptr().cast(), &arg, 1, &mut out, 1, &mut n) })?;
        if n == 1 { Ok(out) } else { Err(E_FAIL) }
    }

    fn temp(&self) -> Result<f32, i32> {
        let t = if self.amd {
            // Le bus PCI est partagé avec les autres logiciels de mesure : chacun son tour.
            let lock = Handle(unsafe { CreateMutexW(null(), 0, wide(r"Global\Access_PCI").as_ptr()) });
            let got = !lock.0.is_null() && matches!(unsafe { WaitForSingleObject(lock.0, 500) }, WAIT_OBJECT_0 | WAIT_ABANDONED);
            if !got {
                return Err(E_FAIL);
            }
            let v = self.call(c"ioctl_read_smn", 0x59800);
            unsafe { ReleaseMutex(lock.0) };
            amd_temp(v? as u32)
        } else {
            // 0x1A2 : limite du processeur ; 0x1B1 : écart avant cette limite, puce entière.
            intel_temp(self.call(c"ioctl_read_msr", 0x1A2)?, self.call(c"ioctl_read_msr", 0x1B1)?)
        };
        if t > 5.0 && t < 125.0 { Ok(t) } else { Err(E_FAIL) }
    }
}

fn intel_temp(target: u64, status: u64) -> f32 {
    ((target >> 16) & 0xFF) as f32 - ((status >> 16) & 0x7F) as f32
}

// shortcut: les Ryzen 1600X à 2700X et vieux Threadripper affichent 10 à 27 °C de trop, à corriger si l'un d'eux sert.
fn amd_temp(v: u32) -> f32 {
    let shifted = v & 1 << 19 != 0 || v >> 16 & 3 == 3;
    (v >> 21) as f32 / 8.0 - if shifted { 49.0 } else { 0.0 }
}

fn is_amd() -> bool {
    reg_str(HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "VendorIdentifier").is_some_and(|v| v == "AuthenticAMD")
}

#[test]
fn calcule_la_temperature() {
    assert_eq!(intel_temp(100 << 16, 58 << 16 | 1 << 31), 42.0);
    assert_eq!(amd_temp(400 << 21), 50.0);
    assert_eq!(amd_temp(800 << 21 | 1 << 19), 51.0);
    let b = |t: f32, at: u32| [t.to_bits().to_le_bytes(), at.to_le_bytes()].concat();
    assert_eq!(decode(&b(42.0, 1000), 2500), Some(42.0));
    // Sonde arrêtée : la dernière valeur ne doit pas rester affichée.
    assert_eq!(decode(&b(42.0, 1000), 9000), None);
    assert_eq!(decode(&b(42.0, u32::MAX - 500), 500), Some(42.0));
    assert_eq!(decode(&[], 0), None);
}
