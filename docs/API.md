# API HTTP

`banlite serve` sert l'API d'addok telle que la publie l'API Adresse
(adresse.data.gouv.fr) : mêmes points d'entrée, mêmes paramètres, mêmes
réponses GeoJSON, mêmes erreurs. Un client d'addok fonctionne sans
changement. Les rares écarts sont listés
[plus bas](#différences-avec-addok). S'y ajoute, pour un index
construit avec l'historique des adresses, ce qu'addok n'a pas : le paramètre
`history` et la propriété `last_published`
([adresses disparues](#adresses-disparues)).

Les exemples ci-dessous ont été obtenus sur l'index de la France entière
(BAN du 11 décembre 2026, sans les identifiants BAN), servi sur
`http://127.0.0.1:7979`.

| Méthode | Chemin | Rôle |
|---|---|---|
| `GET` | [`/search`](#get-search) | Géocodage : d'une adresse en texte libre à sa position |
| `GET` | [`/reverse`](#get-reverse) | Géocodage inverse : d'un point à l'adresse la plus proche |
| `POST` | [`/search/csv`](#post-searchcsv) | Géocodage de chaque ligne d'un fichier CSV |
| `POST` | [`/reverse/csv`](#post-reversecsv) | Géocodage inverse de chaque ligne d'un fichier CSV |
| `GET` | [`/health`](#get-health) | Sonde de vie : répond `ok` |

La barre finale est facultative (`/search/` vaut `/search`). `HEAD` est
accepté là où `GET` l'est.

Avec `serve --sleep-after-hours`, l'index est libéré après une période sans
requête ; la requête suivante le rouvre, et prend alors ≈ 0,1 s au lieu
d'une milliseconde. Avec `serve --update-every-days`, un nouvel index
remplace l'ancien sans interrompre les requêtes.

## Lecture des paramètres

Les paramètres se lisent comme dans falcon, le cadre web d'addok :

- une valeur vide vaut une absence (`postcode=` n'est pas un filtre) ;
- pour un paramètre répété, la dernière valeur l'emporte, sauf `columns` et
  `result_columns` des points CSV, qui se répètent ;
- un entier s'écrit en décimal, espaces autour tolérés ;
- un booléen vaut `true`, `True`, `t`, `yes`, `y`, `1` ou `on`, ou bien
  `false`, `False`, `f`, `no`, `n`, `0` ou `off` ; toute autre valeur est une
  erreur 400.

## GET /search

Géocodage direct : les adresses, voies, lieux-dits et communes qui
correspondent le mieux au texte, du plus pertinent au moins pertinent.

| Paramètre | Obligatoire | Défaut | Description |
|---|---|---|---|
| `q` | oui | | Texte cherché, de 1 à 200 caractères. Fautes de frappe, abréviations (« bd », « st ») et mots dans le désordre sont tolérés. |
| `limit` | | 5 | Nombre de résultats au plus, ramené entre 1 et 100 ; `0` vaut le défaut. |
| `autocomplete` | | `true` | Complète le dernier mot comme un préfixe (saisie en cours) : « 36 rue du te » trouve « 36 Rue du Temple ». |
| `lat`, `lon` | | | Point de référence (WGS84, degrés décimaux). À score voisin, les résultats proches passent devant, et chacun donne sa `distance`. `lng` et `long` valent `lon`. Un point invalide ou hors bornes est ignoré. |
| `type` | | | Ne garde que ce type : `housenumber` (numéro), `street` (voie), `locality` (lieu-dit) ou `municipality` (commune). Un autre type donne une liste vide. |
| `postcode` | | | Ne garde que ce code postal. |
| `citycode` | | | Ne garde que cette commune, par son code INSEE : aussi celui d'une ancienne commune (déléguée ou associée), d'un arrondissement municipal, ou de Paris, Lyon ou Marseille entière (`75056`, `69123`, `13055`). |
| `history` | | `include` | Place des [adresses disparues](#adresses-disparues), si l'index a un historique : `include` (avec les adresses actuelles), `exclude` (sans elles) ou `only` (elles seules). Une autre valeur est une erreur 400. |

Exemple :

```console
$ curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens&limit=1'
```

```json
{
  "type": "FeatureCollection",
  "version": "draft",
  "features": [
    {
      "type": "Feature",
      "geometry": { "type": "Point", "coordinates": [2.2901, 49.897447] },
      "properties": {
        "label": "8 Boulevard du Port 80000 Amiens",
        "score": 0.9435389,
        "housenumber": "8",
        "id": "80021_6590_00008",
        "name": "8 Boulevard du Port",
        "postcode": "80000",
        "citycode": "80021",
        "x": 648953.73,
        "y": 6977867.69,
        "city": "Amiens",
        "context": "80, Somme, Hauts-de-France",
        "type": "housenumber",
        "importance": 0.58757854,
        "street": "Boulevard du Port"
      }
    }
  ],
  "attribution": "BAN",
  "licence": "ETALAB-2.0",
  "query": "8 bd du port amiens",
  "limit": 1
}
```

Avec un filtre et un point de référence, la réponse rappelle les filtres
(`filters`) et le point (`center`), et chaque résultat a sa `distance` en
mètres :

```console
$ curl 'http://127.0.0.1:7979/search?q=rue+du+temple&lat=48.86&lon=2.36&postcode=75003&limit=2'
```

```json
{
  "type": "FeatureCollection",
  "version": "draft",
  "features": [
    {
      "type": "Feature",
      "geometry": { "type": "Point", "coordinates": [...] },
      "properties": {
        "label": "Rue du Temple 75003 Paris",
        "score": 0.92915446,
        "id": "75103_9191",
        "name": "Rue du Temple",
        "postcode": "75003",
        "citycode": "75103",
        "x": 652944.89,
        "y": 6862815.44,
        "city": "Paris",
        "district": "Paris 3e Arrondissement",
        "context": "75, Paris, Île-de-France",
        "type": "street",
        "importance": 0.53558475,
        "distance": 418
      }
    },
    {
      "type": "Feature",
      "geometry": { "type": "Point", "coordinates": [...] },
      "properties": {
        "label": "Rue Vieille du Temple 75003 Paris",
        "score": 0.8385874,
        "id": "75103_9783",
        "...": "..."
      }
    }
  ],
  "attribution": "BAN",
  "licence": "ETALAB-2.0",
  "query": "rue du temple",
  "filters": { "postcode": "75003" },
  "center": [2.36, 48.86],
  "limit": 2
}
```

Une commune :

```console
$ curl 'http://127.0.0.1:7979/search?q=paris&type=municipality&limit=1'
```

```json
"properties": {
  "label": "Paris",
  "score": 0.9525,
  "id": "75056",
  "name": "Paris",
  "postcode": "75001",
  "citycode": "75056",
  "x": 652089.7,
  "y": 6862305.26,
  "population": 2103778,
  "city": "Paris",
  "context": "75, Paris, Île-de-France",
  "type": "municipality",
  "importance": 1.0
}
```

Aucun résultat n'est pas une erreur : `features` est vide.

```console
$ curl 'http://127.0.0.1:7979/search?q=zzzzqqqq'
{"type":"FeatureCollection","version":"draft","features":[],"attribution":"BAN","licence":"ETALAB-2.0","query":"zzzzqqqq","limit":5}
```

### Adresses disparues

Un index construit avec l'historique des adresses (`banlite update
--history`, ou `build` avec `historique.csv.gz`) contient aussi les adresses
que la BAN a publiées puis retirées depuis juillet 2019, et les lieux-dits
qu'elle a retirés depuis décembre 2019. `/search` les trouve comme les
autres. Un tel résultat se reconnaît à sa propriété `last_published`, la
date de la dernière publication de la BAN où l'adresse figure ; sa position
est celle qu'elle y avait. À texte égal, une adresse actuelle passe devant.
Pour une voie disparue, `last_published` est la date de sa dernière
adresse ; pour un lieu-dit disparu (`type` `locality`), la sienne.

```console
$ curl 'http://127.0.0.1:7979/search?q=128+chemin+de+peyrolis+cahors&limit=2'
```

```json
"features": [
  {
    "type": "Feature",
    "geometry": { "type": "Point", "coordinates": [1.427449, 44.434453] },
    "properties": {
      "label": "128 Chemin de Peyrolis 46000 Cahors",
      "score": 0.89788514,
      "housenumber": "128",
      "id": "46042_2677_00128",
      "name": "128 Chemin de Peyrolis",
      "postcode": "46000",
      "citycode": "46042",
      "x": 574841.2,
      "y": 6371846.95,
      "city": "Cahors",
      "context": "46, Lot, Occitanie",
      "type": "housenumber",
      "importance": 0.50326705,
      "street": "Chemin de Peyrolis",
      "last_published": "2022-12-07"
    }
  },
  {
    "type": "Feature",
    "geometry": { "type": "Point", "coordinates": [1.427483, 44.434517] },
    "properties": {
      "label": "128 Chemin de Peyrolis-Est 46000 Cahors",
      "score": 0.88370335,
      "id": "46042_4016_00128",
      "...": "..."
    }
  }
]
```

Le numéro 128 a quitté le chemin de Peyrolis en décembre 2022 : la même
porte est aujourd'hui au 128 chemin de Peyrolis-Est, second résultat.
`history=exclude` ne garde que les adresses actuelles, comme le ferait un
index sans historique, et `history=only` que les adresses, les voies et les
lieux-dits disparus ; le paramètre est alors rappelé dans `filters` :

```console
$ curl 'http://127.0.0.1:7979/search?q=128+chemin+de+peyrolis+cahors&limit=1&history=exclude'
```

```json
"features": [
  {
    "properties": {
      "label": "128 Chemin de Peyrolis-Est 46000 Cahors",
      "score": 0.88370335,
      "...": "..."
    }
  }
],
"query": "128 chemin de peyrolis cahors",
"filters": { "history": "exclude" },
"limit": 1
```

Une voie qui a seulement changé de nom n'est pas une adresse disparue :
l'ancien nom mène à la voie actuelle, sous son nom actuel et sans
`last_published`, avec `include` comme avec `exclude` ; `only`, qui ne
garde que ce qui a disparu, ne la donne pas. Sur un index sans historique,
`include` et `exclude` reviennent au même et `only` ne trouve rien.
`/reverse` ne connaît que les adresses actuelles.

## GET /reverse

Géocodage inverse : ce qui est le plus proche d'un point, du plus proche au
plus lointain.

| Paramètre | Obligatoire | Défaut | Description |
|---|---|---|---|
| `lat`, `lon` | oui | | Point interrogé (WGS84, degrés décimaux). `lng` et `long` valent `lon`. |
| `limit` | | 1 | Nombre de résultats au plus, ramené entre 1 et 100 ; `0` vaut le défaut. |
| `type` | | `housenumber` | Type cherché : `housenumber`, `street`, `locality` ou `municipality`. Un autre type donne une liste vide. |
| `postcode` | | | Ne garde que ce code postal. |
| `citycode` | | | Ne garde que cette commune, par son code INSEE, comme pour `/search`. |

Un numéro et un lieu-dit sont trouvés par leur position. Une voie ou une
commune est trouvée par son point d'adresse le plus proche, puis donnée à
sa propre position (barycentre de ses adresses pour une voie), à laquelle
se rapportent sa `distance` et son `score`. Le score vaut 1 sur le point,
et 0,5 à 100 m.

```console
$ curl 'http://127.0.0.1:7979/reverse?lat=49.8974&lon=2.2901'
```

```json
{
  "type": "FeatureCollection",
  "version": "draft",
  "features": [
    {
      "type": "Feature",
      "geometry": { "type": "Point", "coordinates": [2.29006, 49.897396] },
      "properties": {
        "label": "6 Boulevard du Port 80000 Amiens",
        "score": 0.97182286,
        "housenumber": "6",
        "id": "80021_6590_00006",
        "name": "6 Boulevard du Port",
        "postcode": "80000",
        "citycode": "80021",
        "x": 648950.8,
        "y": 6977862.04,
        "city": "Amiens",
        "context": "80, Somme, Hauts-de-France",
        "type": "housenumber",
        "importance": 0.58757854,
        "street": "Boulevard du Port",
        "distance": 2
      }
    }
  ],
  "attribution": "BAN",
  "licence": "ETALAB-2.0",
  "limit": 1
}
```

Les deux voies les plus proches de l'Hôtel de Ville de Paris :

```console
$ curl 'http://127.0.0.1:7979/reverse?lat=48.8566&lon=2.3522&type=street&limit=2'
```

```text
Place de l'Hôtel de Ville-esplanade de la Libération 75004 Paris   distance 59    score 0.62672055
Rue de Rivoli 75004 Paris                                           distance 214   score 0.3182291
```

## Réponse de /search et /reverse

Une `FeatureCollection` GeoJSON, dont les clés suivent l'ordre d'addok :

| Clé | Présence | Contenu |
|---|---|---|
| `type` | toujours | `"FeatureCollection"` |
| `version` | toujours | `"draft"` |
| `features` | toujours | Résultats, du meilleur au moins bon ; chacun est un `Feature` de géométrie `Point` (`[longitude, latitude]`, WGS84) et porte les propriétés ci-dessous. |
| `attribution` | toujours | `"BAN"` |
| `licence` | toujours | `"ETALAB-2.0"` |
| `query` | `/search` | Le texte `q`, tel que reçu. |
| `filters` | avec un filtre | Les filtres `type`, `citycode`, `postcode` reçus, valeurs brutes, et `history` s'il a été donné à `/search`. |
| `center` | `/search` avec un point | `[lon, lat]` du point de référence (omis si l'un des deux vaut 0, comme chez addok). |
| `limit` | toujours | Le nombre de résultats demandé, après plafonnement. |

Propriétés de chaque résultat (une propriété sans valeur est omise) :

| Propriété | Types | Contenu |
|---|---|---|
| `label` | tous | Libellé complet : « 36 Rue du Temple 75004 Paris » ; le nom seul pour une commune, ou quand il est celui de la ville. |
| `score` | tous | Pertinence entre 0 et 1 : score textuel combiné à l'importance et, s'il y a un point de référence, à la proximité ; en inverse, selon la distance seule. |
| `housenumber` | numéro | Numéro et indice accolés, dans la casse de la BAN (« 6A », « 38bis »). |
| `id` | tous | Identifiant addok : clé de la voie (`75104_9191`), suivie pour un numéro du numéro sur 5 chiffres et de l'indice (`75104_9191_00036_bis`) ; identifiant du lieu-dit ; code INSEE d'une commune. |
| `banId` | tous | Identifiant BAN (UUID), si l'index a été construit avec les CSV « with-ids » (`download` ou `update` avec `--with-ids`). |
| `name` | tous | Nom de la voie, du lieu-dit ou de la commune, précédé du numéro pour un numéro. |
| `postcode` | tous | Code postal. Pour une commune, le premier de sa liste officielle, ou celui du filtre `postcode`. |
| `citycode` | tous | Code INSEE de la commune, ou de l'arrondissement municipal (`75104`). |
| `x`, `y` | tous | Coordonnées en mètres dans la projection légale du territoire : Lambert-93 en métropole, UTM ou Lambert Nouvelle-Calédonie outre-mer. |
| `population` | commune | Population (index construit avec `communes.json`). |
| `city` | tous | Commune ; « Paris » pour un arrondissement. |
| `district` | dans un arrondissement | « Paris 4e Arrondissement ». |
| `oldcitycode`, `oldcity` | dans une ancienne commune | Code INSEE et nom de l'ancienne commune (déléguée ou associée). |
| `context` | tous | Département, son nom et la région : « 75, Paris, Île-de-France ». |
| `type` | tous | `housenumber`, `street`, `locality` ou `municipality`. |
| `importance` | tous | Importance de l'entité entre 0 et 1 (celle de la voie pour un numéro). |
| `street` | numéro | Nom de la voie. |
| `distance` | avec un point | Distance au point, en mètres entiers. |
| `last_published` | adresse, voie ou lieu-dit disparu | Date (`AAAA-MM-JJ`) de la dernière publication de la BAN où elle figure. Absente d'un résultat actuel : c'est ce qui distingue une [adresse disparue](#adresses-disparues). |

## POST /search/csv

Géocode chaque ligne d'un fichier CSV et le renvoie complété des colonnes
de résultat (le meilleur résultat de chaque ligne, ou des cellules vides).
Le fichier est envoyé en `multipart/form-data`, dans le champ `data`. Les
autres paramètres se donnent indifféremment dans l'URL ou comme champs du
formulaire. Taille maximale : 50 Mio.

| Paramètre | Défaut | Description |
|---|---|---|
| `data` | (obligatoire) | Le fichier CSV, avec une ligne d'en-tête. |
| `columns` | toutes | Colonne qui compose l'adresse cherchée ; à répéter (`columns=adresse&columns=ville`). Les valeurs des colonnes sont jointes par une espace, dans l'ordre donné ; l'adresse obtenue ne doit pas dépasser 200 caractères. |
| `result_columns` | toutes | Colonne de résultat à garder ; à répéter. |
| `postcode`, `citycode`, `type` | | Nom de la colonne qui porte, pour chaque ligne, le filtre correspondant (`postcode=cp`). |
| `lat`, `lon` | | Noms des colonnes du point de référence de chaque ligne. |
| `history` | `include` | Place des [adresses disparues](#adresses-disparues), pour tout le fichier : `include`, `exclude` ou `only`. Une valeur, non un nom de colonne. Les colonnes de résultat sont celles d'addok : aucune ne dit si un résultat est une adresse disparue. |
| `delimiter` | deviné | Séparateur, un caractère. Sinon deviné comme le fait `csv.Sniffer` de Python (`,` `;` tabulation `\|`…). |
| `quote` | deviné | Caractère de citation. |
| `encoding` | `utf-8-sig` | Encodage du fichier, et de la réponse : `utf-8`, `utf-8-sig` (UTF-8 avec BOM éventuel en entrée, écrit en sortie), `latin-1` (`iso-8859-1`), `cp1252` (`windows-1252`) ou `ascii`. |
| `with_bom` | `false` | Booléen : écrit un BOM en tête d'une réponse `utf-8` (`utf-8-sig` en écrit déjà un). |

Colonnes ajoutées, après celles du fichier : `latitude`, `longitude`,
`result_label`, `result_score` (arrondi au centième), `result_type`,
`result_id`, `result_housenumber`, `result_name`, `result_street` (toujours
vide, comme chez addok), `result_postcode`, `result_city`, `result_context`,
`result_citycode`, `result_oldcitycode`, `result_oldcity`, `result_district`.
Une colonne de résultat déjà présente dans le fichier est remplie à sa
place.

La réponse a le séparateur et les guillemets du fichier, des fins de ligne
`\r\n`, l'en-tête `Content-Type: text/csv; charset=<encoding>` et le nom de
fichier `<nom envoyé sans extension>.geocoded.csv`. Les lignes sont
géocodées sans autocomplétion, sur tous les threads du serveur
(`serve --threads`), un fichier à la fois : un second envoi attend la fin
du premier.

Une ligne plus courte que l'en-tête est complétée de cellules vides. Un
fichier dont les lignes sont bien plus courtes que l'en-tête (plus de dix
millions de cellules manquantes en tout) est refusé : la réponse serait
sans commune mesure avec l'envoi.

Exemple, avec `adresses.csv` :

```csv
nom,adresse,cp,ville
Mairie,73 bd gambetta,46000,Cahors
Gare,8 bd du port,80000,Amiens
```

```console
$ curl -X POST http://127.0.0.1:7979/search/csv \
    -F data=@adresses.csv -F columns=adresse -F columns=ville -F postcode=cp
```

```http
HTTP/1.1 200 OK
content-type: text/csv; charset=utf-8-sig
content-disposition: attachment; filename="adresses.geocoded.csv"
access-control-allow-origin: *
access-control-allow-headers: X-Requested-With
```

```csv
nom,adresse,cp,ville,latitude,longitude,result_label,result_score,result_type,result_id,result_housenumber,result_name,result_street,result_postcode,result_city,result_context,result_citycode,result_oldcitycode,result_oldcity,result_district
Mairie,73 bd gambetta,46000,Cahors,44.4468,1.44097,73 Boulevard Léon-Gambetta 46000 Cahors,0.88,housenumber,46042_1925_00073,73,Boulevard Léon-Gambetta,,46000,Cahors,"46, Lot, Occitanie",46042,,,
Gare,8 bd du port,80000,Amiens,49.897447,2.2901,8 Boulevard du Port 80000 Amiens,0.94,housenumber,80021_6590_00008,8,Boulevard du Port,,80000,Amiens,"80, Somme, Hauts-de-France",80021,,,
```

En ne gardant que certaines colonnes de résultat :

```console
$ curl -X POST 'http://127.0.0.1:7979/search/csv?columns=adresse&columns=cp&columns=ville&result_columns=result_label&result_columns=result_score&result_columns=result_id' \
    -F data=@adresses.csv
nom,adresse,cp,ville,result_label,result_score,result_id
Mairie,73 bd gambetta,46000,Cahors,73 Boulevard Léon-Gambetta 46000 Cahors,0.93,46042_1925_00073
Gare,8 bd du port,80000,Amiens,8 Boulevard du Port 80000 Amiens,0.98,80021_6590_00008
```

## POST /reverse/csv

Géocodage inverse de chaque ligne d'un fichier CSV. Le point de chaque ligne
est lu dans la colonne `latitude` (ou `lat`) et la colonne `longitude` (ou
`lon`, `lng`, `long`), la première qui est remplie ; une ligne sans point
valide reste sans résultat.
Mêmes paramètres que `/search/csv`, hors `columns`, `lat`, `lon` et
`history`, qui sont ignorés. Avec un
filtre (`type=nom_de_colonne`…), une ligne dont la cellule de filtre est vide
ou absente reste sans résultat, comme chez addok.

Colonnes ajoutées : `result_latitude`, `result_longitude`, `result_label`,
`result_distance` (mètres entiers), `result_type`, `result_id`,
`result_housenumber`, puis les mêmes que pour `/search/csv` à partir de
`result_name`.

Exemple, avec `points.csv` :

```csv
nom;lat;lon
A;49.8974;2.2901
B;48.8566;2.3522
```

```console
$ curl -X POST http://127.0.0.1:7979/reverse/csv -F data=@points.csv
nom;lat;lon;result_latitude;result_longitude;result_label;result_distance;result_type;result_id;result_housenumber;result_name;result_street;result_postcode;result_city;result_context;result_citycode;result_oldcitycode;result_oldcity;result_district
A;49.8974;2.2901;49.897396;2.29006;6 Boulevard du Port 80000 Amiens;2;housenumber;80021_6590_00006;6;Boulevard du Port;;80000;Amiens;80, Somme, Hauts-de-France;80021;;;
B;48.8566;2.3522;48.856737;2.352092;8 Place de l'Hôtel de Ville-esplanade de la Libération 75004 Paris;17;housenumber;75104_4664_00008;8;Place de l'Hôtel de Ville-esplanade de la Libération;;75004;Paris;75, Paris, Île-de-France;75104;;;Paris 4e Arrondissement
```

## GET /health

Sonde de vie, pour un répartiteur de charge ou un orchestrateur : répond
`200 OK`, `text/plain`, avec le corps `ok`. Elle ne réveille pas un index
en veille (`serve --sleep-after-hours`) : une supervision n'empêche pas la
veille.

```console
$ curl http://127.0.0.1:7979/health
ok
```

`banlite health` interroge cette sonde et sort avec le code 0 si le
serveur répond : c'est le `HEALTHCHECK` de l'image Docker.

## CORS et OPTIONS

Toutes les réponses, erreurs comprises, portent les en-têtes CORS d'addok :

```http
access-control-allow-origin: *
access-control-allow-headers: X-Requested-With
```

`OPTIONS` (requête préalable des navigateurs) répond `200` avec la méthode
permise :

```console
$ curl -i -X OPTIONS http://127.0.0.1:7979/search/csv
HTTP/1.1 200 OK
allow: POST
content-type: application/json
access-control-allow-origin: *
access-control-allow-headers: X-Requested-With
content-length: 0
```

## Différences avec addok

Pour qui remplace addok, ou l'API Adresse, par BanLite :

- **Scores.** Ils ne sont pas comparables à ceux d'addok. Un seuil
  d'acceptation réglé pour addok (0,8 le plus souvent) est à recalibrer sur
  vos propres adresses.
- **Classement.** Les deux moteurs ne donnent pas toujours le même premier
  résultat : voir [BENCHMARK.md](BENCHMARK.md#qualité-des-réponses).
- **Inverse sans `type`.** Toujours un numéro. addok peut préférer la voie
  quand son centre est plus proche que tous ses numéros.
- **Inverse d'une voie ou d'une commune.** Celle du point d'adresse le plus
  proche. addok cherche dans une grille de 3 × 3 cellules d'environ 150 m,
  et ne trouve souvent aucune commune.
- **Position d'une commune.** L'export addok la tient d'une source
  extérieure à la BAN : elle diffère.
- **Code postal.** Chaque adresse a le sien, là où addok n'en a qu'un par
  voie. Une commune filtrée sur un code postal donne ce code, et non le
  premier de sa liste officielle.
- **Index de l'IGN** (`index=poi`, `parcel`). Non repris.
- **`HEAD`.** Accepté.
- **Fichiers CSV.** Un encodage inconnu est une erreur 400, et non 500. Les
  fins de ligne Windows et celles des anciens Mac sont toujours lues comme
  des fins de ligne, là où addok-csv 1.0.1 s'y trompe parfois. `with_bom`
  avec `utf-8-sig` n'écrit qu'un BOM, et non deux.
- **En plus.** Le paramètre `history` et la propriété `last_published`
  ([adresses disparues](#adresses-disparues)).

La comparaison réponse par réponse, et le détail de chaque écart, sont dans
le [rapport, section 2.5](RAPPORT.md#25-api).

## Erreurs

Une erreur a le corps JSON de falcon : `title`, et `description` s'il y en
a une, avec l'en-tête `Content-Type: application/json`.

| Statut | Cas | Corps |
|---|---|---|
| 400 | `/search` sans `q` (ou `q` vide) | `{"title":"Missing query"}` |
| 400 | `limit` qui n'est pas un entier | `{"title":"Invalid parameter","description":"The \"limit\" parameter is invalid. The value must be an integer."}` |
| 400 | `autocomplete` qui n'est pas un booléen | `{"title":"Invalid parameter","description":"The \"autocomplete\" parameter is invalid. The value of the parameter must be \"true\" or \"false\"."}` |
| 400 | `history` qui n'est ni `include`, ni `exclude`, ni `only` (`/search`, `/search/csv`) | `{"title":"Invalid parameter","description":"The \"history\" parameter is invalid. The value must be \"include\", \"exclude\" or \"only\"."}` |
| 400 | `/reverse` sans point valide (absent, illisible, ou hors bornes) | `{"title":"Invalid args"}` |
| 400 | CSV sans fichier `data` | `{"title":"Missing file","description":"Missing file"}` |
| 400 | CSV vide | `{"title":"Empty file","description":"Empty file"}` |
| 400 | `columns` absente du fichier | `{"title":"Cannot found column 'rue' in columns ['nom', 'adresse', 'cp', 'ville']","description":"…"}` (même texte) |
| 400 | Encodage inconnu, ou fichier qui n'est pas dans l'encodage annoncé | `{"title":"Unknown encoding klingon","description":"…"}` |
| 400 | Fichier que l'encodage demandé ne peut pas écrire (résultat accentué en `ascii`) | `{"title":"Wrong encoding","description":"Wrong encoding"}` |
| 400 | `with_bom` qui n'est pas un booléen | `{"title":"Invalid with_bom","description":"Invalid with_bom"}` |
| 400 | Lignes bien plus courtes que l'en-tête (plus de dix millions de cellules manquantes) | `{"title":"Too many missing cells: rows are much shorter than the header.","description":"…"}` |
| 400 | Séparateur introuvable | `{"title":"Unable to detect delimiter, please add one with \"delimiter\" parameter.","description":"…"}` |
| 404 | Chemin inconnu | `{"title":"404 Not Found"}` |
| 405 | Méthode non permise (`POST /search`…) ; l'en-tête `Allow` donne les méthodes permises | `{"title":"405 Method Not Allowed"}` |
| 413 | `q`, ou l'adresse d'une ligne CSV, de plus de 200 caractères | `{"title":"Query too long, 201 chars, limit is 200"}` |
| 413 | Fichier CSV de plus de 50 Mio | `{"title":"Request payload is too large"}` |
| 503 | Index en veille qui n'a pu être rouvert (fichier supprimé ou abîmé) | `{"title":"503 Service Unavailable"}` |
