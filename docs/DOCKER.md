# Docker

Depuis une copie du dépôt :

```bash
docker compose up -d
docker compose logs -f    # prêt à « à l'écoute sur http://0.0.0.0:7979 »
curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens'
```

Au premier démarrage, le conteneur télécharge la BAN et `communes.json`,
puis construit l'index dans le volume `ban-data`. Aux démarrages suivants,
il sert l'index déjà construit, sans rien télécharger.

| Premier démarrage, France entière | Par défaut | Avec `BAN_WITH_IDS=1` |
|---|---|---|
| Téléchargement | ≈ 1 Go | ≈ 1,9 Go |
| Construction | 33 s | 50 s |
| Mémoire en pointe | 3,3 Go | 4,2 Go |

Avec `BAN_PREBUILT=1`, il prend à la place
l'[index déjà construit](UTILISATION.md#prendre-lindex-déjà-construit),
publié chaque semaine : ≈ 260 Mo à télécharger, aucune construction, donc
quelques dizaines de Mo de mémoire. La France entière seulement.

Le port n'est publié que sur `127.0.0.1` de l'hôte : un proxy inverse peut
le servir au-dehors.

L'image déclare un `HEALTHCHECK` (`banlite health`, qui interroge
`/health`). `docker ps` montre le conteneur `starting` pendant le premier
téléchargement, puis `healthy` une fois l'index servi.

- [Mises à jour de la BAN](#mises-à-jour-de-la-ban)
- [Mise en veille](#mise-en-veille)
- [Historique des adresses](#historique-des-adresses)
- [Données sur l'hôte](#données-sur-lhôte)
- [Variables d'environnement](#variables-denvironnement)

## Mises à jour de la BAN

Avec `BAN_UPDATE_EVERY_DAYS=7`, le serveur cherche une nouvelle version
tous les 7 jours. S'il y en a une, il télécharge les fichiers changés,
reconstruit l'index et le sert à la place de l'ancien, sans interrompre les
requêtes : celles en cours finissent sur l'ancien index.

La reconstruction se fait dans le conteneur, à côté du service. Pour la
France entière, elle prend 34 s, avec 3,7 Go de mémoire en pointe pour le
serveur entier, puis 57 Mo (50 s et 4,9 Go avec `BAN_WITH_IDS=1`).
Avec `BAN_PREBUILT=1`, rien n'est reconstruit : le serveur télécharge le
nouvel index publié et le décompresse.

Autres moyens :

- `BAN_UPDATE_ON_START=1` vérifie à chaque démarrage ;
- `docker compose exec banlite banlite update`, puis
  `docker compose restart`, le fait à la main.

## Mise en veille

Avec `BAN_SLEEP_AFTER_HOURS=3`, l'index est libéré après 3 heures sans
requête : sa projection est défaite, ses pages quittent le cache disque du
système, et la mémoire libre est rendue. Le port reste ouvert ; la requête
suivante rouvre l'index et le relit d'un trait.

Mesures sur la France entière (index de 444 Mo, SSD NVMe), après 200 000
requêtes :

| | Avant la veille | En veille | Au réveil |
|---|---:|---:|---:|
| Mémoire du processus (RSS), index projeté compris | 428 Mo | 45 Mo | |
| Pages de l'index dans le cache disque | 371 Mo | 0 | 423 Mo : fichier entier relu en 92 ms |
| Première requête | | | ≈ 0,1 s, puis ≈ 1 ms |

`/health` ne réveille pas l'index : une sonde de supervision n'empêche pas
la veille. Les 45 Mo restants sont surtout les réserves de l'allocateur des
threads de travail.

## Historique des adresses

Avec `BAN_HISTORY=1`, le conteneur tient aussi
l'[historique des adresses](HISTORIQUE.md) dans `/data/historique` et
l'indexe, à la construction comme à chaque mise à jour.

Le premier démarrage télécharge alors toutes les publications de la BAN
depuis 2019 avant de servir l'API. Pour la France entière : ≈ 138 Go et
6 heures. Pendant ce temps, `docker ps` montre le conteneur `starting`,
puis `unhealthy` au bout d'une demi-heure, délai de grâce de la sonde :
c'est attendu, et il devient `healthy` dès que l'API répond. Un
redémarrage reprend où il en était. L'index pèse 662 Mo au lieu de 444, et
sa construction demande 5,1 Go de mémoire en pointe au lieu de 3,3.

Pour ne pas attendre, le plus simple est `BAN_PREBUILT=1` avec
`BAN_HISTORY=1` : l'index publié contient déjà les adresses disparues
(≈ 360 Mo à télécharger), et aucune publication archivée n'est
parcourue.

Pour tenir l'historique soi-même sans retarder le service :

1. démarrez sans `BAN_HISTORY` ;
2. lancez `docker compose exec banlite banlite history` à côté du service ;
3. relancez le conteneur avec les deux variables :
   `BAN_HISTORY=1 BAN_UPDATE_ON_START=1 docker compose up -d`
   (`docker compose restart` ne relit pas les variables).

## Données sur l'hôte

Le volume `/data` contient l'index (`index.bin`), les fichiers téléchargés
(`ban/`) et, s'il est demandé, l'historique des adresses (`historique/`).

Pour les garder dans un dossier de l'hôte, montez celui-ci sur `/data`. Le
dossier doit être accessible en écriture à l'utilisateur du conteneur :
soit l'utilisateur 10001 de l'image (`sudo chown 10001 /srv/ban`), soit le
vôtre avec `--user`.

```bash
docker build -t banlite .
mkdir -p /srv/ban
docker run -d --name banlite -p 127.0.0.1:7979:7979 \
    --user "$(id -u):$(id -g)" -v /srv/ban:/data \
    -e BAN_UPDATE_EVERY_DAYS=7 -e BAN_SLEEP_AFTER_HOURS=3 banlite
```

Avec compose, remplacez `ban-data:/data` par `/srv/ban:/data` dans
`docker-compose.yml`, et ajoutez `user: "1000:1000"` (votre identifiant) si
le dossier n'appartient pas à l'utilisateur 10001.

Autres lancements :

```bash
# Avec un volume nommé et quelques départements seulement
docker run -d --name banlite -p 127.0.0.1:7979:7979 -v ban-data:/data \
    -e BAN_AREAS=46,2A banlite
# Avec des arguments, le conteneur lance cette commande au lieu du serveur
docker run --rm -v ban-data:/data banlite search /data/index.bin "8 bd du port amiens"
```

## Variables d'environnement

Elles se donnent dans `environment:` de `docker-compose.yml`, ou par
`docker run -e`. Un booléen vaut `1`, `true`, `yes` ou `on` (ou `0`, `false`,
`no`, `off`) ; toute autre valeur arrête le conteneur avec un message.

`docker-compose.yml` relaie sept d'entre elles depuis la ligne de commande,
ou depuis un fichier `.env` posé à côté de lui : `BAN_AREAS`,
`BAN_PREBUILT`, `BAN_HISTORY`, `BAN_UPDATE_ON_START`,
`BAN_UPDATE_EVERY_DAYS`, `BAN_SLEEP_AFTER_HOURS` et `BAN_PORT`.

```bash
BAN_PREBUILT=1 BAN_UPDATE_EVERY_DAYS=7 docker compose up -d
```

Les autres (`BAN_WITH_IDS`, `BAN_THREADS`…) n'ont d'effet qu'ajoutées sous
`environment:`.

### Service

| Variable | Défaut | Rôle |
|---|---|---|
| `BAN_UPDATE_EVERY_DAYS` | `0` | Cherche une nouvelle version de la BAN tous les N jours, et sert le nouvel index sans interruption. Décimales admises ; `0` : jamais. Première vérification N jours après le démarrage, nouvel essai une heure après un échec. |
| `BAN_UPDATE_ON_START` | `0` | Booléen : à chaque démarrage, cherche une nouvelle version de la BAN et reconstruit l'index si elle a changé. Sinon, l'index n'est construit qu'en son absence. |
| `BAN_SLEEP_AFTER_HOURS` | `0` | Met l'index en veille après N heures sans requête. Décimales admises ; `0` : jamais. |
| `BAN_THREADS` | un par cœur | Threads de traitement des requêtes. |
| `BAN_ADDR` | `0.0.0.0:7979` | Adresse d'écoute dans le conteneur. |
| `BAN_PORT` | `7979` | `docker-compose.yml` seulement : port publié sur `127.0.0.1` de l'hôte. |

### Données

| Variable | Défaut | Rôle |
|---|---|---|
| `BAN_AREAS` | `france` | France entière, ou départements séparés par des virgules (`46,2A,971`). |
| `BAN_WITH_IDS` | `0` | Booléen : CSV avec les identifiants BAN (`csv-with-ids/`), pour la propriété `banId`. Téléchargement deux fois plus gros, index de 902 Mo au lieu de 444. |
| `BAN_HISTORY` | `0` | Booléen : tient l'[historique des adresses](HISTORIQUE.md) et des lieux-dits et l'indexe. |
| `BAN_PREBUILT` | `0` | Booléen : prend l'[index déjà construit](UTILISATION.md#prendre-lindex-déjà-construit) de la France entière au lieu de télécharger la BAN et de le construire, au démarrage comme aux mises à jour. Avec `BAN_HISTORY`, l'index publié qui contient les adresses disparues ; pas avec `BAN_WITH_IDS` ni des départements, qui ne sont pas publiés. |
| `BAN_NO_LIEUX_DITS` | `0` | Booléen : sans les lieux-dits, ni leur historique. |
| `BAN_NO_COMMUNES` | `0` | Booléen : sans `communes.json`, donc sans population ni code postal officiel des communes. |

### Sources et emplacements

| Variable | Défaut | Rôle |
|---|---|---|
| `BAN_BASE_URL` | `https://adresse.data.gouv.fr/data/ban/adresses/latest` | Dossier de publication de la BAN, qui contient `csv/` et `csv-with-ids/` (miroir). |
| `BAN_COMMUNES_URL` | `communes.json` d'Etalab sur unpkg.com | Adresse de `communes.json`. Avec `BAN_BASE_URL` ou `BAN_URLS`, il n'est pris que s'il est donné ici. |
| `BAN_URLS` | | URL complètes des fichiers de la BAN, séparées par des virgules, à la place de `BAN_BASE_URL` et `BAN_AREAS`. |
| `BAN_ADD_URLS` | | Fichiers supplémentaires, séparés par des virgules. |
| `BAN_ARCHIVE_URL` | `https://adresse.data.gouv.fr/data/ban/adresses` | Dossier des publications archivées de la BAN, un sous-dossier `AAAA-MM-JJ` par publication (miroir). |
| `BAN_PREBUILT_URL` | release `data` du dépôt de BanLite | Dossier des index déjà construits (miroir). |
| `BAN_INDEX` | `/data/index.bin` | Fichier d'index, dans le volume. |
| `BAN_DATA_DIR` | `/data/ban` | Dossier des fichiers téléchargés, dans le volume. |
| `BAN_HISTORY_DIR` | `/data/historique` | Dossier de l'historique des adresses, dans le volume. |
