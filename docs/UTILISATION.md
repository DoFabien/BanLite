# Utilisation

- [Installer](#installer)
- [Construire l'index](#construire-lindex)
- [Prendre l'index déjà construit](#prendre-lindex-déjà-construit)
- [Interroger](#interroger)
- [Servir l'API HTTP](#servir-lapi-http)
- [Options de téléchargement](#options-de-téléchargement)
- [Depuis un programme Rust](#depuis-un-programme-rust)

Chaque commande détaille ses options, leurs valeurs par défaut et leurs
variables d'environnement : `banlite --help`, puis
`banlite <commande> --help`.

## Installer

```bash
cargo install banlite      # depuis crates.io, dans ~/.cargo/bin
```

Ou depuis les sources :

```bash
cargo build --release      # produit target/release/banlite
cargo install --path .     # ou l'installe dans ~/.cargo/bin
```

Rust 1.88 ou plus récent. BanLite est développé et testé sous Linux. Les
exemples supposent `banlite` dans le `PATH`.
Avec Docker, rien à installer : voir [DOCKER.md](DOCKER.md).

## Construire l'index

```bash
banlite update -o data/france.bin
```

`update` télécharge la BAN depuis adresse.data.gouv.fr (≈ 1 Go) et
construit l'index, en 33 s pour la France entière. Relancé, il ne
télécharge que les fichiers changés et ne reconstruit l'index que si
nécessaire.

Quelques départements seulement :

```bash
banlite update -o data/lot.bin --area 46,2A
```

Savoir si une mise à jour est publiée, sans rien télécharger (code de
sortie 0 : à jour, 3 : mise à jour disponible) :

```bash
banlite check --index data/france.bin
```

Avec les options de l'index (`--area`, `--history`…), `check` répond comme
`update` agirait : il signale aussi une publication archivée plus récente
que l'historique, et un fichier dont l'index est issu mais que ces options
ne demandent plus.

En deux étapes, téléchargement puis construction à partir de fichiers
locaux :

```bash
banlite download --dir data/ban
banlite build -o data/france.bin data/ban/adresses-france.csv.gz \
    data/ban/lieux-dits-beta-france.csv.gz data/ban/communes.json
```

`build` reconnaît chaque fichier à son en-tête. Les lieux-dits et
`communes.json` sont facultatifs.

Avec les adresses que la BAN ne publie plus : `--history`, décrit dans
[HISTORIQUE.md](HISTORIQUE.md).

## Prendre l'index déjà construit

```bash
banlite update -o data/france.bin --prebuilt
```

Avec `--prebuilt`, `update` ne télécharge pas la BAN et ne construit rien :
il prend l'index de la France entière tel qu'il est
[publié chaque semaine](https://github.com/DoFabien/banlite/releases/tag/data)
avec BanLite, et le décompresse. Relancé, il ne le reprend que si un nouvel
index est publié. `check --index` et `serve --update-every-days` suivent de
même l'index publié, qui a au plus une semaine de retard sur la BAN.

| | À télécharger | Mémoire | Publications archivées |
|---|---:|---:|---|
| `update` | ≈ 1 Go | 3,3 Go en pointe | |
| `update --prebuilt` | ≈ 260 Mo | négligeable | |
| `update --history` | ≈ 1 Go | 5,1 Go en pointe | ≈ 138 Go la première fois |
| `update --prebuilt --history` | ≈ 360 Mo | négligeable | aucune |

Ses limites :

- la France entière seulement (pas `--area 46`), et sans les identifiants
  BAN (pas `--with-ids`) : pour ceux-là, `update` construit l'index ;
- l'index se prend tel qu'il est publié : pas de `--no-lieux-dits`, de
  `--no-communes` ni d'autres fichiers ;
- un index est publié pour une version du format d'index. Une version de
  BanLite d'un autre format cherche un autre fichier ; s'il n'est pas
  publié, `update` le dit, et sans `--prebuilt` construit l'index lui-même.

`--prebuilt-url` désigne un autre dossier d'index publiés, un miroir par
exemple. Ce qui est publié, et comment : [PUBLICATION.md](PUBLICATION.md).

## Interroger

```bash
banlite search data/france.bin "36 rue du temple 75004 paris"
banlite reverse data/france.bin --lat 48.8606 --lon 2.3580
```

`search` accepte un point de référence (`--lat`, `--lon`), des filtres
(`--type`, `--postcode`, `--citycode`), `--limit`, `--history` et
`--autocomplete`. Sans `--autocomplete`, le dernier mot n'est pas complété :
c'est l'inverse de `/search`, qui le complète par défaut.

## Servir l'API HTTP

```bash
banlite serve data/france.bin --addr 127.0.0.1:7979
```

```bash
curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens&lat=49.89&lon=2.29'
curl 'http://127.0.0.1:7979/reverse?lat=48.8606&lon=2.3580'
curl -X POST -F data=@adresses.csv -F columns=adresse -F columns=ville \
    http://127.0.0.1:7979/search/csv/ -o adresses.geocoded.csv
```

L'API est celle d'addok : `/search`, `/reverse`, `/search/csv` et
`/reverse/csv`, décrits dans [API.md](API.md).

Deux options pour un service qui dure :

| Option | Effet |
|---|---|
| `--update-every-days 7` | Cherche une nouvelle version de la BAN tous les 7 jours, reconstruit l'index et le sert sans interrompre les requêtes. |
| `--sleep-after-hours 3` | Libère la mémoire de l'index après 3 heures sans requête ; la requête suivante le rouvre en ≈ 0,1 s. |

Leur fonctionnement et leurs mesures sont dans [DOCKER.md](DOCKER.md), qui
s'en sert par les variables `BAN_UPDATE_EVERY_DAYS` et
`BAN_SLEEP_AFTER_HOURS`.

## Options de téléchargement

Elles valent pour `download`, `check` et `update`, et pour les mises à
jour de `serve --update-every-days`. Chacune a sa variable
d'environnement ; un booléen vaut `1`, `true`, `yes` ou `on` (ou `0`,
`false`, `no`, `off`), toute autre valeur étant refusée. `download` et
`update` ont aussi `--force` : tout est retéléchargé, et l'index
reconstruit.

| Option | Variable | Effet |
|---|---|---|
| `--area 46,2A` | `BAN_AREAS` | Départements à prendre, au lieu de la France entière. |
| `--with-ids` | `BAN_WITH_IDS` | Prend les CSV avec identifiants (`csv-with-ids/`), pour la propriété `banId`. Fichiers deux fois plus gros, index de 902 Mo au lieu de 444. |
| `--no-lieux-dits` | `BAN_NO_LIEUX_DITS` | Sans les lieux-dits. |
| `--no-communes` | `BAN_NO_COMMUNES` | Sans `communes.json`, donc sans population ni code postal officiel des communes. |
| `--prebuilt` | `BAN_PREBUILT` | Prend l'[index déjà construit](#prendre-lindex-déjà-construit) au lieu de télécharger la BAN et de le construire. |
| `--history` | `BAN_HISTORY` | Tient aussi l'[historique des adresses](HISTORIQUE.md) et des lieux-dits disparus, et l'indexe. Pour `check` et `update` : `download` ne prend pas les publications archivées. |
| `--history-dir` | `BAN_HISTORY_DIR` | Dossier de l'historique (`data/historique`). |
| `--dir` | `BAN_DATA_DIR` | Dossier de téléchargement (`data/ban`). |
| `-o` (`update`) | `BAN_INDEX` | Fichier d'index. |

Pour un miroir, ou d'autres fichiers :

| Option | Variable | Effet |
|---|---|---|
| `--base-url` | `BAN_BASE_URL` | Remplace le dossier `latest/` de la BAN, qui contient `csv/` et `csv-with-ids/`. |
| `--url a.csv.gz,b.csv.gz` | `BAN_URLS` | Donne directement les fichiers de la BAN. |
| `--add-url` | `BAN_ADD_URLS` | Ajoute des fichiers. |
| `--communes-url` | `BAN_COMMUNES_URL` | Adresse de `communes.json`. |
| `--archive-url` | `BAN_ARCHIVE_URL` | Remplace le dossier des publications archivées de la BAN (avec `--history`). |
| `--prebuilt-url` | `BAN_PREBUILT_URL` | Remplace le dossier des index déjà construits (avec `--prebuilt`). |

Avec `--base-url` ou `--url`, `communes.json` n'est pris que si
`--communes-url` le donne : un miroir ne dépend pas d'unpkg.com. Un
`communes.json` donné par `--url` ou `--add-url` remplace celui par défaut.

**Sources par défaut.** Les
[adresses et lieux-dits](https://adresse.data.gouv.fr/data/ban/adresses/latest/)
de la BAN (`csv/`, sans identifiants) et le
[`communes.json`](https://unpkg.com/@etalab/decoupage-administratif@6.1.0/data/communes.json)
du découpage administratif.

**Suivi des versions.** Le dossier de téléchargement garde la version
(ETag, date, taille) de chaque fichier dans `manifest.json`, et l'index
celle des fichiers dont il est issu dans `<index>.source.json`.

**Reprise.** Un téléchargement interrompu reprend où il s'était arrêté. Les
coupures et les erreurs passagères du serveur (429, 5xx) sont retentées,
5 tentatives au plus. Un fichier facultatif disparu de la source est retiré
du dossier.

## Depuis un programme Rust

La crate s'utilise directement, sans serveur HTTP ; sa documentation est
sur [docs.rs](https://docs.rs/banlite).

```toml
[dependencies]
banlite = { version = "0.1", default-features = false }
```

Sans les fonctionnalités par défaut, elle n'apporte que le moteur et ses
quelques dépendances, sans axum, tokio ni clap.

| Fonctionnalité | Apporte |
|---|---|
| `download` | le téléchargement et la mise à jour de la BAN (module `source`) |
| `server` | l'API HTTP (axum) |
| `cli` | les programmes `banlite` et `banlite-bench` |

```rust
use banlite::engine::Engine;
use banlite::reverse::ReverseQuery;
use banlite::search::Query;

let engine = Engine::open("data/france.bin")?; // quelques millisecondes
for hit in engine.search(&Query { limit: 3, ..Query::new("8 bd du port amiens") }) {
    println!("{} {:.2} {} {}", hit.label, hit.score, hit.lat, hit.lon);
}
let near = engine.reverse(&ReverseQuery { lon: 2.2901, lat: 49.8974, limit: 1, kind: None, postcode: None, citycode: None });
```

- **`Engine`** est `Send + Sync` : un seul, dans un `Arc`, sert tous les
  threads. Les résultats (`Hit`) ont les propriétés de l'API d'addok
  (`label`, `score`, `id`, `postcode`, `citycode`…), plus `lon` et `lat`.
- **`build::build`** construit l'index à partir des CSV, et
  **`source::update`** (fonctionnalité `download`) télécharge la BAN et le
  reconstruit si nécessaire, ou prend l'index déjà construit
  (`Source::prebuilt`).
- **`history::update`** tient l'historique des adresses et des lieux-dits
  disparus, que `Source::with_history` fait suivre et indexer par
  `source::update`. `Query::history` choisit ensuite entre adresses
  actuelles, disparues ou les deux, et `Hit::last_published` les distingue.
- **`engine::LiveIndex`** ajoute la veille (`spawn_sleeper`) et la bascule
  sur un index mis à jour (`reload`, `spawn_updater`), comme `serve`.

Exemple complet : [examples/geocode.rs](../examples/geocode.rs), lancé par
`cargo run --release --example geocode -- data/france.bin "8 bd du port amiens"`.
Référence de l'API : `cargo doc --open`.
