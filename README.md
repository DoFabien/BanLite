<h1>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo/banlite-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/logo/banlite-light.svg">
  <img alt="BanLite" src="assets/logo/banlite-light.svg" height="56">
</picture>
</h1>

Géocodeur et géocodeur inverse pour la Base Adresse Nationale (BAN), en
Rust. Un binaire et un fichier d'index, sans Redis ni base de données.
Avec son historique, il géocode aussi les adresses historiques qui
n'existent plus (rues renommées, numéros supprimés, etc.).

- **Plus juste et 35 fois plus rapide qu'addok**, le géocodeur officiel de
  la BAN : 99,45 % de bonnes réponses contre 94,36 %, 54 300 req/s contre
  1 550 ([mesures](#face-à-addok)).
- **Les adresses disparues, en option** : sept ans de publications de la
  BAN rejouées, et 96,70 % des adresses disparues retrouvées, contre
  60,79 % sans ([détails](#adresses-disparues)).
- **Compatible avec l'API d'addok**, celle de l'API Adresse
  (adresse.data.gouv.fr) : `/search`, `/reverse`, `/search/csv` et
  `/reverse/csv`.
- **Autonome** : il télécharge la BAN, construit l'index France en 33 s et
  le tient à jour sans interrompre le service.
- **Léger** : un index de 444 Mo, ≈ 60 Mo de mémoire propre, prêt en 75 ms.

## Démo

Une démo tourne sur une toute petite machine, une VM Oracle Cloud
« Always Free » à 2 cœurs ARM, et y sert 2 000 req/s, adresses
disparues comprises :

```bash
curl 'https://banlite.dogeo.fr/search?q=8+bd+du+port+amiens&limit=1'
```

## Face à addok

Mesuré face à l'installation officielle de la BAN (image `etalab/addok`,
Redis, bundle France), sur la même machine :

| | BanLite | addok |
|---|---:|---:|
| Bonne réponse, corpus synthétique (67 367 requêtes) | **99,45 %** | 94,36 % |
| Réponse à moins de 100 m, adresses réelles DVF (25 779) | **83,87 %** | 82,27 % |
| Débit maximal | **54 300 req/s** | 1 550 req/s |
| Latence médiane / p99 (16 connexions) | **0,28 / 2,1 ms** | 6,1 / 74 ms |
| Mémoire en service | **≈ 430 Mo**, dont 370 de cache disque récupérable | 5,6 à 6,0 Go |
| Démarrage | **75 ms** | 13,3 s |

Tous les résultats, les conditions de mesure et de quoi les reproduire :
[docs/BENCHMARK.md](docs/BENCHMARK.md).

## Démarrage rapide

Avec Docker :

```bash
git clone https://github.com/DoFabien/banlite && cd banlite
docker compose up -d
docker compose logs -f    # prêt à « à l'écoute sur http://0.0.0.0:7979 »
curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens&limit=1'
```

```json
"geometry": { "type": "Point", "coordinates": [2.2901, 49.897447] },
"properties": {
  "label": "8 Boulevard du Port 80000 Amiens",
  "score": 0.9435389,
  "id": "80021_6590_00008",
  "type": "housenumber",
  "...": "..."
}
```

Le premier démarrage compile l'image, télécharge la BAN (≈ 1 Go) et
construit l'index, avec 3,3 Go de mémoire en pointe. Pour prendre à la
place l'index déjà construit, publié chaque semaine (≈ 260 Mo, sans
construction) :

```bash
BAN_PREBUILT=1 docker compose up -d
```

Sans Docker, avec Rust 1.88 ou plus récent :

```bash
cargo install banlite
banlite update -o data/france.bin    # télécharge la BAN, construit l'index (--prebuilt : le prend déjà construit)
banlite serve data/france.bin        # API sur http://127.0.0.1:7979
```

En ligne de commande, sans serveur :

```bash
banlite search data/france.bin "36 rue du temple 75004 paris"
banlite reverse data/france.bin --lat 48.8606 --lon 2.3580
```

## Adresses disparues

La BAN ne publie que les adresses du jour : une rue renommée ou un numéro
supprimé, et l'adresse ne se géocode plus. Avec `--history`, BanLite rejoue
les publications archivées depuis juillet 2019 : 7,4 millions d'adresses et
256 000 lieux-dits en ont disparu. Il en remet 4,7 millions et 178 000
dans l'index, et rend leur ancien nom à 250 000 voies.

```bash
banlite update -o data/france.bin --prebuilt --history    # ≈ 360 Mo, rien à construire
```

| Réponse à moins de 100 m | Sans historique | Avec |
|---|---:|---:|
| Adresses disparues (34 534) | 60,79 % | **96,70 %** |
| Adresses réelles DVF 2025 (25 779) | 83,87 % | **88,01 %** |

Aucune réponse du corpus des adresses actuelles ne change. Mise en place
et fonctionnement : [docs/HISTORIQUE.md](docs/HISTORIQUE.md).

## Documentation

| | |
|---|---|
| [Utilisation](docs/UTILISATION.md) | Les commandes, les options de téléchargement, l'usage comme bibliothèque Rust |
| [Docker](docs/DOCKER.md) | Mises à jour, mise en veille, volumes, variables d'environnement |
| [API HTTP](docs/API.md) | Chaque point d'entrée, ses paramètres, ses réponses et ses erreurs |
| [Historique des adresses](docs/HISTORIQUE.md) | Les adresses et lieux-dits que la BAN ne publie plus |
| [Publication](docs/PUBLICATION.md) | Les index déjà construits : ce qui est publié, comment, tenir un miroir ; publier une version du crate |
| [Mesures](docs/BENCHMARK.md) | Qualité, débit et ressources, face à addok |
| [Rapport](docs/RAPPORT.md) | Conception du moteur, méthode et démarche d'optimisation |

`banlite --help` et `banlite <commande> --help` décrivent chaque commande.

## Licence

Au choix, [MIT](LICENSE-MIT) ou [Apache 2.0](LICENSE-APACHE). Sauf mention
contraire, toute contribution proposée au projet est placée sous cette
double licence, sans condition supplémentaire.

Les données de la Base Adresse Nationale, que BanLite télécharge, sont
publiées sous
[Licence Ouverte 2.0](https://www.etalab.gouv.fr/licence-ouverte-open-licence/).
Les index et l'historique
[publiés avec BanLite](https://github.com/DoFabien/banlite/releases/tag/data)
en sont issus, et se réutilisent aux mêmes conditions.
