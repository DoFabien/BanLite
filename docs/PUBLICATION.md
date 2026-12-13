# Publication

Deux choses sont publiées : les index déjà construits, chaque semaine, et
le crate, à chaque version ([Publier une version du crate](#publier-une-version-du-crate)).

Pour la France entière, l'index et l'historique des adresses disparues
sont publiés dans la
[release `data`](https://github.com/DoFabien/banlite/releases/tag/data) du
dépôt. C'est ce que télécharge `banlite update --prebuilt` (voir
[UTILISATION.md](UTILISATION.md#prendre-lindex-déjà-construit)). Cette page
décrit comment ces fichiers sont produits, pour qui maintient le dépôt ou
veut en tenir un miroir.

- [Les fichiers](#les-fichiers)
- [La publication hebdomadaire](#la-publication-hebdomadaire)
- [Publier à la main](#publier-à-la-main)
- [L'historique](#lhistorique)
- [Changement de format d'index](#changement-de-format-dindex)
- [Tenir un miroir](#tenir-un-miroir)
- [Publier une version du crate](#publier-une-version-du-crate)

## Les fichiers

| Fichier | Taille | Contenu |
|---|---:|---|
| `france-v4.bin.gz` | ≈ 260 Mo | Index de la France entière (444 Mo une fois décompressé). |
| `france-history-v4.bin.gz` | ≈ 360 Mo | Le même avec les adresses et les lieux-dits disparus (662 Mo). |
| `historique-france.tar` | ≈ 1,3 Go | Le dossier de l'historique, dernière publication de la BAN comprise (voir [HISTORIQUE.md](HISTORIQUE.md#sans-le-premier-parcours)). |
| `SHA256SUMS` | | Empreintes des fichiers publiés. |

`v4` est la version du format d'index. Les index sont compressés en gzip.
Aucun index n'est publié avec les identifiants BAN (710 Mo une fois
compressé, pour peu d'usages) ni pour des départements : `update` les
construit.

Vérifier un téléchargement fait à la main :

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

`banlite` n'en a pas besoin : il vérifie la somme de contrôle de l'archive
en la décompressant, puis que l'index se lit.

## La publication hebdomadaire

Le workflow [publish-data.yml](../.github/workflows/publish-data.yml) tourne
chaque jeudi vers 4 h UTC, le lendemain de la publication que la BAN
archive le mercredi. Il lance
[publish-data.sh](../.github/scripts/publish-data.sh), qui :

1. reprend `historique-france.tar` dans la release et le prolonge des
   publications de la BAN parues depuis ;
2. télécharge la BAN du jour et construit les deux index ;
3. envoie les fichiers dont le contenu a changé, puis `SHA256SUMS` et les
   notes de la release (date, version de la BAN).

Un fichier inchangé n'est pas renvoyé : il garde son ETag, et personne ne
le retélécharge. Les index publiés ont donc au plus une semaine de retard
sur la BAN.

Sur un dépôt public, GitHub Actions et les fichiers de release sont
gratuits. En revanche, GitHub désactive les workflows planifiés d'un dépôt
public resté 60 jours sans commit : il prévient par courriel, et le
workflow se réactive dans l'onglet Actions. Tant qu'il est arrêté, les
index publiés ne changent plus, et ceux qui les prennent gardent le leur
sans erreur.

## Publier à la main

Sans attendre le jeudi :

```bash
gh workflow run publish-data.yml
```

Ou depuis une machine, avec `gh` connecté au dépôt :

```bash
cargo build --release
WORK=/un/dossier .github/scripts/publish-data.sh
```

| Variable | Défaut | Rôle |
|---|---|---|
| `WORK` | `publish-data` | Dossier de travail, ≈ 6 Go. Gardé, il évite de retélécharger la BAN et l'historique la fois suivante. |
| `VARIANTS` | `france france-history` | Index à publier. `france-with-ids` existe aussi, avec les identifiants BAN. |
| `DRY_RUN` | `0` | `1` : prépare les fichiers dans `WORK/assets` sans rien publier. |
| `TAG` | `data` | Tag de la release. |
| `BANLITE` | `target/release/banlite` | Le programme. |

La construction avec l'historique demande 5,1 Go de mémoire en pointe.

## L'historique

La release est le seul endroit où le workflow garde l'historique d'une
semaine à l'autre. Si `historique-france.tar` en est supprimé, le workflow
ne publie plus `france-history` et le signale par un avertissement : le
premier parcours des publications archivées (≈ 138 Go, 6 heures) ne tient
pas dans une tâche d'intégration.

Pour le rétablir, constituez l'historique sur une machine
(`banlite history --dir /un/dossier/historique`), puis publiez de là avec
`WORK=/un/dossier`.

## Changement de format d'index

Quand la version du format change (`format::VERSION`), la publication
suivante crée de nouveaux fichiers (`france-v5.bin.gz`…). Ceux de l'ancien
format restent dans la release, figés : les versions de BanLite qui les
lisent continuent de les trouver, sans mise à jour. Ils se suppriment à la
main quand ils ne servent plus :

```bash
gh release delete-asset data france-v4.bin.gz
```

## Tenir un miroir

Copiez les fichiers `*.bin.gz` sous leur nom dans un dossier servi en HTTP,
et donnez ce dossier à `--prebuilt-url` (`BAN_PREBUILT_URL`). Le serveur
doit donner un `ETag` ou un `Last-Modified` : c'est à eux que `banlite`
reconnaît un index déjà en place.

Un miroir peut aussi publier d'autres index, sous le nom que cherche
`banlite` : les zones, puis `-with-ids` et `-history` s'il y a lieu, puis
la version du format (`46-2A-v4.bin.gz`, `france-with-ids-v4.bin.gz`).

## Publier une version du crate

Le crate `banlite` se publie sur [crates.io](https://crates.io/crates/banlite)
par [.github/workflows/publish-crate.yml](../.github/workflows/publish-crate.yml),
quand un tag de version est poussé :

1. mettez la version dans `Cargo.toml` (`version = "0.2.0"`), lancez
   `cargo check` pour que `Cargo.lock` la reprenne, et poussez sur `main` ;
2. attendez que la CI passe : elle prépare déjà le paquet
   (`cargo package`) et le garde comme artefact `crate` ;
3. posez le tag et poussez-le :

```bash
git tag v0.2.0
```

```bash
git push origin v0.2.0
```

Le workflow vérifie que le tag est bien la version de `Cargo.toml`, relance
les tests, compile le paquet à partir de ses seuls fichiers, puis l'envoie.
Une version publiée ne se remplace pas et ne se supprime pas : elle peut
seulement être retirée des résolutions (`cargo yank`). Le commit du tag doit
donc rester dans le dépôt.

Lancé à la main (`gh workflow run publish-crate.yml`), le workflow fait
tout sauf l'envoi : c'est l'essai à blanc.

**Droits.** Deux façons de les donner, au choix :

- un jeton d'API de crates.io (portée `publish-new` pour la première
  publication, `publish-update` ensuite), dans le secret
  `CARGO_REGISTRY_TOKEN` du dépôt. La première publication en a besoin : le
  crate n'existe pas encore ;
- ensuite, la publication de confiance : dans les réglages du crate sur
  crates.io, « Trusted Publishing », déclarez le dépôt `DoFabien/banlite`
  et le workflow `publish-crate.yml`, puis supprimez le secret. Le workflow
  obtient alors un jeton temporaire à chaque publication, sans secret à
  garder.

**Contenu du paquet.** Le code, les exemples, les tests, le README, les
licences et `docs/*.md` (`include` de `Cargo.toml`) : ni les corpus du banc
d'essai, ni les images. `cargo install banlite` installe `banlite` et
`banlite-bench`.
