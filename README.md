# AudioPulse Tray

Petit moniteur audio pour la zone de notification de Windows 10/11, écrit en Rust.
Il montre le trajet du son en trois étapes :

1. **Ce que joue l'app** : les canaux qu'elle remplit réellement (mesurés pour chaque appli), et pour
   VLC, MPC-HC et MPC-BE le codec, les canaux et la fréquence de la piste. Pour les autres lecteurs
   (Films & TV, Lecteur multimédia, mpv, PotPlayer…), AudioPulse retrouve le fichier qu'ils ont
   ouvert et lit ses pistes comme MediaInfo (piste par défaut du fichier).
2. **Ce que fait Windows** : format du mixeur, canaux, niveau réel de chaque canal.
3. **Ce qui sort** : périphérique de sortie, ton installation réelle d'enceintes (déclarée, ou lue
   dans Windows) et l'audio spatial s'il est actif (Windows Sonic, Dolby Atmos, DTS).

Il signale ce qui se passe entre deux étapes : **canaux fusionnés** (film 7.1 sur une sortie 5.1),
**son envoyé dans le vide** (canaux sans enceinte derrière), **upmix**, **faux surround** (canaux
qui ne font que recopier d'autres canaux), **bitstream** (confirmé par le mode exclusif),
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
- **bleu** : canal rempli alors que la source ne l'a pas (upmix), ou simple copie d'un autre canal
  (faux surround) ;
- **rouge ✕** : canal qui porte du son sans enceinte déclarée derrière.

### L'icône

Le chiffre dit ce qui sort vraiment : les canaux que l'appli suivie a remplis ces 20 dernières secondes
(YouTube en stéréo sur un mixeur 5.1 affiche `2.0`). Quand rien ne joue, c'est le format du mixeur Windows. Deux points en haut = canaux de hauteur (7.1.2…).
La couleur ne sert qu'aux situations à signaler, toujours avec un symbole :

| Tuile | Situation |
| --- | --- |
| neutre | rien à signaler |
| bleue ↑ | upmix : plus de canaux actifs que la source n'en contient, ou faux surround mesuré |
| orange ↓ | canaux de la source fusionnés dans d'autres (downmix) |
| rouge ✕ | des canaux portent du son sans enceinte déclarée |
| violette | bitstream vers l'ampli (probable, ou constaté par le mode exclusif) |
| pointillés | silence |
| point jaune | une source configurée ne répond pas |

## Configuration

Clic droit sur l'icône › **Options…** : tous les réglages, enregistrés aussitôt.

Ils sont gardés dans `%APPDATA%\AudioPulseTray\config.toml` (Options › Avancé › **Ouvrir**), relu
automatiquement s'il est modifié à la main :

- `speakers = "5.1"` : ton installation réelle, pour détecter le son envoyé dans le vide.
  Avec `"auto"`, AudioPulse reprend les enceintes cochées dans Windows (Panneau de configuration ›
  Son › ton périphérique › **Configurer**). Windows ne sait pas ce qui est branché derrière un ampli :
  si tu n'as jamais passé cet assistant, il suppose autant d'enceintes que de canaux.
- `[analysis] loopback = false` pour ne pas écouter la sortie (détection du faux surround).
- `[output] keep_awake = true` (ou menu **Garder la sortie numérique éveillée**) : envoie du silence
  en continu sur une sortie numérique (S/PDIF, HDMI) pour que l'ampli ne coupe pas le début des sons
  (notifications). Lâché après 10 min sans clavier ni souris pour laisser le PC se mettre en veille.
- `[upmix] mode = "x2"` ou `"x3"` (ou menu **Upmix stéréo**) : la stéréo recopiée sur les enceintes
  arrière (X2, 5.1) ou sur les côtés et l'arrière (X3, 7.1), enceintes principales baissées de
  `x2_db` / `x3_db` (-1,5 / -2,5 dB par défaut), graves envoyés au caisson (`lfe`). Le menu ne propose
  que ce que ta sortie permet. Nécessite [VB-Cable](https://vb-audio.com/Cable/) : pendant l'upmix,
  « CABLE Input » devient la sortie par défaut, AudioPulse la relit et envoie le résultat à ta vraie
  sortie (environ 40 ms de délai). Une source déjà multicanale passe telle quelle. Ta sortie habituelle
  est rétablie quand tu désactives ou quittes.
- `[update] check = false` pour ne pas vérifier les mises à jour (une requête par jour vers api.github.com).
- `[ui] notifications = false` pour couper les notifications (elles respectent le mode Ne pas déranger).

### Règles par appli

Options › **Règles** : tant qu'une appli tourne, AudioPulse peut choisir la **sortie**, l'**upmix**, le
**maintien en éveil** de la sortie numérique et activer le **HDR** ; à la fermeture, tout revient comme avant.

- Les applis entendues récemment sont proposées ; **Parcourir…** choisit n'importe quel `.exe`.
- Deux applis ouvertes : pour chaque réglage, celle lancée en dernier gagne.
- Un choix fait à la main pendant la règle (sortie, upmix) est respecté.
- L'état d'avant est noté dans `%APPDATA%\AudioPulseTray\rules-state.json` avant tout changement : après
  un plantage, il est rétabli au lancement suivant.
- Deux exécutables de même nom : écrire le chemin complet dans `app`, dans `config.toml`.
- **HDR** ON ou OFF vaut pour tous les écrans allumés compatibles ; chacun retrouve ensuite son état d'avant. L'appli est
  repérée dans la seconde qui suit son lancement : un jeu qui ne regarde le HDR qu'au tout début
  peut demander d'être relancé.

- **Profil couleur** (Windows 11) : par écran, parmi les profils ICC déjà associés à cet écran dans
  Windows (Paramètres › Affichage › Profil de couleur). Windows garde un profil pour le SDR et un autre
  pour le HDR : AudioPulse change celui du mode en cours. Un lecteur qui gère lui-même les couleurs
  (madVR, mpv) peut l'ignorer ou ne le lire qu'au lancement.
- Les applis déjà vues (nom et chemin, pour l'icône) sont gardées dans `apps.json`, à côté de `config.toml`.

### HDR

Options › **HDR** (ou clic droit › **HDR**) : un interrupteur par écran compatible, et la liste
des applis avec leur icône : **ON** ou **OFF** tant que l'appli tourne, **Auto** pour ne rien changer. Le
bouton **…** ouvre tous ses réglages (sortie, upmix, profil couleur : c'est sa règle). Un écran changé à la main
pendant une règle garde ce choix quand elle se termine.

En haut de la fenêtre de détail :

- **HDR** : au moins un écran de Windows est en HDR.
- **HDR10**, **HLG**, **HDR10+**, **Dolby Vision** : le format du film, lu dans le fichier (MKV, MP4). Un
  film qui porte HDR10+ et Dolby Vision montre les deux. Badge grisé : Windows est en SDR.

`[ui] show_hdr = false` pour ne pas les afficher.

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
- Les badges HDR10+ et Dolby Vision disent ce que contient le fichier, pas ce que l'écran affiche :
  Windows ne le publie pas, et beaucoup de lecteurs n'envoient que la base HDR10. Netflix, YouTube et
  les autres sites ou applis de streaming n'ont pas de fichier à lire : seul le badge HDR y apparaît.
- Navigateurs : faute d'URL, un changement de titre de fenêtre (onglet, vidéo) remet à zéro les
  canaux mémorisés.
- Bitstream : quand un lecteur joue un format Dolby/DTS sans aucun son dans le mixeur, AudioPulse
  vérifie si la sortie est prise en **mode exclusif** (Windows refuse alors tout autre flux). Oui :
  bitstream constaté. Non : ce n'est pas du bitstream (lecteur muet, autre sortie). Un lecteur qui
  décode en PCM en mode exclusif donne le même signe que le bitstream : on ne peut pas les distinguer
  de l'extérieur.
- Faux surround : AudioPulse écoute la sortie (capture « loopback », rien n'est enregistré) et mesure,
  par demi-seconde, si les surround et le centre sont des copies de l'avant (corrélation ≥ 0,97 sur
  3 s au moins). La mesure porte sur tout le mixage : elle n'est attribuée à une appli que si elle
  joue seule. Un upmix qui retarde ou filtre les surround (Pro Logic II, FreeSurround) n'est pas vu
  comme une copie. La capture ne tourne que quand du son sort sur plus de deux canaux.
- Audio spatial : le format actif est lu par l'API Windows (Windows 10 1903 et plus). Avec un rendu
  casque, les canaux affichés sont ceux du mixeur, pas le rendu binaural qui arrive aux oreilles.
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
