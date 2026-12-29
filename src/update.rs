//! Mise à jour depuis GitHub : vérification de la dernière version publiée, téléchargement
//! vérifié par SHA-256 (BCrypt) et remplacement de l'exécutable sans perte.
use crate::scan;
use crate::speed::Http;
use crate::win::wide;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::*;

/// Dépôt GitHub (propriétaire/nom).
pub const REPO: &str = "iTwiixZ/kiloctane";

/// Taille maximale acceptée pour le nouveau programme : 64 Mo.
const MAX: u64 = 64 << 20;
/// Taille maximale de la réponse JSON de GitHub : 1 Mo.
const MAX_JSON: u64 = 1 << 20;
/// Nom du fichier publié dans la version GitHub.
const ASSET: &str = "kiloctane.exe";
/// Seul en-tête qui nous identifie : rien sur l'utilisateur ni sur son PC.
const AGENT: &str = "Kiloctane";
const ACCEPT_JSON: &str = "application/vnd.github+json";
const ACCEPT_BIN: &str = "application/octet-stream";

/// Une version publiée sur GitHub, prête à être proposée.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Numéro sans le « v » initial (ex. « 0.5.0 »).
    pub version: String,
    /// Notes de version (texte Markdown de GitHub, peut être vide).
    pub notes: String,
    /// Adresse HTTPS du fichier `kiloctane.exe`.
    pub url: String,
    /// Taille annoncée en octets (au plus 64 Mo).
    pub size: u64,
    /// Empreinte SHA-256 en hexadécimal minuscule (64 caractères), obligatoire.
    pub sha256: String,
}

// ---------- Versions ----------

/// « v0.5.0 » → [0, 5, 0]. Refuse tout ce qui n'est pas des nombres séparés par des points.
fn numbers(v: &str) -> Option<Vec<u64>> {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
    if v.is_empty() {
        return None;
    }
    let mut out = vec![];
    for part in v.split('.') {
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push(part.parse().ok()?);
    }
    Some(out)
}

/// Vrai si `a` est strictement plus récente que `b`, en comparant les nombres.
fn newer(a: &str, b: &str) -> Option<bool> {
    let (a, b) = (numbers(a)?, numbers(b)?);
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return Some(x > y);
        }
    }
    Some(false)
}

// ---------- Lecture stricte du JSON ----------

mod json {
    #[derive(Debug, PartialEq)]
    pub enum Json {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<Json>),
        Obj(Vec<(String, Json)>),
    }

    pub fn parse(s: &str) -> Result<Json, ()> {
        let mut p = Parser { s: s.as_bytes(), src: s, at: 0 };
        p.ws();
        let v = p.value(0)?;
        p.ws();
        (p.at == p.s.len()).then_some(v).ok_or(())
    }

    struct Parser<'a> {
        s: &'a [u8],
        src: &'a str,
        at: usize,
    }

    impl Parser<'_> {
        fn ws(&mut self) {
            while matches!(self.s.get(self.at), Some(b' ' | b'\n' | b'\r' | b'\t')) {
                self.at += 1;
            }
        }
        fn value(&mut self, depth: usize) -> Result<Json, ()> {
            if depth > 32 {
                return Err(());
            }
            match self.s.get(self.at) {
                Some(b'{') => self.object(depth),
                Some(b'[') => self.array(depth),
                Some(b'"') => Ok(Json::Str(self.string()?)),
                Some(b't') if self.s[self.at..].starts_with(b"true") => {
                    self.at += 4;
                    Ok(Json::Bool(true))
                }
                Some(b'f') if self.s[self.at..].starts_with(b"false") => {
                    self.at += 5;
                    Ok(Json::Bool(false))
                }
                Some(b'n') if self.s[self.at..].starts_with(b"null") => {
                    self.at += 4;
                    Ok(Json::Null)
                }
                Some(b'-' | b'0'..=b'9') => self.number(),
                _ => Err(()),
            }
        }
        fn object(&mut self, depth: usize) -> Result<Json, ()> {
            self.at += 1;
            let mut out = vec![];
            self.ws();
            if self.s.get(self.at) == Some(&b'}') {
                self.at += 1;
                return Ok(Json::Obj(out));
            }
            loop {
                self.ws();
                if self.s.get(self.at) != Some(&b'"') {
                    return Err(());
                }
                let key = self.string()?;
                self.ws();
                if self.s.get(self.at) != Some(&b':') {
                    return Err(());
                }
                self.at += 1;
                self.ws();
                let v = self.value(depth + 1)?;
                out.push((key, v));
                self.ws();
                match self.s.get(self.at) {
                    Some(b',') => self.at += 1,
                    Some(b'}') => {
                        self.at += 1;
                        return Ok(Json::Obj(out));
                    }
                    _ => return Err(()),
                }
            }
        }
        fn array(&mut self, depth: usize) -> Result<Json, ()> {
            self.at += 1;
            let mut out = vec![];
            self.ws();
            if self.s.get(self.at) == Some(&b']') {
                self.at += 1;
                return Ok(Json::Arr(out));
            }
            loop {
                self.ws();
                out.push(self.value(depth + 1)?);
                self.ws();
                match self.s.get(self.at) {
                    Some(b',') => self.at += 1,
                    Some(b']') => {
                        self.at += 1;
                        return Ok(Json::Arr(out));
                    }
                    _ => return Err(()),
                }
            }
        }
        fn string(&mut self) -> Result<String, ()> {
            self.at += 1; // guillemet ouvrant
            let mut out = String::new();
            loop {
                let c = self.src[self.at..].chars().next().ok_or(())?;
                self.at += c.len_utf8();
                match c {
                    '"' => return Ok(out),
                    '\\' => {
                        let e = *self.s.get(self.at).ok_or(())?;
                        self.at += 1;
                        match e {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{8}'),
                            b'f' => out.push('\u{c}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hi = self.hex4()?;
                                let cp = if (0xD800..=0xDBFF).contains(&hi) {
                                    // Paire de substitution.
                                    if self.s.get(self.at..self.at + 2) != Some(b"\\u") {
                                        return Err(());
                                    }
                                    self.at += 2;
                                    let lo = self.hex4()?;
                                    if !(0xDC00..=0xDFFF).contains(&lo) {
                                        return Err(());
                                    }
                                    0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                                } else if (0xDC00..=0xDFFF).contains(&hi) {
                                    return Err(());
                                } else {
                                    hi
                                };
                                out.push(char::from_u32(cp).ok_or(())?);
                            }
                            _ => return Err(()),
                        }
                    }
                    c if (c as u32) < 0x20 => return Err(()),
                    c => out.push(c),
                }
            }
        }
        fn hex4(&mut self) -> Result<u32, ()> {
            let mut v = 0u32;
            for _ in 0..4 {
                let c = *self.s.get(self.at).ok_or(())?;
                self.at += 1;
                v = v * 16 + (c as char).to_digit(16).ok_or(())?;
            }
            Ok(v)
        }
        fn number(&mut self) -> Result<Json, ()> {
            let start = self.at;
            if self.s.get(self.at) == Some(&b'-') {
                self.at += 1;
            }
            let digits = |p: &mut Self| {
                let st = p.at;
                while matches!(p.s.get(p.at), Some(b'0'..=b'9')) {
                    p.at += 1;
                }
                p.at - st
            };
            if digits(self) == 0 {
                return Err(());
            }
            if self.s.get(self.at) == Some(&b'.') {
                self.at += 1;
                if digits(self) == 0 {
                    return Err(());
                }
            }
            if matches!(self.s.get(self.at), Some(b'e' | b'E')) {
                self.at += 1;
                if matches!(self.s.get(self.at), Some(b'+' | b'-')) {
                    self.at += 1;
                }
                if digits(self) == 0 {
                    return Err(());
                }
            }
            let num: f64 = std::str::from_utf8(&self.s[start..self.at]).map_err(|_| ())?.parse().map_err(|_| ())?;
            if !num.is_finite() {
                return Err(());
            }
            Ok(Json::Num(num))
        }
    }
}

fn field<'a>(o: &'a [(String, json::Json)], key: &str) -> Option<&'a json::Json> {
    o.iter().find(|(n, _)| n == key).map(|(_, v)| v)
}

fn as_text(j: &json::Json) -> Option<&str> {
    match j {
        json::Json::Str(s) => Some(s),
        _ => None,
    }
}

// ---------- Adresses et HTTPS ----------

const BAD_URL: &str = "Adresse refusée : HTTPS seulement.";

/// « https://hôte/chemin » → (hôte, chemin). Refuse tout ce qui n'est pas HTTPS.
fn split_url(url: &str) -> Result<(String, String), String> {
    let scheme = url.get(..8).ok_or(BAD_URL)?;
    if !scheme.eq_ignore_ascii_case("https://") {
        return Err(BAD_URL.into());
    }
    let rest = &url[8..];
    if rest.is_empty() || rest.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '#' | '\\')) {
        return Err(BAD_URL.into());
    }
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(':') || host.contains('[') {
        return Err(BAD_URL.into());
    }
    Ok((host.to_string(), path.to_string()))
}

/// Redirection : chemin relatif sur le même hôte, ou adresse absolue HTTPS. Jamais HTTP.
fn redirect_target(host: &str, loc: &str) -> Result<String, String> {
    if loc.starts_with('/') && !loc.starts_with("//") {
        return Ok(format!("https://{host}{loc}"));
    }
    if loc.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        return Ok(loc.to_string());
    }
    Err("Redirection refusée : HTTPS seulement.".into())
}

/// Une requête GET HTTPS. `sink` reçoit le corps (200 seulement), au plus `limit` octets.
/// Renvoie (code, adresse de redirection, octets lus).
fn request_once(host: &str, path: &str, accept: &str, limit: u64, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(u32, Option<String>, u64), String> {
    let fail = || "Impossible de joindre le serveur de mise à jour (connexion, proxy ou certificat).".to_string();
    unsafe {
        let session = Http::new(WinHttpOpen(wide(AGENT).as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0)).ok_or_else(fail)?;
        WinHttpSetTimeouts(session.0, 10000, 10000, 15000, 20000);
        let conn = Http::new(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0)).ok_or_else(fail)?;
        let req = Http::new(WinHttpOpenRequest(conn.0, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE)).ok_or_else(fail)?;
        // Redirections gérées à la main pour n'accepter que HTTPS.
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(req.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), 4);
        let headers = wide(format!("Accept: {accept}\r\n"));
        if WinHttpSendRequest(req.0, headers.as_ptr(), u32::MAX, null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 {
            return Err(fail());
        }
        let (mut status, mut len) = (0u32, 4u32);
        if WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut len, null_mut()) == 0 {
            return Err(fail());
        }
        if status != 200 {
            let mut loc = None;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let mut b = [0u16; 2048];
                let mut n = (b.len() * 2) as u32;
                if WinHttpQueryHeaders(req.0, WINHTTP_QUERY_LOCATION, null(), b.as_mut_ptr().cast(), &mut n, null_mut()) != 0 {
                    loc = Some(crate::win::unwide(&b[..(n as usize / 2).min(b.len())]));
                }
            }
            return Ok((status, loc, 0));
        }
        let mut buf = vec![0u8; 64 << 10];
        let mut total = 0u64;
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err("Téléchargement interrompu : connexion perdue.".into());
            }
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > limit {
                return Err("Fichier reçu plus gros qu'annoncé : téléchargement refusé.".into());
            }
            sink(&buf[..n as usize])?;
        }
        Ok((status, None, total))
    }
}

/// GET HTTPS avec jusqu'à 5 redirections HTTPS. Renvoie le nombre d'octets reçus.
fn get(url: &str, accept: &str, limit: u64, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<u64, String> {
    let mut url = url.to_string();
    for _ in 0..5 {
        let (host, path) = split_url(&url)?;
        let (status, loc, total) = request_once(&host, &path, accept, limit, sink)?;
        match status {
            200 => return Ok(total),
            301 | 302 | 303 | 307 | 308 => {
                let loc = loc.filter(|s| !s.is_empty()).ok_or("Redirection sans adresse.".to_string())?;
                url = redirect_target(&host, &loc)?;
            }
            403 => return Err("GitHub a refusé la requête (trop d'essais ?).".into()),
            404 => return Err("Ressource introuvable sur GitHub (404).".into()),
            _ => return Err(format!("Le serveur de mise à jour a répondu par le code {status}.")),
        }
    }
    Err("Trop de redirections.".into())
}

// ---------- Empreinte SHA-256 (BCrypt) ----------

struct Sha256 {
    alg: BCRYPT_ALG_HANDLE,
    hash: BCRYPT_HASH_HANDLE,
    len: u32,
    /// Mémoire de travail de `hash`, à garder en vie autant que lui.
    _object: Vec<u8>,
}

impl Sha256 {
    fn new() -> Option<Self> {
        unsafe {
            let mut alg: BCRYPT_ALG_HANDLE = null_mut();
            if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, null(), 0) != 0 {
                return None;
            }
            let prop = |name: *const u16| -> Option<u32> {
                let mut v = 0u32;
                let mut got = 0u32;
                (BCryptGetProperty(alg, name, (&mut v as *mut u32).cast(), 4, &mut got, 0) == 0 && got == 4).then_some(v)
            };
            let (Some(len), Some(obj_len)) = (prop(BCRYPT_HASH_LENGTH), prop(BCRYPT_OBJECT_LENGTH)) else {
                BCryptCloseAlgorithmProvider(alg, 0);
                return None;
            };
            let mut object = vec![0u8; obj_len as usize];
            let mut hash: BCRYPT_HASH_HANDLE = null_mut();
            if BCryptCreateHash(alg, &mut hash, object.as_mut_ptr(), obj_len, null(), 0, 0) != 0 {
                BCryptCloseAlgorithmProvider(alg, 0);
                return None;
            }
            Some(Sha256 { alg, hash, len, _object: object })
        }
    }
    fn update(&mut self, data: &[u8]) -> bool {
        data.is_empty() || unsafe { BCryptHashData(self.hash, data.as_ptr(), data.len() as u32, 0) == 0 }
    }
    fn finish(&mut self) -> Option<String> {
        let mut digest = vec![0u8; self.len as usize];
        if unsafe { BCryptFinishHash(self.hash, digest.as_mut_ptr(), self.len, 0) } != 0 {
            return None;
        }
        Some(digest.iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe {
            if !self.hash.is_null() {
                BCryptDestroyHash(self.hash);
            }
            if !self.alg.is_null() {
                BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

#[cfg(test)]
fn sha256_hex(data: &[u8]) -> Option<String> {
    let mut s = Sha256::new()?;
    if !s.update(data) {
        return None;
    }
    s.finish()
}

// ---------- Réponse de GitHub ----------

fn valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Lit la réponse de GitHub et construit la version à proposer, ou constate qu'on est à jour.
fn parse_release(body: &str, current: &str) -> Result<Option<Release>, String> {
    const BAD: &str = "Réponse de GitHub illisible.";
    let root = json::parse(body).map_err(|_| BAD.to_string())?;
    let json::Json::Obj(fields) = root else { return Err(BAD.into()) };
    let tag = field(&fields, "tag_name").and_then(as_text).ok_or("La version publiée n'a pas de numéro.")?;
    let version = tag.trim();
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version).to_string();
    if numbers(&version).is_none() {
        return Err(format!("Le numéro de version publié « {tag} » est illisible."));
    }
    numbers(current).ok_or("La version actuelle de Kiloctane est illisible.")?;
    // Jamais de retour à une version plus ancienne ; à jour ou en avance : rien à faire.
    if !newer(&version, current).unwrap_or(false) {
        return Ok(None);
    }
    let notes = match field(&fields, "body") {
        None | Some(json::Json::Null) => String::new(),
        Some(json::Json::Str(s)) => s.clone(),
        Some(_) => return Err(BAD.into()),
    };
    let Some(json::Json::Arr(assets)) = field(&fields, "assets") else {
        return Err("La version publiée ne contient pas de fichiers.".into());
    };
    let mut asset = None;
    for a in assets {
        if let json::Json::Obj(f) = a {
            if field(f, "name").and_then(as_text) == Some(ASSET) {
                asset = Some(f);
                break;
            }
        }
    }
    let Some(asset) = asset else {
        return Err(format!("La version publiée ne contient pas le fichier {ASSET}."));
    };
    let digest = field(asset, "digest").and_then(as_text).unwrap_or("");
    let hex = digest.strip_prefix("sha256:").or_else(|| digest.strip_prefix("SHA256:")).unwrap_or("");
    if digest.is_empty() {
        return Err("Empreinte SHA-256 absente dans la version publiée : mise à jour refusée.".into());
    }
    if !valid_digest(hex) {
        return Err("Empreinte SHA-256 illisible dans la version publiée : mise à jour refusée.".into());
    }
    let size = match field(asset, "size") {
        Some(json::Json::Num(n)) if *n >= 0.0 && n.fract() == 0.0 => *n as u64,
        _ => return Err("Taille du fichier publié illisible.".into()),
    };
    let url = field(asset, "browser_download_url").and_then(as_text).ok_or("Adresse de téléchargement absente dans la version publiée.")?;
    // Seulement un fichier publié par ce dépôt.
    if !url.starts_with(&format!("https://github.com/{REPO}/releases/download/")) {
        return Err("Adresse de téléchargement inattendue : mise à jour refusée.".into());
    }
    let release = Release { version, notes, url: url.to_string(), size, sha256: hex.to_ascii_lowercase() };
    validate_release(&release)?;
    Ok(Some(release))
}

/// Contrôles locaux, refaits au moment d'installer : rien d'invalide ne part sur le réseau.
fn validate_release(r: &Release) -> Result<(), String> {
    split_url(&r.url).map_err(|_| "Adresse de téléchargement refusée : HTTPS seulement.".to_string())?;
    if !valid_digest(&r.sha256) {
        return Err("Empreinte SHA-256 invalide : mise à jour refusée.".into());
    }
    if r.size == 0 || r.size > MAX {
        return Err("Taille du fichier invalide (limite 64 Mo) : mise à jour refusée.".into());
    }
    Ok(())
}

// ---------- Vérification du fichier et remplacement ----------

/// Vrai si le fichier commence par un en-tête PE valide (« MZ » puis « PE\0\0 »).
fn is_pe(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut dos = [0u8; 64];
    if f.read_exact(&mut dos).is_err() || &dos[..2] != b"MZ" {
        return false;
    }
    let at = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    let mut sig = [0u8; 4];
    f.seek(SeekFrom::Start(at)).is_ok() && f.read_exact(&mut sig).is_ok() && &sig == b"PE\0\0"
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Télécharge dans `temp`, vérifie taille, empreinte et en-tête PE. Ne remplace jamais l'exe.
fn download(r: &Release, p: &scan::Progress, temp: &Path) -> Result<(), String> {
    let mut file = std::fs::File::create(temp).map_err(|_| "Le dossier de Kiloctane n'est pas modifiable : rien n'a été changé.".to_string())?;
    let mut sha = Sha256::new().ok_or("Impossible de préparer la vérification SHA-256.")?;
    let mut received = 0u64;
    p.done.store(0, Relaxed);
    p.total.store(r.size, Relaxed);
    let res = get(&r.url, ACCEPT_BIN, r.size, &mut |chunk| {
        if p.cancel.load(Relaxed) {
            return Err("Mise à jour annulée.".into());
        }
        received += chunk.len() as u64;
        if received > r.size {
            return Err("Le fichier reçu dépasse la taille annoncée : rien n'a été changé.".into());
        }
        file.write_all(chunk).map_err(|_| "Écriture impossible (disque plein ?) : rien n'a été changé.".to_string())?;
        if !sha.update(chunk) {
            return Err("Vérification SHA-256 impossible.".into());
        }
        p.done.store(received, Relaxed);
        Ok(())
    });
    // Ferme le fichier avant toute autre manipulation.
    drop(file);
    if let Err(e) = res {
        return Err(if p.cancel.load(Relaxed) { "Mise à jour annulée.".into() } else { e });
    }
    if received != r.size {
        return Err("Taille reçue différente de la taille annoncée : rien n'a été changé.".into());
    }
    let digest = sha.finish().ok_or("Vérification SHA-256 impossible.")?;
    if digest != r.sha256.to_ascii_lowercase() {
        return Err("Empreinte SHA-256 différente de celle publiée : fichier refusé, rien n'a été changé.".into());
    }
    if !is_pe(temp) {
        return Err("Le fichier téléchargé n'est pas un programme Windows : rien n'a été changé.".into());
    }
    Ok(())
}

/// Remplace `exe` par `temp` : l'ancien devient `old`, remis en place si la pose échoue.
fn replace_files(temp: &Path, exe: &Path, old: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(old);
    std::fs::rename(exe, old).map_err(|_| "Impossible de renommer le programme en cours : rien n'a été changé.".to_string())?;
    if std::fs::rename(temp, exe).is_err() {
        return match std::fs::rename(old, exe) {
            Ok(()) => Err("Le nouveau programme n'a pas pu être mis en place ; l'ancien a été remis à sa place. Rien n'a changé.".to_string()),
            Err(_) => Err(format!(
                "Le nouveau programme n'a pas pu être mis en place et l'ancien n'a pas pu être remis. L'ancien est dans {} et le nouveau dans {}.",
                old.display(),
                temp.display()
            )),
        };
    }
    Ok(())
}

// ---------- Fonctions publiques ----------

/// Interroge la dernière version publiée. `Ok(None)` : déjà à jour (ou version publiée plus ancienne).
pub fn check() -> Result<Option<Release>, String> {
    let api = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut body = Vec::new();
    get(&api, ACCEPT_JSON, MAX_JSON, &mut |chunk| {
        body.extend_from_slice(chunk);
        Ok(())
    })?;
    let text = String::from_utf8(body).map_err(|_| "Réponse de GitHub illisible.".to_string())?;
    parse_release(&text, env!("CARGO_PKG_VERSION"))
}

/// Télécharge, vérifie (taille, SHA-256, PE) puis remplace l'exécutable sans perte.
/// En cas d'annulation ou d'erreur, rien n'est remplacé (ou l'ancien est remis en place).
pub fn install(r: &Release, p: &scan::Progress) -> Result<(), String> {
    validate_release(r)?;
    if p.cancel.load(Relaxed) {
        return Err("Mise à jour annulée.".into());
    }
    let exe = std::env::current_exe().map_err(|_| "Chemin de Kiloctane introuvable : rien n'a été changé.".to_string())?;
    let temp = sibling(&exe, ".nouveau");
    let old = sibling(&exe, ".ancien");
    if let Err(e) = download(r, p, &temp) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    let res = replace_files(&temp, &exe, &old);
    if res.is_err() && exe.exists() {
        let _ = std::fs::remove_file(&temp);
    }
    res
}

/// Relance le nouveau programme (même chemin, mêmes arguments) puis ferme celui-ci.
pub fn restart() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match std::process::Command::new(&exe).args(args).spawn() {
        Ok(_) => std::process::exit(0),
        Err(_) => false,
    }
}

/// Efface l'ancien exécutable resté après une mise à jour ; à appeler au démarrage.
pub fn clean_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(sibling(&exe, ".ancien"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiloctane-update-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn release_json(digest: &str, url: &str, size: u64) -> String {
        format!(
            r#"{{
  "tag_name": "v0.5.0",
  "body": "Nouveautés :\n- recherche instantanée \"rapide\"\n- corrections \u00e9t\u00e9",
  "draft": false,
  "assets": [
    {{"name": "notes.txt", "size": 10, "digest": null}},
    {{"name": "kiloctane.exe", "size": {size}, "digest": "{digest}", "browser_download_url": "{url}"}}
  ]
}}"#
        )
    }

    #[test]
    fn versions_comparees_en_nombres() {
        assert_eq!(numbers("v0.5.0"), Some(vec![0, 5, 0]));
        assert_eq!(numbers("V1.2"), Some(vec![1, 2]));
        assert_eq!(numbers("abc"), None);
        assert_eq!(numbers("1..2"), None);
        assert_eq!(numbers(""), None);
        assert_eq!(newer("0.10.0", "0.9.0"), Some(true));
        assert_eq!(newer("0.5.0", "0.5.0"), Some(false));
        assert_eq!(newer("0.5", "0.5.0"), Some(false));
        assert_eq!(newer("0.4.9", "0.5.0"), Some(false), "jamais de retour en arrière");
        assert_eq!(newer("v1.0", "0.9.9"), Some(true));
        assert_eq!(newer("1.0.0.1", "1.0.0"), Some(true));
        assert_eq!(newer("1.0", "abc"), None);
    }

    #[test]
    fn lecture_du_json_de_github() {
        let url = "https://github.com/iTwiixZ/kiloctane/releases/download/v0.5.0/kiloctane.exe";
        let json = release_json(&format!("sha256:{DIGEST}"), url, 1234);
        let r = parse_release(&json, "0.4.0").unwrap().expect("version proposée");
        assert_eq!(r.version, "0.5.0");
        assert_eq!(r.size, 1234);
        assert_eq!(r.sha256, DIGEST);
        assert_eq!(r.url, url);
        assert_eq!(r.notes, "Nouveautés :\n- recherche instantanée \"rapide\"\n- corrections été");
        // Un fichier hébergé ailleurs est refusé, même en HTTPS.
        let elsewhere = release_json(&format!("sha256:{DIGEST}"), "https://github.com/autre/kiloctane/releases/download/v0.5.0/kiloctane.exe", 1234);
        assert!(parse_release(&elsewhere, "0.4.0").unwrap_err().contains("inattendue"));
        // Déjà à jour, ou version publiée plus ancienne : rien à faire.
        assert_eq!(parse_release(&json, "0.5.0").unwrap(), None);
        assert_eq!(parse_release(&json, "0.6.0").unwrap(), None);
        assert_eq!(parse_release(&json, "0.4.10").unwrap().unwrap().version, "0.5.0");

        // Sans empreinte : refus.
        let no_digest = json.replace(&format!("\"digest\": \"sha256:{DIGEST}\""), "\"digest\": null");
        let e = parse_release(&no_digest, "0.4.0").unwrap_err();
        assert!(e.contains("Empreinte SHA-256 absente"), "{e}");
        // Empreinte d'un autre type ou abîmée : refus.
        let bad_alg = json.replace("sha256:", "sha512:");
        assert!(parse_release(&bad_alg, "0.4.0").unwrap_err().contains("illisible"));
        let short = json.replace(DIGEST, "abcd");
        assert!(parse_release(&short, "0.4.0").unwrap_err().contains("illisible"));
        // JSON abîmé : échec propre.
        for cut in [0, 10, json.len() / 2] {
            assert!(parse_release(&json[..cut], "0.4.0").is_err());
        }
        assert!(parse_release(&json.replace("}", ""), "0.4.0").is_err());
        assert!(parse_release("[]", "0.4.0").is_err());
        // Fichier absent, trop gros, adresse non HTTPS.
        let no_file = json.replace("\"kiloctane.exe\"", "\"autre.exe\"");
        assert!(parse_release(&no_file, "0.4.0").unwrap_err().contains("kiloctane.exe"));
        let big = release_json(&format!("sha256:{DIGEST}"), url, MAX + 1);
        assert!(parse_release(&big, "0.4.0").unwrap_err().contains("64 Mo"));
        let http = release_json(&format!("sha256:{DIGEST}"), "http://example.com/kiloctane.exe", 1234);
        assert!(parse_release(&http, "0.4.0").is_err());
        // Numéro de version illisible.
        assert!(parse_release(&json.replace("v0.5.0", "v0.5.x"), "0.4.0").unwrap_err().contains("illisible"));
    }

    #[test]
    fn adresses_https_et_redirections() {
        assert_eq!(split_url("https://api.github.com/repos/a/b/releases/latest").unwrap(), ("api.github.com".into(), "/repos/a/b/releases/latest".into()));
        for bad in ["http://github.com/x", "https://", "https://exemple.com/a http", "https://a@github.com/x", "ftp://github.com/x"] {
            assert!(split_url(bad).is_err(), "{bad}");
        }
        assert_eq!(redirect_target("github.com", "/next").unwrap(), "https://github.com/next");
        assert_eq!(redirect_target("github.com", "https://objects.githubusercontent.com/x").unwrap(), "https://objects.githubusercontent.com/x");
        assert!(redirect_target("github.com", "http://objets.example/x").is_err());
        assert!(redirect_target("github.com", "//objets.example/x").is_err());
    }

    #[test]
    fn empreinte_sha256_connue() {
        // Empreintes SHA-256 connues de « abc » et de la chaîne vide.
        assert_eq!(sha256_hex(b"abc").unwrap(), DIGEST);
        assert_eq!(sha256_hex(b"").unwrap(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        // Un flux coupé en morceaux donne la même empreinte.
        let mut s = Sha256::new().unwrap();
        assert!(s.update(b"a") && s.update(b"") && s.update(b"bc"));
        assert_eq!(s.finish().unwrap(), DIGEST);
    }

    #[test]
    fn en_tete_pe_reconnu() {
        let d = temp_dir("pe");
        let p = d.join("faux.exe");
        std::fs::write(&p, b"pas un programme").unwrap();
        assert!(!is_pe(&p));
        let mut pe = vec![0u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&64u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        std::fs::write(&p, &pe).unwrap();
        assert!(is_pe(&p));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn remplacement_et_retour_arriere() {
        // Remplacement normal : l'ancien va dans .ancien, le nouveau prend sa place.
        let d = temp_dir("remplace");
        let exe = d.join("kiloctane.exe");
        let temp = sibling(&exe, ".nouveau");
        let old = sibling(&exe, ".ancien");
        std::fs::write(&exe, b"ancien").unwrap();
        std::fs::write(&temp, b"nouveau").unwrap();
        replace_files(&temp, &exe, &old).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"nouveau");
        assert_eq!(std::fs::read(&old).unwrap(), b"ancien");
        assert!(!temp.exists());
        std::fs::remove_dir_all(&d).unwrap();

        // Le nouveau manque : la pose échoue et l'ancien est remis en place.
        let d = temp_dir("retour");
        let exe = d.join("kiloctane.exe");
        let temp = sibling(&exe, ".nouveau");
        let old = sibling(&exe, ".ancien");
        std::fs::write(&exe, b"ancien").unwrap();
        let e = replace_files(&temp, &exe, &old).unwrap_err();
        assert!(e.contains("l'ancien a été remis à sa place"), "{e}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"ancien");
        assert!(!old.exists());
        std::fs::remove_dir_all(&d).unwrap();

        // Programme en cours impossible à renommer (ici absent) : erreur claire, rien de changé.
        let d = temp_dir("absent");
        let exe = d.join("kiloctane.exe");
        let temp = sibling(&exe, ".nouveau");
        let old = sibling(&exe, ".ancien");
        std::fs::write(&temp, b"nouveau").unwrap();
        assert!(replace_files(&temp, &exe, &old).unwrap_err().contains("rien n'a été changé"));
        assert!(!exe.exists() && !old.exists() && temp.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn installation_refusee_avant_reseau() {
        let p = scan::Progress::default();
        let ok_url = "https://github.com/iTwiixZ/kiloctane/releases/download/v0.5.0/kiloctane.exe";
        let base = |url: &str, size: u64, sha: &str| Release { version: "0.5.0".into(), notes: String::new(), url: url.into(), size, sha256: sha.into() };
        // Adresse HTTP : refusée sans rien télécharger.
        assert!(install(&base("http://example.com/kiloctane.exe", 100, DIGEST), &p).unwrap_err().contains("HTTPS"));
        // Empreinte invalide : refusée.
        assert!(install(&base(ok_url, 100, "abcd"), &p).unwrap_err().contains("Empreinte"));
        // Taille nulle ou trop grosse : refusée.
        assert!(install(&base(ok_url, 0, DIGEST), &p).is_err());
        assert!(install(&base(ok_url, MAX + 1, DIGEST), &p).unwrap_err().contains("64 Mo"));
        // Annulation demandée : arrêt avant le réseau.
        p.cancel.store(true, Relaxed);
        assert!(install(&base(ok_url, 100, DIGEST), &p).unwrap_err().contains("annulée"));
    }
}
