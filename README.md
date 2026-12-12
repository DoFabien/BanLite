<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo/banlite-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/logo/banlite-light.svg">
  <img alt="BanLite" src="assets/logo/banlite-light.svg" height="56">
</picture>

Géocodeur et géocodeur inverse pour la Base Adresse Nationale (BAN), en
Rust. Un binaire et un fichier d'index, sans Redis ni base de données.

- **Compatible avec l'API d'addok** : `/search`, `/reverse`,
  `/search/csv` et `/reverse/csv`.
- **Autonome** : il télécharge la BAN, construit l'index France en 33 s et
  le tient à jour sans interrompre le service.
- **Léger** : un index de 444 Mo, ≈ 60 Mo de mémoire propre, prêt en 75 ms.
- **Les adresses disparues, en option** : sept ans de publications de la
  BAN, pour géocoder aussi les adresses qu'elle ne publie plus.

## Démarrage rapide

Avec Docker :

```bash
docker compose up -d
curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens'
```

Le premier démarrage télécharge la BAN (≈ 1 Go) et construit l'index. Avec
`BAN_PREBUILT=1` (`--prebuilt` en ligne de commande), il prend à la place
l'index déjà construit, publié chaque semaine : ≈ 260 Mo, sans construction.

Sans Docker :

```bash
cargo build --release
target/release/banlite update -o data/france.bin    # télécharge la BAN, construit l'index
target/release/banlite serve data/france.bin        # API sur http://127.0.0.1:7979
```

En ligne de commande, sans serveur :

```bash
target/release/banlite search data/france.bin "36 rue du temple 75004 paris"
target/release/banlite reverse data/france.bin --lat 48.8606 --lon 2.3580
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

## Adresses disparues

La BAN ne publie que les adresses du jour : une rue renommée ou un numéro
supprimé, et l'adresse ne se géocode plus. Avec `--history`, BanLite rejoue
les publications archivées depuis juillet 2019 et rend à l'index
7,4 millions d'adresses disparues, 256 000 lieux-dits et les anciens noms
de 250 000 voies.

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
