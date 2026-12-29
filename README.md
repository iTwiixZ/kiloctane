<p align="center"><img src="docs/icone.png" width="96" alt=""></p>
<h1 align="center">Kiloctane</h1>
<p align="center">Le tableau de bord de votre PC Windows, en un seul fichier.</p>
<p align="center"><a href="https://github.com/iTwiixZ/kiloctane/releases/latest"><b>Télécharger la dernière version</b></a></p>

![La page Ressources : trois cadrans et la courbe des mesures](docs/mesures.png)

Kiloctane réunit dans un petit programme ce qui demande d'habitude plusieurs logiciels : état des disques, mesures en direct, recherche de fichiers, ménage, réseau. Fermé, il ne laisse rien tourner (sauf la sonde de température, si vous l'activez), et chaque outil ne travaille que lorsqu'il est ouvert.

## Ce qu'il fait

| | |
| --- | --- |
| **Santé** | État des disques (SMART, usure NVMe), mémoire, écrans, arrêts brutaux de Windows |
| **Ressources** | Processeur, mémoire, carte graphique, disques et réseau, avec minimum, maximum et courbe sur une heure |
| **Réseau** | Débit, ping, gigue et pertes, pour savoir si un problème vient de la box ou de la ligne |
| **Trouver un fichier** | Tous les noms de fichiers du PC, au fil de la frappe (`Ctrl K`) |
| **Texte à l'écran** | Tracer un rectangle n'importe où : le texte est copié |
| **Espace disque** | Carte de ce qui remplit un disque, plus gros fichiers, doublons |
| **Nettoyage** | Fichiers temporaires et caches, avec l'explication de chacun avant de supprimer |
| **Logiciels, Démarrage** | Désinstaller, choisir ce qui se lance avec Windows |
| **Mineurs crypto** | Repère un programme qui utiliserait le PC pour miner à votre insu |
| **Widget** | Petite fenêtre toujours visible, pour garder un œil sur les températures en jeu |

Thème clair ou sombre, cinq couleurs, image de fond au choix.

![La page Apparence](docs/apparence.png)

## Installer

1. Télécharger `kiloctane.exe` depuis la [dernière version](https://github.com/iTwiixZ/kiloctane/releases/latest).
2. L'ouvrir. Il marche tel quel, sans installation.
3. Pour l'avoir dans le menu Démarrer : **Installer sur ce PC**, en bas du menu.

Windows 10 ou 11, 64 bits. Le programme n'est pas signé : Windows peut afficher « Windows a protégé votre ordinateur » à la première ouverture. **Informations complémentaires**, puis **Exécuter quand même**. L'empreinte SHA-256 de chaque fichier est affichée sur la page de la version.

## Mettre à jour

Kiloctane signale une nouvelle version dans son menu. Après votre accord, il la télécharge, vérifie son empreinte, puis se relance. La vérification se fait au plus une fois par jour et se coupe dans **Apparence**.

## Bon à savoir

- **Droits administrateur** : jamais demandés d'office. Ils servent à lire les dossiers protégés, à accélérer l'analyse et à nettoyer les fichiers de Windows.
- **Température du processeur** : désactivée au départ. L'activer installe le pilote signé [PawnIO](https://pawnio.eu) et une petite sonde, retirables à tout moment.
- **Ventilateurs et tensions de la carte mère** : non lus.
- **Vie privée** : aucun compte, aucune statistique. Les noms de fichiers et les captures restent en mémoire et ne quittent jamais le PC. Internet ne sert qu'aux tests de la page Réseau (Cloudflare) et à la mise à jour (GitHub).

## Compiler

Avec [Rust](https://rustup.rs) et les outils de compilation Visual Studio :

```powershell
cargo build --release          # target\release\kiloctane.exe
cargo test --profile essai     # tests
.\target\release\kiloctane.exe --widget
.\target\release\kiloctane.exe --diag rapport.txt C   # tout ce que lit l'outil, en texte
```

<details>
<summary>Où se trouve quoi</summary>

| Fichier | Rôle |
| --- | --- |
| `src/scan.rs` | Analyse d'espace : table NTFS en administrateur, parcours des dossiers sinon ; carte |
| `src/search.rs` | Noms de tous les fichiers en mémoire, recherche au fil de la frappe |
| `src/ocr.rs` | Capture d'un écran, lecture du texte par Windows, raccourci clavier |
| `src/live.rs`, `src/measures.rs` | Mesures en direct, historique d'une heure ; arrêt d'un programme |
| `src/update.rs` | Mise à jour depuis GitHub, avec vérification de l'empreinte |
| `src/kind.rs` | Nature des fichiers (jeux, vidéos…), qui donne les couleurs de la carte |
| `src/dup.rs` | Doublons parmi photos, vidéos, sons, archives et documents |
| `src/disks.rs`, `src/checkup.rs` | SMART et journal NVMe ; bilan de la machine |
| `src/probe.rs`, `src/sensors.rs` | Température du processeur : service Windows par le pilote PawnIO, sinon Core Temp ou MSI Afterburner s'il est ouvert |
| `src/startup.rs`, `src/clean.rs`, `src/software.rs` | Démarrage, nettoyage, désinstallation |
| `src/net.rs`, `src/speed.rs` | Stabilité de la connexion, débit |
| `src/miner.rs` | Détection de mineurs de cryptomonnaie en cours d'exécution |
| `src/pagefile.rs` | Réglage du fichier d'échange, jamais supprimé directement |
| `src/remove.rs` | Suppression depuis Espace disque, avec refus des emplacements système |
| `src/install.rs`, `src/look.rs`, `src/about.rs`, `src/win.rs` | Installation, apparence, nom d'un programme, aides Windows |
| `ui/` | Interface ; couleurs, tailles et cadrans dans `base.slint` |

</details>

## Crédits

Textes complets dans [LICENCES.md](LICENCES.md). Interface faite avec [Slint](https://slint.dev), sous sa licence libre de redevances. Icônes [Lucide](https://lucide.dev) (ISC). Modules [PawnIO](https://github.com/namazso/PawnIO.Modules) © namazso (LGPL-2.1 ou ultérieure), repris tels quels.
