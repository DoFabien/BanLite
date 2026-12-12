# Mesures et comparaison avec addok

BanLite est comparé à l'installation officielle de la BAN : l'image
`etalab/addok`, avec Redis et le bundle France pré-construit. Cette page
donne les résultats. La méthode complète, l'analyse des écarts et la
démarche d'optimisation sont dans le [rapport](RAPPORT.md).

- [En bref](#en-bref)
- [Conditions de mesure](#conditions-de-mesure)
- [Qualité des réponses](#qualité-des-réponses)
- [Débit et latence](#débit-et-latence)
- [Ressources](#ressources)
- [Avec l'historique des adresses](#avec-lhistorique-des-adresses)
- [Reproduire](#reproduire)

## En bref

| | BanLite | addok (officiel) | Écart |
|---|---:|---:|---:|
| Bonne réponse, corpus synthétique (67 367 requêtes) | 99,45 % | 94,36 % | |
| Réponse à moins de 100 m, adresses réelles DVF (25 779) | 83,87 % (88,01 % avec l'historique) | 82,27 % | |
| Débit maximal (mélange de 13 jeux de requêtes) | 54 300 req/s | 1 550 req/s | ×35 |
| Latence médiane / p99 (16 connexions) | 0,28 / 2,1 ms | 6,1 / 74 ms | ×22 / ×35 |
| Débit en géocodage inverse (16 connexions) | 166 000 req/s | 4 480 req/s | ×37 |
| Débit sur un seul cœur | 4 800 req/s | | 3,1 fois le débit maximal d'addok |
| Fichier CSV de 2 000 adresses | 0,05 s | 4,95 s | |
| Mémoire en service | ≈ 60 Mo + ≈ 370 Mo d'index projeté (cache disque récupérable) | 5,1 Go (Redis) + 0,5 à 0,9 Go (workers) | ÷13 à ÷100 |
| Disque | 444 Mo d'index + 8 Mo de binaire | 3,3 Go (SQLite + RDB) | ÷7,4 |
| Démarrage | 75 ms | 13,3 s | ×180 |
| Construction de l'index France | 33 s sur 1 cœur | 6 min 9 s sur 23 workers | ×11 |

## Conditions de mesure

| | |
|---|---|
| Date | 11 décembre 2026 (12 décembre pour l'historique) |
| Machine | AMD Ryzen 9 5900X (12 cœurs / 24 threads), 92 Go de RAM, SSD NVMe, Linux 7.0 |
| BanLite | Rust 1.99.1 (1.100.1 pour la construction de l'index), profil release, BAN du 11 décembre : 26 129 529 adresses, 230 669 lieux-dits |
| addok | `etalab/addok` (addok 1.0.3) et `etalab/addok-redis` (Redis 7.0.5), bundle France de la BAN du 10 décembre |
| Client | `banlite-bench`, sur la même machine, une réponse demandée (`limit=1`) |
| Charge | paliers de 20 s après 3 s de chauffe, sur le mélange des 13 jeux |

Ce qui diffère entre les deux installations :

- **Conteneurs.** BanLite tourne hors conteneur. addok tourne dans ses deux
  conteneurs, et le client vise directement l'adresse du conteneur.
- **Connexions.** BanLite garde les connexions ouvertes. addok ferme la
  connexion après chaque réponse.
- **Workers d'addok.** 12 pour les latences, 24 pour les débits.
- **CSV.** BanLite traite un fichier sur tous les cœurs, addok sur un seul
  worker.
- **Identifiants BAN.** Toutes les mesures sont faites sur l'index par
  défaut de BanLite, sans les identifiants BAN (`banId`). L'index d'addok
  les contient ; l'option `--with-ids` les ajoute à celui de BanLite, qui
  pèse alors 902 Mo et se construit en 50 s.
- **Images Docker.** Elles ne sont pas comptées dans le disque : 1,6 Go
  pour addok, 148 Mo pour BanLite.

Le bundle d'addok a aussi été reconstruit de bout en bout depuis l'export
officiel, pour vérifier qu'il est représentatif ([rapport](RAPPORT.md),
section 3.3).

## Qualité des réponses

### Corpus synthétique

Une adresse sur 5 000 de la BAN est tirée avec une graine fixe, puis
déclinée en 13 jeux, chacun avec la réponse attendue (67 367 requêtes,
`bench/queries/france.tsv`).

| Jeu | Requête | n | BanLite | addok |
|---|---|---:|---:|---:|
| complete | « 49 Rue des Apôtres 01500 Ambérieu-en-Bugey » | 5 224 | **99,85 %** | 99,12 % |
| postale | commune remplacée par son libellé d'acheminement, en majuscules sans accents | 5 224 | **99,85 %** | 98,99 % |
| sans_cp | sans code postal | 5 224 | **99,77 %** | 98,79 % |
| dgfip | majuscules, abréviations DGFiP (« CHE », « IMP »…) | 5 224 | **99,85 %** | 98,97 % |
| sans_type | type de voie omis (« 49 des Apôtres… ») | 4 679 | **98,80 %** | 88,54 % |
| faute_voie | une faute de frappe dans le nom de voie | 5 224 | **99,69 %** | 96,09 % |
| faute_commune | une faute dans la commune, sans code postal | 5 224 | **99,52 %** | 90,45 % |
| autocompletion | commune tronquée à mi-longueur, `autocomplete=1` | 5 224 | **99,85 %** | 97,30 % |
| proximite | numéro et voie seuls, avec un point à moins de 3 km | 5 224 | **98,72 %** | 72,99 % |
| point_eloigne | numéro, voie et commune, point dans une autre région | 5 224 | **99,79 %** | 99,06 % |
| voie | voie, code postal, commune | 5 224 | 99,69 % | **99,73 %** |
| commune | nom de commune seul | 5 224 | **97,42 %** | 86,20 % |
| inverse | point d'adresse décalé de moins de 15 m | 5 224 | **100,00 %** | 99,85 % |
| **Total** | | **67 367** | **99,45 %** | **94,36 %** |

Ce corpus est dérivé de la BAN et le moteur a été mis au point dessus : il
y a un risque de sur-ajustement, d'où le second corpus.

### Adresses réelles (DVF)

Les adresses des mutations foncières de 2025, saisies par la DGFiP
indépendamment de la BAN : « 296 RTE DE PUY L'EVEQUE 46700 Vire-sur-Lot ».
25 779 requêtes dans 9 départements (75, 13, 69, 33, 59, 46, 29, 2A, 974),
`bench/queries/dvf.tsv`. La position de référence est le centroïde de la
parcelle, qui peut être à plusieurs dizaines de mètres de l'adresse : aucun
moteur ne peut atteindre 100 %.

| Seuil | BanLite | addok |
|---|---:|---:|
| < 50 m | **75,55 %** | 73,64 % |
| < 100 m | **83,87 %** | 82,27 % |
| < 250 m | **90,40 %** | 89,10 % |
| < 1 km | **95,82 %** | 94,75 % |
| Erreur médiane | 19,1 m | 19,6 m |

Les deux moteurs ont raison ensemble dans 81,4 % des cas. BanLite seul a
raison dans 638 cas, addok seul dans 225.

## Débit et latence

Mélange des 13 jeux, addok à 12 workers :

| Connexions | BanLite req/s | p50 | p99 | addok req/s | p50 | p99 |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | **4 422** | 0,15 ms | 1,3 ms | 250 | 2,1 ms | 34 ms |
| 4 | **13 548** | 0,21 ms | 1,6 ms | 764 | 2,5 ms | 44 ms |
| 16 | **40 688** | 0,28 ms | 2,1 ms | 1 442 | 6,1 ms | 74 ms |
| 64 | **54 263** | 1,1 ms | 3,5 ms | 1 465 | 36 ms | 205 ms |

Avec 24 workers, addok plafonne à 1 552 req/s : son goulot est Redis,
mono-thread, à 100 % d'un cœur. Avec `--threads 1`, BanLite sert encore
4 800 req/s sur un seul cœur.

Par type de requête, à 16 connexions, addok à 24 workers :

| Requêtes | BanLite | addok | Rapport |
|---|---:|---:|---:|
| Inverse | **166 000 req/s**, p50 0,09 ms, p99 0,23 ms | 4 480 req/s, p50 3,2 ms, p99 9,2 ms | ×37 |
| Adresse complète | **32 800 req/s**, p50 0,39 ms, p99 1,5 ms | 3 350 req/s, p50 4,1 ms, p99 22 ms | ×10 |
| Adresses DVF réelles | **35 000 req/s**, p50 0,34 ms, p99 2,1 ms | 2 520 req/s, p50 4,4 ms, p99 41 ms | ×14 |

**Fichiers CSV.** Un fichier de 2 000 adresses prend 0,05 s, contre 4,95 s
pour addok. Pour 20 000 adresses, il faut 0,36 s à BanLite ; addok abandonne
au bout de 30 s, délai de son serveur gunicorn.

## Ressources

| | BanLite | addok |
|---|---|---|
| Mémoire en service | 11 Mo au repos. Sous charge, ≈ 430 Mo : ≈ 58 Mo propres au processus et ≈ 370 Mo de pages de l'index projeté, qui sont du cache disque récupérable par le noyau | Redis 5,1 Go (tout l'index en RAM, obligatoire) + 12 workers Python (480 à 880 Mo) |
| Disque | index 444 Mo, binaire 8 Mo | `addok.db` 2,45 Go + `dump.rdb` 834 Mo |
| Démarrage | serveur prêt en 75 ms, première requête à 0,27 s avec le cache disque vidé | 13,3 s de chargement par Redis, puis démarrage des workers |
| Construction | 33 s sur 1 cœur, 3,3 Go en pointe | 6 min 9 s sur 23 workers, Redis 5,3 Go en pointe |
| CPU à saturation | 21,6 cœurs pour 52 800 req/s, soit ≈ 2 440 req/s par cœur | ≈ 6,6 cœurs pour 1 550 req/s, soit ≈ 235 req/s par cœur |

### Sous mémoire limitée

Le serveur est lancé dans un groupe de contrôle du noyau
(`systemd-run --user -p MemoryMax=… -p MemorySwapMax=0`), l'index retiré du
cache disque au préalable. La limite couvre tout : mémoire propre du
processus et pages de l'index. Les requêtes sont tirées au hasard sur toute
la France, le cas le plus défavorable.

| Limite de mémoire | 16 connexions | Une connexion |
|---:|---:|---:|
| aucune (pic mesuré) | 41 400 req/s (422 Mo) | 4 410 req/s |
| 400 Mo | 36 100 req/s | 3 990 req/s |
| 300 Mo | 13 400 req/s | 1 410 req/s |
| 250 Mo | 8 500 req/s | 790 req/s |
| 200 Mo | 3 800 req/s | 330 req/s |
| 150 Mo | 890 req/s | 98 req/s |

Aucune erreur ni redémarrage à aucun niveau. Jusqu'à 200 Mo, le débit reste
supérieur à celui d'addok, qui ne peut pas démarrer sans ses 5,1 Go. Ces
mesures sont faites sur SSD NVMe : sur disque dur, les niveaux contraints
seraient bien plus lents.

## Avec l'historique des adresses

L'[historique](HISTORIQUE.md) ajoute à l'index les adresses et les
lieux-dits que la BAN ne publie plus. Mesures du 12 décembre 2026, France
entière, paramètre `history` par défaut (`include`).

### Qualité

| Corpus, réponse à moins de 100 m | Requêtes | Sans historique | Avec |
|---|---:|---:|---:|
| Adresses disparues | 34 534 | 60,79 % | **96,70 %** |
| Lieux-dits disparus | 49 125 | 42,91 % | **87,34 %** |
| Adresses réelles DVF | 25 779 | 83,87 % | **88,01 %** |
| … en Corse-du-Sud | | 35,6 % | **53,7 %** |
| … dans les Bouches-du-Rhône | | 76,6 % | **84,0 %** |
| … en Gironde | | 87,9 % | **92,0 %** |
| … dans le Finistère | | 90,1 % | **94,0 %** |
| Corpus synthétique, adresses actuelles (bonne réponse) | 67 367 | 99,45 % | 99,45 %, aucune réponse changée |

Sur DVF, l'erreur médiane passe de 19,1 à 17,7 m, et la part des réponses à
moins d'un kilomètre de 95,8 à 98,1 %. Les transactions de 2025 portent
souvent l'adresse du cadastre, que la BAN a renommée ou renumérotée depuis.

### Coût

| France entière | Sans historique | Avec |
|---|---:|---:|
| Index | 444 Mo | 662 Mo |
| Construction (1 cœur) | 33 s, 3,3 Go en pointe | 58 s, 5,1 Go |
| Mémoire du serveur après charge (index projeté compris) | 483 Mo | 698 Mo |
| Débit, corpus synthétique (16 connexions) | 39 800 req/s | 29 800 req/s |
| Débit, DVF (16 connexions) | 33 800 req/s | 26 800 req/s |
| Latence médiane / p99, corpus synthétique | 0,29 / 1,99 ms | 0,37 / 2,61 ms |

Le débit baisse d'un quart environ. Sans l'option, rien ne change : l'index
est identique à l'octet près.

Détail par département, part des adresses et des lieux-dits, numéros
fictifs du cadastre : [rapport](RAPPORT.md), section 4.4.

## Reproduire

Les corpus sont dans `bench/queries/`, les résultats détaillés de chaque
requête dans `bench/results/*.tsv.gz` (identifiant obtenu, type, score,
erreur en mètres, latence).

```bash
# Qualité, par jeu
target/release/banlite-bench quality --addr 127.0.0.1:7979 --queries bench/queries/france.tsv
# Débit et latences à 1, 4, 16 et 64 connexions
bench/run_load.sh 127.0.0.1:7979 1 4 16 64
```

La mise en place d'addok et les autres commandes sont dans le
[rapport](RAPPORT.md), section 8.
