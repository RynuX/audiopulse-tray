# AudioPulse Tray

Petit moniteur audio pour la zone de notification de Windows 10/11, écrit en Rust.
Il montre le trajet du son en trois étapes :

1. **Ce que joue l'app** : les canaux qu'elle remplit réellement (mesurés pour chaque appli), et pour
   VLC, MPC-HC et MPC-BE le codec, les canaux et la fréquence de la piste.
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

Ensuite, plus besoin de retélécharger : AudioPulse regarde une fois par jour s'il existe une nouvelle
version et propose **Mettre à jour vers vX** dans son menu. Un clic télécharge la version depuis
GitHub, remplace l'exe au même endroit et relance l'appli. Lancer un autre exe d'AudioPulse pendant
qu'il tourne ferme l'ancien et prend sa place.

## Utilisation

| Action | Effet |
| --- | --- |
| Survol de l'icône | Résumé en 3 ou 4 lignes |
| Clic gauche | Fenêtre de détail : se déplace en glissant l'en-tête, Échap ferme, Ctrl+C copie, P épingle |
| Clic droit | Menu : détails, copier le résumé (avec l'historique), source prioritaire (auto, VLC, MPC, Windows), paramètres, lancer au démarrage, module VLC, mise à jour, quitter |

### Le plan des canaux

La fenêtre de détail dessine les canaux à leur place autour de toi, pour l'appli suivie (le lecteur,
sinon l'appli la plus forte) :

- **plein** : le canal porte du son (plus il est clair, plus il est fort) ;
- **vide** : le canal existe mais l'appli n'y envoie rien (stéréo sur une sortie 5.1, par exemple) ;
- **pointillé orange et flèche** : canal de la source sans canal de sortie, mélangé dans celui que
  pointe la flèche (7.1 lu en 5.1 : les latérales vont dans les arrières) ;
- **bleu** : canal rempli alors que la source ne l'a pas (upmix) ;
- **rouge ✕** : canal qui porte du son sans enceinte déclarée derrière.

### L'icône

Le chiffre dit ce qui sort vraiment : les canaux que l'appli suivie a remplis ces 20 dernières secondes
(YouTube en stéréo sur un mixeur 5.1 affiche `2.0`). Quand rien ne joue, c'est le format du mixeur Windows. Deux points en haut = canaux de hauteur (7.1.2…).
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
- `[update] check = false` pour ne pas vérifier les mises à jour (une requête par jour vers api.github.com).
- `[ui] notifications = false` pour couper les notifications (elles respectent le mode Ne pas déranger).

### Activer l'interface web de MPC-HC / MPC-BE

Options › Lecteur › Interface Web : cocher **Écouter sur le port** (13579 par défaut).
L'interface web de MPC ne donne pas le codec : AudioPulse lit l'en-tête du fichier en cours
(MKV/WebM et MP4/MOV), une seule fois par fichier. `[mpc] read_files = false` pour s'en passer.

### VLC : le module

Clic droit sur l'icône › **Installer le module VLC** (VLC fermé). Un petit script Lua est copié dans
`%APPDATA%\vlc\lua\intf\audiopulse.lua` et deux lignes sont ajoutées à la configuration de VLC
(`extraintf=luaintf`, `lua-intf=audiopulse` ; copie de sécurité dans `vlcrc.avant-audiopulse`).
VLC écrit alors toutes les 2 secondes, dans `%APPDATA%\AudioPulseTray\vlc-now.json`, la piste audio
**réellement choisie** : rien ne passe par le réseau, pas de mot de passe. Le même menu le retire.

L'interface web de VLC reste possible en secours : elle n'est utilisée que si `[vlc] password` est
renseigné, et elle ne dit pas quelle piste est active.

## Limites connues (honnêtes)

- Windows ne publie pas le format dans lequel une application lui envoie le son. Sans lecteur
  compatible (jeux, navigateurs, Spotify…), on voit le format du mixeur et les canaux qui portent du son,
  pas le codec d'origine.
- Sans le module VLC, la piste exacte de VLC est inconnue. MPC ne dit pas non plus quelle piste est
  active : c'est la piste « par défaut » du fichier qui est affichée.
- Les canaux mesurés pour une appli sont ceux du mixeur Windows : un 7.1 lu sur un mixeur 5.1 apparaît
  en 5.1 (c'est la fusion qu'on veut voir), mais le nombre de canaux de la source vient du lecteur.
- Détails de piste (débit, CBR/VBR, résolution) : lus dans le fichier comme le fait MediaInfo
  (en-têtes MKV/MP4, statistiques de mkvmerge, première trame AC3/E-AC3/DTS/TrueHD). Un format avec
  perte (Dolby Digital, DD+, DTS, AAC) n'a pas de résolution en bits : rien n'est affiché.
  DTS-HD MA écrit sa résolution dans le flux (lue). TrueHD ne l'écrit pas : seule l'étiquette
  BitDepth du MKV, si elle existe, est affichée.
- Atmos (DD+ JOC et TrueHD) et DTS:X (et IMAX Enhanced) sont détectés dans la première trame du
  fichier. VLC ne les signale pas : il faut un fichier local lisible.
- Navigateurs : faute d'URL, un changement de titre de fenêtre (onglet, vidéo) remet à zéro les
  canaux mémorisés.
- Le bitstream est **déduit** (format Dolby/DTS en lecture et aucun son dans le mixeur), pas mesuré.
- Un upmix fait par l'ampli (Dolby Surround, Neural:X) est invisible depuis Windows.
- Les barres « Niveau par canal » sont celles de la sortie, toutes applis confondues ; le plan, lui,
  montre l'appli suivie seule.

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
