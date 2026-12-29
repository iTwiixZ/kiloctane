//! Nature d'un fichier, d'après son dossier puis son extension. Donne sa couleur à la carte des disques.

pub const NAMES: [&str; 8] = ["Jeux", "Vidéos", "Images, sons", "Archives", "Documents", "Programmes", "Système", "Autre"];
pub const GAME: u8 = 0;
pub const PROGRAM: u8 = 5;
pub const SYSTEM: u8 = 6;
pub const OTHER: u8 = 7;

/// Nature imposée par un dossier à tout ce qu'il contient ; `top` : à la racine du disque.
pub fn of_dir(name: &str, top: bool) -> Option<u8> {
    let n = name.to_lowercase();
    if top && (n.starts_with('$') || ["windows", "windows.old", "system volume information", "recovery", "boot", "efi", "perflogs"].contains(&n.as_str())) {
        return Some(SYSTEM);
    }
    const PLACES: &[&str] = &["steamapps", "steamlibrary", "xboxgames", "riot games", "epic games", "battle.net", "ubisoft game launcher", ".minecraft", "modifiablewindowsapps"];
    // shortcut: titres courants seulement, à compléter si un gros jeu hors lanceur reste gris.
    const TITLES: &[&str] = &["grand theft auto", "overwatch", "call of duty", "world of warcraft", "diablo", "valorant", "league of legends", "fortnite", "minecraft", "genshin impact", "star citizen"];
    if PLACES.contains(&n.as_str()) || TITLES.iter().any(|t| n.starts_with(t)) || n.split([' ', '-', '_']).any(|w| w == "jeux" || w == "games") {
        return Some(GAME);
    }
    if ["program files", "program files (x86)", "programdata", "appdata", "windowsapps", "node_modules", ".cargo", ".rustup", ".git"].contains(&n.as_str()) {
        return Some(PROGRAM);
    }
    None
}

pub fn of_file(name: &str) -> u8 {
    let ext = name.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    match ext.as_str() {
        "pak" | "ucas" | "utoc" | "vpk" | "rpf" | "forge" | "bsa" | "ba2" | "xvc" | "wad" => GAME,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "flv" | "mpg" | "mpeg" | "vob" | "m2ts" => 1,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "heic" | "webp" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "psd" | "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "wma" => 2,
        "zip" | "rar" | "7z" | "gz" | "xz" | "tar" | "bz2" | "zst" | "iso" | "img" | "cab" | "wim" | "vhd" | "vhdx" | "vmdk" => 3,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "txt" | "csv" | "epub" | "pst" | "ost" => 4,
        "exe" | "dll" | "msi" | "msix" | "lib" | "pdb" | "obj" | "o" | "a" | "rlib" | "rmeta" | "node" | "jar" | "apk" => PROGRAM,
        "sys" => SYSTEM,
        _ => OTHER,
    }
}

#[test]
fn nature_des_fichiers() {
    assert_eq!(of_dir("Windows", true), Some(SYSTEM));
    assert_eq!(of_dir("Windows", false), None);
    assert_eq!(of_dir("Jeux gamepass", true), Some(GAME));
    assert_eq!(of_dir("Photos", true), None);
    assert_eq!((of_file("Film.MKV"), of_file("sans extension")), (1, OTHER));
}
