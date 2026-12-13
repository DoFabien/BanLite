# Historique des adresses

La BAN ne publie que les adresses du jour. Une adresse supprimée, ou dont
la voie a été renommée, disparaît de la publication suivante : un fichier
d'adresses saisies il y a quelques années ne se géocode plus entièrement.

En option, BanLite reconstitue ces adresses à partir des publications
archivées de la BAN (une par mois depuis juillet 2019, une par semaine
depuis 2024) et les ajoute à l'index. Il fait de même pour les lieux-dits,
que la BAN retire d'une commune quand celle-ci publie ses propres adresses.

Pour la France entière, 7,4 millions d'adresses et 256 000 lieux-dits ont
disparu depuis 2019. 4,7 millions d'adresses et 178 000 lieux-dits
retournent dans l'index, et 250 000 voies actuelles retrouvent leur ancien
nom ([ce qui est indexé](#fonctionnement)). Les gains mesurés sont dans
[BENCHMARK.md](BENCHMARK.md#avec-lhistorique-des-adresses).

## Mise en place

Le plus court, pour la France entière : l'index déjà construit, adresses
disparues comprises (≈ 360 Mo à télécharger, rien à construire, voir
[UTILISATION.md](UTILISATION.md#prendre-lindex-déjà-construit)).

```bash
banlite update -o data/france.bin --prebuilt --history
```

Avec Docker : `BAN_PREBUILT=1 BAN_HISTORY=1 docker compose up -d` (voir
[DOCKER.md](DOCKER.md#historique-des-adresses)).

Pour tenir l'historique soi-même (des départements, les identifiants BAN,
un miroir) :

```bash
# Tient l'historique à jour (data/historique) et l'indexe avec la BAN du jour
banlite update -o data/france.bin --history
```

La première fois, toutes les publications archivées sont parcourues :
voir [ce que ça coûte](#ce-que-ça-coûte), et comment
[partir de l'historique publié](#sans-le-premier-parcours).

En deux temps, l'historique puis l'index :

```bash
banlite history
banlite download
banlite build -o data/france.bin data/ban/adresses-france.csv.gz \
    data/ban/lieux-dits-beta-france.csv.gz data/ban/communes.json \
    data/historique/historique.csv.gz data/historique/lieux-dits/historique.csv.gz
```

Sans `--history`, rien ne change : l'index est identique, à l'octet près.

## Ce que ça coûte

La première fois, toutes les publications sont téléchargées une à une.

| Premier parcours | Téléchargé | Durée |
|---|---:|---:|
| France entière, adresses | ≈ 138 Go en 178 publications | 6 heures |
| France entière, lieux-dits | ≈ 1 Go | une demi-heure |
| Un département (`--area 46`) | 640 Mo | 3 minutes |

Rien n'est gardé sur le disque que la dernière publication (≈ 2 Go
occupés). L'index France passe de 444 à 662 Mo.

Ensuite, seules les nouvelles publications sont téléchargées. Un parcours
interrompu reprend où il s'était arrêté. Une publication défectueuse de
l'archive (fichier absent, illisible ou tronqué) est écartée.

## Sans le premier parcours

Pour la France entière, l'index et l'historique sont
[publiés chaque semaine](https://github.com/DoFabien/banlite/releases/tag/data)
avec BanLite. L'index se prend avec `--prebuilt --history`
([mise en place](#mise-en-place)).

Le dossier de l'historique (≈ 1,3 Go, dernière publication de la BAN
comprise) sert à le tenir soi-même à partir de là et à construire son
propre index, avec `--with-ids` par exemple :

```bash
mkdir -p data
curl -L https://github.com/DoFabien/banlite/releases/download/data/historique-france.tar | tar -x -C data
banlite update -o data/france.bin --history
```

`update` ne télécharge alors que les publications parues depuis.

## Interroger

Le géocodage direct trouve les adresses et les lieux-dits disparus. Chacun
porte la propriété `last_published`, date de sa dernière publication.

```console
$ curl 'http://127.0.0.1:7979/search?q=128+chemin+de+peyrolis+cahors'
```

```json
"label": "128 Chemin de Peyrolis 46000 Cahors",
"score": 0.89788514,
"last_published": "2022-12-07"
```

Ce numéro a quitté la BAN en décembre 2022. BanLite le retrouve, et donne
en second la même porte sous son adresse d'aujourd'hui, 128 chemin de
Peyrolis-Est.

Le paramètre `history` de `/search` et `/search/csv` (`--history` de
`banlite search`, `Query::history` en Rust) choisit :

| Valeur | Réponses |
|---|---|
| `include` (défaut) | adresses actuelles et disparues ; à texte égal, une adresse actuelle passe devant |
| `exclude` | l'actuel seul, mêmes réponses qu'un index sans historique |
| `only` | l'historique seul |

Le géocodage inverse ne connaît que les adresses actuelles.

## Fonctionnement

**Ce qui est gardé.** L'historique (`historique.csv.gz`) contient les
adresses d'une publication absentes de la dernière, avec les dates de leur
première et de leur dernière publication et leur dernière position.

- Une adresse est reconnue à sa commune, au nom de sa voie, à son numéro et
  à son indice : une adresse déplacée ou réidentifiée n'a pas disparu, une
  adresse revenue quitte l'historique.
- Les lieux-dits ont le même fichier, à part
  (`lieux-dits/historique.csv.gz`, depuis décembre 2019). Un lieu-dit est
  reconnu à sa commune et à son nom. `--no-lieux-dits` s'en passe.

**Ce qui est indexé.**

- Une adresse publiée moins de trois semaines est écartée : c'est une
  erreur vite corrigée.
- Si la porte existe toujours sous un autre nom de voie (même commune, même
  numéro, au même endroit), la voie actuelle reçoit l'ancien nom et c'est
  l'adresse actuelle qui répond.
- Les autres adresses sont indexées à part.
- Un lieu-dit disparu l'est aussi, sauf si une voie ou un lieu-dit actuel
  de la commune porte son nom.

Conception et mesures détaillées : [rapport](RAPPORT.md), sections 2.6 et
4.4.
