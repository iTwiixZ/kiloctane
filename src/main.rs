// Pas de console derrière la fenêtre.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod about;
mod checkup;
mod clean;
mod diag;
mod disks;
mod dup;
mod install;
mod kind;
mod live;
mod look;
mod measures;
mod miner;
mod net;
mod ocr;
mod pagefile;
mod probe;
mod remove;
mod scan;
mod search;
mod sensors;
mod software;
mod speed;
mod startup;
mod update;
mod win;

use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

slint::include_modules!();

enum Ask {
    Stop(live::App),
    Clean,
    Install,
    /// Élément, chemin, et pour un doublon la copie qui reste.
    Remove(u32, std::path::PathBuf, Option<std::path::PathBuf>),
    Pagefile(char),
    Suspect(miner::Process),
    Uninstall(software::Software),
    Update,
}

/// État côté Rust, touché uniquement depuis le fil de l'interface.
#[derive(Default)]
struct State {
    volumes: Vec<win::Volume>,
    progress: Option<Arc<scan::Progress>>,
    tree: Option<scan::Tree>,
    current: u32,
    /// Durée et remarques de l'analyse, après le total.
    note: String,
    map: (f32, f32),
    apps: Vec<live::App>,
    startup: Vec<startup::Entry>,
    clean: Vec<Option<Vec<(String, u64)>>>,
    checked: Vec<bool>,
    /// Lignes du nettoyage dépliées.
    opened: Vec<bool>,
    ask: Option<Ask>,
    ping: Option<Arc<AtomicBool>>,
    speed: Option<Arc<AtomicBool>>,
    suspects: Vec<miner::Suspect>,
    pagefiles: Vec<pagefile::File>,
    live: Option<std::thread::Thread>,
    points: Vec<checkup::Point>,
    software: Vec<software::Software>,
    dup: Option<Arc<dup::Progress>>,
    /// Groupes de doublons (numéros dans l'arbre) ; None tant qu'ils n'ont pas été cherchés.
    copies: Option<Vec<Vec<u32>>>,
    widget: Option<Widget>,
    place: (i32, i32),
    look: Option<look::Look>,
    index: Option<Arc<search::Index>>,
    indexed: Option<std::time::Instant>,
    /// Lecture des noms en cours.
    indexing: Option<Arc<scan::Progress>>,
    /// Recherche en cours : une nouvelle frappe l'arrête.
    finding: Option<Arc<AtomicBool>>,
    found: Vec<search::Found>,
    history: measures::History,
    curve: (f32, f32),
    hotkey: Option<ocr::Hotkey>,
    aim: Option<Viseur>,
    release: Option<update::Release>,
    /// Description des programmes déjà vus, par nom.
    roles: std::collections::HashMap<String, SharedString>,
}

thread_local!(static STATE: RefCell<State> = RefCell::default());

fn state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(f)
}

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Fait le travail à côté, puis rend le résultat au fil de l'interface.
fn background<T: Send + 'static>(ui: &Fenetre, work: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(Fenetre, T) + Send + 'static) {
    let ui = ui.as_weak();
    std::thread::spawn(move || {
        let r = work();
        let _ = ui.upgrade_in_event_loop(move |ui| then(ui, r));
    });
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--diag") => {
            if let Some(mut f) = args.get(2).and_then(|f| std::fs::File::create(f).ok()) {
                diag::report(&mut f, args.get(3).map_or("", |s| s));
            }
            return Ok(());
        }
        Some("--sonde") => {
            probe::serve();
            return Ok(());
        }
        Some("--installer-sonde") => {
            probe::install();
            return Ok(());
        }
        Some("--retirer-sonde") => {
            probe::remove();
            return Ok(());
        }
        Some("--desinstaller") => {
            install::uninstall();
            return Ok(());
        }
        _ => {}
    }

    // Rendu logiciel : aucune mémoire vidéo prise aux jeux, et marche sans pilote graphique.
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    let ui = Fenetre::new()?;
    let app = ui.global::<App>();
    app.set_admin(win::is_admin());
    app.set_installe(install::installed());

    app.set_widget_auto(install::autostart());

    state(|s| s.look = Some(look::Look::load()));
    show_look(&ui);
    load_background(&ui);
    wire(&ui);
    set_hotkey(&ui, saved_hotkey());
    update::clean_old();
    install::refresh_version();
    app.set_version(env!("CARGO_PKG_VERSION").into());
    app.set_maj_auto(setting("MajAuto").as_deref() != Some("0"));
    app.set_maj_etat("Pas encore vérifié".into());
    if args.iter().any(|a| a == "--widget") {
        open_widget(&ui)?;
        let end = slint::run_event_loop();
        free_hotkey();
        return end;
    }
    let page = args.iter().skip_while(|a| *a != "--page").nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
    open_page(&ui, page);
    if app.get_maj_auto() && setting("MajVue").as_deref() != Some(&win::day(std::time::SystemTime::now())) {
        check_update(&ui, true);
    }
    let end = ui.run();
    free_hotkey();
    end
}

/// Avant la fin du programme : le fil du raccourci ne peut plus être attendu pendant la fermeture.
fn free_hotkey() {
    drop(state(|s| s.hotkey.take()));
}

/// Remplace la grande fenêtre par le widget.
fn open_widget(ui: &Fenetre) -> Result<(), slint::PlatformError> {
    let w = Widget::new()?;
    let weak = ui.as_weak();
    w.on_agrandir(move || {
        let ui = weak.unwrap();
        let page = ui.global::<App>().get_page();
        open_page(&ui, page);
        let _ = ui.show();
        close_widget();
    });
    w.on_fermer(close_widget);
    let weak = ui.as_weak();
    w.on_activer(move || {
        background(&weak.unwrap(), probe::activate, |ui, r| {
            show_sensor(&ui);
            if let Err(e) = r {
                // Le widget n'a pas la place d'expliquer : la page Apparence le fait.
                open_page(&ui, 8);
                ui.global::<App>().set_capteur_etat(e.into());
                let _ = ui.show();
                close_widget();
            }
        });
    });
    if let Some((x, y)) = win::reg_str(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, "Widget")
        .and_then(|s| s.split_once(',').and_then(|(x, y)| Some((x.parse::<i32>().ok()?, y.parse::<i32>().ok()?))))
        .filter(|&(x, y)| on_screen(x, y))
    {
        w.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    let look = state(|s| s.look.clone()).unwrap();
    let t = w.global::<T>();
    t.invoke_appliquer(look.theme);
    t.set_accent(look.accent);
    w.set_lignes(list((0..3).map(|i| look.lines >> i & 1 == 1).collect()));
    w.show()?;
    // La fenêtre Windows n'existe qu'au tour suivant.
    Timer::single_shot(Duration::from_millis(30), move || win::set_opacity("Widget Kiloctane", look.opacity));
    // L'analyse gardée en mémoire ne sert plus : le widget reste léger pendant un jeu.
    if state(|s| s.progress.is_none() && s.dup.is_none()) {
        forget_scan(ui);
    }
    forget_index(ui);
    ui.hide()?;
    state(|s| s.widget = Some(w));
    wake_live(ui);
    Ok(())
}

fn close_widget() {
    if let Some(w) = state(|s| s.widget.take()) {
        let _ = w.hide();
        // Libéré au tour suivant : c'est un de ses boutons qui nous appelle.
        Timer::single_shot(Duration::ZERO, move || drop(w));
    }
}

/// Un écran a pu être débranché depuis la dernière fois.
fn on_screen(x: i32, y: i32) -> bool {
    use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::*};
    unsafe { !MonitorFromPoint(POINT { x: x + 100, y: y + 60 }, MONITOR_DEFAULTTONULL).is_null() }
}

fn forget_scan(ui: &Fenetre) {
    state(|s| {
        s.tree = None;
        s.copies = None;
    });
    let a = ui.global::<App>();
    a.set_resultat(false);
    a.set_elements(Default::default());
    a.set_cases(Default::default());
    a.set_copies(Default::default());
}

// ---------- Apparence ----------

fn show_look(ui: &Fenetre) {
    let Some(l) = state(|s| s.look.clone()) else { return };
    let (a, t) = (ui.global::<App>(), ui.global::<T>());
    t.invoke_appliquer(l.theme);
    t.set_accent(l.accent);
    a.set_theme(l.theme);
    a.set_visibilite(l.show);
    a.set_adoucir(l.soft);
    a.set_widget_lignes(list((0..3).map(|i| l.lines >> i & 1 == 1).collect()));
    a.set_widget_opacite(l.opacity);
}

fn change_look(ui: &Fenetre, f: impl FnOnce(&mut look::Look)) {
    state(|s| {
        if let Some(l) = &mut s.look {
            f(l);
            l.save();
        }
    });
    show_look(ui);
}

/// Charge l'image de fond, ou la retire s'il n'y en a pas.
fn load_background(ui: &Fenetre) {
    let Some(l) = state(|s| s.look.clone()) else { return };
    let Some(path) = l.image.clone() else {
        let a = ui.global::<App>();
        a.set_a_image(false);
        ui.global::<T>().set_image(false);
        a.set_image(Default::default());
        a.set_image_nom("Aucune".into());
        return;
    };
    let from = path.clone();
    background(ui, move || look::load_image(&from, l.soft), move |ui, r| {
        // Un autre choix a pu être fait pendant la lecture.
        if state(|s| s.look.as_ref().is_none_or(|n| n.image.as_ref() != Some(&path) || n.soft != l.soft)) {
            return;
        }
        let a = ui.global::<App>();
        let ok = r.is_ok();
        a.set_image_nom(if ok { path.file_name().unwrap_or_default().to_string_lossy().as_ref().into() } else { format!("Illisible : {}", path.display()).into() });
        a.set_image_clarte(r.as_ref().map_or(0.5, look::brightness));
        a.set_image(r.map(slint::Image::from_rgb8).unwrap_or_default());
        a.set_a_image(ok);
        ui.global::<T>().set_image(ok);
    });
}

fn show_sensor(ui: &Fenetre) {
    let a = ui.global::<App>();
    let on = probe::installed();
    let text = match (sensors::cpu_temp(), on) {
        (Some(t), true) => format!("{t:.0} °C, lue par Kiloctane."),
        (Some(t), false) => format!("{t:.0} °C, transmise par le logiciel de mesure ouvert. Activer la lecture pour s'en passer."),
        (None, true) => probe::error().map_or("En attente de la première mesure.".into(), |e| format!("Ce processeur n'a pas pu être lu (code {e:08X}).")),
        (None, false) if probe::driver() => "Installe une petite sonde qui la lit en arrière-plan. Windows demandera une autorisation, une seule fois.".into(),
        (None, false) => "Installe le pilote signé PawnIO (en acceptant sa licence) et une petite sonde qui la lit en arrière-plan. Windows demandera deux autorisations, une seule fois.".into(),
    };
    a.set_capteur_etat(text.into());
    a.set_capteur(on);
    a.set_capteur_lu(sensors::cpu_temp().is_some());
}

fn wire(ui: &Fenetre) {
    let app = ui.global::<App>();
    // Raccourci : chaque action reçoit la fenêtre.
    macro_rules! on {
        ($set:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            app.$set(move |$($a),*| { let $ui = weak.unwrap(); $body; });
        }};
    }
    on!(on_ouvrir_page, |ui, p| open_page(&ui, p));
    on!(on_relancer_admin, |ui| {
        let page = ui.global::<App>().get_page();
        if std::env::current_exe().is_ok_and(|e| win::shell_execute("runas", e.as_os_str(), &format!("--page {page}"))) {
            let _ = slint::quit_event_loop();
        }
    });
    on!(on_installer, |ui| ask(&ui, Ask::Install, "Installer Kiloctane ?", "Copie le programme dans votre profil et l'ajoute au menu Démarrer. Il se désinstalle depuis les Paramètres Windows.", "Installer"));
    on!(on_confirmer, |ui| confirmed(&ui, false));
    on!(on_confirmer_autre, |ui| confirmed(&ui, true));

    on!(on_refaire_bilan, |ui| checkup(&ui));
    on!(on_deplier, |ui, i| {
        let m = ui.global::<App>().get_disques();
        if let Some(mut d) = m.row_data(i as usize) {
            d.ouvert = !d.ouvert;
            m.set_row_data(i as usize, d);
        }
    });

    on!(on_analyser, |ui, i| start_scan(&ui, i as usize));
    on!(on_annuler, |_ui| state(|s| s.progress.iter().for_each(|p| p.cancel.store(true, Relaxed))));
    on!(on_entrer, |ui, id| {
        let id = id as u32;
        let dir = state(|s| s.tree.as_ref().is_some_and(|t| t.nodes[id as usize].dir));
        if dir {
            state(|s| s.current = id);
            show_folder(&ui);
        } else {
            select(&ui, id as i32);
        }
    });
    on!(on_remonter, |ui| {
        state(|s| s.current = s.tree.as_ref().map_or(0, |t| if s.current == 0 { 0 } else { t.nodes[s.current as usize].parent }));
        show_folder(&ui);
    });
    on!(on_changer_vue, |ui, view| {
        ui.global::<App>().set_vue(view);
        if view == 2 { find_dup(&ui) } else { show_folder(&ui) }
    });
    on!(on_annuler_doublons, |ui| {
        stop_dup(&ui);
        ui.global::<App>().set_vue(0);
        show_folder(&ui);
    });
    on!(on_jeter_copie, |ui, id| ask_copy(&ui, id as u32));

    on!(on_masquer, |ui, i| {
        if let Some(k) = state(|s| visible(s).get(i as usize).map(|p| p.key.to_string())) {
            set_muted(&[muted(), vec![k]].concat());
            show_points(&ui);
        }
    });
    on!(on_reafficher, |ui| {
        set_muted(&[]);
        show_points(&ui);
    });

    on!(on_lister_logiciels, |ui| show_software(&ui));
    on!(on_desinstaller, |ui, i| {
        if let Some(s) = state(|s| s.software.get(i as usize).cloned()) {
            let title = format!("Désinstaller {} ?", s.name);
            ask(&ui, Ask::Uninstall(s), &title, "Ouvre le désinstalleur de ce logiciel. Cliquer ensuite sur Actualiser pour mettre la liste à jour.", "Désinstaller");
        }
    });

    on!(on_choisir_theme, |ui, i| change_look(&ui, |l| l.theme = i));
    on!(on_choisir_accent, |ui, i| change_look(&ui, |l| l.accent = i));
    on!(on_regler_visibilite, |ui, v| change_look(&ui, |l| l.show = v));
    on!(on_regler_opacite, |ui, v| change_look(&ui, |l| l.opacity = v));
    on!(on_basculer_ligne, |ui, i| change_look(&ui, |l| l.lines ^= 1 << i));
    on!(on_basculer_adoucir, |ui| {
        change_look(&ui, |l| l.soft ^= true);
        load_background(&ui);
    });
    on!(on_retirer_image, |ui| {
        change_look(&ui, |l| l.image = None);
        load_background(&ui);
    });
    on!(on_fond_windows, |ui| match look::wallpaper() {
        Some(p) => {
            change_look(&ui, |l| l.image = Some(p));
            load_background(&ui);
        }
        None => ui.global::<App>().set_message("Windows n'affiche pas d'image de fond en ce moment".into()),
    });
    // À côté : la fenêtre de choix a sa propre boucle, qui gênerait la nôtre.
    on!(on_choisir_image, |ui| background(&ui, look::pick, |ui, p| {
        if p.is_some() {
            change_look(&ui, |l| l.image = p);
            load_background(&ui);
        }
    }));
    on!(on_basculer_capteur, |ui| {
        let on = probe::installed();
        let a = ui.global::<App>();
        a.set_capteur_occupe(true);
        a.set_capteur_etat("En cours. Répondre à la demande de Windows.".into());
        background(&ui, move || if on { probe::deactivate() } else { probe::activate() }, |ui, r| {
            show_sensor(&ui);
            let a = ui.global::<App>();
            a.set_capteur_occupe(false);
            if let Err(e) = r {
                a.set_capteur_etat(e.into());
            }
        });
    });

    on!(on_ouvrir_widget, |ui| if let Err(e) = open_widget(&ui) {
        ui.global::<App>().set_message(format!("Widget impossible à ouvrir : {e}").into());
    });
    on!(on_basculer_widget_auto, |ui| {
        let a = ui.global::<App>();
        let ok = install::set_autostart(!a.get_widget_auto());
        a.set_widget_auto(install::autostart());
        a.set_message(if ok { "" } else { "Windows a refusé le changement" }.into());
    });
    on!(on_montrer, |ui| {
        let i = ui.global::<App>().get_choisi();
        if let Some(p) = state(|s| s.tree.as_ref().map(|t| t.path(if i < 0 { s.current } else { i as u32 }))) {
            win::reveal(&p);
        }
    });
    on!(on_carte, |ui, w, h| {
        state(|s| s.map = (w, h));
        show_map(&ui);
    });
    on!(on_autre_disque, |ui| {
        stop_dup(&ui);
        forget_scan(&ui);
        show_volumes(&ui);
    });

    on!(on_supprimer, |ui| ask_remove(&ui));

    on!(on_reduire_echange, |ui, i| {
        if let Some(f) = state(|s| s.pagefiles.get(i as usize).cloned()) {
            let text = format!("Windows recréera ce fichier à 1 Go au prochain redémarrage, ce qui rendra environ {}. Les fichiers d'échange des autres disques prennent le relais. Le réglage actuel est gardé et peut être remis.", win::size(f.size.saturating_sub(1 << 30)));
            ask(&ui, Ask::Pagefile(f.letter), &format!("Réduire le fichier d'échange de {}: ?", f.letter), &text, "Réduire");
        }
    });
    on!(on_retablir_echange, |ui| pagefile_done(&ui, pagefile::restore()));
    on!(on_effacer_echange, |ui| pagefile_done(&ui, pagefile::set_wipe(!ui.global::<App>().get_echange_efface())));

    on!(on_chercher_mineurs, |ui| search_miners(&ui));
    on!(on_montrer_suspect, |_ui, i| {
        if let Some(p) = state(|s| s.suspects.get(i as usize).map(|x| x.process.path.clone())).filter(|p| !p.is_empty()) {
            win::reveal(p.as_ref());
        }
    });
    on!(on_arreter_suspect, |ui, i| {
        if let Some(p) = state(|s| s.suspects.get(i as usize).map(|x| x.process.clone())) {
            let title = format!("Arrêter {} ?", p.name);
            ask(&ui, Ask::Suspect(p), &title, "Arrête ce programme sans l'effacer. S'il revient, regarder dans Démarrage et lancer l'antivirus.", "Arrêter");
        }
    });

    on!(on_mesurer_debit, |ui| toggle_speed(&ui));

    on!(on_trier, |ui, by_cpu| {
        ui.global::<App>().set_par_cpu(by_cpu);
        show_apps(&ui);
    });
    on!(on_arreter, |ui, name| {
        if let Some(a) = state(|s| s.apps.iter().find(|a| a.name == name.as_str()).cloned()) {
            let text = "Ce qui n'est pas enregistré dans ce programme sera perdu.";
            ask(&ui, Ask::Stop(a), &format!("Arrêter {name} ?"), text, "Arrêter");
        }
    });

    on!(on_basculer_lancement, |ui, i| {
        let ok = state(|s| s.startup.get(i as usize).is_some_and(|e| startup::set(e, !e.enabled)));
        let a = ui.global::<App>();
        a.set_message(if ok { "" } else { "Windows a refusé le changement" }.into());
        // Changer la ligne en place : la liste ne saute pas sous la souris.
        if ok {
            state(|s| s.startup[i as usize].enabled ^= true);
            let m = a.get_lancements();
            if let Some(mut l) = m.row_data(i as usize) {
                l.actif = !l.actif;
                m.set_row_data(i as usize, l);
            }
            startup_summary(&ui);
        }
    });

    on!(on_cocher, |ui, i| {
        state(|s| s.checked[i as usize] ^= true);
        show_clean(&ui);
    });
    on!(on_expliquer, |ui, i| {
        state(|s| s.opened[i as usize] ^= true);
        show_clean(&ui);
    });
    on!(on_nettoyer, |ui| {
        let names: Vec<&str> = state(|s| clean::targets().iter().zip(&s.checked).filter(|x| *x.1).map(|x| x.0.name).collect());
        ask(&ui, Ask::Clean, "Supprimer ces fichiers ?", &format!("{}.\nLa suppression est définitive.", names.join(", ")), "Supprimer");
    });

    on!(on_basculer_ping, |ui| toggle_ping(&ui));

    on!(on_choisir_mesure, |ui, key| {
        ui.global::<App>().set_mesure_cle(key);
        show_measures(&ui);
    });
    on!(on_dessiner_courbe, |ui, w, h| {
        state(|s| s.curve = (w, h));
        show_measures(&ui);
    });
    on!(on_effacer_extremes, |ui| {
        state(|s| s.history.clear_extremes());
        show_measures(&ui);
    });

    on!(on_indexer, |ui| build_index(&ui));
    on!(on_chercher, |ui, q| find(&ui, q.to_string(), false));
    on!(on_ouvrir_trouve, |ui, i| if let Some(p) = found(i) {
        let ok = win::open(&p);
        ui.global::<App>().set_message(if ok { "" } else { "Windows n'a pas pu ouvrir ce fichier" }.into());
    });
    on!(on_montrer_trouve, |_ui, i| if let Some(p) = found(i) { win::reveal(&p) });
    on!(on_copier_trouve, |ui, i| if let Some(p) = found(i) {
        copied(&ui, ocr::copy(&p.display().to_string()), "Chemin copié");
    });

    on!(on_viser, |ui| {
        // La fenêtre cacherait ce qu'on veut lire : la réduire, et attendre la fin de l'animation.
        ui.window().set_minimized(true);
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(350), move || aim(&weak.unwrap(), true));
    });
    on!(on_licences, |ui| {
        // Le texte voyage dans l'exe, seul fichier distribué.
        let f = std::env::temp_dir().join("Kiloctane - licences.txt");
        let ok = std::fs::write(&f, include_str!("../LICENCES.md")).is_ok() && win::open(&f);
        ui.global::<App>().set_message(if ok { "" } else { "Licences impossibles à ouvrir" }.into());
    });
    on!(on_chercher_maj, |ui| check_update(&ui, false));
    on!(on_basculer_maj_auto, |ui| {
        let a = ui.global::<App>();
        a.set_maj_auto(!a.get_maj_auto());
        set_setting("MajAuto", if a.get_maj_auto() { "1" } else { "0" });
    });
    on!(on_installer_maj, |ui| {
        if let Some((version, notes)) = state(|s| s.release.as_ref().map(|r| (r.version.clone(), r.notes.clone()))) {
            // Les notes viennent d'Internet : bornées pour que les boutons restent visibles.
            let notes: String = notes.chars().take(600).collect();
            ask(&ui, Ask::Update, &format!("Passer à la version {version} ?"), &format!("{}\n\nKiloctane se ferme puis se rouvre tout seul.", notes.trim()), "Mettre à jour");
        }
    });
    on!(on_copier_texte, |ui, t| copied(&ui, ocr::copy(&t), "Texte copié"));
    on!(on_choisir_raccourci, |ui, i| {
        set_setting("Raccourci", &i.to_string());
        set_hotkey(&ui, i as usize);
    });
}

/// Réglage de Kiloctane gardé dans le registre du compte.
fn setting(name: &str) -> Option<String> {
    win::reg_str(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, name)
}
fn set_setting(name: &str, value: &str) {
    win::reg_set_str(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, name, value);
}

fn copied(ui: &Fenetre, ok: bool, text: &str) {
    ui.global::<App>().set_message(if ok { text } else { "Le presse-papiers est occupé par un autre programme" }.into());
}

fn open_page(ui: &Fenetre, page: i32) {
    let a = ui.global::<App>();
    a.set_page(page);
    a.set_message("".into());
    if page != 9 {
        leave_search(ui);
    }
    match page {
        0 if state(|s| s.points.is_empty()) && a.get_verdict().is_empty() => checkup(ui),
        7 => show_software(ui),
        8 => show_sensor(ui),
        // Des noms lus il y a longtemps ne connaissent pas les fichiers récents.
        9 if state(|s| s.indexed.is_none_or(|t| t.elapsed() > Duration::from_secs(300))) => build_index(ui),
        10 => a.set_ecran_langue(ocr::language().map_or_else(
            || {
                a.set_ecran_etat("Aucune langue de lecture n'est installée dans Windows : Paramètres, Heure et langue, Langue et région".into());
                "".into()
            },
            Into::into,
        )),
        1 if state(|s| s.tree.is_none() && s.progress.is_none()) => show_volumes(ui),
        2 => {
            show_sensor(ui);
            wake_live(ui);
        }
        3 => {
            let entries = startup::list();
            let admin = win::is_admin();
            a.set_lancements(list(
                entries
                    .iter()
                    .map(|e| {
                        // Un raccourci du dossier Démarrage est un chemin entier, espaces compris.
                        let whole = std::path::Path::new(&e.command).exists();
                        let file = if whole { e.command.clone() } else { software::split(&e.command).0 };
                        // Sans guillemets, un chemin avec espaces est ambigu : ne rien affirmer.
                        let sure = e.command.starts_with('"') || !e.command.contains(' ');
                        let missing = !whole && sure && file.contains(":\\") && matches!(std::path::Path::new(&file).try_exists(), Ok(false));
                        let (name, company) = about::about(&file).unwrap_or_default();
                        Lancement {
                            nom: if name.is_empty() || name.eq_ignore_ascii_case(&e.name) { e.name.as_str().into() } else { format!("{} ({name})", e.name).into() },
                            editeur: if missing { "Fichier introuvable, reste d'un ancien programme".into() } else { company.into() },
                            commande: e.command.as_str().into(),
                            actif: e.enabled,
                            verrou: e.machine && !admin,
                        }
                    })
                    .collect(),
            ));
            state(|s| s.startup = entries);
            startup_summary(ui);
        }
        4 => {
            show_pagefiles(ui);
            if !a.get_menage_en_cours() {
                measure_clean(ui);
            }
        }
        _ => {}
    }
}

fn ask(ui: &Fenetre, what: Ask, title: &str, text: &str, action: &str) {
    let a = ui.global::<App>();
    state(|s| s.ask = Some(what));
    a.set_demande_titre(title.into());
    a.set_demande_texte(text.into());
    a.set_demande_action(action.into());
    a.set_demande_autre("".into());
    a.set_demande(true);
}

/// Message à fermer, sans action.
fn tell(ui: &Fenetre, title: &str, text: &str) {
    let a = ui.global::<App>();
    a.set_demande_titre(title.into());
    a.set_demande_texte(text.into());
    a.set_demande_action("".into());
    a.set_demande_autre("".into());
    a.set_demande(true);
}

/// `other` : le second choix proposé dans la demande.
fn confirmed(ui: &Fenetre, other: bool) {
    let a = ui.global::<App>();
    match state(|s| s.ask.take()) {
        Some(Ask::Stop(app)) => {
            let n = live::stop(&app);
            a.set_message(if n > 0 { format!("{} arrêté", app.name) } else { format!("Windows a refusé d'arrêter {}", app.name) }.into());
        }
        Some(Ask::Clean) => {
            a.set_menage_en_cours(true);
            a.set_menage_total("Nettoyage en cours…".into());
            let checked = state(|s| s.checked.clone());
            background(
                ui,
                move || clean::targets().iter().zip(checked).filter(|x| x.1).map(|x| clean::clean(x.0)).sum::<u64>(),
                |ui, freed| {
                    ui.global::<App>().set_message(format!("{} libérés", win::size(freed)).into());
                    measure_clean(&ui);
                },
            );
        }
        Some(Ask::Install) => match install::install() {
            Ok(()) => {
                a.set_installe(true);
                a.set_message("Installé dans le menu Démarrer".into());
            }
            Err(e) => a.set_message(format!("Installation impossible : {e}").into()),
        },
        Some(Ask::Remove(id, path, keep)) => {
            let bin = other || keep.is_some();
            remove_item(ui, id, path, bin, keep)
        }
        Some(Ask::Uninstall(s)) => a.set_message(if software::uninstall(&s) { "Désinstalleur ouvert".into() } else { format!("Impossible d'ouvrir le désinstalleur de {}", s.name).into() }),
        Some(Ask::Update) => install_update(ui),
        Some(Ask::Pagefile(letter)) => pagefile_done(ui, pagefile::reduce(letter)),
        Some(Ask::Suspect(p)) => {
            let ok = live::kill(p.pid, |path| path == p.path);
            a.set_message(if ok { format!("{} arrêté", p.name) } else { format!("Windows a refusé d'arrêter {}", p.name) }.into());
            if ok {
                state(|s| s.suspects.retain(|x| x.process.pid != p.pid));
                show_suspects(ui);
            }
        }
        None => {}
    }
}

// ---------- Mise à jour ----------

/// `quiet` : vérification du jour, sans rien dire si elle échoue.
fn check_update(ui: &Fenetre, quiet: bool) {
    let a = ui.global::<App>();
    a.set_maj_en_cours(true);
    background(ui, update::check, move |ui, r| {
        let a = ui.global::<App>();
        a.set_maj_en_cours(false);
        if r.is_ok() {
            set_setting("MajVue", &win::day(std::time::SystemTime::now()));
        }
        match r {
            Ok(Some(new)) => {
                a.set_maj_etat("Une version plus récente est prête à être installée".into());
                a.set_maj_version(new.version.as_str().into());
                state(|s| s.release = Some(new));
            }
            Ok(None) => a.set_maj_etat("C'est la dernière version".into()),
            Err(e) if !quiet => a.set_maj_etat(e.into()),
            Err(_) => {}
        }
    });
}

fn install_update(ui: &Fenetre) {
    let Some(release) = state(|s| s.release.clone()) else { return };
    let a = ui.global::<App>();
    a.set_maj_en_cours(true);
    a.set_message("Téléchargement de la nouvelle version…".into());
    let p = scan::Progress::default();
    background(ui, move || update::install(&release, &p), |ui, r| {
        let a = ui.global::<App>();
        a.set_maj_en_cours(false);
        match r {
            // Le raccourci clavier doit être libre pour la nouvelle version.
            Ok(()) => {
                free_hotkey();
                if update::restart() {
                    let _ = slint::quit_event_loop();
                } else {
                    a.set_message("Nouvelle version en place : rouvrir Kiloctane".into());
                }
            }
            Err(e) => {
                a.set_message("".into());
                a.set_maj_etat(e.as_str().into());
                tell(&ui, "Mise à jour impossible", &e);
            }
        }
    });
}

// ---------- Santé ----------

fn checkup(ui: &Fenetre) {
    let a = ui.global::<App>();
    a.set_bilan_en_cours(true);
    a.set_verdict_detail("Lecture des disques et de la machine".into());
    background(ui, || (disks::all(), checkup::run()), |ui, (disks, report)| {
        let a = ui.global::<App>();
        let mut points = report.points;
        for d in disks.iter().filter(|d| d.level >= disks::Level::Warn) {
            points.push(checkup::Point { level: d.level, title: format!("Disque {}", d.model), advice: d.verdict.clone(), key: "" });
        }
        points.sort_by_key(|p| std::cmp::Reverse(p.level));
        let blind = disks.iter().filter(|d| d.level == disks::Level::Unknown).count();
        let read = disks.len() - blind;
        let mut detail = format!("{read} disque{} contrôlé{}", if read > 1 { "s" } else { "" }, if read > 1 { "s" } else { "" });
        if blind > 0 {
            detail += &format!(", {blind} sans réponse");
        }
        a.set_verdict_detail(detail.into());
        state(|s| s.points = points);
        show_points(&ui);
        a.set_disques(list(disks.iter().map(disk_row).collect()));
        a.set_machine(list(pairs(&report.machine)));
        a.set_bilan_en_cours(false);
    });
}

/// Conseils masqués par l'utilisateur.
fn muted() -> Vec<String> {
    win::reg_multi(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, "Masques").unwrap_or_default()
}
fn set_muted(keys: &[String]) {
    win::reg_set_multi(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, "Masques", keys);
}
fn visible(s: &State) -> Vec<&checkup::Point> {
    let m = muted();
    s.points.iter().filter(|p| p.key.is_empty() || !m.iter().any(|k| k == p.key)).collect()
}

fn show_points(ui: &Fenetre) {
    let a = ui.global::<App>();
    let (rows, all) = state(|s| {
        let v: Vec<Constat> = visible(s).iter().map(|p| Constat { niveau: p.level as i32, titre: p.title.as_str().into(), conseil: p.advice.as_str().into(), masquable: !p.key.is_empty() }).collect();
        (v, s.points.len())
    });
    let count = |l: disks::Level| rows.iter().filter(|r| r.niveau == l as i32).count();
    let urgent = count(disks::Level::Bad);
    a.set_verdict_niveau(if urgent > 0 { 3 } else if count(disks::Level::Warn) > 0 { 2 } else { 0 });
    a.set_verdict(match (count(disks::Level::Warn) + urgent, urgent) {
        (0, _) => "Tout va bien".into(),
        (1, 0) => "1 point à surveiller".into(),
        (n, 0) => format!("{n} points à surveiller").into(),
        (_, 1) => "1 point urgent".into(),
        (_, n) => format!("{n} points urgents").into(),
    });
    a.set_masques((all - rows.len()) as i32);
    a.set_constats(list(rows));
}

fn pairs(v: &[(String, String)]) -> Vec<Paire> {
    v.iter().map(|(k, v)| Paire { cle: k.as_str().into(), valeur: v.as_str().into() }).collect()
}

fn disk_row(d: &disks::Disk) -> Disque {
    let mut sub = format!("{} · {}", d.kind, win::size(d.size));
    if !d.letters.is_empty() {
        sub += &format!(" · {}", d.letters);
    }
    Disque {
        modele: d.model.as_str().into(),
        sous: sub.into(),
        niveau: d.level as i32,
        verdict: d.verdict.as_str().into(),
        vie: d.life.map_or(-1, i32::from),
        temp: d.temp.map_or(SharedString::new(), |t| format!("{t} °C").into()),
        heures: d.hours.map_or(SharedString::new(), |h| format!("{} h", win::count(h)).into()),
        details: list(pairs(&d.details)),
        ouvert: false,
    }
}

// ---------- Espace disque ----------

fn show_volumes(ui: &Fenetre) {
    let v = win::volumes();
    ui.global::<App>().set_volumes(list(
        v.iter()
            .map(|v| Volume {
                lettre: format!("{}:", v.letter).into(),
                nom: if v.label.is_empty() { "Disque local".into() } else { v.label.as_str().into() },
                utilise: format!("{} sur {}", win::size(v.total - v.free), win::size(v.total)).into(),
                libre: win::size(v.free).into(),
                part: (v.total - v.free) as f32 / v.total as f32,
                plein: v.free * 10 < v.total,
            })
            .collect(),
    ));
    state(|s| s.volumes = v);
}

fn start_scan(ui: &Fenetre, i: usize) {
    let Some(vol) = state(|s| if s.progress.is_some() { None } else { s.volumes.get(i).cloned() }) else { return };
    let a = ui.global::<App>();
    let p = Arc::new(scan::Progress::default());
    state(|s| {
        s.progress = Some(p.clone());
        s.tree = None;
        s.copies = None;
        s.current = 0;
    });
    a.set_analyse(true);
    a.set_avancement(0.0);
    a.set_avancement_texte("".into());
    a.set_vue(0);

    let timer = Timer::default();
    let (weak, watch) = (ui.as_weak(), p.clone());
    timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
        let Some(ui) = weak.upgrade() else { return };
        let a = ui.global::<App>();
        let (done, total) = (watch.done.load(Relaxed), watch.total.load(Relaxed).max(1));
        a.set_avancement((done as f32 / total as f32).min(0.99));
        a.set_avancement_texte(format!("{} fichiers", win::count(watch.files.load(Relaxed))).into());
    });
    TIMER.with_borrow_mut(|t| *t = Some(timer));

    let begin = std::time::Instant::now();
    background(ui, move || scan::scan(&vol, &p), move |ui, tree| {
        TIMER.with_borrow_mut(|t| *t = None);
        let a = ui.global::<App>();
        a.set_analyse(false);
        a.set_resultat(tree.is_some());
        if let Some(t) = &tree {
            let mut text = format!("analysé en {:.1} s", begin.elapsed().as_secs_f32()).replace('.', ",");
            if t.denied > 0 {
                text += &format!(" · {} dossiers protégés non lus", win::count(t.denied));
            }
            // Sans droits c'est attendu ; en administrateur, la raison aide à comprendre une analyse lente.
            if win::is_admin() && !t.why.is_empty() {
                text += &format!(" · parcours des dossiers, {}", t.why);
            }
            state(|s| s.note = text);
        }
        state(|s| {
            s.progress = None;
            s.tree = tree;
        });
        show_folder(&ui);
    });
}

thread_local!(static TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) });

fn files(n: u32) -> String {
    format!("{} fichier{}", win::count(n as u64), if n > 1 { "s" } else { "" })
}

const SMALL_NAME: &str = "Fichiers de moins de 1 Mo";

fn show_folder(ui: &Fenetre) {
    let a = ui.global::<App>();
    let big = a.get_vue() == 1;
    let rows = state(|s| {
        let t = s.tree.as_ref()?;
        let row = |i: u32, info: String, whole: u64| {
            let n = &t.nodes[i as usize];
            Element { id: i as i32, nom: t.name(i).into(), taille: win::size(n.size).into(), info: info.into(), part: n.size as f32 / whole.max(1) as f32, dossier: n.dir, nature: n.kind.into() }
        };
        if big {
            let files = t.biggest_files(300);
            let top = files.first().map_or(1, |&f| t.nodes[f as usize].size);
            return Some(files.iter().map(|&f| row(f, t.path(t.nodes[f as usize].parent).display().to_string(), top)).collect());
        }
        let cur = &t.nodes[s.current as usize];
        // Au-delà, les lignes sont trop petites pour intéresser.
        let mut v: Vec<Element> = t
            .children(s.current)
            .iter()
            .take(500)
            .map(|&c| {
                let n = &t.nodes[c as usize];
                row(c, if n.dir { files(n.files) } else { String::new() }, cur.size)
            })
            .collect();
        if cur.small_n > 0 {
            let at = t.children(s.current).iter().take(500).take_while(|&&c| t.nodes[c as usize].size >= cur.small).count();
            v.insert(
                at,
                Element {
                    id: -1,
                    nom: SMALL_NAME.into(),
                    taille: win::size(cur.small).into(),
                    info: files(cur.small_n).into(),
                    part: cur.small as f32 / cur.size.max(1) as f32,
                    dossier: false,
                    nature: if cur.owned { cur.kind } else { kind::OTHER }.into(),
                },
            );
        }
        Some(v)
    });
    a.set_elements(list(rows.unwrap_or_default()));
    if let Some(r) = state(|s| s.tree.as_ref().map(|t| format!("{} {} dans {}, {}", t.name(0).trim_end_matches('\\'), win::size(t.nodes[0].size), files(t.nodes[0].files), s.note))) {
        a.set_resume(r.into());
    }
    let parts = state(|s| s.tree.as_ref().filter(|_| !big).map(|t| t.by_kind(s.current))).unwrap_or_default();
    let whole = parts.iter().sum::<u64>().max(1);
    a.set_parts(list(
        parts
            .iter()
            .enumerate()
            .filter(|x| *x.1 > 0)
            .map(|(i, &b)| Part { nom: kind::NAMES[i].into(), taille: win::size(b).into(), part: b as f32 / whole as f32, nature: i as i32 })
            .collect(),
    ));
    a.set_a_la_racine(state(|s| s.current) == 0);
    select(ui, -1);
    show_map(ui);
}

fn select(ui: &Fenetre, i: i32) {
    let a = ui.global::<App>();
    a.set_choisi(i);
    if let Some((cur, sel)) = state(|s| {
        let t = s.tree.as_ref()?;
        Some((t.path(s.current).display().to_string(), t.path(if i < 0 { s.current } else { i as u32 }).display().to_string()))
    }) {
        a.set_chemin(cur.into());
        a.set_choisi_chemin(sel.into());
    }
    a.set_supprimable(target(ui).is_some());
}

/// Élément visé par « Supprimer » : le fichier choisi, sinon le dossier ouvert.
fn target(ui: &Fenetre) -> Option<u32> {
    let a = ui.global::<App>();
    match a.get_choisi() {
        i if i >= 0 => Some(i as u32),
        _ if a.get_vue() != 0 => None,
        _ => Some(state(|s| s.current)).filter(|&c| c != 0),
    }
}

fn ask_remove(ui: &Fenetre) {
    let Some(id) = target(ui) else { return };
    let Some((path, name, size, n, dir)) = state(|s| {
        let t = s.tree.as_ref()?;
        let n = &t.nodes[id as usize];
        Some((t.path(id), t.name(id).to_string(), n.size, n.files, n.dir))
    }) else {
        return;
    };
    if let Err(e) = remove::check(&path) {
        return tell(ui, "Suppression impossible", &format!("{}\n{e}", path.display()));
    }
    let what = if dir { format!("Ce dossier et tout son contenu : {}, {}.", win::size(size), files(n)) } else { format!("Ce fichier : {}.", win::size(size)) };
    let text = format!("{}\n{what}\nLa corbeille permet de revenir en arrière mais ne libère la place qu'une fois vidée.", path.display());
    ask(ui, Ask::Remove(id, path, None), &format!("Supprimer {name} ?"), &text, "Supprimer définitivement");
    ui.global::<App>().set_demande_autre("Mettre à la corbeille".into());
}

// ---------- Doublons ----------

fn stop_dup(ui: &Fenetre) {
    if let Some(p) = state(|s| s.dup.take()) {
        p.cancel.store(true, Relaxed);
        TIMER.with_borrow_mut(|t| *t = None);
        ui.global::<App>().set_doublons_en_cours(false);
    }
}

fn find_dup(ui: &Fenetre) {
    if state(|s| s.dup.is_some()) {
        return;
    }
    if state(|s| s.copies.is_some()) {
        return show_dup(ui);
    }
    let a = ui.global::<App>();
    // Comparer les fichiers d'un lecteur en ligne les téléchargerait tous.
    if state(|s| s.tree.as_ref().and_then(|t| t.name(0).chars().next())).is_some_and(|c| !disks::physical(c)) {
        a.set_copies(Default::default());
        a.set_doublons_texte("Recherche réservée aux vrais disques : ici, elle téléchargerait vos fichiers en ligne".into());
        return;
    }
    let Some(all) = state(|s| s.tree.as_ref().map(dup::candidates)) else { return };
    let p = Arc::new(dup::Progress::default());
    state(|s| s.dup = Some(p.clone()));
    a.set_doublons_en_cours(true);
    a.set_doublons_avance(0.0);
    a.set_doublons_texte("Photos, vidéos, sons, archives et documents de plus de 1 Mo".into());
    let (weak, watch) = (ui.as_weak(), p.clone());
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(300), move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<App>().set_doublons_avance(watch.part());
        }
    });
    let run = p.clone();
    // Le minuteur vit dans l'attente du résultat, sur le fil de l'interface.
    TIMER.with_borrow_mut(|t| *t = Some(timer));
    background(ui, move || dup::find(all, &run), move |ui, found| {
        // Annulé : l'arbre a pu changer, ne rien afficher.
        if p.cancel.load(Relaxed) {
            return;
        }
        TIMER.with_borrow_mut(|t| *t = None);
        ui.global::<App>().set_doublons_en_cours(false);
        state(|s| {
            s.dup = None;
            s.copies = found.map(|g| g.into_iter().map(|v| v.iter().map(|c| c.id).collect()).collect());
        });
        show_dup(&ui);
    });
}

fn show_dup(ui: &Fenetre) {
    let Some((rows, groups, gain)) = state(|s| {
        let (t, copies) = (s.tree.as_ref()?, s.copies.as_mut()?);
        // Une taille nulle signale un fichier supprimé entre-temps.
        copies.iter_mut().for_each(|g| g.retain(|&i| t.nodes[i as usize].size > 0));
        copies.retain(|g| g.len() > 1);
        let extra = |g: &Vec<u32>| t.nodes[g[0] as usize].size * (g.len() as u64 - 1);
        let mut rows = vec![];
        for g in copies.iter().take(300) {
            let n = &t.nodes[g[0] as usize];
            rows.push(Copie { groupe: true, id: -1, nom: t.name(g[0]).into(), info: format!("{} × {}", g.len(), win::size(n.size)).into(), nature: n.kind.into() });
            rows.extend(g.iter().map(|&i| Copie { groupe: false, id: i as i32, nom: t.path(i).display().to_string().into(), ..Default::default() }));
        }
        Some((rows, copies.len(), copies.iter().map(extra).sum::<u64>()))
    }) else {
        return;
    };
    let a = ui.global::<App>();
    a.set_copies(list(rows));
    a.set_doublons_texte(match groups {
        0 => "Aucun doublon parmi les photos, vidéos, sons, archives et documents".into(),
        n => format!("{} fichier{} en double, {} à récupérer. Programmes et jeux exclus.", win::count(n as u64), if n > 1 { "s" } else { "" }, win::size(gain)).into(),
    });
}

fn ask_copy(ui: &Fenetre, id: u32) {
    let Some((path, keep, size)) = state(|s| {
        let t = s.tree.as_ref()?;
        let keep = s.copies.as_ref()?.iter().find(|g| g.contains(&id))?.iter().copied().find(|&i| i != id)?;
        Some((t.path(id), t.path(keep), t.nodes[id as usize].size))
    }) else {
        return;
    };
    let text = format!("{}\n{}.\nCette copie reste en place : {}\nLes deux sont comparées une dernière fois avant.", path.display(), win::size(size), keep.display());
    ask(ui, Ask::Remove(id, path, Some(keep)), "Mettre cette copie à la corbeille ?", &text, "Mettre à la corbeille");
}

fn remove_item(ui: &Fenetre, id: u32, path: std::path::PathBuf, bin: bool, keep: Option<std::path::PathBuf>) {
    ui.global::<App>().set_suppression(true);
    let from = path.clone();
    let work = move || {
        if keep.is_some_and(|k| !dup::identical(&from, &k)) {
            return Err("Les deux fichiers ne sont plus identiques, rien n'a été supprimé".into());
        }
        remove::remove(&from, bin)
    };
    background(ui, work, move |ui, r| {
        let a = ui.global::<App>();
        a.set_suppression(false);
        if let Err(e) = r {
            return tell(&ui, "Suppression incomplète", &format!("{}\n{e}.\nRefaire l'analyse pour voir ce qui reste.", path.display()));
        }
        // Une autre analyse a pu remplacer celle-ci entre-temps.
        let size = state(|s| {
            let t = s.tree.as_mut().filter(|t| t.nodes.len() > id as usize && t.path(id) == path)?;
            let size = t.nodes[id as usize].size;
            let (mut c, parent) = (s.current, t.nodes[id as usize].parent);
            while c != 0 && c != id {
                c = t.nodes[c as usize].parent;
            }
            if c == id {
                s.current = parent;
            }
            t.remove(id);
            Some(size)
        });
        if let Some(size) = size {
            a.set_message(if bin { format!("{} mis à la corbeille", win::size(size)) } else { format!("{} libérés", win::size(size)) }.into());
            if a.get_vue() == 2 { show_dup(&ui) } else { show_folder(&ui) }
        }
    });
}

fn show_map(ui: &Fenetre) {
    let a = ui.global::<App>();
    if a.get_vue() != 0 {
        return;
    }
    let cases = state(|s| {
        let t = s.tree.as_ref()?;
        let mut out = vec![];
        let area = scan::Rect { x: 0.0, y: 0.0, w: s.map.0, h: s.map.1 };
        blocks(t, s.current, area, 40, false, &mut out);
        Some(out)
    });
    a.set_cases(list(cases.unwrap_or_default()));
}

/// Cases d'un dossier, puis celles de ses sous-dossiers assez grands.
fn blocks(t: &scan::Tree, dir: u32, area: scan::Rect, max: usize, inside: bool, out: &mut Vec<Case>) {
    let kids = t.children(dir);
    let node = &t.nodes[dir as usize];
    let mut items: Vec<(i32, u64)> = kids.iter().take(max).map(|&c| (c as i32, t.nodes[c as usize].size)).collect();
    let rest = node.size - items.iter().map(|x| x.1).sum::<u64>();
    let at = items.partition_point(|x| x.1 >= rest);
    items.insert(at, (-1, rest));
    let sizes: Vec<u64> = items.iter().map(|x| x.1).collect();
    for (r, (id, size)) in scan::treemap(&sizes, area).into_iter().zip(items) {
        if r.w < 4.0 || r.h < 4.0 {
            continue;
        }
        let folder = id >= 0 && t.nodes[id as usize].dir;
        out.push(Case {
            id,
            x: r.x,
            y: r.y,
            l: r.w,
            h: r.h,
            nom: if id >= 0 { t.name(id as u32).into() } else { "Petits éléments".into() },
            taille: win::size(size).into(),
            part: size as f32 / node.size.max(1) as f32,
            dossier: folder,
            dedans: inside,
            nature: if id >= 0 { t.nodes[id as usize].kind } else { kind::OTHER }.into(),
        });
        if folder && !inside && r.w > 70.0 && r.h > 56.0 {
            blocks(t, id as u32, scan::Rect { x: r.x + 4.0, y: r.y + 20.0, w: r.w - 8.0, h: r.h - 25.0 }, 24, true, out);
        }
    }
}

// ---------- Ressources ----------

/// Le fil de mesure ne tourne que si la page est ouverte et la fenêtre visible.
fn wake_live(ui: &Fenetre) {
    if let Some(t) = state(|s| s.live.clone()) {
        t.unpark();
        return;
    }
    let weak = ui.as_weak();
    let t = std::thread::spawn(move || {
        // (page ouverte ou widget, à mesurer maintenant, widget)
        let watched = |ui: Fenetre| {
            let (page, widget) = (ui.global::<App>().get_page() == 2, state(|s| s.widget.is_some()));
            (page && ui.window().is_visible() || widget, widget || !ui.window().is_minimized(), widget)
        };
        while let Some((open, ..)) = on_ui(&weak, watched) {
            if !open {
                std::thread::park();
                continue;
            }
            let mut live = live::Live::new();
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                let Some((open, now, widget)) = on_ui(&weak, watched) else { return };
                if !open {
                    break;
                }
                if !now {
                    continue;
                }
                let sample = live.sample(!widget);
                let ping = widget.then(|| net::ping(net::INTERNET));
                let _ = weak.upgrade_in_event_loop(move |ui| match ping {
                    Some(p) => show_widget(sample, p),
                    None => show_live(&ui, sample),
                });
            }
        }
    });
    state(|s| s.live = Some(t.thread().clone()));
}

/// Pose une question au fil de l'interface et attend la réponse ; None si la fenêtre est fermée.
fn on_ui<R: Send + 'static>(ui: &Weak<Fenetre>, f: impl FnOnce(Fenetre) -> R + Send + 'static) -> Option<R> {
    let (tx, rx) = std::sync::mpsc::channel();
    ui.upgrade_in_event_loop(move |ui| drop(tx.send(f(ui)))).ok()?;
    rx.recv().ok()
}

fn show_widget(s: live::Sample, ping: Option<u32>) {
    state(|st| st.history.push(&s));
    let moved = state(|st| {
        let w = st.widget.as_ref()?;
        w.set_cpu(s.cpu / 100.0);
        w.set_ram(s.mem_used as f32 / s.mem_total.max(1) as f32);
        w.set_gpu(s.gpu.map_or(-1.0, |g| g / 100.0));
        let degrees = |t: Option<f32>| t.map_or("– °C".into(), |t| format!("{t:.0} °C").into());
        w.set_cpu_temp(degrees(s.cpu_temp));
        w.set_cpu_activable(s.cpu_temp.is_none() && !probe::installed());
        w.set_cpu_chaud(s.cpu_temp.is_some_and(|t| t >= 90.0));
        w.set_gpu_temp(degrees(s.gpu_temp));
        w.set_gpu_chaud(s.gpu_temp.is_some_and(|t| t >= 85.0));
        w.set_ram_go(win::size(s.mem_used).into());
        let ghz = s.ghz.map_or(String::new(), |g| format!(" · CPU {g:.1} GHz").replace('.', ","));
        w.set_carte(format!("{}{ghz}", win::size(s.vram)).into());
        w.set_reseau(format!("↓ {}  ↑ {}", rate(s.net.0.into()), rate(s.net.1.into())).into());
        w.set_ping(ping.map_or("perdu".into(), |p| format!("{p} ms").into()));
        w.set_lent(ping.is_none_or(|p| p >= 100));
        let p = w.window().position();
        (st.place != (p.x, p.y)).then(|| {
            st.place = (p.x, p.y);
            st.place
        })
    });
    if let Some((x, y)) = moved {
        win::reg_set_str(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, win::SETTINGS, "Widget", &format!("{x},{y}"));
    }
}

fn show_live(ui: &Fenetre, s: live::Sample) {
    state(|st| st.history.push(&s));
    let a = ui.global::<App>();
    a.set_cpu(s.cpu / 100.0);
    a.set_cpu_texte(format!("{:.0} %", s.cpu).into());
    let temp = s.cpu_temp.map(|t| format!("{t:.0} °C"));
    let ghz = s.ghz.map(|g| format!("{g:.1} GHz").replace('.', ","));
    a.set_cpu_detail([temp, ghz].into_iter().flatten().collect::<Vec<_>>().join(" · ").into());
    let ram = s.mem_used as f32 / s.mem_total.max(1) as f32;
    a.set_ram(ram);
    a.set_ram_texte(format!("{:.0} %", ram * 100.0).into());
    a.set_ram_detail(format!("{} sur {}", win::size(s.mem_used), win::size(s.mem_total)).into());
    a.set_gpu(s.gpu.unwrap_or(0.0) / 100.0);
    a.set_gpu_texte(s.gpu.map_or("–".into(), |g| format!("{g:.0} %").into()));
    let temp = s.gpu_temp.map_or(String::new(), |t| format!("{t:.0} °C · "));
    a.set_gpu_detail(format!("{temp}{} de VRAM", win::size(s.vram)).into());
    state(|st| st.apps = s.apps);
    if a.get_vue_ressources() == 1 { show_measures(ui) } else { show_apps(ui) }
}

fn show_apps(ui: &Fenetre) {
    let a = ui.global::<App>();
    let by_cpu = a.get_par_cpu();
    let rows: Vec<Programme> = state(|s| {
        s.apps.sort_by(|x, y| if by_cpu { y.cpu.total_cmp(&x.cpu) } else { y.mem.cmp(&x.mem) });
        let top = s.apps.first().map_or(1.0, |x| if by_cpu { x.cpu } else { x.mem as f32 }).max(0.1);
        let roles = &mut s.roles;
        s.apps
            .iter()
            .take(40)
            .map(|x| Programme {
                // Lu une seule fois par programme, puis gardé.
                role: roles
                    .entry(x.name.clone())
                    .or_insert_with(|| {
                        if let Some(role) = about::system(&x.name) {
                            return role.into();
                        }
                        let role = x.pids.first().and_then(|&p| about::about(&win::path_of(p))).unwrap_or_default().0;
                        let same = role.eq_ignore_ascii_case(x.name.trim_end_matches(".exe"));
                        if same { "".into() } else { role.into() }
                    })
                    .clone(),
                nom: x.name.as_str().into(),
                cpu: format!("{:.1} %", x.cpu).replace('.', ",").into(),
                mem: win::size(x.mem).into(),
                nombre: if x.pids.len() > 1 { format!("{} processus", x.pids.len()).into() } else { "".into() },
                part: if by_cpu { x.cpu } else { x.mem as f32 } / top,
                arretable: x.can_stop,
            })
            .collect()
    });
    // Mise à jour en place pour garder la position dans la liste.
    let m = a.get_programmes();
    match m.as_any().downcast_ref::<VecModel<Programme>>() {
        Some(v) if v.row_count() == rows.len() => rows.into_iter().enumerate().for_each(|(i, r)| {
            if v.row_data(i).as_ref() != Some(&r) {
                v.set_row_data(i, r);
            }
        }),
        _ => a.set_programmes(list(rows)),
    }
}

/// Nombre avec son unité, à la précision utile.
fn figure(v: f32, unit: &str) -> String {
    let digits = matches!(unit, "GHz" | "Go" | "Mo/s" | "Mb/s") as usize;
    format!("{v:.digits$} {unit}").replace('.', ",")
}

const CORES: &str = "Cœurs du processeur";

fn show_measures(ui: &Fenetre) {
    let a = ui.global::<App>();
    if a.get_vue_ressources() != 1 {
        return;
    }
    let mut all = state(|s| s.history.rows());
    // Une mesure arrivée plus tard (un ventilateur qui démarre) rejoint son groupe.
    // Les cœurs, nombreux, passent après le reste.
    all.iter_mut().filter(|m| m.name.starts_with("Cœur")).for_each(|m| m.group = CORES);
    let groups: Vec<_> = all.iter().map(|m| m.group).filter(|g| *g != CORES).chain(Some(CORES)).collect();
    all.sort_by_key(|m| groups.iter().position(|g| *g == m.group));
    // Au premier affichage, ou si la mesure choisie n'existe plus : la première.
    let Some(chosen) = all.iter().find(|m| m.key == a.get_mesure_cle().as_str()).or(all.first()) else { return };
    let mut rows = vec![];
    let mut group = "";
    for m in &all {
        if m.group != group {
            group = m.group;
            rows.push(Mesure { titre: true, nom: group.into(), ..Default::default() });
        }
        rows.push(Mesure {
            cle: m.key.as_str().into(),
            titre: false,
            nom: m.name.as_str().into(),
            maintenant: m.now.map_or("–".into(), |v| figure(v, m.unit).into()),
            mini: figure(m.min, m.unit).into(),
            maxi: figure(m.max, m.unit).into(),
        });
    }
    let old = a.get_mesures();
    match old.as_any().downcast_ref::<VecModel<Mesure>>() {
        Some(v) if v.row_count() == rows.len() => rows.into_iter().enumerate().for_each(|(i, r)| {
            if v.row_data(i).as_ref() != Some(&r) {
                v.set_row_data(i, r);
            }
        }),
        _ => a.set_mesures(list(rows)),
    }
    a.set_mesure_cle(chosen.key.as_str().into());
    a.set_mesure_nom(format!("{}, {}", chosen.group, chosen.name.to_lowercase()).into());
    a.set_mesure_valeur(chosen.now.map_or("–".into(), |v| figure(v, chosen.unit).into()));
    let (points, (w, h)) = state(|s| (s.history.curve(&chosen.key, 1200), s.curve));
    // 1 200 points pour une heure ; en garder 5 ou 15 minutes, ou un sur deux.
    let points: Vec<Option<f32>> = match a.get_courbe_duree() {
        0 => points[points.len().saturating_sub(100)..].to_vec(),
        1 => points[points.len().saturating_sub(300)..].to_vec(),
        _ => points.chunks(2).map(|c| c.iter().flatten().copied().reduce(f32::max)).collect(),
    };
    let top = match chosen.unit {
        "%" | "°C" => 100.0,
        _ => points.iter().flatten().copied().fold(0.0, f32::max).max(0.1) * 1.15,
    };
    let (line, area) = curve(&points, top, w, h);
    a.set_courbe_trait(line.into());
    a.set_courbe_aire(area.into());
    a.set_mesure_haut(figure(top, chosen.unit).into());
}

/// Tracés de la ligne et de la surface dessous ; une mesure manquante coupe les deux.
fn curve(points: &[Option<f32>], top: f32, w: f32, h: f32) -> (String, String) {
    use std::fmt::Write;
    let (mut line, mut area) = (String::new(), String::new());
    let step = w / points.len().saturating_sub(1).max(1) as f32;
    let mut last = None;
    for (i, p) in points.iter().chain(Some(&None)).enumerate() {
        let x = i as f32 * step;
        match (p, last) {
            (Some(v), before) => {
                let y = h - (v / top).clamp(0.0, 1.0) * (h - 2.0) - 1.0;
                let _ = write!(line, "{}{x:.1} {y:.1}", if before.is_some() { "L" } else { "M" });
                let _ = if before.is_some() { write!(area, "L{x:.1} {y:.1}") } else { write!(area, "M{x:.1} {h:.1}L{x:.1} {y:.1}") };
                last = Some(x);
            }
            (None, Some(x)) => {
                let _ = write!(area, "L{x:.1} {h:.1}Z");
                last = None;
            }
            _ => {}
        }
    }
    (line, area)
}

#[test]
fn courbe_coupee_aux_trous() {
    let (line, area) = curve(&[Some(0.0), Some(100.0), None, Some(50.0)], 100.0, 30.0, 102.0);
    assert_eq!(line, "M0.0 101.0L10.0 1.0M30.0 51.0");
    assert_eq!(area.matches('Z').count(), 2);
    assert_eq!(curve(&[], 1.0, 10.0, 10.0), (String::new(), String::new()));
}

// ---------- Recherche de fichiers ----------

fn forget_index(ui: &Fenetre) {
    state(|s| {
        s.indexing.take().iter().for_each(|p| p.cancel.store(true, Relaxed));
        s.finding.take().iter().for_each(|c| c.store(true, Relaxed));
        (s.index, s.indexed, s.found) = (None, None, vec![]);
    });
    let a = ui.global::<App>();
    a.set_index_en_cours(false);
    a.set_trouves(Default::default());
}

/// Page quittée : rien ne continue, et les noms gardés sont rendus deux minutes plus tard.
fn leave_search(ui: &Fenetre) {
    if state(|s| s.indexing.is_some()) {
        return forget_index(ui);
    }
    if state(|s| s.index.is_none()) {
        return;
    }
    let weak = ui.as_weak();
    let read = state(|s| s.indexed);
    Timer::single_shot(Duration::from_secs(120), move || {
        let Some(ui) = weak.upgrade() else { return };
        // Revenu entre-temps, ou noms relus depuis : les garder.
        if ui.global::<App>().get_page() != 9 && state(|s| s.indexed) == read {
            forget_index(&ui);
        }
    });
}

fn build_index(ui: &Fenetre) {
    if state(|s| s.indexing.is_some()) {
        return;
    }
    let a = ui.global::<App>();
    let p = Arc::new(scan::Progress::default());
    state(|s| s.indexing = Some(p.clone()));
    a.set_index_en_cours(true);
    a.set_index_texte("Lecture des noms de fichiers…".into());
    let timer = Timer::default();
    let (weak, watch) = (ui.as_weak(), p.clone());
    timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<App>().set_index_texte(format!("Lecture des noms de fichiers : {}", win::count(watch.files.load(Relaxed))).into());
        }
    });
    INDEX_TIMER.with_borrow_mut(|t| *t = Some(timer));
    let (begin, run) = (std::time::Instant::now(), p.clone());
    let vols = win::volumes();
    let (weak, now) = (ui.as_weak(), p.clone());
    // Chaque disque sert dès qu'il est lu, sans attendre le plus lent.
    let ready = move |index: search::Index| {
        let now = now.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if now.cancel.load(Relaxed) {
                return;
            }
            // Pendant une mise à jour, l'ancien index, complet, reste meilleur qu'un nouveau partiel.
            if state(|s| s.indexed.is_none()) {
                state(|s| s.index = Some(Arc::new(index)));
                find(&ui, ui.global::<App>().get_requete().to_string(), true);
            }
        });
    };
    background(ui, move || search::build(&vols, &run, ready), move |ui, index| {
        // Abandonnée : une autre lecture a pu commencer depuis.
        if p.cancel.load(Relaxed) {
            return;
        }
        INDEX_TIMER.with_borrow_mut(|t| *t = None);
        let a = ui.global::<App>();
        a.set_index_en_cours(false);
        if let Some(i) = &index {
            let mut text = format!("{} fichiers et dossiers, lus en {:.0} s", win::count(i.count() as u64), begin.elapsed().as_secs_f32().ceil());
            if i.denied() > 0 {
                text += &format!(", {} dossiers protégés non lus", win::count(i.denied()));
            }
            a.set_index_texte(text.into());
        }
        state(|s| {
            s.indexing = None;
            s.index = index.map(Arc::new);
            s.indexed = Some(std::time::Instant::now());
        });
        find(&ui, a.get_requete().to_string(), true);
    });
}

thread_local!(static INDEX_TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) });

/// `keep` : la même recherche refaite sur des noms relus, sans perdre la ligne choisie.
fn find(ui: &Fenetre, query: String, keep: bool) {
    const MAX: usize = 200;
    let a = ui.global::<App>();
    let cancel = Arc::new(AtomicBool::new(false));
    let Some(index) = state(|s| {
        if let Some(old) = s.finding.replace(cancel.clone()) {
            old.store(true, Relaxed);
        }
        s.index.clone()
    }) else {
        return a.set_trouves_texte(if query.trim().is_empty() { "" } else { "La recherche part dès que les noms sont lus" }.into());
    };
    let run = cancel.clone();
    let empty = query.trim().is_empty();
    background(ui, move || index.find(&query, MAX, &run), move |ui, r| {
        let Some(r) = r.filter(|_| !cancel.load(Relaxed)) else { return };
        let a = ui.global::<App>();
        a.set_trouves_texte(match r.total {
            _ if empty => "".into(),
            0 => "Aucun fichier de ce nom".into(),
            1 => "1 résultat".into(),
            n if n > r.hits.len() => format!("{} résultats, les {} plus proches affichés", win::count(n as u64), r.hits.len()).into(),
            n => format!("{} résultats", win::count(n as u64)).into(),
        });
        let rows: Vec<Trouve> = r
            .hits
            .iter()
            .map(|f| Trouve {
                nom: f.name.as_str().into(),
                dossier: f.path.parent().map_or(String::new(), |p| p.display().to_string()).into(),
                taille: if f.dir { "".into() } else { win::size(f.size).into() },
                date: f.modified.map_or("".into(), |t| win::day(t).into()),
                est_dossier: f.dir,
                nature: kind::of_file(&f.name).into(),
            })
            .collect();
        let before = Some(a.get_trouve_choisi()).filter(|&i| keep && i > 0).and_then(found);
        let at = before.and_then(|p| r.hits.iter().position(|f| f.path == p)).unwrap_or(0);
        a.set_trouve_choisi(if rows.is_empty() { -1 } else { at as i32 });
        a.set_trouves(list(rows));
        state(|s| s.found = r.hits);
    });
}

fn found(i: i32) -> Option<std::path::PathBuf> {
    state(|s| s.found.get(usize::try_from(i).ok()?).map(|f| f.path.clone()))
}

// ---------- Texte à l'écran ----------

/// Rang du raccourci choisi ; après le dernier, désactivé.
fn saved_hotkey() -> usize {
    setting("Raccourci").and_then(|s| s.parse().ok()).unwrap_or(0).min(ocr::KEYS.len())
}

fn set_hotkey(ui: &Fenetre, i: usize) {
    let a = ui.global::<App>();
    // Rendre l'ancien d'abord, sinon Windows refuse de reprendre le même.
    free_hotkey();
    let weak = ui.as_weak();
    let key = (i < ocr::KEYS.len()).then(|| {
        ocr::hotkey(i, move || {
            let _ = weak.upgrade_in_event_loop(|ui| aim(&ui, false));
        })
    });
    a.set_raccourci_note(match &key {
        None => "Désactivé".into(),
        Some(None) => format!("{} est déjà pris par un autre programme. En choisir un autre.", ocr::KEYS[i]).into(),
        Some(_) => "Marche partout tant que Kiloctane ou son widget est ouvert".into(),
    });
    a.set_raccourcis(list(ocr::KEYS.iter().copied().chain(Some("Aucun")).map(Into::into).collect()));
    a.set_raccourci(i as i32);
    state(|s| s.hotkey = key.flatten());
}

/// Fige l'écran et laisse tracer la zone à lire. `back` : rouvrir la fenêtre ensuite.
fn aim(ui: &Fenetre, back: bool) {
    let a = ui.global::<App>();
    if a.get_ecran_en_cours() {
        return;
    }
    a.set_ecran_en_cours(true);
    background(ui, ocr::capture, move |ui, shot| {
        let shown = shot.ok_or("Capture impossible".to_string()).and_then(|s| show_aim(&ui, s, back).map_err(|e| e.to_string()));
        if let Err(e) = shown {
            ui.global::<App>().set_ecran_etat(e.into());
            end_aim(&ui, back);
        }
    });
}

fn show_aim(ui: &Fenetre, shot: ocr::Shot, back: bool) -> Result<(), slint::PlatformError> {
    let v = Viseur::new()?;
    let look = state(|s| s.look.clone()).unwrap();
    v.global::<T>().invoke_appliquer(look.theme);
    v.global::<T>().set_accent(look.accent);
    v.set_image(slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&shot.rgba, shot.w, shot.h)));
    // Position et taille réelles de l'écran, quelle que soit son échelle.
    let (at, size) = (slint::PhysicalPosition::new(shot.x, shot.y), slint::PhysicalSize::new(shot.w, shot.h));
    let place = move |w: &slint::Window| {
        w.set_position(at);
        w.set_size(size);
    };
    let weak = ui.as_weak();
    v.on_annuler(move || end_aim(&weak.unwrap(), back));
    let (weak, shot) = (ui.as_weak(), Arc::new(shot));
    v.on_choisie(move |x, y, w, h| {
        if let Some(v) = state(|s| s.aim.as_ref().map(|v| v.as_weak())).and_then(|v| v.upgrade()) {
            v.set_etat("Lecture…".into());
        }
        let shot = shot.clone();
        let part = |v: f32, whole: u32| (v * whole as f32).round() as u32;
        let zone = (part(x, shot.w), part(y, shot.h), part(w, shot.w), part(h, shot.h));
        background(&weak.unwrap(), move || ocr::read(&shot, zone.0, zone.1, zone.2, zone.3), move |ui, r| {
            let a = ui.global::<App>();
            let (text, wait) = match r {
                Ok(t) if ocr::copy(&t) => {
                    let n = t.chars().count();
                    a.set_ecran_texte(t.into());
                    (format!("Texte copié, {} caractères", win::count(n as u64)), 900)
                }
                Ok(t) => {
                    a.set_ecran_texte(t.into());
                    ("Texte lu, mais le presse-papiers est occupé".into(), 2200)
                }
                Err(e) => (e, 2200),
            };
            a.set_ecran_etat(text.as_str().into());
            state(|s| s.aim.iter().for_each(|v| v.set_etat(text.as_str().into())));
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(wait), move || end_aim(&weak.unwrap(), back));
        });
    });
    place(v.window());
    v.show()?;
    // Sur un écran d'une autre échelle, Windows redimensionne la fenêtre à son arrivée.
    let weak = v.as_weak();
    Timer::single_shot(Duration::from_millis(30), move || {
        if let Some(v) = weak.upgrade() {
            place(v.window());
        }
    });
    state(|s| s.aim = Some(v));
    Ok(())
}

fn end_aim(ui: &Fenetre, back: bool) {
    if let Some(v) = state(|s| s.aim.take()) {
        let _ = v.hide();
        // Libéré au tour suivant : c'est une de ses actions qui nous appelle.
        Timer::single_shot(Duration::ZERO, move || drop(v));
    }
    ui.global::<App>().set_ecran_en_cours(false);
    if back {
        ui.window().set_minimized(false);
    }
}

// ---------- Démarrage ----------

fn startup_summary(ui: &Fenetre) {
    let (on, all) = state(|s| (s.startup.iter().filter(|e| e.enabled).count(), s.startup.len()));
    ui.global::<App>().set_lancements_resume(format!("{on} programmes sur {all} se lancent avec Windows. Désactiver n'enlève pas le programme.").into());
}

// ---------- Logiciels ----------

fn show_software(ui: &Fenetre) {
    let all = software::list();
    let a = ui.global::<App>();
    let top = all.iter().filter_map(|s| s.size).max().unwrap_or(1) as f32;
    a.set_logiciels_resume(format!("{} logiciels. La taille est celle déclarée par chacun ; certains ne la donnent pas.", all.len()).into());
    a.set_logiciels(list(
        all.iter()
            .map(|s| Logiciel {
                nom: s.name.as_str().into(),
                editeur: s.publisher.as_str().into(),
                taille: s.size.map_or("–".into(), |b| win::size(b).into()),
                date: s.date.as_str().into(),
                part: s.size.unwrap_or(0) as f32 / top,
            })
            .collect(),
    ));
    state(|s| s.software = all);
}

// ---------- Nettoyage ----------

fn measure_clean(ui: &Fenetre) {
    let a = ui.global::<App>();
    a.set_menage_en_cours(true);
    state(|s| {
        let admin = win::is_admin();
        let t = clean::targets();
        s.clean = vec![None; t.len()];
        s.opened.resize(t.len(), false);
        if s.checked.is_empty() {
            s.checked = t.iter().map(|t| t.default && (admin || !t.admin)).collect();
        }
    });
    show_clean(ui);
    background(ui, || clean::targets().iter().map(|t| Some(clean::parts(t))).collect(), |ui, sizes| {
        state(|s| s.clean = sizes);
        ui.global::<App>().set_menage_en_cours(false);
        show_clean(&ui);
    });
}

fn show_clean(ui: &Fenetre) {
    let a = ui.global::<App>();
    let admin = win::is_admin();
    let (rows, total): (Vec<Menage>, Option<u64>) = state(|s| {
        let sum = |v: &Vec<(String, u64)>| v.iter().map(|x| x.1).sum::<u64>();
        let top = s.clean.iter().flatten().map(sum).max().unwrap_or(0).max(1);
        let rows = clean::targets()
            .iter()
            .zip(&s.opened)
            .zip(s.clean.iter().zip(&s.checked))
            .map(|((t, &open), (places, &on))| {
                let size = places.as_ref().map(sum);
                let locked = t.admin && !admin;
                let text = match size {
                    None => "…".into(),
                    // Zéro sans les droits veut dire « pas pu regarder ».
                    Some(0) if locked => "–".into(),
                    Some(b) => win::size(b).into(),
                };
                let places = places.iter().flatten().filter(|p| p.1 > 0).map(|p| Paire { cle: p.0.as_str().into(), valeur: win::size(p.1).into() }).collect::<Vec<_>>();
                Menage {
                    nom: t.name.into(),
                    note: t.note.into(),
                    taille: text,
                    coche: on,
                    verrou: locked,
                    part: size.unwrap_or(0) as f32 / top as f32,
                    quoi: t.what.into(),
                    apres: t.after.into(),
                    sans_risque: t.safe,
                    lieux: list(if places.is_empty() { vec![Paire { cle: if locked { "Visible en administrateur" } else { "Rien à supprimer" }.into(), valeur: "".into() }] } else { places }),
                    ouvert: open,
                }
            })
            .collect();
        (rows, s.clean.iter().zip(&s.checked).filter(|x| *x.1).map(|x| x.0.as_ref().map(sum)).sum())
    });
    a.set_menages(list(rows));
    a.set_menage_possible(total.is_some_and(|t| t > 0));
    a.set_menage_total(total.map_or("Mesure en cours…".into(), |t| format!("{} à libérer", win::size(t)).into()));
}

// ---------- Réseau ----------

fn toggle_ping(ui: &Fenetre) {
    let a = ui.global::<App>();
    if let Some(run) = state(|s| s.ping.take()) {
        run.store(false, Relaxed);
        a.set_ping_actif(false);
        return;
    }
    let run = Arc::new(AtomicBool::new(true));
    state(|s| s.ping = Some(run.clone()));
    a.set_ping_actif(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let gateway = net::gateway();
        let (mut near, mut far) = (vec![], vec![]);
        while run.load(Relaxed) {
            let begin = std::time::Instant::now();
            if let Some(g) = gateway {
                near.push(net::ping(g));
            }
            far.push(net::ping(net::INTERNET));
            // 10 minutes glissantes
            for v in [&mut near, &mut far] {
                if v.len() > 600 {
                    v.remove(0);
                }
            }
            let (n, f, go) = (near.clone(), far.clone(), run.clone());
            if weak.upgrade_in_event_loop(move |ui| if go.load(Relaxed) { show_ping(&ui, &n, &f) }).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1).saturating_sub(begin.elapsed()));
        }
    });
}

fn show_ping(ui: &Fenetre, near: &[Option<u32>], far: &[Option<u32>]) {
    let a = ui.global::<App>();
    let cells = |s: net::Stats| -> ModelRc<SharedString> {
        list([format!("{:.0} ms", s.avg), format!("{} ms", s.max), format!("{:.1} ms", s.jitter), format!("{:.1} %", s.loss)].iter().map(|t| t.replace('.', ",").into()).collect())
    };
    let (g, i) = ((!near.is_empty()).then(|| net::stats(near)), net::stats(far));
    if let Some(g) = g {
        a.set_ping_box(cells(g));
    }
    a.set_ping_net(cells(i));
    a.set_ping_verdict(net::verdict(g, i, far.len()).into());
    let last = &far[far.len().saturating_sub(120)..];
    let top = last.iter().flatten().max().map_or(50, |&m| m.next_multiple_of(50).max(50));
    a.set_ping_echelle(format!("Réponse d'Internet sur les 2 dernières minutes, haut du graphique : {top} ms. Bande rouge : réponse perdue.").into());
    a.set_ping_courbe(list(last.iter().map(|v| v.map_or(-1.0, |v| v as f32 / top as f32)).collect()));
}

fn toggle_speed(ui: &Fenetre) {
    let a = ui.global::<App>();
    if let Some(cancel) = state(|s| s.speed.take()) {
        cancel.store(true, Relaxed);
        a.set_debit_en_cours(false);
        a.set_debit_envoi(false);
        needle(&a, 0.0);
        a.set_debit_texte("Mesure annulée".into());
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    state(|s| s.speed = Some(cancel.clone()));
    a.set_debit_en_cours(true);
    a.set_debit_envoi(false);
    needle(&a, 0.0);
    a.set_debit_descend("–".into());
    a.set_debit_monte("–".into());
    a.set_debit_ping("–".into());
    a.set_debit_texte("Mesure de la réception…".into());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let idle: Vec<_> = (0..5).map(|_| net::ping(net::INTERNET)).collect();
        let idle = net::stats(&idle);
        // Chaque affichage vérifie que la mesure n'a pas été annulée depuis.
        let show = |f: Box<dyn FnOnce(App) + Send>| {
            let c = cancel.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| if !c.load(Relaxed) { f(ui.global::<App>()) });
        };
        let down = speed::measure(speed::Way::Down, &cancel, |v| show(Box::new(move |a| needle(&a, v))));
        if let Some(d) = down {
            show(Box::new(move |a| {
                a.set_debit_descend(rate(d.rate));
                a.set_debit_envoi(true);
                a.set_debit_texte("Mesure de l'envoi…".into());
            }));
        }
        let up = down.and_then(|_| speed::measure(speed::Way::Up, &cancel, |v| show(Box::new(move |a| needle(&a, v)))));
        let c = cancel.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if c.load(Relaxed) {
                return;
            }
            state(|s| s.speed = None);
            let a = ui.global::<App>();
            a.set_debit_en_cours(false);
            // Le compteur se pose sur la réception, le chiffre qu'on cherche en premier.
            a.set_debit_envoi(false);
            needle(&a, down.map_or(0.0, |d| d.rate));
            a.set_debit_descend(down.map_or("–".into(), |d| rate(d.rate)));
            a.set_debit_monte(up.map_or("–".into(), |u| rate(u.rate)));
            let loaded = [down, up].into_iter().flatten().filter_map(|r| r.ping).reduce(f32::max);
            a.set_debit_ping(loaded.map_or("–".into(), |p| format!("{p:.0} ms").into()));
            a.set_debit_texte(match down {
                Some(d) => speed::verdict(d.rate, (idle.loss < 100.0).then_some(idle.avg), loaded).into(),
                None => "Serveur de mesure injoignable : vérifier la connexion puis réessayer".into(),
            });
        });
    });
}

fn needle(a: &App, v: f64) {
    a.set_debit_aiguille(speed::dial(v));
    a.set_debit_centre(if v > 0.0 { rate(v).trim_end_matches(" Mb/s").into() } else { "–".into() });
}

fn rate(v: f64) -> SharedString {
    if v >= 10.0 { format!("{v:.0} Mb/s") } else { format!("{v:.1} Mb/s").replace('.', ",") }.into()
}

// ---------- Fichier d'échange ----------

fn show_pagefiles(ui: &Fenetre) {
    let a = ui.global::<App>();
    let p = pagefile::state();
    a.set_echange_efface(p.wipe);
    a.set_echange_change(p.changed);
    a.set_echanges(list(
        p.files
            .iter()
            .map(|f| Echange {
                lettre: format!("{}:", f.letter).into(),
                taille: win::size(f.size).into(),
                note: match f.refusal {
                    Some(r) => r.into(),
                    None => format!("{} utilisés au plus depuis le démarrage", win::size(f.peak)).into(),
                },
                possible: f.refusal.is_none(),
            })
            .collect(),
    ));
    state(|s| s.pagefiles = p.files);
}

fn pagefile_done(ui: &Fenetre, ok: bool) {
    ui.global::<App>().set_message(if ok { "Réglage enregistré, appliqué au prochain redémarrage" } else { "Windows a refusé le changement" }.into());
    show_pagefiles(ui);
}

// ---------- Mineurs ----------

fn search_miners(ui: &Fenetre) {
    let a = ui.global::<App>();
    a.set_mineurs_en_cours(true);
    a.set_mineurs_titre("Recherche en cours…".into());
    a.set_mineurs_detail("Observation des programmes pendant 10 secondes".into());
    a.set_suspects(Default::default());
    background(ui, miner::search, |ui, (found, seen, hidden)| {
        let a = ui.global::<App>();
        let mut detail = format!("{seen} processus examinés");
        if hidden > 0 {
            detail += &format!(", dont {hidden} protégés par Windows et vus en partie seulement");
            if !win::is_admin() {
                detail += " : relancer en administrateur pour en voir plus";
            }
        }
        a.set_mineurs_detail(detail.into());
        a.set_mineurs_en_cours(false);
        state(|s| s.suspects = found);
        show_suspects(&ui);
    });
}

fn show_suspects(ui: &Fenetre) {
    let rows = state(|s| {
        s.suspects
            .iter()
            .map(|x| Suspect {
                niveau: x.level as i32,
                nom: x.process.name.as_str().into(),
                chemin: x.process.path.as_str().into(),
                raisons: x.reasons.join("\n").into(),
            })
            .collect()
    });
    let a = ui.global::<App>();
    a.set_suspects(list(rows));
    let (sure, all) = state(|s| (s.suspects.iter().filter(|x| x.level == disks::Level::Bad).count(), s.suspects.len()));
    a.set_mineurs_titre(match (sure, all) {
        (0, 0) => "Aucun mineur repéré".into(),
        (0, 1) => "1 programme à vérifier".into(),
        (0, n) => format!("{n} programmes à vérifier").into(),
        (1, _) => "1 mineur probable".into(),
        (n, _) => format!("{n} mineurs probables").into(),
    });
}
