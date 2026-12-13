# BanLite : conception et comparaison avec addok

*Rapport du 11 décembre 2026, complété le 12 pour l'historique des adresses
(2.6 et 4.4). Données : BAN du 10–11 décembre 2026.*

Ce rapport explique comment BanLite est conçu, comment il a été mesuré face
à addok et ce qui a été essayé pour l'accélérer. Pour s'en servir, voir le
[README](../README.md) et [UTILISATION.md](UTILISATION.md) ; pour les seuls
résultats, [BENCHMARK.md](BENCHMARK.md).

- [1. Résumé](#1-résumé)
- [2. Architecture](#2-architecture)
  - [2.1 Format d'index : colonnaire, mmap, sans désérialisation](#21-format-dindex--colonnaire-mmap-sans-désérialisation)
  - [2.2 Normalisation](#22-normalisation)
  - [2.3 Géocodage direct](#23-géocodage-direct)
  - [2.4 Points d'adresse et géocodage inverse](#24-points-dadresse-et-géocodage-inverse)
  - [2.5 API](#25-api)
  - [2.6 Historique des adresses disparues](#26-historique-des-adresses-disparues)
- [3. Méthodologie](#3-méthodologie)
  - [3.1 Environnement](#31-environnement)
  - [3.2 Corpus](#32-corpus)
  - [3.3 Installation addok de bout en bout](#33-installation-addok-de-bout-en-bout)
- [4. Qualité](#4-qualité)
  - [4.1 Corpus synthétique](#41-corpus-synthétique)
  - [4.2 Adresses réelles (DVF)](#42-adresses-réelles-dvf)
  - [4.3 Relecture : saisie, mots répétés, lieux-dits](#43-relecture--saisie-mots-répétés-lieux-dits)
  - [4.4 Avec l'historique des adresses disparues](#44-avec-lhistorique-des-adresses-disparues)
- [5. Efficacité](#5-efficacité)
  - [5.1 Débit et latence sous charge](#51-débit-et-latence-sous-charge)
  - [5.2 Ressources](#52-ressources)
- [6. Démarche d'optimisation](#6-démarche-doptimisation)
- [7. Limites et suites possibles](#7-limites-et-suites-possibles)
- [8. Reproduire](#8-reproduire)
- [9. Références](#9-références)

## 1. Résumé

L'objectif était un géocodeur direct et inverse pour la Base Adresse Nationale.
Il devait être fiable, le plus rapide possible et sobre en ressources. Il devait
aussi tenir compte d'un point (lat, lon) pour classer les résultats, les plus
proches d'abord. La référence est l'installation officielle : addok,
l'image `etalab/addok`, avec Redis et le bundle France pré-construit par la BAN,
vérifié par une reconstruction complète depuis l'export officiel (3.3).

| | **BanLite (Rust)** | **addok (officiel)** | Rapport |
|---|---:|---:|---:|
| Bonne réponse, corpus synthétique (67 367 requêtes, 13 jeux) | **99,45 %** | 94,36 % | |
| Réponse à < 100 m, adresses réelles DVF (25 779) | **83,87 %** | 82,27 % | |
| Débit maximal, mélange des 13 jeux | **54 300 req/s** | 1 550 req/s | ×35 |
| Débit, géocodage inverse seul (16 connexions) | **166 000 req/s** (229 000 à 64 connexions) | 4 480 req/s | ×37 |
| Latence médiane / p99 (16 connexions) | **0,28 / 2,1 ms** | 6,1 / 74 ms | ×22 / ×35 |
| Débit sur **un seul cœur** | 4 800 req/s | — | 3,1× le débit max. d'addok |
| Mémoire en service | **≈ 60 Mo** propres + ≈ 370 Mo d'index projeté (cache disque récupérable ; 36 100 req/s encore avec 400 Mo en tout, 8 500 avec 250 Mo) | 5,1 Go (Redis) + 0,5 à 0,9 Go (workers) | ÷13 à ÷100 |
| Disque | **444 Mo** (index) + 8 Mo (binaire) | 3,3 Go (SQLite + RDB) | ÷7,4 |
| Démarrage | **75 ms** (0,27 s pour la 1ʳᵉ requête à froid) | 13,3 s (chargement Redis) | ×180 |
| Construction de l'index France | **33 s**, 1 cœur, 3,3 Go en pointe | 6 min 9 s sur 23 workers, Redis 5,3 Go en pointe | ×11 |
| API | celle d'addok : `/search`, `/reverse`, `/search/csv`, `/reverse/csv`, mêmes propriétés, mêmes erreurs (2.5) | | |
| Dépendances de service | aucune : un binaire, un fichier | Python, gunicorn, Redis, SQLite, Docker | |

Le moteur fait mieux qu'addok en qualité sur les deux corpus, et l'écart est
large sur les requêtes difficiles :

| Jeu | BanLite | addok |
|---|---:|---:|
| Proximité, sans commune, départagée par le point | 98,7 % | 73,0 % |
| Nom de commune seul | 97,4 % | 86,2 % |
| Faute de frappe dans la commune | 99,5 % | 90,5 % |
| Type de voie omis | 98,8 % | 88,5 % |

Il est aussi un à deux ordres de grandeur plus économe en temps, en mémoire et
en disque.

## 2. Architecture

```
CSV BAN (adresses + lieux-dits) ──build (33 s)──▶ france.bin (444 Mo, immuable)
                                                     │ mmap (lecture seule)
                     ┌───────────────────────────────┴──────────────────────┐
             search (direct)                                       reverse (inverse)
   FST des termes + listes d'entités + index direct          R-tree des voies (ordre de Hilbert)
                     └──────────── serve : API HTTP compatible addok ───────┘
```

### 2.1 Format d'index : colonnaire, mmap, sans désérialisation

L'index est un seul fichier en colonnes. Chaque section est un tableau de types
simples (`u32`, `i32`, `f32`…), aligné sur 8 octets. À l'ouverture, on projette
le fichier en mémoire (`mmap`) et on y emprunte les colonnes, avec
`bytemuck::try_cast_slice`, sans copie ni désérialisation. L'ouverture prend
0,3 ms. Le noyau ne charge que les pages touchées, et plusieurs processus
partagent la même copie en cache. Seules les tailles sont vérifiées à
l'ouverture. Tout accès hors bornes provoquerait une panique, jamais un
comportement indéfini. Le fichier est écrit dans un fichier temporaire puis
renommé, si bien qu'un serveur ne voit jamais un index à moitié écrit.

Le choix du format a été discuté en amont :

- **Parquet** est excellent pour l'échange, mais il est compressé par pages. Il
  faut décoder pour lire, ce qui est incompatible avec l'accès aléatoire d'un
  index.
- **Arrow IPC** est projetable en mémoire, mais il apporte une dépendance lourde
  pour un usage où un format maison de quelques dizaines de lignes suffit.

| Section | Taille | Rôle |
|---|---:|---|
| `adr_blk` | 106 Mo | les 26,1 M points d'adresse, un bloc compressé par voie : numéros, indices de répétition, coordonnées (voir 2.4) |
| `adr_off`, `ent_addr` | 2 × 10 Mo | début du bloc de chaque entité, et numéro global de son premier point d'adresse |
| `rev_streets`, `rev_leaf`, `rev_box` | 16 Mo | index spatial : voies rangées selon une courbe de Hilbert, boîtes des feuilles et des nœuds |
| `ent_*` | ≈ 140 Mo | 2,47 M entités : 35 309 communes (une par couple commune × code postal), 2,21 M voies, 231 k lieux-dits |
| `name/city/sec.ids` | ≈ 60 Mo | listes d'entités par terme, trois catégories |
| `fwd.bytes` | 39 Mo | index direct : termes de chaque entité, en varint par différences |
| `terms.fst` | < 3 Mo | dictionnaire de 400 k termes (transducteur à états finis) |
| `terms_rev.fst` | 3,8 Mo | les mêmes termes écrits à l'envers, pour la recherche approchée par la fin du mot |

Seuls les points d'adresse font exception au principe « une section = un
tableau » : leurs blocs se décodent à la lecture, en quelques nanosecondes
par valeur, parce qu'ils occupaient 61 % du fichier (voir 2.4).

### 2.2 Normalisation

La requête et les données passent par la même normalisation :

- **Casse et accents** : passage en minuscules, accents retirés (œ, æ et ß
  compris), ponctuation remplacée par des espaces.
- **Découpage** à la frontière entre chiffres et lettres, pour que « 36bis »
  donne « 36 » et « bis ».
- **Abréviations** usuelles (av, bd, st…) et de la DGFiP (VLA, TRA, RPE…),
  en deux groupes :
  - celles qui ne sont jamais un mot sont remplacées par leur forme développée,
    à l'indexation comme à la requête ;
  - celles qui sont aussi des mots ou des noms courants (« Prés », « Lot »,
    « Ham », « Pas », « Che », « Aven », « r »…) ne sont développées qu'à la
    requête, comme seconde lecture du mot : « PAS DES LILAS » trouve le passage
    des Lilas, et « rue des Prés » ne devient pas « rue du Président ».

Le numéro et l'indice de répétition sont extraits en tête de requête :

- un numéro a au plus 4 chiffres, car 5 chiffres en tête forment un code postal ;
- « P3 », découpé en « p » « 3 », est recollé ;
- le champ `rep` de la BAN contient des valeurs parasites (« chemin »,
  « villa »), d'où une liste stricte de formes acceptées.

Les suffixes DGFiP B, T, Q et C valent bis, ter, quater et quinquies.

### 2.3 Géocodage direct

Le modèle est une **recherche par jetons sur des entités** : voies, lieux-dits
et communes. Chaque terme a trois listes d'entités, triées :

- **nom** : le nom de la voie, ou de la commune ;
- **localité** : la commune et le code postal d'une voie ;
- **secondaire** : anciennes communes, libellés d'acheminement et lieux-dits des
  adresses (`nom_ld`).

Dans un arrondissement de Paris, Lyon ou Marseille, la localité est la ville
entière (« Lyon ») et le nom de l'arrondissement (« Lyon 2e Arrondissement »)
un nom secondaire : il se cherche, mais son absence de la requête ne coûte
rien. Avant cela, « rue Victor Hugo Lyon » donnait Chazelles-sur-Lyon avant
Lyon, et « rue de la Paix Paris » Le Touquet-Paris-Plage avant Paris. Aucune
des 67 367 réponses du corpus synthétique n'en est changée, et une seule des
25 779 du corpus DVF.

1. **Créneaux.** Chaque jeton de la requête devient un créneau. Il contient le
   terme exact et, si le jeton est absent du dictionnaire, ses variantes à
   distance de Levenshtein 1 (2 à partir de 8 lettres). Ces variantes viennent
   d'un **automate de Levenshtein** parcouru directement sur le FST
   (Schulz & Mihov, 2002), via la crate `levenshtein_automata` de tantivy, qui
   gère aussi les transpositions. À distance 2, le parcours est coupé en
   deux (méthode avant-arrière de Mihov & Schulz, 2004) : à l'endroit avec
   au plus une faute dans la première moitié du mot, puis sur le
   dictionnaire des termes écrits à l'envers avec au plus une faute dans la
   seconde moitié. Il ne coûte que 3,8 Mo de plus, sans table de
   suppressions à la SymSpell ni BK-tree. Si le
   meilleur score textuel reste sous 0,8, la recherche est relancée avec des
   variantes pour les jetons qui existent tels quels : c'est le cas d'une faute
   qui forme un autre mot existant. Les mots très fréquents, présents dans plus
   de 20 000 entités (« rue », « croix »), ne sont pas soupçonnés, et la relance n'a pas lieu si aucun mot
   ne l'est. Un terme de l'index ne satisfait qu'un jeton : le terme exact d'un
   jeton n'est pas la variante d'un autre (« paris pari » ne compte pas deux
   fois « paris »). Un mot répété en fin de requête est gardé : c'est souvent
   la commune qui porte le nom de la voie (« Route de Camelin Camelin »). Son
   créneau ne compte que si le candidat contient le terme une seconde fois,
   dans une autre catégorie (nom de voie et commune), et il est facultatif :
   il ne génère pas, et un candidat qui ne le satisfait pas n'est pas pénalisé
   (le second « de » de « rue de la croix de » ne peut pas figurer dans le
   nom, où chaque terme n'est stocké qu'une fois). En cours de saisie, il
   garde ses complétions : « rue de la la » cherche « rue de la lande ».
2. **Autocomplétion.** Le dernier jeton peut être un préfixe. Les identifiants
   de termes suivent l'ordre lexicographique du FST, donc les complétions
   forment une **plage contiguë d'identifiants**. On la vérifie sur chaque
   candidat via l'index direct. La plage est calculée sur le mot tel que
   saisi, avant développement des abréviations : « car » se complète en
   « carcassonne » et pas seulement en « carrefour ». Le poids du mot saisi est
   celui de sa complétion la plus fréquente, trouvée à l'aide du maximum
   précalculé de chaque bloc de 256 termes consécutifs. Il ne dépend donc pas
   de la complétion que contient chaque candidat, et une complétion plus rare
   est moins créditée (0,9 × le rapport des poids à la puissance 0,25) :
   « pari » privilégie « paris » sur « parisis ». Les termes exacts des autres
   jetons sont exclus de ce calcul (« chemin des vignes ch »).
3. **Génération des candidats.** Elle part des créneaux les plus sélectifs, par
   fusion de listes triées. Les entités sont **numérotées par importance
   décroissante** (rang statique). Pour un mot très fréquent (« rue » : un
   million d'entités), on ne lit donc que les 10 000 premières entrées (20 000
   si le mot en cours de saisie ne génère pas), qui
   sont les entités les plus importantes. Les candidats venus d'un autre mot
   et situés au-delà de cette coupure reçoivent quand même le crédit du mot
   fréquent : on les cherche dans sa liste complète (recherche
   exponentielle). Et quand l'intersection des deux mots les plus sélectifs
   a été calculée (voir 6), ses entités restent candidates même au-delà des
   coupures. C'est l'élagage statique d'index de
   la littérature des moteurs de recherche (index ordonnés par impact,
   *tiering*).
   - Les filtres (`type`, `postcode`, `citycode`) sont appliqués **avant**
     cette coupure.
   - Si un point est fourni et que la génération a été tronquée (ou faite par
     intersection, voir 6), on ajoute les voies (et leurs communes) des
     3 000 points d'adresse les plus proches, et les 300 lieux-dits les plus
     proches. Une « rue de l'Église » ou un « Le Bourg » voisins ne peuvent
     ainsi pas être éclipsés par ceux des grandes villes.
   - Le mot en cours de saisie ne génère pas, sauf en dernier recours. S'il
     est déjà un terme complet et sélectif (au plus 5 000 entités), ses
     entités sont ajoutées aux candidats : sans elles, « rue de dallon »
     ne trouverait que les voies les plus importantes de « rue » et « de ».
4. **Complétion des candidats.** Les créneaux non générateurs sont vérifiés en
   parcourant les quelques termes de chaque candidat dans l'index direct. On
   évite ainsi d'intersecter des listes immenses : c'est ce qui ramène
   « chemin d » de 20 ms à quelques millisecondes.
5. **Score textuel.** C'est un **indice de Tversky pondéré par l'IDF**
   (Tversky, 1977 ; Spärck Jones, 1972) :
   `recouvrement / (recouvrement + manquants + 0,25·surplus_nom + 0,1·surplus_localité)`.
   - Les jetons du candidat absents de la requête coûtent moins cher que
     l'inverse, car on omet souvent une partie du nom officiel.
   - Une variante avec faute est créditée à 0,85 (distance 1) ou 0,7
     (distance 2), une complétion à 0,9 au plus, la forme développée d'une
     abréviation ambiguë à 0,95.
   - Sans aucune localité dans la requête, un facteur commun de 0,95
     s'applique, pour que la longueur du nom de commune ne départage pas les
     homonymes.
6. **Score final.** `0,75·texte + 0,05·importance + 0,2·proximité` si un point
   est fourni, sinon `0,95·texte + 0,05·importance`.
   - La proximité vaut `1 − ln(1+km)/ln(1001)` : 0,90 à 1 km, 0,65 à 10 km,
     0,33 à 100 km. Elle est **logarithmique** pour départager aussi bien deux
     homonymes à 2 et 20 km que deux à 200 et 600 km. Celle d'addok,
     `exp(−(km/50)²)`, est nulle au-delà de 150 km et ne pèse qu'environ 8 %.
   - L'importance mesure la taille de la commune et de la voie, en nombre
     d'adresses, faute de population dans la BAN. Une voie reste toujours
     moins importante que sa commune.
   - Le pré-classement utilise une distance plane approchée, sans
     trigonométrie : l'erreur est inférieure à 1 % sur la France. La distance
     exacte (haversine) n'est calculée que pour les 100 meilleurs.
7. **Numéro.** Il est cherché en parcourant les numéros de la voie, dans
   l'ordre (2.4 : 789 points au plus). L'indice exact (ou son autre graphie) est préféré, puis le numéro
   seul. Un numéro inexistant renvoie la voie (×0,9), et un numéro donné sur
   une commune est pénalisé (×0,85).

### 2.4 Points d'adresse et géocodage inverse

**Stockage.** Les 26,1 M points d'adresse sont rangés par voie, et chaque
voie a un bloc d'octets qui contient tous ses points (`src/addr.rs`) :

- un en-tête : les largeurs en bits de chaque champ (3 octets), puis en
  varint le premier numéro et l'écart entre le coin bas-gauche des points et
  la position de la voie ;
- un flux de bits à largeur fixe par champ (*frame of reference* et
  *bit-packing*, Lemire & Boytsov 2015) : les écarts entre numéros
  consécutifs (3,6 bits en moyenne), les indices de répétition, numérotés par
  fréquence, puis les longitudes et les latitudes relatives au coin
  (11 à 12 bits chacune au lieu de 32 ; la précision reste le micro-degré).

Longitudes, latitudes et indices sont en accès direct, les numéros se lisent
par sommes cumulées (789 points au plus par voie). Un point garde un numéro
global (`ent_addr`), ce qui laisse le reste du moteur inchangé. Chercher un
numéro dans une voie ne lit plus qu'un endroit du fichier, souvent une page,
au lieu de quatre colonnes séparées : c'est ce qui compte quand la mémoire
est limitée (voir 5.2). Les quatre colonnes de 313 Mo deviennent 106 Mo de
blocs.

**Index spatial.** Les voies sont rangées selon une courbe de Hilbert de
leur position, puis groupées en feuilles d'au moins 64 points et en nœuds de
16 enfants : un R-tree compact, à la manière de Flatbush (V. Agafonkin ;
Kamel & Faloutsos 1994), qui ne stocke que les boîtes et la liste des voies
(16 Mo). Les blocs sont rangés dans le fichier dans ce même ordre : les voies
proches sur le terrain sont proches dans le fichier.

La recherche des k plus proches voisins est **best-first**, comme geokdbush :

- un seul tas mélange nœuds et points, ordonné par distance minimale ; une
  feuille extraite du tas décode les points de ses voies ;
- la distance utilise une métrique équirectangulaire locale, borne inférieure
  exacte pour l'élagage ;
- à distance égale, le plus petit numéro de point passe en premier ;
- la distance finale est la haversine.

La recherche s'arrête dès que `limit` voies ou communes distinctes ont été
trouvées, ou au-delà d'un plafond de points examinés.

Cette structure a remplacé un arbre k-d implicite sur les 26 M points
(permutation `kd_ids` de 104 Mo, à la manière de KDBush). Comparée à lui, sur
171 611 requêtes, elle donne les mêmes résultats, à l'ordre près des points à
égale distance, que l'arbre départageait au hasard de son tas (858 réponses
inverses). Le géocodage inverse seul est 8 % moins rapide, l'index chaud
(une feuille décode des voies entières au lieu de 64 points), mais il touche
bien moins de pages à froid : p50 de 0,09 ms au lieu de 1,04 ms juste après
le démarrage.

Une grille de géohash, comme dans addok, demande d'explorer les cellules
voisines et dépend de la densité.

Les lieux-dits n'ont pas de point d'adresse. Ils forment un arbre k-d
implicite à part (à la manière de KDBush), sur leur propre position,
interrogé par `/reverse?type=locality`.

### 2.5 API

`serve` reproduit l'API d'addok telle que la sert l'API Adresse (addok 1.0.3,
addok-france 1.1.3, addok-csv 1.0.1). Chaque point a été comparé à une
instance locale d'addok, réponse par réponse.

- **Points d'entrée** : `GET /search/` et `GET /reverse/` ; `POST /search/csv/`
  et `POST /reverse/csv/` ; `/health`. La barre finale est facultative.
  - `OPTIONS` répond 200 avec la méthode permise : c'est la requête préalable
    CORS des navigateurs.
  - Une autre méthode répond 405, un autre chemin 404.
  - Les erreurs ont le corps JSON de falcon : `{"title": "404 Not Found"}`.
  - Toutes les réponses portent les en-têtes CORS d'addok.
- **Paramètres** :
  - `q`, de 1 à 200 caractères ; `limit`.
  - `autocomplete`, avec les booléens de falcon (`1`, `true`, `yes`, `on`…).
  - `lat` et `lon`, ou `lng`, ou `long`.
  - Les filtres `type`, `postcode` et `citycode`, que `/reverse` accepte aussi.
  - Un paramètre vide est ignoré.
  - Comme chez addok, `citycode` accepte aussi le code d'une ancienne commune,
    et celui de Paris, Lyon ou Marseille entière.
- **Réponse** : la `FeatureCollection` d'addok, clés dans le même ordre :
  `version`, `attribution`, `licence`, `query`, `filters` (valeurs brutes),
  `center`, `limit`. Les propriétés sont celles des documents de la BAN :
  - `label`, `score`, `housenumber`, `id`, `banId`, `name`, `postcode`,
    `citycode` ;
  - `x` et `y`, au centimètre, dans la projection légale du territoire :
    Lambert-93 en métropole, UTM ou Lambert Nouvelle-Calédonie outre-mer.
    Ils sont calculés au service, et identiques à ceux des CSV de la BAN à
    1 cm près ;
  - `population`, `city`, `district`, `oldcitycode`, `oldcity`, `context`,
    `type`, `importance`, `street` ;
  - `distance`, en mètres entiers, sur le rayon terrestre d'addok
    (6 367 km).
- **Libellés et noms** : comme addok-france.
  - Le nom seul quand c'est celui de la ville.
  - Le numéro accolé à son indice, dans la casse de la BAN (« 6A », « 38bis »).
  - Dans un arrondissement, `city` « Paris » et `district`
    « Paris 4e Arrondissement ».
  - Une commune nouvelle ajoute l'ancienne commune entre parenthèses
    (« Rue des Lilas (Gesté) »), à chaque lieu-dit qui en a une, et à une voie
    homonyme d'une voie d'une autre ancienne commune. Cette règle est déduite
    de l'export addok, qui ne la documente pas. Elle redonne le nom exact de
    99,4 % des 164 000 voies d'anciennes communes. Les autres ont pour
    homonyme un toponyme sans adresse, absent des CSV.
  - Le suffixe est affiché, mais ne compte pas dans le score du nom.
    L'ancienne commune est déjà un nom secondaire, et le suffixe ferait
    perdre « 103 Rue Jean-Jacques Rousseau » à Hellemmes quand on ne le
    tape pas.
  - Paris, Lyon et Marseille existent aussi comme communes entières.
- **Positions** :
  - Une voie est au barycentre de ses adresses, comme chez addok.
    Auparavant, elle était au point d'adresse le plus proche de ce
    barycentre.
  - En inverse, une voie ou une commune est cherchée par son point
    d'adresse le plus proche. Elle est ensuite donnée, comme chez addok, à
    sa propre position. Sa distance et son score se rapportent à cette
    position, et classent les résultats retenus.
- **Erreurs** : mêmes statuts et mêmes messages qu'addok.
  - `Missing query`.
  - `Query too long, N chars, limit is 200`, en 413.
  - `Invalid parameter`, pour `limit` ou `autocomplete`.
  - `Invalid args`, pour un inverse sans point valide.
  - Un `type` inconnu donne une liste vide.
- **CSV** :
  - Champs reconnus : le fichier `data` en multipart, `columns` (répété),
    `encoding`, `delimiter`, `quote`, `with_bom`, et les filtres et
    `lat`/`lon` qui désignent des colonnes.
  - Le format est deviné comme le fait `csv.Sniffer` de Python, porté dans
    `src/csv_api.rs` : motifs de guillemets, puis fréquences des caractères
    par lots de 10 lignes. Le fichier est réécrit comme le fait l'écrivain
    de Python.
  - Mêmes colonnes ajoutées, même nom de fichier (`….geocoded.csv`), mêmes
    erreurs qu'addok-csv.
  - En plus : `result_columns`, de l'API Adresse, pour ne garder que
    certaines colonnes.
  - Les lignes sont géocodées sur tous les cœurs.
- **Données** :
  - `banId` vient des CSV BAN « with-ids ».
  - `population` et le code postal d'une commune viennent du `communes.json`
    du découpage administratif d'Etalab. Le code postal est le premier de sa
    liste officielle, comme chez addok, sauf filtre sur un autre de ses codes.
  - Sans ces fichiers, ces propriétés sont absentes. Les identifiants
    coûtent 16 octets par adresse : l'index passe de 444 à 902 Mo, et le
    temps moyen par requête de 195 à 206 µs (moteur seul). Ils ne sont
    écrits que si les adresses en ont : des lieux-dits « with-ids » seuls
    n'ajoutent que ceux des entités.

Le serveur est axum/tokio. Une requête ne prend que quelques centaines de
microsecondes de calcul : elle est donc traitée directement sur les threads
du runtime. Un fichier CSV est confié à un thread bloquant, qui répartit ses
lignes sur les cœurs.

#### Compatibilité mesurée

Le corpus a été rejoué sur les deux serveurs : 3 711 requêtes, directes et
inverses (inverses avec chaque `type`). Les réponses ont les mêmes clés
partout. 5 242 résultats ont le même identifiant de part et d'autre ; leurs
propriétés sont comparées une à une. Elles sont identiques, sauf :

| Écart | Résultats | Cause |
|---|---:|---|
| Position d'une voie | 72, dont 55 distances | addok s'écarte du barycentre pour 1 % des voies ; ailleurs, quelques centimètres d'arrondi |
| Position d'une commune | 33 | l'export addok tient la position des communes d'une source extérieure à la BAN : ce n'est ni le barycentre des adresses ou des voies, ni le centre, la mairie ou le centroïde du contour de l'API Géo |
| Code postal d'un numéro ou d'une voie | 10 | addok n'a qu'un code postal par voie (6 adresses en 27700 l'emportent sur 48 en 27150) ; nous donnons à chaque adresse le sien |
| `banId` d'un numéro ou d'une voie | 4 | adresses ou voies en double dans la BAN |
| Ancienne commune | 4 | voie à cheval sur deux anciennes communes |

Les fichiers CSV ont été comparés de la même façon :

- **Cas comparés** : séparateurs `,` `;` et tabulation ; champs tous entre
  guillemets ; une seule colonne ; `latin-1` ; BOM ; colonne inconnue ;
  fichier vide ou absent ; filtres et point pris dans les colonnes ; inverse.
- **Format** : statut, en-têtes HTTP, ligne d'en-tête, BOM, guillemets et
  ordre des colonnes sont identiques.
- **Résultats** : 95 % sont identiques sur 400 adresses ; les autres
  diffèrent par le classement (4).
- **Débit** : un fichier de 2 000 adresses prend 0,05 s, contre 4,95 s pour
  addok. Pour 20 000 adresses, il nous faut 0,36 s ; addok abandonne au
  bout de 30 s, délai de son serveur gunicorn.

Écarts assumés :

- **Encodage inconnu** : erreur 400 « Unknown encoding », là où addok
  répond 500.
- **`HEAD`** : accepté.
- **Inverse d'une voie ou d'une commune** : nous prenons celle du point
  d'adresse le plus proche. addok prend les documents d'une grille géohash
  de 3 × 3 cellules d'environ 150 m, et ne trouve donc souvent aucune
  commune.
- **Inverse sans type** : nous donnons toujours un numéro. addok peut
  préférer la voie quand son centre est plus proche que tous ses numéros.
- **Inverse d'une commune filtré sur Paris, Lyon ou Marseille entière**
  (`citycode=75056`) : nous donnons la ville, comme le fait la recherche
  directe avec ce filtre. Sans ce filtre, c'est l'arrondissement.
- **Code postal d'une commune filtrée sur un code postal** : nous donnons le
  code demandé. addok donne le premier de la liste officielle, même quand
  il contredit le filtre (`postcode=75116` donnait « 75016 » pour Paris 16e).
- **CSV d'une colonne aux fins de ligne Windows** : addok-csv 1.0.1 prend le
  `\r` pour séparateur, et chaque ligne du résultat devient un seul champ.
  Nous en choisissons un autre, comme le font les versions suivantes
  d'addok-csv.
- **CSV d'Excel aux adresses entre guillemets** (fins de ligne Windows,
  dernière colonne du type `"36, rue du Temple"`) : addok-csv devine le
  séparateur sur le texte brut, où le `\r` cache le guillemet de fin de
  ligne, et lit le fichier comme une seule colonne (erreur 400 sur
  `columns`). Nous le devinons sans les `\r` : même lecture que pour le
  fichier aux fins de ligne Unix.
- **CSV aux fins de ligne d'un ancien Mac** (`\r` seul) : addok supprime ces
  `\r` et colle toutes les lignes en une. Nous les lisons comme des fins de
  ligne.
- **`with_bom` avec l'encodage par défaut** (`utf-8-sig`) : un seul BOM.
  addok-csv en écrit deux, le second se retrouvant dans le nom de la
  première colonne.
- **Index de l'IGN** (`index=poi`, `parcel`) : non repris.
- **Adresses disparues** (2.6) : un index construit avec l'historique
  ajoute à l'API d'addok le paramètre `history` de `/search` et de
  `/search/csv`, et la propriété `last_published` des résultats. Sans
  historique, ni l'un ni l'autre n'apparaît.

### 2.6 Historique des adresses disparues

La BAN ne publie que son état du jour. Une adresse supprimée, ou dont la
voie change de nom, n'est plus dans la publication suivante. Or les
fichiers à géocoder ont souvent quelques années : c'est le cas des
transactions DVF (4.2). En option, l'index contient donc aussi les adresses
que la BAN a publiées puis retirées.

**Constitution** (`history`). Les publications archivées de la BAN (une par
mois depuis juillet 2019, une par semaine depuis 2024) sont lues dans
l'ordre, une seule à la fois sur le disque. L'historique est le fichier des
adresses d'une publication absentes de la dernière lue, avec les dates de
leur première et de leur dernière publication.

- **Identité d'une adresse** : sa commune, les mots normalisés de sa voie,
  son numéro sans zéros de tête et son indice sous sa forme courte (« bis »
  vaut « B »). L'identifiant de la BAN ne convient pas : il change parfois
  pour une adresse restée en place, quand sa voie est recodée. Une adresse
  déplacée garde donc son identité, et seule sa dernière position compte.
- **Communes fusionnées** : une adresse retrouvée dans la commune nouvelle,
  sous le code de son ancienne commune, n'a pas disparu.
- **Mémoire** : les identités sont des empreintes de 64 bits triées. Celles
  déjà vues sont gardées avec le rang de leur première publication, pour
  dater une adresse qui disparaît.
- **Reprise** : chaque publication est un pas, validé à la fin. Un parcours
  interrompu reprend au pas en cours.
- **Publications défectueuses** : l'archive en compte. Celle du 25
  septembre 2024 pèse 71 Mo au lieu de 722, sans en-tête et avec une
  dizaine de départements ; celle du 1ᵉʳ novembre 2023 n'a pas de fichier.
  Une publication illisible, ou qui a moins de la moitié des adresses de la
  précédente, est écartée et le parcours continue. Prise en compte, elle
  aurait fait passer par l'historique, pour une semaine, toutes les
  adresses qui lui manquent. Si la publication suivante est aussi petite,
  elle est prise : la source a vraiment rétréci.

**Lieux-dits.** Les lieux-dits sans adresse viennent du cadastre. La BAN
les retire d'une commune quand celle-ci publie ses propres adresses, alors
que les actes et les fichiers continuent de les employer : DVF localise
ainsi une parcelle sans numéro par son lieu-dit (4.4). Ils ont leur propre
historique, tenu de la même façon dans un sous-dossier (`lieux-dits/`) :
un historique d'adresses déjà constitué n'est pas refait.

- **Identité d'un lieu-dit** : sa commune et les mots normalisés de son
  nom.
- **Fichiers** : la BAN publie les lieux-dits depuis décembre 2019, par
  département, et pour la France entière depuis décembre 2023 seulement.
  Pour la France, les 49 publications d'avant sont donc lues dans leurs
  101 fichiers départementaux, dont les noms viennent de la liste du
  dossier. Celui de Paris est vide depuis 2021, sans même un en-tête :
  c'est un fichier sans lieu-dit, non un défaut.

**Indexation** (`build`). L'historique est lu après les adresses actuelles,
auxquelles il se rapporte.

1. Une adresse publiée moins de trois semaines est écartée : une erreur
   vite corrigée, plus souvent qu'une adresse qui a existé. La première
   publication des Bouches-du-Rhône, par exemple, portait 107 000 voies au
   nom suivi du code postal, corrigées onze jours plus tard.
2. Une adresse dont la **porte existe toujours** n'est pas indexée une
   seconde fois : même commune, même numéro, même indice, à moins de 30 m
   d'une adresse actuelle, alors que le nom de sa voie, lui, n'existe plus.
   Quand c'est le cas de la majorité des adresses d'une ancienne voie, vers
   une même voie actuelle, celle-ci reçoit l'ancien nom en nom secondaire
   (« Lieu Dit Combe d'Angor » pour le « Chemin de la Combe d'Angor ») : la
   requête à l'ancienne trouve l'adresse actuelle. La distance est portée à
   300 m quand un des deux noms contient tous les mots de l'autre (« Lieu
   Dit Conte » devenu « Conte »), l'adresse ayant alors été replacée en même
   temps que renommée.
3. Les autres adresses forment des **voies à part**, numérotées après
   toutes les entités actuelles et absentes de l'index spatial : le
   géocodage inverse ne les voit pas. Une telle voie dont le nom est encore
   celui d'une voie actuelle de la commune ne répond que par ses numéros
   disparus, jamais comme voie.
4. Un **lieu-dit disparu** devient un lieu-dit à part, à sa dernière
   position, s'il a été publié trois semaines au moins et si plus aucune
   voie ni aucun lieu-dit actuel de sa commune ne porte son nom : sinon il
   n'a pas disparu, la commune en a fait une voie. Il porte la date de sa
   dernière publication, et reste hors de l'arbre des lieux-dits du
   géocodage inverse.

**Recherche.** Une adresse, une voie ou un lieu-dit de l'historique voit
son score textuel multiplié par 0,95 : à texte égal, un résultat actuel passe devant.
Elle l'emporte en revanche sur la voie actuelle qui n'a plus le numéro
demandé (0,9). Un lieu-dit disparu, qui n'a jamais eu de numéro, cède
encore 0,95 quand la requête en porte un : « Métro Rue de la Pompe »,
retiré en 2020, ne devance plus le 183 rue de la Pompe. Essayé de 1 à 0,8
sur DVF : 0,95 divise les pertes par deux (20 → 11) sans toucher au gain,
qui baisse en dessous. Le résultat porte `last_published`. Le paramètre `history`
écarte ces résultats (`exclude`) ou ne garde qu'eux (`only`).

Le même facteur s'applique à une voie actuelle quand un mot de la requête
ne se retrouve que dans son ancien nom. Sans lui, « 15 route de Gueugnon
Toulon-sur-Arroux » donnait le 15 route de Toulon à Gueugnon, autrefois
« Route de Toulon sur Arroux » : les deux adresses contiennent tous les
mots, et la plus grande commune l'emportait. Les mots d'un ancien nom
gardent pour cela leur catégorie dans les termes de chaque voie.

**Ce qui ne change pas.** L'historique ne doit rien coûter à qui ne le
demande pas, ni rien retirer aux adresses actuelles :

- Sans historique, l'index est identique à l'octet près : ses sections
  propres (drapeaux des voies, dates des adresses et des lieux-dits,
  fréquences par terme) sont facultatives.
- Les poids des termes (IDF) ne comptent que les entités actuelles. Une
  adresse actuelle a donc le même score avec ou sans historique, sauf si la
  requête emploie un ancien nom de sa voie.
- Un mot que seul l'historique contient est essayé en faute de frappe
  d'emblée, et pèse dans la requête comme un mot inconnu : la rue « des
  Vetivers » disparue ne cache pas la rue « des Vetyvers » actuelle.
- Les adresses actuelles sont triées et rangées à part : leur ordre, leurs
  blocs et l'index spatial ne dépendent pas de l'historique.

## 3. Méthodologie

### 3.1 Environnement

| | |
|---|---|
| Machine | AMD Ryzen 9 5900X (12 cœurs / 24 threads), 92 Go de RAM, SSD NVMe, Linux 7.0 |
| Rust | 1.99.1, profil release |
| Données BAN | `adresses-france.csv.gz` et `lieux-dits-beta-france.csv.gz` téléchargés le 11/12/2026 : 26 129 529 adresses indexées, 230 669 lieux-dits avec position |
| addok | image `etalab/addok` (addok 1.0.3) et `etalab/addok-redis` (Redis 7.0.5), bundle France pré-construit de la BAN du 10/12/2026, 12 workers gunicorn (24 testés aussi). C'est la procédure d'installation documentée par la BAN (dépôt addok-docker) : télécharger le bundle pré-indexé et lancer les deux conteneurs. Seuls changent le nombre de workers et l'absence de journal de requêtes. L'index a aussi été **reconstruit de bout en bout** depuis l'export addok officiel de la BAN (voir 3.3). |
| Client | `banlite-bench` (inclus) : HTTP/1.1 *keep-alive* quand le serveur l'accepte, une seule réponse demandée (`limit=1`) |

addok répond avec `Connection: close`, donc une connexion TCP par requête. Pour
ne pas mesurer le proxy Docker ni épuiser les ports éphémères, le client vise
directement l'IP du conteneur et ferme les sockets par RST (`SO_LINGER` à 0).
Sans cela, plus de la moitié des requêtes échouaient côté client.

### 3.2 Corpus

**Corpus synthétique** (`bench/queries/france.tsv`, 67 367 requêtes). Une
adresse sur 5 000 de la BAN est tirée avec une graine fixe, puis déclinée en
13 jeux, chacun avec la réponse attendue (identifiant BAN) :

| Jeu | Requête | Attendu |
|---|---|---|
| complete | « 49 Rue des Apôtres 01500 Ambérieu-en-Bugey » | l'adresse |
| postale | commune remplacée par son libellé d'acheminement, en majuscules sans accents (« … 01500 AMBERIEU EN BUGEY ») | l'adresse |
| sans_cp | sans code postal | l'adresse |
| dgfip | majuscules, abréviations DGFiP (« CHE », « IMP »…) | l'adresse |
| sans_type | type de voie omis (« 49 des Apôtres… ») | l'adresse |
| faute_voie | une faute de frappe dans le nom de voie | l'adresse |
| faute_commune | une faute dans la commune, sans code postal | l'adresse |
| autocompletion | commune tronquée à mi-longueur, `autocomplete=1` | l'adresse |
| proximite | numéro et voie seuls, avec un point à moins de 3 km | l'adresse |
| point_eloigne | numéro, voie et commune, sans code postal, point dans une autre région | l'adresse (le texte doit l'emporter) |
| voie | voie, code postal, commune | la voie |
| commune | nom de commune seul | la commune |
| inverse | point d'adresse décalé de moins de 15 m | une adresse au moins aussi proche que l'originale |

Ce corpus est dérivé de la BAN. Le moteur a été mis au point dessus, ce qui
induit un **risque de sur-ajustement**. D'où un second corpus indépendant.

**Corpus réel DVF** (`bench/queries/dvf.tsv`, 25 779 requêtes). Ce sont les
adresses des mutations foncières 2025 (DVF géolocalisées, Etalab), saisies par
la DGFiP indépendamment de la BAN : « 296 RTE DE PUY L'EVEQUE 46700
Vire-sur-Lot ». Jusqu'à 3 000 adresses distinctes sont tirées par département,
dans 9 départements variés : 75, 13, 69, 33, 59, 46, 29, 2A et 974. L'Alsace-
Moselle n'est pas couverte par DVF.

La position de référence est le **centroïde de la parcelle cadastrale**, qui
peut être à plusieurs dizaines de mètres du point d'adresse. On mesure donc la
part de réponses à moins de 50, 100, 250 et 1 000 m. Aucun moteur ne peut
atteindre 100 %, car ce corpus contient aussi :

- des numéros fictifs de la DGFiP (5xxx, 9xxx) ;
- des parcelles éloignées de leur adresse ;
- des voies absentes de la BAN.

### 3.3 Installation addok de bout en bout

Pour vérifier que le bundle téléchargé est bien représentatif, l'index addok a
aussi été reconstruit depuis les données brutes, avec les images officielles
et la configuration du bundle (`bench/addok/import.sh`) :

1. Redis vide ;
2. `addok batch` sur l'export addok officiel de la BAN
   (`adresses-addok-france.ndjson.gz`, 1,3 Go, du 10/12/2026) ;
3. `addok ngrams` ;
4. sauvegarde Redis.

| | Durée | Remarque |
|---|---:|---|
| `addok batch` (23 workers) | 324 s | |
| `addok ngrams` | 26 s | |
| Sauvegarde Redis | 19 s | |
| **Total** | **6 min 9 s** | Redis à 5,3 Go en pointe ; `addok.db` 2,4 Go, `dump.rdb` 834 Mo, comme le bundle |

Servi avec la même configuration, cet index donne les mêmes résultats que le
bundle :

| | Bundle | Import de bout en bout |
|---|---:|---:|
| Corpus synthétique | 94,36 % | 94,38 % |
| DVF, à moins de 100 m | 82,27 % | 82,26 % |
| Réponses identiques | | 99,95 % (synthétique), 99,79 % (DVF) |
| Débit, 16 connexions | 1 442 req/s | 1 470 req/s |

Les chiffres d'addok de ce rapport valent donc pour une installation complète.
Notre construction, des CSV à l'index, prend 33 s sur un cœur (39 s avant
que les noms ne soient découpés qu'une seule fois).

## 4. Qualité

### 4.1 Corpus synthétique

| Jeu | n | **BanLite** | addok |
|---|---:|---:|---:|
| complete | 5 224 | **99,85 %** | 99,12 % |
| postale | 5 224 | **99,85 %** | 98,99 % |
| sans_cp | 5 224 | **99,77 %** | 98,79 % |
| dgfip | 5 224 | **99,85 %** | 98,97 % |
| sans_type | 4 679 | **98,80 %** | 88,54 % |
| faute_voie | 5 224 | **99,69 %** | 96,09 % |
| faute_commune | 5 224 | **99,52 %** | 90,45 % |
| autocompletion | 5 224 | **99,85 %** | 97,30 % |
| proximite | 5 224 | **98,72 %** | 72,99 % |
| point_eloigne | 5 224 | **99,79 %** | 99,06 % |
| voie | 5 224 | 99,69 % | **99,73 %** |
| commune | 5 224 | **97,42 %** | 86,20 % |
| inverse | 5 224 | **100,00 %** | 99,85 % |
| **Total** | **67 367** | **99,45 %** | **94,36 %** |

Ce que montrent les écarts :

- **proximite** (+25,7 points) : quand la requête ne nomme pas la commune, notre
  proximité logarithmique départage les homonymes à toute distance. Le biais
  gaussien d'addok est faible (environ 8 % du score) et s'annule au-delà de
  150 km.
- **commune** (+11,2 points) : pour « Viviers » ou « La Rochelle », addok
  renvoie souvent une voie ou un lieu-dit homonyme d'une autre commune. Nos
  communes portent l'importance la plus forte et le nom complet.
- **faute_commune** et **sans_type** : les automates de Levenshtein trouvent
  aussi les fautes à distance 2, et les transpositions. L'indice de Tversky
  tolère mieux les jetons manquants que la comparaison de chaînes d'addok.
- Nos échecs restants (≈ 0,6 %) sont surtout de vraies ambiguïtés :
  - communes homonymes sans département dans la requête ;
  - voies présentes en double dans la BAN, sous deux identifiants ;
  - deux voies qui ne diffèrent que par leur type, quand on l'omet.
- Les communes de deux lettres (« Us », « Gy ») étaient refusées par une
  longueur minimale de 3 caractères, attribuée à tort à addok, qui accepte
  une seule lettre. Le serveur accepte désormais de 1 à 200 caractères.

### 4.2 Adresses réelles (DVF)

| Seuil | **BanLite** | addok |
|---|---:|---:|
| < 50 m | **75,55 %** | 73,64 % |
| < 100 m | **83,87 %** | 82,27 % |
| < 250 m | **90,40 %** | 89,10 % |
| < 1 km | **95,82 %** | 94,75 % |
| Erreur médiane | 19,1 m | 19,6 m |

Les deux moteurs ont raison ensemble dans 81,4 % des cas. Nous seuls avons
raison dans 638 cas, addok seul dans 225.

Sur données réelles, l'écart est plus faible que sur le corpus synthétique, ce
qui est attendu : beaucoup de requêtes DVF n'ont pas de bonne réponse
atteignable. Trois ajouts, motivés par l'analyse des désaccords sur ce corpus,
ont fait passer notre taux de 82,99 % à 83,84 % :

- les **lieux-dits** ;
- le **lieu-dit des adresses** (`nom_ld`, par exemple « RUE DES VIOLETTES
  BIVER ») ;
- les **abréviations DGFiP** (VLA, TRA, PAS, RPE, suffixes B/T/Q).

Les correctifs de la relecture (4.3) l'ont porté à 83,87 %.

### 4.3 Relecture : saisie, mots répétés, lieux-dits

Une relecture du code a signalé des cas que les corpus ne couvraient pas,
vérifiés puis corrigés. Le corpus synthétique interroge presque toujours
avec `autocomplete=0`, alors que l'API l'active par défaut, comme addok.

| Mesure | Avant | Après |
|---|---:|---:|
| Corpus synthétique, `autocomplete=1` partout | 99,16 % | **99,34 %** |
| … dont proximite | 96,04 % | **98,43 %** |
| Voies au nom de leur commune, « voie commune », en saisie (2 698) | 411 échecs | **59** |
| … sans saisie | 334 échecs | **93** |
| « Le Bourg », position du lieu-dit pour point, `type=locality` (40) | 4 trouvés | **35** |
| « Le Moulin », de même | 6 | **35** |
| « Le Village », de même | 4 | **29** |
| Corpus synthétique (tel quel) / DVF à < 100 m | 99,45 % / 83,84 % | 99,45 % / 83,87 % |

- **Mot en cours de saisie, déjà complet** (voir 2.3). En saisie, la voie
  seule échouait 420 fois sur les 2 698 voies au nom de leur commune, 337
  fois sans saisie ; c'est désormais 339. Sur le corpus synthétique en
  saisie, 130 requêtes sont gagnées et 8 perdues. Six de ces pertes sont
  des fautes dans la commune qui forment un autre mot (« Aras », « Cron »,
  « Sales ») : ses entités deviennent candidates et passent devant la
  correction, qui ne l'emportait qu'avec un score de 0,43 à 0,56. Le seuil
  de 5 000 entités coûte 1,5 % de débit sur le mélange des 13 jeux, et 9 %
  quand toutes les recherches sont en saisie (29 400 → 26 700 req/s) ;
  1 000 en coûterait 2,4 % pour 99,29 % au lieu de 99,34 %. La fiabilité
  passant avant la vitesse, on garde 5 000.
- **Mot répété** (voir 2.3) : la commune homonyme de la voie était
  supprimée de la requête, et « Rue Amiral Gaspard de Coligny Coligny »
  donnait Rennes avant Coligny.
- **Lieux-dits voisins du point** (voir 2.3) : les voisins ajoutés n'étaient
  que des voies et des communes.
- **Accents décomposés** (NFD, fréquent sous macOS) : chaque diacritique
  combinant coupait le mot (« Saint-Céré » devenait « saint ce re »). Deux
  noms de la BAN sont dans ce cas (« Pervenchère », à La Croixille).
- **Lieu-dit ou commune commençant par un nombre** : avec `type=locality`
  ou `municipality`, « 4 chemins » n'est plus lu comme le numéro 4 de
  « chemins ».
- Plus mineurs : départage à crédit égal entre deux variantes d'un même
  jeton aligné sur celui des listes (le nom avant la localité) ; haversine
  bornée entre points opposés ; codes postaux et types débarrassés de leurs
  espaces, `autocomplete` vide ou en majuscules lu comme addok ; arrêt
  propre sur SIGTERM ; coordonnées hors bornes et index sans adresse rejetés
  proprement à la construction ; fichier temporaire propre à chaque
  construction.

Les cas où addok fait mieux restent surtout :

- les toponymes corses à numéro fictif ;
- les voies dédoublées de la BAN, où addok choisit par chance le bon doublon.

### 4.4 Avec l'historique des adresses disparues

Mesures du 12 décembre 2026, France entière : l'historique (2.6) va de la
publication du 1ᵉʳ juillet 2019 à celle du 9 décembre 2026, et l'index est
construit avec la BAN du 11 décembre.

**L'historique.** L'archive compte 182 dossiers datés : 178 publications
prises en compte, 3 défectueuses écartées (25 septembre 2024, 5 février et
12 mars 2025 : fichier France sans en-tête, dix fois trop petit) et une sans
fichier. Le parcours a pris 6 h 07 pour ≈ 138 Go téléchargés, dont 25 à
70 s de traitement par publication, avec 830 Mo de mémoire en pointe. Le
disque ne garde que la dernière publication (1,3 Go occupés à la fin). Il
en sort 7 440 923 adresses disparues (128 Mo compressés), pour 26 069 930
adresses courantes.

Les lieux-dits sont publiés depuis le 2 décembre 2019 : 170 publications
prises en compte, 5 défectueuses écartées (les trois ci-dessus, et celles du
2 mars et du 3 août 2022, cinq fois trop petites). Le parcours a pris une
demi-heure pour ≈ 1 Go, dont les trois quarts pour les 49 publications aux
101 fichiers départementaux, avec 550 Mo de mémoire en pointe. Il en sort
256 017 lieux-dits disparus (6 Mo compressés), pour 264 661 courants : la
BAN en a retiré presque autant qu'elle en publie.

**L'index.** Sur ces 7,4 millions d'adresses :

| | Adresses |
|---|---:|
| Indexées comme adresses disparues | 4 668 268 |
| Porte toujours là sous un autre nom de voie : non indexées | ≈ 2 231 000 |
| Écartées (publiées moins de trois semaines, commune inconnue) | 541 407 |

250 079 voies actuelles reçoivent un ancien nom.

Sur les 256 017 lieux-dits disparus, 178 162 sont indexés, 10 673 sont
écartés (publiés moins de trois semaines, commune inconnue, sans position)
et 67 182 portent le nom d'une voie ou d'un lieu-dit actuel de leur
commune : ceux-là n'ont pas disparu.

**La qualité.** Les requêtes sont rejouées sur l'index sans historique,
avec celui des adresses seul, puis avec les deux, paramètre `history` par
défaut (`include`).

| Corpus | Requêtes | Sans historique | Adresses | Adresses et lieux-dits |
|---|---:|---:|---:|---:|
| Synthétique, adresses actuelles (3.2) | 67 367 | 99,45 % | 99,45 % | 99,45 % |
| Adresses réelles DVF, à moins de 100 m (4.2) | 25 779 | 83,87 % | 87,31 % | **88,01 %** |
| … numéro de voirie réel | 22 740 | 91,09 % | 94,50 % | 94,51 % |
| … numéro de 5 000 ou plus | 3 039 | 29,85 % | 33,50 % | **39,39 %** |
| Adresses disparues, à moins de 100 m | 34 534 | 60,79 % | 96,70 % | **96,70 %** |
| Lieux-dits disparus, à moins de 100 m | 49 125 | 42,91 % | 45,70 % | **87,34 %** |

- **Adresses actuelles** : avec l'historique des adresses, aucune des
  67 367 réponses ne change, et 67 360 scores sont identiques. Même mesure
  sur chaque adresse d'un département, une sur vingt : une réponse changée
  sur 82 550 dans le Lot, une sur 97 858 à Paris. Les lieux-dits disparus
  n'y changent ni une réponse ni un score.
- **DVF** : à moins de 100 m, l'historique des adresses gagne 975 adresses
  et en perd 89 ; celui des lieux-dits en gagne encore 191 et en perd 11.
  Les transactions de 2025 portent souvent l'adresse du cadastre, que la
  BAN a renommée ou renumérotée depuis ; l'erreur médiane passe de 19,1 à
  17,7 m, et la part des réponses à moins d'un kilomètre de 95,8 à 98,1 %.
  Les pertes sont des voies ou des lieux-dits disparus qui devancent une
  adresse actuelle correcte mais moins ressemblante. Par département, le
  gain suit l'ampleur des renommages (sans historique → avec les
  adresses → avec les lieux-dits) : Corse-du-Sud 35,6 → 48,0 → 53,7 %,
  Bouches-du-Rhône 76,6 → 82,7 → 84,0 %, Gironde 87,9 → 92,0 → 92,0 %,
  Finistère 90,1 → 93,9 → 94,0 %, La Réunion 83,4 → 86,5 → 86,5 %, Rhône
  91,3 → 93,4 → 93,6 %, Lot 76,7 → 78,6 → 79,5 %, Nord 94,8 → 95,9 →
  95,9 %, Paris 98,9 % partout.
- **Numéros de 5 000 ou plus** : 11,8 % des adresses DVF en portent un. Ce
  ne sont pas des numéros de voirie, ni des numéros métriques : DVF compte
  54 numéros de 3 000 à 4 999, puis 1 890 de 5 000 à 5 999 et 964 à partir
  de 9 000, les plus fréquents étant 9001, 9002, 5001, 9003 et 5000 ; la
  voie retrouvée a pour plus grand numéro, dans la BAN, 137 en médiane et
  moins de 5 000 dans 99,1 % des cas (« 5476 place Auguste Baret », que la
  BAN numérote de 1 à 40). Ce sont vraisemblablement des numéros que le
  cadastre attribue à un bien sans numéro de voirie, à partir de 5000 et
  de 9000 ; nous n'en avons pas trouvé la règle écrite. La BAN ne les
  connaît pas : la réponse est la voie ou le lieu-dit, à moins de 100 m de
  la parcelle quatre fois sur dix (39,4 %) depuis que les lieux-dits
  disparus sont indexés, car ces biens sont souvent désignés par leur
  lieu-dit. C'est ce qui explique la Corse-du-Sud : 64 % de ses adresses
  DVF ont un tel numéro, contre 8 % ailleurs. Avec un vrai numéro, elle
  passe de 60,6 % à 82,8 % grâce à l'historique (addok : 59,2 %) ; avec
  un numéro de 5 000 ou plus, de 21,3 % à 37,1 %.
- **Lieux-dits disparus** : une ligne de leur historique sur cinq, écrite
  « nom code postal commune ». Sans leur historique, 43 % se retrouvent à
  moins de 100 m (la voie qui a pris le nom). Dans les 13 % qui restent,
  la réponse est le plus souvent la voie actuelle qui porte ce nom ou un
  nom voisin, à quelques centaines de mètres du point du lieu-dit : neuf
  fois sur dix à moins d'un kilomètre.
- **Adresses disparues** : une ligne de l'historique sur 200, écrite
  « numéro voie code postal commune » comme elle était publiée. Sans
  historique, 61 % se retrouvent quand même à moins de 100 m (la voie
  actuelle, ou la porte sous son nouveau nom). Dans les 3 % qui restent,
  la réponse est le plus souvent un numéro actuel à plus de 100 m, une
  fois sur deux entre 100 et 300 m. Même mesure sur un département :
  46,07 % → 97,95 % dans le Lot, 77,76 % → 97,87 % à Paris.
- **`history=exclude`** : mêmes réponses que l'index sans historique (Lot
  et Paris, 41 618 requêtes, aucune différence).

**Le coût.**

| France entière | Sans historique | Adresses | Adresses et lieux-dits |
|---|---:|---:|---:|
| Index | 444 Mo | 639 Mo | 662 Mo |
| Construction (1 cœur) | 33 s, 3,3 Go en pointe | 55 s, 4,7 Go | 58 s, 5,1 Go |
| Mémoire du serveur après charge (RSS, index projeté compris) | 483 Mo | 673 Mo | 698 Mo |
| dont mémoire propre | 48 Mo | 59 Mo | 59 Mo |
| Débit, corpus synthétique (16 connexions) | 39 800 req/s | 30 800 req/s | 29 800 req/s |
| Débit, DVF (16 connexions) | 33 800 req/s | 27 400 req/s | 26 800 req/s |
| Latence médiane / p99, corpus synthétique | 0,29 / 1,99 ms | 0,36 / 2,53 ms | 0,37 / 2,61 ms |

Le débit baisse d'un quart environ : l'index compte 18 % d'adresses en
plus, leurs voies et 178 000 lieux-dits, dans les listes que parcourt
chaque recherche. Sans historique, rien ne change : l'index est identique à
l'octet près.

## 5. Efficacité

Toutes les mesures portent sur la même machine. Le client tourne sur la même
machine que le serveur et prend une partie du CPU. Chaque palier dure 20 s
après 3 s de chauffe, sur le mélange des 13 jeux, avec `limit=1`.

### 5.1 Débit et latence sous charge

| Connexions | **BanLite** req/s | p50 | p99 | addok (12 workers) req/s | p50 | p99 |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | **4 422** | 0,15 ms | 1,3 ms | 250 | 2,1 ms | 34 ms |
| 4 | **13 548** | 0,21 ms | 1,6 ms | 764 | 2,5 ms | 44 ms |
| 16 | **40 688** | 0,28 ms | 2,1 ms | 1 442 | 6,1 ms | 74 ms |
| 64 | **54 263** | 1,1 ms | 3,5 ms | 1 465 | 36 ms | 205 ms |

Avec 24 workers, un par thread matériel, addok plafonne à 1 552 req/s
(p99 200 ms à 64 connexions). Son goulot est **Redis, mono-thread, à 100 %
d'un cœur**, pendant que les workers Python consomment 5,6 cœurs. Notre
serveur utilise les 24 threads (≈ 21,6 cœurs mesurés à 52 800 req/s, lors d'une mesure séparée). Avec
`--threads 1`, il sert encore **4 800 req/s sur un seul cœur**, soit 3,1 fois
le maximum d'addok sur toute la machine.

Par type de requête (16 connexions ; addok à 24 workers) :

| Requêtes | **BanLite** | addok | Rapport |
|---|---:|---:|---:|
| Inverse | **166 000 req/s**, p50 0,09 ms, p99 0,23 ms | 4 480 req/s, p50 3,2 ms, p99 9,2 ms | ×37 |
| Adresse complète | **32 800 req/s**, p50 0,39 ms, p99 1,5 ms | 3 350 req/s, p50 4,1 ms, p99 22 ms | ×10 |
| Adresses DVF réelles | **35 000 req/s**, p50 0,34 ms, p99 2,1 ms (48 600 req/s à 64 connexions) | 2 520 req/s, p50 4,4 ms, p99 41 ms | ×14 |

Latence par jeu, mesurée pendant l'évaluation de qualité (nous : 8 connexions ;
addok : 12) :

| Jeu | BanLite p50 | BanLite p99 | addok p50 | addok p99 |
|---|---:|---:|---:|---:|
| complete | 0,24 ms | 0,7 ms | 2,9 ms | 49 ms |
| dgfip | 0,23 ms | 0,8 ms | 3,2 ms | 55 ms |
| faute_voie | 0,52 ms | 2,0 ms | 6,5 ms | 58 ms |
| faute_commune | 0,55 ms | 2,3 ms | 4,9 ms | 94 ms |
| autocompletion | 0,24 ms | 1,9 ms | 6,0 ms | 73 ms |
| proximite | 0,22 ms | 2,8 ms | 5,5 ms | 80 ms |
| commune | 0,11 ms | 1,0 ms | 3,6 ms | 32 ms |
| inverse | 0,08 ms | 0,4 ms | 3,3 ms | 30 ms |
| **tous** | **0,23 ms** | **1,9 ms** | **3,5 ms** | **61 ms** |

Les requêtes les plus lentes chez nous, de 2 à 5 ms sous charge, combinent
des mots de voie fréquents, un numéro et un point de référence, ou une faute
de frappe dans la commune (relance floue). Le profilage (`perf`) attribue ce
temps à la complétion et au score des candidats, puis aux automates de
Levenshtein. C'est le prix d'un classement exhaustif parmi les entités les plus
importantes. L'élagage à seuil de type MaxScore a été implémenté et mesuré,
puis écarté, car il ralentissait ces requêtes (voir 6).

**Où va le temps.** La couche HTTP n'est pas le facteur limitant : le
géocodage inverse, une recherche dans l'index spatial de quelques
microsecondes, passe par le même serveur à **229 000 req/s** à 64 connexions
(166 000 à 16, 19 500 sur une seule connexion, client compris sur la même machine). Le
mélange des 13 jeux plafonne à 54 300 req/s : l'essentiel du coût est donc
la recherche elle-même. Sous charge, le profil du serveur se répartit ainsi :

| Étape | Part du temps |
|---|---:|
| Complétion des candidats (lecture de leurs termes, ≈ 50 ns par candidat, ≈ 1 800 candidats par appel en moyenne) | 37 % |
| Score des candidats (texte, importance, distance au point) | 18 % |
| Recherche approchée dans le dictionnaire (automates de Levenshtein, avant-arrière) | 13 % |
| Génération et intersection des listes, tri des meilleurs | 13 % |
| Noyau (réseau, appels système) | 7 % |
| Serveur HTTP et sérialisation JSON | 3 % |
| Allocation mémoire | 2,5 % |
| Numéros et voisins du point | 2 % |
| Divers (normalisation, chaînes…) | 4 % |

(`perf record` sur le serveur à 64 connexions, symboles regroupés par étape,
avant les deux retouches ci-dessous.)

Ce profil a montré deux calculs refaits pour chaque candidat alors qu'ils ne
dépendent que de la requête : le poids IDF d'un terme cherché (un
logarithme et trois lectures de tables à chaque correspondance) et le
sinus de la latitude du point de référence (une racine carrée par
distance). Les calculer une fois par requête donne exactement les mêmes
nombres : réponses, scores et distances identiques sur les deux corpus,
débit 52 300 → 54 200 req/s (+3,6 %, comparaison alternée des deux
binaires).

Chacune des pistes qui réduiraient encore la première ligne a été mesurée
(voir 6 : coupures plus courtes, élagage MaxScore, tables de bits) : elles
perdent des réponses, ralentissent, ou gagnent moins de 2 %.

### 5.2 Ressources

| | **BanLite** | addok |
|---|---|---|
| Mémoire résidente en service | 11 Mo au repos. Sous charge, ≈ 430 Mo : **≈ 58 Mo propres au processus** et ≈ 370 Mo de pages de l'index projeté (sur 444 Mo, le reste n'est jamais lu). Ces pages sont du cache disque partagé et récupérable par le noyau : avec moins de mémoire, le service continue, plus lentement (tableau ci-dessous) | Redis **5,1 Go** (`used_memory` : tout l'index en RAM, obligatoire) + 12 workers Python à ≈ 54 Mo (480 à 880 Mo) |
| Disque | index 444 Mo (902 Mo avec les identifiants BAN), binaire 8 Mo (dépend seulement de la glibc et de libgcc_s) | `addok.db` 2,45 Go + `dump.rdb` 834 Mo, soit 3,3 Go, identifiants BAN compris. Images Docker : 1,6 Go (148 Mo pour la nôtre) |
| Démarrage | serveur prêt en **75 ms**, première requête à 0,27 s avec le cache disque vidé (20 ms et 95 ms sans l'indication d'accès aléatoire, voir plus bas) | **13,3 s** de chargement du RDB par Redis, puis démarrage des workers |
| Construction | **33 s** sur 1 cœur, 3,3 Go en pointe, des CSV à l'index (identifiants BAN compris : 50 s, 4,2 Go) | **6 min 9 s** sur 23 workers (`addok batch` 324 s, `addok ngrams` 26 s, sauvegarde Redis 19 s), Redis 5,3 Go en pointe, depuis l'export addok officiel (1,3 Go compressé) |
| CPU à saturation | 21,6 cœurs pour 52 800 req/s (mesure séparée) ≈ **2 440 req/s/cœur** | ≈ 6,6 cœurs pour 1 550 req/s ≈ **235 req/s/cœur** |

**Sous mémoire limitée.** Le serveur a été lancé dans un groupe de contrôle
du noyau (`systemd-run --user -p MemoryMax=… -p MemorySwapMax=0`), l'index
retiré du cache disque au préalable (`posix_fadvise(DONTNEED)`) pour que ses
pages soient comptées dans la limite. La limite couvre tout : mémoire propre
du processus et pages de l'index. Mélange des 13 jeux, tirés au hasard sur
toute la France (le cas le plus défavorable : un trafic régional se contente
de bien moins de pages) :

| Limite de mémoire | Débit (16 connexions) | p50 | p99 | Une connexion | Avant les blocs d'adresses |
|---:|---:|---:|---:|---:|---:|
| aucune | 40 700 req/s | 0,28 ms | 2,0 ms | 4 420 req/s | 39 900 req/s |
| 400 Mo | 39 400 req/s | 0,28 ms | 2,2 ms | 4 250 req/s | 10 800 req/s |
| 300 Mo | 13 700 req/s | 0,48 ms | 9,9 ms | 1 450 req/s | 5 800 req/s |
| 250 Mo | 9 000 req/s | 0,78 ms | 13 ms | 820 req/s | 4 000 req/s |
| 200 Mo | 4 000 req/s | 1,9 ms | 28 ms | 360 req/s | 2 300 req/s |
| 150 Mo | 940 req/s | 10 ms | 99 ms | 108 req/s | 770 req/s |
| 100 Mo | 210 req/s | 64 ms | 327 ms | 41 req/s | 210 req/s |

La dernière colonne est l'index précédent (colonnes d'adresses et arbre k-d,
718 Mo), mesuré en alternance dans la même série.

**Identifiants BAN et propriétés d'addok.** Après l'ajout des propriétés
d'addok (2.5), même série, deux index mesurés en alternance :

- l'index ordinaire, 444 Mo, qui gagne les anciennes communes, la commune
  parente et les codes postaux officiels ;
- l'index avec les identifiants BAN, 902 Mo : 16 octets par adresse, lus
  seulement pour les résultats renvoyés.

| Limite de mémoire | Sans `banId` (16 connexions) | Avec `banId` | Écart | Une connexion, sans / avec |
|---:|---:|---:|---:|---:|
| aucune (pic mesuré) | 41 400 req/s (422 Mo) | 41 200 req/s (463 Mo) | 0 % | 4 410 / 4 370 req/s |
| 400 Mo | 36 100 req/s | 29 000 req/s | −20 % | 3 990 / 3 140 req/s |
| 300 Mo | 13 400 req/s | 12 000 req/s | −11 % | 1 410 / 1 270 req/s |
| 250 Mo | 8 500 req/s | 7 900 req/s | −7 % | 790 / 740 req/s |
| 200 Mo | 3 800 req/s | 3 500 req/s | −6 % | 330 / 310 req/s |
| 150 Mo | 890 req/s | 810 req/s | −9 % | 98 / 100 req/s |

Sans limite, les identifiants ne coûtent que 41 Mo de pages en plus, et
aucun débit. C'est à 400 Mo qu'ils pèsent le plus : l'index ordinaire y
tient presque entier, mais pas l'autre, auquel il manque ces 41 Mo. Plus
bas, les deux index manquent de pages, et l'écart retombe sous 10 %.
L'index ordinaire perd lui-même 8 % à 400 Mo par rapport au tableau
précédent (36 100 contre 39 400 req/s) : il a grossi de 12 Mo, et son pic
sans limite atteint 422 Mo, juste au-dessus de la limite. Avec peu de mémoire, mieux vaut donc construire l'index sans les
identifiants, sauf besoin du `banId`.

Aucune erreur ni redémarrage à aucun niveau. Jusqu'à 200 Mo, le débit reste
supérieur à celui d'addok, qui ne peut pas démarrer sans ses 5,1 Go. Le
fichier d'index est sur SSD NVMe ; sur disque dur, les niveaux contraints
seraient bien plus lents.

L'index est projeté avec `madvise(MADV_RANDOM)` : par défaut, le noyau lit
128 Ko (réglage `read_ahead_kb` du disque) autour de chaque page manquante, ce qui, pour des accès épars,
remplit la mémoire de pages inutiles et chasse les pages utiles. Sans cette
indication (mesures faites avec l'index précédent), à 400 Mo le débit tombait à 4 100 req/s (×2,5), à 250 Mo à
820 req/s (×4,6), à 150 Mo à 194 req/s (×3,6). Sans contrainte, rien ne
change une fois l'index chaud. Seule la mise en route est un peu plus
lente : 35 000 au lieu de 40 000 req/s pendant les 5 premières secondes,
plus aucun écart à 30 s ; le serveur est prêt en 75 ms au lieu de 20, et
sa première requête à froid prend 0,27 s au lieu de 0,1 s.

**Points d'adresse compressés par voie.** Avec l'index précédent, à
400 Mo, la mémoire allait surtout aux points d'adresse : `adr_lon` et
`adr_lat` (2 × 56 Mo présents sur 2 × 105 Mo), `adr_num` et `adr_rep` (42 et
34 Mo), en plus de l'index direct (`fwd.bytes`, 44 Mo) et des colonnes des
entités (≈ 10 Mo chacune). L'essentiel de ces lectures venait de la
recherche du numéro dans chacun des 100 meilleurs candidats : quatre
colonnes lues dans 100 voies différentes, soit jusqu'à 400 pages. Ranger une
copie des coordonnées dans l'ordre de l'arbre k-d (essayé, réponses
identiques sur 122 167 requêtes) ne gagnait que 8 à 14 % de débit sous
contrainte, pour 210 Mo de disque : écarté.

Les blocs par voie (voir 2.4) règlent les deux problèmes à la fois. Ils sont
trois fois plus petits, et une voie ne se lit plus qu'à un endroit du
fichier. Le fichier passe de 718 à 432 Mo, les pages chargées en service de
604 à ≈ 370 Mo, et le service tient son débit maximal avec 400 Mo en tout.
Entre 300 et 200 Mo, le débit est multiplié par 1,7 à 2,4 ; à débit égal, il
faut 50 à 150 Mo de moins. Les réponses des recherches sont identiques sur
171 611 requêtes (les deux corpus jusqu'à 10 résultats, avec et sans point,
et des géocodages inverses de tous types) ; seul change l'ordre des points
inverses à égale distance (voir 2.4). Le débit sans contrainte ne change
pas : décoder quelques dizaines de valeurs coûte moins qu'une page manquante.

Ranger les blocs dans l'ordre de Hilbert plutôt que par importance des voies
fait encore 18 à 28 % de mieux entre 300 et 200 Mo, et rien sans limite :
les voisins d'un point se lisent dans des blocs voisins, et les voies d'une
même ville restent groupées.

À 250 Mo, ce qui reste en mémoire : la moitié des blocs (52 Mo), l'index
direct en entier (44 Mo), les colonnes des entités et les tables de début
par entité (`fwd.off`, `ent_addr`, `adr_off`), ≈ 10 Mo chacune. Ce sont les
prochains leviers (voir 7).

## 6. Démarche d'optimisation

Mesures successives, par profilage puis correction, en temps « à chaud » sur un
cœur :

| Étape | « chemin d » | « Rue » | « 36 rue du temple 75004 paris » |
|---|---:|---:|---:|
| Première version : intersection galopante des listes | 20,5 ms | 87,6 ms | 0,38 ms |
| Rang statique, listes tronquées à 50 k | 34 → 9,5 ms | 4,5 → 2,2 ms | 0,34 ms |
| Complétion par l'index direct, fusion de listes triées | 12,4 ms¹ | 2,2 ms | 0,24 ms |
| Troncature à 20 k, distance approchée, fusion des voisins | 3,7 ms | 0,24 ms | 0,22 ms |
| Intersection des deux mots les plus sélectifs, relance floue ciblée | 1,4 ms | 0,25 ms | 0,23 ms |
| Crédit au-delà de la coupure, troncature à 10 k (20 k en saisie) | 1,8 ms | 0,39 ms² | 0,23 ms |

¹ « chemin d » est cherché deux fois (relance floue, score < 0,8), à chaque
fois sur 50 000 candidats : la complétion de ces candidats dominait le profil,
d'où l'étape suivante.

² Hausse propre à la ligne de commande : le tas principal de la glibc, plus
petit, est rendu au système et redemandé à chaque requête (190 fautes de
page). Les threads du serveur n'utilisent pas ce tas : en service, la requête
n'est pas plus lente.

Le passage de 50 000 à 20 000 candidats a coûté 0,01 point de qualité sur le
corpus synthétique. Les filtres, appliqués avant la coupure, et l'ajout des
voisins du point gardent les cas sensibles corrects.

Avec un point de référence, les voisins ajoutés sont désormais scorés à part,
sans re-trier les candidats. « 1900 Chemin du Moulin de la Croix » avec un
point passe ainsi de 6,8 à 2,9 ms.

Dernière étape, sur les requêtes faites de mots fréquents :

- **Intersection.** Quand le mot le plus sélectif a entre 20 000 (aujourd'hui
  10 000, 20 000 en saisie) et 100 000 entités, les candidats sont ses entités qui contiennent aussi le deuxième
  mot. Chacune est cherchée dans les listes du deuxième par recherche
  exponentielle (*galloping*). Le premier mot est lu en entier ; seule
  l'intersection est coupée à 20 000 (aujourd'hui 10 000, 20 000 en saisie)
  entités, par rang. Il faut au moins
  100 entités communes, sinon on revient à la fusion tronquée. Les voisins du
  point de référence sont alors toujours ajoutés.
- **Relance floue ciblée** : les mots très fréquents ne sont plus soupçonnés.

Mesuré à chaud sur un cœur, version précédente puis celle-ci, sur le même
index : « chemin d » passe de 3,9 à 1,4 ms et « 1900 Chemin du Moulin de la
Croix » avec un point de 2,9 à 1,3 ms. La qualité est inchangée.

Enfin, le **filet de sécurité** a été revu. C'est le deuxième mot générateur,
toujours pris pour qu'un mot rare faux ne fasse pas tout rater :

- **À la relance floue**, il est supprimé. La première passe l'a déjà tendu, et
  le meilleur résultat des deux passes est gardé. La relance coûtait 5 à 6 ms,
  surtout à cause de ce filet (20 000 à 36 000 candidats).
- **En première passe**, quand les deux mots totalisent plus de 20 000
  (aujourd'hui 10 000, 20 000 en saisie) entités (sans filtre de code postal ou INSEE), on prend leur intersection, moins coûteuse à scorer. On revient à la réunion si
  l'intersection compte moins de 100 entités.

| Requête, à chaud sur un cœur | Avant | Après |
|---|---:|---:|
| « 27 Rue de la Croix Chamagne-et-Fontaine » | 8,4 ms | 4,9 ms |
| « 13 Rue de la Fontaine Sucy » | 6,5 ms | 3,4 ms |
| « 9 Rue du Grand Pré » avec un point | 3,9 ms | 1,1 ms |
| « 1 Rue du Pré de la Fontaine » avec un point | 3,6 ms | 0,9 ms |

La qualité progresse légèrement, de 99,43 à 99,44 % (fautes dans la commune
99,41 → 99,44 %), et le p99 global passe de 4,7 à 4,4 ms.

Puis, le **crédit au-delà de la coupure**. Réduire la coupure des listes
faisait perdre des requêtes de proximité, et l'analyse des échecs a montré
pourquoi : ce n'étaient pas des candidats manquants. Pour « 12 Rue Paul
Gauguin » (coupure à 20 000), la rue est trouvée par « gauguin » (566
entités) ; mais la liste de « paul » (15 808) est coupée, et cette rue,
au-delà de la coupure, ne recevait pas le crédit de « paul ». Elle passait
derrière une homonyme à 12 km. Quatre corrections :

- **Crédit.** Quand une liste génératrice est coupée, les candidats venus
  d'un autre mot et situés au-delà de sa coupure sont cherchés dans sa liste
  complète, par recherche exponentielle (au plus une recherche par candidat
  et par liste du mot).
- **Intersection rejetée.** Quand l'intersection des deux mots les plus
  sélectifs compte moins de 100 entités, on revient à la réunion, mais ses
  entités, déjà calculées, restent candidates : « eglise moulin » trouve
  « Moulin de l'Eglise » (Vernou-la-Celle-sur-Seine), peu important et
  au-delà de la coupure d'« eglise ».
- **Soupçon de faute.** Le seuil au-delà duquel un mot n'est pas soupçonné
  d'être une faute reste à 20 000 entités, indépendant de la coupure :
  « mairie hugo » vise « Rue Marie Hugo ».
- **Saisie.** Quand le mot en cours de saisie ne génère pas, ses complétions
  sont vérifiées sur les candidats des autres mots, souvent fréquents (« rue saint
  ma »). La coupure reste alors à 20 000.

La coupure peut alors descendre de 20 000 à 10 000 entrées sans perte mesurée :

| | Coupure 20 000, sans ces corrections | **10 000, avec** | 5 000, avec crédit seul |
|---|---:|---:|---:|
| Corpus synthétique | 99,44 % | **99,45 %** | 99,43 % |
| proximite | 98,70 % | **98,72 %** | 98,72 % |
| DVF à < 100 m | 83,84 % | **83,84 %** | 83,84 % |
| p99 (8 connexions) | 4,4 ms | **3,5 ms** | 2,6 ms |

Le corpus ne suffit pas ici : deux relectures ont trouvé des régressions hors
corpus (« eglise saint paul », « rue saint ma » en saisie), d'où les deux
dernières corrections. On a donc aussi comparé les deux versions :

- sur 2 151 combinaisons de 2 et 3 mots fréquents (« mairie champ haut »,
  « rue verger lavoir ») : aucune réponse au score plus bas, 20 au score plus
  haut ;
- sur les requêtes du jeu proximite dont le dernier mot est tronqué à 2 ou 4
  lettres, en autocomplétion, avec et sans point (19 000 requêtes) : aucune
  perdue, une gagnée.

| Requête, à chaud sur un cœur | Avant | Après |
|---|---:|---:|
| « 29 Rue de la Place » avec un point | 6,3 ms | 5,7 ms |
| « 21 Rue du Moulin » avec un point | 4,4 ms | 3,5 ms |
| « 9 Rue de la Grand Chaume » avec un point | 3,5 ms | 2,1 ms |
| « 12 Rue Paul Gauguin » avec un point | 1,5 ms (mauvaise rue) | 0,48 ms |
| « 27 Rue de la Croix Chamagne-et-Fontaine » | 5,0 ms | 4,1 ms |

Le débit maximal passe de 30 900 à 32 800 req/s, et le p99 à 16 connexions de
5,1 à 4,1 ms. À 5 000, le gain continue, mais 13 requêtes du corpus sont
perdues (fautes dans la commune, point éloigné) : la fiabilité prime.

Enfin, l'**arrêt anticipé de l'intersection**. Le profil de « 29 Rue de la
Place » avec un point montrait 3,8 ms sur 5,7 dans l'intersection de
« place » (75 862 entités) et « rue » : on calculait ses 19 360 entités
communes pour n'en garder que les 10 000 premières. Les entités de « place »
étant parcourues dans l'ordre du rang, on s'arrête désormais, par blocs de
1 024, dès que 10 000 entités communes sont trouvées. Le repli sur la réunion
(moins de 100 entités) ne se produit qu'après une lecture complète. Les
réponses sont strictement identiques sur les 93 146 requêtes des deux
corpus, les 2 151 combinaisons de mots fréquents et 5 072 requêtes
d'autocomplétion. « 29 Rue de la Place » avec un point passe de 5,7 à 4,8 ms,
« 21 Rue du Moulin » de 3,5 à 2,9 ms, le p99 du jeu proximite de 5,8 à
5,1 ms, et le débit maximal de 32 800 à 33 400 req/s. Lire aussi « place »
par tranches croissantes (4 fois le quota, puis 16 fois) était plus lent : la
première tranche ne suffisait pas, et la seconde refaisait tout.

Le profil suivant montrait encore 1,9 ms dans la fusion complète des listes
de « place » (75 859 entités), dont la recherche dans « rue » n'en lisait que
47 104. Cette fusion est désormais **paresseuse** : les entités de « place »
sont produites bloc par bloc, au fil de la recherche, avec le même départage
des égalités. Réponses de nouveau strictement identiques (corpus,
combinaisons de mots fréquents, 10 144 requêtes d'autocomplétion avec et
sans point). « 29 Rue de la Place » avec un point passe de 4,8 à 2,8 ms,
« 21 Rue du Moulin » avec un point de 2,9 à 2,4 ms, « eglise moulin » de 1,8
à 1,5 ms.
Sous charge, le débit maximal atteint 33 800 req/s ; le p99 bouge peu.

Enfin, l'**élagage exact du repli**. Dans le 1 % le plus lent, deux requêtes
sur trois passaient par le repli : l'intersection des deux mots les plus
sélectifs est exacte mais compte moins de 100 entités (« marie » et
« fontaine » : 44), et on lisait alors leur réunion, environ 20 000
candidats, au cas où l'un des deux mots serait faux. Or une entité de la
réunion absente de l'intersection n'a pas l'un des deux mots (lequel, on
l'ignore : les voisins du point peuvent n'avoir que le second) : son score
textuel est au plus (poids total − poids du plus léger des deux) / poids total,
et son score final au plus cette valeur avec importance et proximité
maximales. On classe donc d'abord l'intersection seule ; si ses `limit`
meilleurs résultats dépassent cette borne, la réunion ne peut rien y ajouter
et n'est pas lue. Sinon (souvent un mot faux, ou trop peu de résultats
communs), on la lit comme avant.
C'est l'élagage à seuil de MaxScore, appliqué une seule fois par requête
plutôt qu'entité par entité.

Réponses identiques sur les 93 146 requêtes des deux corpus, les 2 151
combinaisons de mots fréquents, 10 144 requêtes d'autocomplétion, les
1 440 requêtes adverses (un mot remplacé, avec et sans point) et 10 316
requêtes à deux mots générées pour déclencher l'élagage, jusqu'à 10
résultats. Une première version supposait que le mot manquant était
toujours le second : la relecture a trouvé des voisins du point qui
n'avaient que celui-là et dépassaient la borne (« boulevard aignes » à
5 résultats perdait la commune d'Aignes) ; la borne prend désormais le plus
léger des deux.

| | Avant | Après |
|---|---:|---:|
| « 1944 Route de la Fontaine Marie » avec un point | 1,8 ms | 0,20 ms |
| « 15 Rue du Petit Saint-Germain » avec un point | 1,9 ms | 0,22 ms |
| « eglise moulin » | 1,5 ms | 0,45 ms |
| p99 global (8 connexions) | 3,5 ms | 2,9 ms |
| p99 à 16 connexions | 4,0 ms | 3,3 ms |
| Débit maximal | 33 800 req/s | 37 100 req/s |
| Débit sur un cœur | 3 030 req/s | 3 260 req/s |

L'index de paires de mots fréquents, envisagé pour ces requêtes, a été
chiffré : 31 Mo bruts (2 627 paires de mots présents dans plus de 10 000
entités, 7,6 M entrées), soit 4 % de l'index. Mais il n'accélérerait que
l'intersection acceptée, qui ne pèse plus qu'environ 0,7 ms dans le 1 % le
plus lent : il n'a pas été construit.

Côté fautes de frappe, la relance refaisait tous les créneaux. Or seuls
ceux des mots existants soupçonnés y changent ; un mot introuvable
(« ouzouerosur ») était développé deux fois à l'identique, et à distance 2
cela coûte 0,7 à 1 ms (parcours du dictionnaire par l'automate de
Levenshtein). Les créneaux de la première passe sont désormais repris :
réponses et scores identiques, « 58 Rue de la Forêt Ouzouerosur-Loire »
7,4 → 6,7 ms, p99 de faute_commune 3,9 → 3,7 ms.

Enfin, le profil du **serveur sous charge** (et non plus d'une requête
isolée) a montré que la complétion des candidats prenait 40 % du temps, à
attendre la mémoire : pour chacun des ~10 000 candidats, elle lit ses
termes à un endroit différent de l'index direct (39 Mo, bien plus que les
caches). Deux corrections, à réponses et scores identiques :

- **Prélecture.** La boucle annonce au processeur les termes du candidat
  situé 8 rangs plus loin (et l'adresse de ceux situés 16 rangs plus
  loin), de même pour les colonnes du score. Les lectures se recouvrent au
  lieu de se succéder. Sur une requête isolée le gain est faible (3 à 7 %),
  car un cœur seul a toute la bande passante ; sous charge, quand 24 cœurs
  se disputent la mémoire, il est fort.
- **Arrêt au dernier terme utile.** Les termes d'une entité sont triés par
  numéro : au-delà du plus grand terme cherché (ou de la fin de la plage
  d'un préfixe), aucun ne peut plus correspondre, on arrête le décodage.

| | Avant | Prélecture | + arrêt |
|---|---:|---:|---:|
| Débit maximal (64 connexions) | 36 700 req/s | 45 600 req/s | 49 600 req/s |
| p99 à 16 connexions | 3,3 ms | 2,55 ms | 2,4 ms |
| p99 global (8 connexions) | 2,8 ms | | 2,2 ms |
| Débit sur un cœur | 3 260 req/s | | 4 200 req/s |

Restait la **recherche approchée à distance 2** (mots de 8 lettres et plus),
environ 950 µs par mot et 15 % du temps du serveur sur le corpus : deux
fautes permises dès les premières lettres ouvrent des milliers de branches
du dictionnaire. Or, le mot coupé en deux moitiés, l'une d'elles a au plus
une faute (une inversion à cheval sur la coupure en compte une de chaque
côté, mais n'en laisse alors qu'une autre). On parcourt donc le
dictionnaire à l'endroit en exigeant un préfixe à une faute au plus de la
première moitié, puis un dictionnaire des termes écrits à l'envers (3,8 Mo,
0,5 % de l'index) avec la seconde moitié à l'envers : c'est la méthode
avant-arrière de Mihov & Schulz (2004). Les deux parcours réunis donnent
exactement les mêmes termes, remis dans l'ordre du dictionnaire avant le
tri, donc les mêmes variantes. Vérifié mot à mot contre le parcours complet
sur 10 758 mots (ceux du corpus et 4 000 fautes construites, dont des
inversions et insertions à la coupure) : aucune différence, médiane 946 →
378 µs.

| | Avant | Après |
|---|---:|---:|
| Débit maximal (64 connexions) | 49 600 req/s | 53 000 req/s |
| p99 à 16 connexions | 2,4 ms | 2,1 ms |
| p99 global (8 connexions) | 2,2 ms | 1,8 ms |
| p99 faute_commune / faute_voie | 3,1 / 2,9 ms | 2,3 / 2,0 ms |
| Débit sur un cœur | 4 200 req/s | 4 800 req/s |

Pistes écartées :

- **Allocateur mimalloc.** Il évite les fautes de page des grands tableaux
  de candidats, alloués puis rendus au système à chaque requête par la
  glibc : une requête isolée gagne 25 à 28 % (« 29 Rue de la Place » avec un
  point : 6,1 → 4,4 ms). Mais sous charge le débit baisse de 11 % à 64
  connexions (30 500 → 27 000 req/s) et la mémoire anonyme passe de 123 à
  282 Mo.
- **Demi-coupure au repli.** Quand l'intersection des deux mots les plus
  sélectifs est trop petite, on revient à leur réunion, coupée à 10 000 par
  liste. L'intersection exacte étant ajoutée, on a essayé de couper chaque
  liste à 5 000 : p99 3,5 → 2,8 ms, débit 33 800 → 36 000 req/s, sans aucun
  changement sur les deux corpus. Mais une relecture adverse (1 440 requêtes
  dont un mot est remplacé) a trouvé des pertes réalistes sans point : une
  commune erronée (« 1944 route de la fontaine marie chateauneuf » ne
  trouvait plus la route de la Fontaine Marie, Vallons-de-l'Erdre). Ne couper
  que si les deux listes sont longues évite ces pertes, mais le gain
  disparaît (p99 3,46 ms, 33 500 req/s) : il venait de ces cas-là.
  L'élagage exact ci-dessus obtient mieux, sans aucune perte.
- **Balayage régional.** Avant de trouver la cause ci-dessus, on a ajouté aux
  voisins du point les entités du mot le plus sélectif situées dans un rayon
  de 20 ou 50 km. C'est peu coûteux (0,1 à 0,3 ms), mais cela ne récupérait
  aucune requête : les bonnes voies étaient déjà candidates, seul leur crédit
  manquait. De même, élargir le voisinage à 10 000 ou 20 000 adresses coûtait
  autant que la coupure faisait gagner.
- **Réglage de malloc** (`GLIBC_TUNABLES`, seuils de `mmap` et de restitution
  relevés). En ligne de commande, il supprime les fautes de page (« Rue » :
  381 → 112 µs). En service, rien ne change (33 300 contre 33 700 req/s, p99
  identique, mesuré avant les deux dernières corrections) et la mémoire anonyme croît de 22 Mo.

- **Tables de bits des mots très fréquents.** La complétion lit les termes
  de chaque candidat (≈ 50 ns par candidat, 37 % du temps sous charge).
  Pour « rue », « de », « la »… (14 listes de plus de 100 000 entités,
  4,3 Mo construits au démarrage), on peut tester l'appartenance du
  candidat sans rien lire, dans le même ordre, donc au même résultat.
  Mesuré : +1 % de débit (53 400 → 53 900 req/s), car il reste presque
  toujours un mot de fréquence moyenne qui oblige à lire les termes. Écarté.
- **Élagage à seuil (MaxScore, Turtle & Flood 1995 ; WAND, Broder et al.
  2003)**. Il a été implémenté puis mesuré :
  - Principe : le terme non générateur le plus rare sert de sonde. On score
    d'abord les candidats qui le contiennent, ce qui fixe le seuil du 100ᵉ
    meilleur. Sans la sonde, le score textuel d'un candidat est borné par
    (Q − w)/Q (Q : poids total de la requête, w : poids de la sonde), et il
    n'est examiné que si cette borne, avec son importance et sa distance
    réelles, peut atteindre le seuil.
  - Résultat : les requêtes lentes ne contiennent que des mots fréquents, aux
    poids IDF voisins. L'absence de l'un d'eux abaisse donc à peine la borne
    (≈ 0,85), et presque aucun candidat n'est écarté.
  - Mesure : la recherche exponentielle de la sonde coûte plus qu'elle ne fait
    gagner. Par exemple 3,4 ms au lieu de 2,1 ms pour « 1900 Chemin du Moulin
    de la Croix », 1,5 ms au lieu de 0,94 ms pour « rue de la gare » avec un
    point, et 0,32 ms au lieu de 0,22 ms pour une adresse complète.
  - Ces méthodes conviennent aux collections où les poids des termes de la
    requête sont très contrastés. Ici, les termes rares sont déjà traités par
    la génération des candidats.

- **SymSpell / BK-tree** : l'automate de Levenshtein sur le FST, coupé en
  deux à distance 2, ne demande qu'un dictionnaire inversé de 3,8 Mo ; une
  table de suppressions en demanderait des centaines.
- **N-grammes d'arêtes** pour l'autocomplétion, comme le fait addok : la plage
  de termes du FST suffit, sans multiplier la taille du dictionnaire.
- **Arrow ou Parquet** pour l'index : voir 2.1.

### Pistes de la relecture

Mesurées sur le moteur seul, sans HTTP (`examples/engine.rs`) : le corpus
synthétique rejoué sur un cœur fixé, meilleure de deux passes, avec une
empreinte des 10 premières réponses de chaque requête. Deux tours successifs
diffèrent de ±0,3 %. Les requêtes filtrées viennent d'un jeu dérivé du jeu
`complete` : code postal sorti du texte et passé en filtre, ou code INSEE,
ou type.

| Piste | Temps moyen | Réponses |
|---|---:|---|
| Référence | 201 µs | |
| `codegen-units = 1` seul | +4,1 % | identiques |
| `lto = "thin"`, `codegen-units = 1` | −0,6 % | identiques |
| `lto = "fat"`, `codegen-units = 1` | −2,2 % | identiques |
| **`lto = "fat"`** (16 unités) | **−2,8 %** | identiques |
| **Filtres résolus une fois**, requêtes filtrées | **−35 %** (code INSEE seul −86 %) | identiques |
| … requêtes sans filtre | 0 % | identiques |
| Colonnes du score regroupées (prototype en mémoire) | −1,4 % | identiques |
| Meilleurs candidats gardés au fil du score | −0,2 à −0,5 % | identiques |
| Complétion et score par paquets de 256 | +2,3 % | identiques |

- **Retenu : `lto = "fat"`.** Le binaire passe de 3,9 à 2,7 Mo. En HTTP, le
  débit sur un cœur gagne 4,1 % (4 500 → 4 680 req/s) ; à 16 connexions,
  1 % seulement, car le serveur HTTP et le client de charge y pèsent
  davantage. Le prix : une recompilation de 14 s au lieu de 3 s après une
  modification (`CARGO_PROFILE_RELEASE_LTO=false` pour s'en passer en
  développement).
- **Retenu : filtres résolus une fois par requête.** Le code INSEE était
  comparé en chaîne pour chaque entrée des listes filtrées, et le code
  postal reconverti en entier à chaque fois. Ils deviennent un numéro de
  commune (dichotomie dans une table des communes triées par code INSEE,
  140 Ko construits au démarrage) et un entier : il ne reste que des
  comparaisons d'entiers. Un filtre qui ne peut rien accepter (code postal
  invalide, code INSEE inconnu) répond aussitôt, au lieu de parcourir les
  listes (957 µs → 4 µs).
- **Écarté : colonnes du score regroupées.** Le score lit pour chaque
  candidat cinq colonnes (poids du nom et de la commune, importance,
  coordonnées), donc cinq lignes de cache ; regroupées en 20 octets, une
  seule. Mais ce calcul ne pèse que 11 % du profil, prélecture comprise, et
  la prélecture masque déjà l'essentiel de l'attente : le prototype, une
  copie regroupée en mémoire (46 Mo), ne gagne que 1,4 %. Cela ne justifie
  pas de changer le format de l'index. Le gain serait peut-être plus fort
  quand l'index ne tient pas en mémoire (une page lue au lieu de cinq), ce
  qui n'est pas mesuré.
- **Écarté : complétion et score fusionnés.** La complétion pèse 39 % du
  profil, mais la fusion ne retire pas son travail. Seuls disparaissent le
  vecteur de tous les candidats scorés et sa sélection partielle (3,6 % du
  profil), que remplacent des sélections répétées sur un tampon : rien de
  mesurable. Compléter et scorer par paquets, pour scorer un candidat
  encore en cache, est même plus lent : la préparation de la complétion se
  refait à chaque paquet, et la prélecture s'interrompt à chaque fin de
  paquet.

## 7. Limites et suites possibles

**Arbitrage retenu.** Les pistes de vitesse qui restent ont toutes un prix,
mesuré en section 6. Soit elles perdent des réponses : coupures plus
courtes des listes, ou demi-coupure au repli, qui faisait perdre de vraies
adresses à la relecture adverse. Soit elles demandent plus de mémoire : un
index des paires de mots fréquents (31 Mo), ou des tables de bits (4,3 Mo
pour +1 %). L'ordre des objectifs est d'abord la fiabilité, puis la vitesse,
puis la sobriété. On garde donc toutes les réponses, et on ne paie de la
mémoire que pour un gain net. C'est le cas du seul ajout retenu, le
dictionnaire inversé : 3,8 Mo pour +7 % de débit et un p99 des fautes de
frappe divisé par 1,4. À ce point, la vitesse restante tient au travail
lui-même, à savoir vérifier et noter environ 1 800 candidats par recherche
(55 % du temps, voir 5.1), et non à des calculs redondants ni à la couche
HTTP.

- **Préfixes très courts en autocomplétion** : avec une ou deux lettres, le
  choix entre des milliers de complétions reste une heuristique (fréquence,
  importance, proximité). Comparaison sur quelques requêtes :

  | Saisie | BanLite | addok |
  |---|---|---|
  | rue de la r | Rue de la Roche, Poitiers | La Rue, La Hague |
  | rue de la re | Rue de la République, Dunkerque | Rue de la République, Sainte-Marie-de-Ré |
  | avenue de paris ma | Avenue de Paris, Massy | Impasse du Mas de Parri, Ambeyrac |
  | nantes p | Rue Saint-Pierre, Nantes | Impasse du P'tit Nant, La Clusaz |
  | mar | Rue Martin, Strasbourg | Mare Gaillard, Le Gosier |

  Un point de référence, que les interfaces de saisie fournissent en
  général, départage ces cas par la proximité. Mesure systématique
  (`bench/scripts/short_prefix.py`) : requêtes du jeu proximite (numéro et
  voie, sans commune) dont le dernier mot est tronqué, une sur cinq :

  | Dernier mot | BanLite, sans point | BanLite, avec point | addok, sans point | addok, avec point |
  |---|---:|---:|---:|---:|
  | 2 lettres (1 042 requêtes) | **21,0 %** | **72,0 %** | 5,5 % | 6,3 % |
  | 3 lettres (1 015) | **28,3 %** | **84,2 %** | 22,5 % | 29,7 % |
  | 4 lettres (931) | **34,7 %** | **88,9 %** | 33,2 % | 45,3 % |

  Sans commune ni point, ces requêtes sont ambiguës par nature (des
  centaines de « 12 rue de la ma… ») : le taux mesure surtout la part de
  cas où la voie attendue est aussi la plus importante. Avec un point, le
  préfixe court est résolu dans près des trois quarts des cas dès 2 lettres.
- **Scores** : ils ne sont pas comparables à ceux d'addok. Le seuil de 0,8,
  usuel avec addok pour accepter un résultat, doit être recalibré.
- **Importance** : elle repose sur le nombre d'adresses. La population des
  communes est désormais dans l'index (`communes.json`), mais seulement
  affichée. S'en servir dans l'importance départagerait sans doute mieux
  certaines communes homonymes, à revalider sur le corpus.
- **Numéros au-delà de 65 535** (10 lignes de la BAN) : ils sont ignorés, car
  stockés sur `u16`.
- **Mémoire** : avec 250 Mo et moins, ce sont désormais les colonnes par
  entité (`u32` et `f32` sur 2,47 M entités) et leurs tables de début qui
  occupent la mémoire. Communes et codes postaux tiennent sur 16 bits (via
  une table des 6 192 codes), les poids pourraient passer en `f16` après
  revalidation des réponses, et les trois tables de début par entité
  pourraient être échantillonnées. Le géocodage inverse seul, 8 % plus lent
  depuis les blocs d'adresses, gagnerait sans doute à des feuilles plus
  petites.
- **Historique des adresses** (2.6, 4.4) :
  - Le débit baisse d'un quart avec l'historique complet. Le paramètre
    `history=exclude` n'a pas été mesuré en charge.
  - Une adresse disparue n'est reconnue qu'à son texte. Une voie renommée
    dont les numéros ont aussi changé reste une voie disparue, qui peut
    devancer la voie actuelle (89 pertes sur 25 779 en DVF).
  - L'historique mesuré ici a été constitué avant une correction : une
    adresse absente quelques semaines puis revenue perdait la date de sa
    première publication, et pouvait être écartée comme « brève » si elle
    disparaissait peu après. D'après les neuf départements recoupés, cela
    concerne ≈ 0,3 % des adresses indexées. Un historique reconstitué
    aujourd'hui ne les perd plus.
  - Un lieu-dit disparu n'a que sa dernière position, un point au milieu
    de ses parcelles. Il peut devancer la voie actuelle qui a pris un nom
    voisin et passe plus près du bien (11 pertes en DVF). Face à un numéro,
    son score est réduit de 5 % de plus pour qu'il ne devance pas de peu
    l'adresse actuelle qui porte ce numéro.
  - Les lieux-dits ne sont archivés que depuis décembre 2019.
  - Avant juillet 2019, la BAN n'a pas d'archive publique à ce format.
- **Construction** : elle est mono-thread. Elle pourrait être parallélisée
  (tri des points, construction de l'index spatial, listes), et sa pointe mémoire
  réduite par des tris externes.
- **Compatibilité avec addok** : restent les écarts de données et les choix
  listés en 2.5. Il s'agit surtout de la position des communes, qui vient
  d'une source extérieure à la BAN, et des index de l'IGN (`poi`, `parcel`),
  non repris.
- **Colonnes du score regroupées** : à mesurer quand l'index ne tient pas
  en mémoire (voir 6, « Pistes de la relecture »).
- **Latence de queue** : les fautes de frappe dans la commune (relance
  floue) et les requêtes faites de mots fréquents avec un point restent
  autour de 2 ms (p99 global 1,8 ms ; à 64 connexions, p99 3,5 ms et pire
  cas 18 ms). L'élagage à seuil entité par entité n'y aide pas ; appliqué
  une fois par requête au repli, il a beaucoup gagné (voir 6). Il resterait à
  paralléliser le score des candidats d'une même requête (meilleure latence
  à faible charge, pas de débit en plus).

## 8. Reproduire

```bash
# Moteur
cargo build --release
curl -LO https://adresse.data.gouv.fr/data/ban/adresses/latest/csv/adresses-france.csv.gz
curl -LO https://adresse.data.gouv.fr/data/ban/adresses/latest/csv/lieux-dits-beta-france.csv.gz
curl -LO https://unpkg.com/@etalab/decoupage-administratif@6.1.0/data/communes.json
target/release/banlite build -o data/france.bin adresses-france.csv.gz lieux-dits-beta-france.csv.gz communes.json
# … ou avec les identifiants BAN (banId), 902 Mo au lieu de 444 Mo
curl -LO https://adresse.data.gouv.fr/data/ban/adresses/latest/csv-with-ids/adresses-with-ids-france.csv.gz
curl -LO https://adresse.data.gouv.fr/data/ban/adresses/latest/csv-with-ids/lieux-dits-with-ids-beta-france.csv.gz
target/release/banlite build -o data/france.bin adresses-with-ids-france.csv.gz \
  lieux-dits-with-ids-beta-france.csv.gz communes.json
target/release/banlite serve data/france.bin --addr 127.0.0.1:7979
# … ou avec l'historique des adresses et des lieux-dits disparus (2.6,
# 4.4) : 178 publications, ≈ 138 Go en 6 heures pour les adresses, ≈ 1 Go
# en une demi-heure pour les lieux-dits, puis l'index (662 Mo)
target/release/banlite history --dir data/historique
target/release/banlite build -o data/france-historique.bin adresses-france.csv.gz \
  lieux-dits-beta-france.csv.gz communes.json data/historique/historique.csv.gz \
  data/historique/lieux-dits/historique.csv.gz

# Référence addok : bundle pré-construit (addok.conf, addok.db, dump.rdb)
# décompressé dans data/addok/addok-data/, puis
docker compose -f bench/addok/docker-compose.yml -p banaddok up -d
# … ou index construit de bout en bout depuis l'export addok officiel
curl -L -o data/addok-import/adresses-addok-france.ndjson.gz \
  https://adresse.data.gouv.fr/data/ban/adresses/latest/addok/adresses-addok-france.ndjson.gz
bench/addok/import.sh
ADDOK_DATA=../../data/addok-import/out docker compose -f bench/addok/docker-compose.yml -p banaddok up -d
ADDOK=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' banaddok-addok-1)

# Corpus (déjà fournis dans bench/queries/)
target/release/banlite gen-queries -o bench/queries/france.tsv --step 5000 adresses-france.csv.gz
python3 bench/scripts/dvf_queries.py bench/queries/dvf.tsv data/dvf/*.csv.gz   # DVF géolocalisées 2025

# Qualité, avec les résultats détaillés par requête
target/release/banlite-bench quality --addr 127.0.0.1:7979 --queries bench/queries/france.tsv --out ours.tsv
target/release/banlite-bench quality --addr $ADDOK:7878 --queries bench/queries/france.tsv --threads 12 --out addok.tsv
python3 bench/scripts/short_prefix.py bench/queries/france.tsv 2 127.0.0.1:7979 $ADDOK:7878   # préfixes courts (puis 3, 4)

# Moteur seul, sans HTTP : temps par jeu et empreinte des réponses
cargo run --release --example engine -- data/france.bin bench/queries/france.tsv

# Charge
bench/run_load.sh 127.0.0.1:7979 1 4 16 64
bench/run_load.sh $ADDOK:7878 1 4 16 64
```

Les résultats détaillés de chaque requête sont dans `bench/results/*.tsv.gz` :
identifiant obtenu, type, score, erreur en mètres et latence.

## 9. Références

- K. U. Schulz, S. Mihov, *Fast string correction with Levenshtein automata*,
  IJDAR 5, 2002. Implémentation : crate `levenshtein_automata` (tantivy), et
  P. Masurel, *Of Levenshtein Automata implementations*, 2016.
- S. Mihov, K. U. Schulz, *Fast approximate search in large dictionaries*,
  Computational Linguistics 30(4), 2004 (méthode avant-arrière).
- A. Gallant, *Index 1,600,000,000 Keys with Automata and Rust*, 2015 (crate
  `fst`).
- A. Tversky, *Features of similarity*, Psychological Review 84(4), 1977.
- K. Spärck Jones, *A statistical interpretation of term specificity and its
  application in retrieval*, Journal of Documentation 28(1), 1972.
- A. Broder et al., *Efficient query evaluation using a two-level retrieval
  process* (WAND), CIKM 2003 ; H. Turtle, J. Flood, *Query evaluation:
  strategies and optimizations* (MaxScore), IP&M 31(6), 1995.
- X. Long, T. Suel, *Optimized query execution in large search engines with
  global page ordering*, VLDB 2003 (index ordonnés par rang statique).
- V. Agafonkin, KDBush, geokdbush et Flatbush : index spatiaux statiques
  (github.com/mourner).
- D. Lemire, L. Boytsov, *Decoding billions of integers per second through
  vectorization*, Software: Practice and Experience 45(1), 2015 (*frame of
  reference*, *bit-packing*).
- I. Kamel, C. Faloutsos, *Hilbert R-tree: an improved R-tree using
  fractals*, VLDB 1994.
- W. Garbe, SymSpell (recherche par suppressions symétriques) ; W. Burkhard,
  R. Keller, BK-trees, CACM 1973 : alternatives écartées.
- addok, code source (`addok/helpers/results.py`, `config/default.py`) et
  configuration addok-docker de la BAN.
- Évaluation de géocodeurs : Qwant `geocoder-tester` ; études de taux
  d'appariement (E3N, PMC5324215) ; MESSY STREETS (arXiv 2609.01612).
- Données : Base Adresse Nationale (adresse.data.gouv.fr, licence
  ETALAB-2.0) ; DVF géolocalisées (files.data.gouv.fr/geo-dvf).
