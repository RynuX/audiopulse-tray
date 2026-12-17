# AudioPulse Tray

Petit moniteur audio pour la zone de notification de Windows 10/11, écrit en Rust.
Il montre le trajet du son en trois étapes :

1. **Ce que joue l'app** : codec, canaux et fréquence, quand le lecteur les expose (VLC, MPC-HC, MPC-BE).
2. **Ce que fait Windows** : format du mixeur, canaux, niveau réel de chaque canal.
3. **Ce qui sort** : périphérique de sortie et, si tu la déclares, ton installation réelle d'enceintes.

Il signale ce qui se passe entre deux étapes : **canaux fusionnés** (film 7.1 sur une sortie 5.1),
**son envoyé dans le vide** (canaux sans enceinte derrière), **upmix**, **bitstream** probable,
**rééchantillonnage**, **silence**. Il garde l'historique des 10 derniers changements de format
et peut prévenir par une notification quand la sortie change ou que le format se dégrade.

## Télécharger

Dernière version : [audiopulse-tray.exe](https://github.com/RynuX/audiopulse-tray/releases/latest/download/audiopulse-tray.exe)
(toutes les versions : [Releases](https://github.com/RynuX/audiopulse-tray/releases)).
L'exe n'est pas signé : SmartScreen demande « Informations complémentaires › Exécuter quand même ».

## Utilisation

| Action | Effet |
| --- | --- |
| Survol de l'icône | Résumé en 3 ou 4 lignes |
| Clic gauche | Fenêtre de détail : se déplace en glissant l'en-tête, Échap ferme, Ctrl+C copie, P épingle |
| Clic droit | Menu : détails, copier le résumé (avec l'historique), source prioritaire (auto, VLC, MPC, Windows), paramètres, lancer au démarrage, quitter |

### L'icône

Le chiffre dit le format de sortie (`2.0`, `5.1`, `7.1`). Deux points en haut = canaux de hauteur (7.1.2…).
La couleur ne sert qu'aux situations à signaler, toujours avec un symbole :

| Tuile | Situation |
| --- | --- |
| neutre | rien à signaler |
| bleue ↑ | upmix : plus de canaux actifs que la source n'en contient |
| orange ↓ | canaux de la source fusionnés dans d'autres (downmix) |
| rouge ✕ | des canaux portent du son sans enceinte déclarée |
| violette | bitstream probable vers l'ampli |
| pointillés | silence |
| point jaune | une source configurée ne répond pas |

## Configuration

`%APPDATA%\AudioPulseTray\config.toml`, créé au premier lancement (menu **Paramètres…**).
Il est relu automatiquement à chaque enregistrement.

- `speakers = "5.1"` : ton installation réelle. Indispensable pour détecter le son envoyé dans le vide,
  car Windows ne sait pas combien d'enceintes sont branchées derrière un ampli.
- `[vlc] password` : **obligatoire**. VLC refuse de démarrer son interface web sans mot de passe.
- `[ui] notifications = false` pour couper les notifications (elles respectent le mode Ne pas déranger).

### Activer l'interface web de MPC-HC / MPC-BE

Options › Lecteur › Interface Web : cocher **Écouter sur le port** (13579 par défaut).
L'interface web de MPC ne donne pas le codec : AudioPulse lit l'en-tête du fichier en cours
(MKV/WebM et MP4/MOV), une seule fois par fichier. `[mpc] read_files = false` pour s'en passer.

### Activer l'interface web de VLC

Outils › Préférences › Tout afficher › Interface › Interfaces principales : cocher **Web**.
Puis Interfaces principales › Lua : définir un mot de passe, le recopier dans `config.toml`, redémarrer VLC.

## Limites connues (honnêtes)

- Windows ne publie pas le format dans lequel une application lui envoie le son. Sans lecteur
  compatible (jeux, navigateurs, Spotify…), on voit le format du mixeur et les canaux qui portent du son,
  pas le codec d'origine.
- VLC 3 ne dit pas quelle piste audio est active : s'il y en a plusieurs, la première est affichée.
  MPC non plus : c'est la piste « par défaut » du fichier qui est affichée.
- Dans un MKV, DTS-HD MA et TrueHD Atmos ne se distinguent pas toujours de leur cœur (DTS, TrueHD)
  sans décoder le flux : le nom affiché peut être le plus générique des deux.
- Le bitstream est **déduit** (format Dolby/DTS en lecture et aucun son dans le mixeur), pas mesuré.
- Un upmix fait par l'ampli (Dolby Surround, Neural:X) est invisible depuis Windows.
- Les niveaux par canal sont ceux de la sortie, toutes applis confondues.

## Compiler

```sh
cargo test
cargo build --release   # target/release/audiopulse-tray.exe
```

La CI GitHub (Windows) lance fmt, clippy, les tests et publie l'exe en artefact.
Dépendance Windows : crate `windows` 0.62 (les noms et signatures de l'API changent entre versions).

## Mentions légales

Dolby, Dolby Atmos, Dolby Digital, Dolby Digital Plus et Dolby TrueHD sont des marques de
Dolby Laboratories. DTS et DTS-HD sont des marques de DTS, Inc. (Xperi). VLC est une marque de VideoLAN.
Ces noms servent uniquement à décrire le format détecté ; aucun logo n'est utilisé.
AudioPulse Tray n'est ni affilié, ni approuvé, ni certifié par ces sociétés.

Licence MIT.
