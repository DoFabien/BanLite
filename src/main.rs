use anyhow::{Context, Result};
use banlite::build::{BuildStats, build};
use banlite::engine::{Engine, LiveIndex};
use banlite::geocoder::{History, Hit, Kind};
use banlite::history;
use banlite::reverse::ReverseQuery;
use banlite::search::Query;
use banlite::source::{self, Client, Event, Flavor, Manifest, Source};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use std::io::{IsTerminal, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod queries;

/// Géocodeur et géocodeur inverse de la Base Adresse Nationale (BAN),
/// compatible avec l'API d'addok.
///
/// Démarrage rapide : `update -o data/france.bin` télécharge la BAN et
/// construit l'index (avec --prebuilt : télécharge l'index déjà construit),
/// puis `serve data/france.bin` sert l'API HTTP.
/// L'aide de chaque commande : banlite COMMANDE --help. L'API HTTP est
/// décrite dans docs/API.md.
#[derive(Parser)]
#[command(
    name = "banlite",
    version,
    after_help = "Exemples :
  banlite update -o data/france.bin
  banlite serve data/france.bin --addr 0.0.0.0:7979
  banlite search data/france.bin \"8 bd du port amiens\"
  banlite reverse data/france.bin --lat 49.8974 --lon 2.2901"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Affiche l'aide.
    #[arg(short, long, global = true, action = clap::ArgAction::HelpLong, display_order = 1000)]
    help: Option<bool>,
    /// Affiche la version.
    #[arg(short = 'V', long, action = clap::ArgAction::Version, display_order = 1001)]
    version: Option<bool>,
}

/// Gabarit d'aide, en français.
const HELP_TEMPLATE: &str = "{before-help}{about-with-newline}\nUtilisation : {usage}\n\n{all-args}{after-help}\n";

/// La CLI, avec l'habillage de l'aide en français (titres, options d'aide et
/// de version) pour chaque commande.
fn command() -> clap::Command {
    let fr = |c: clap::Command| c.help_template(HELP_TEMPLATE).subcommand_help_heading("Commandes").subcommand_value_name("COMMANDE");
    fr(Cli::command()).disable_help_flag(true).disable_version_flag(true).disable_help_subcommand(true).mut_subcommands(fr)
}

/// Code de sortie de `check` quand une mise à jour est publiée.
const UPDATE_AVAILABLE: i32 = 3;

/// Types de résultat, pour --type.
const KINDS: [&str; 4] = ["housenumber", "street", "locality", "municipality"];
const HISTORIES: [&str; 3] = ["include", "exclude", "only"];

/// Où trouver les données et où les ranger.
#[derive(Args)]
#[command(next_help_heading = "Source des données")]
struct SourceArgs {
    /// Dossier des fichiers téléchargés, avec leur manifest.json (version de
    /// chaque fichier).
    #[arg(long, value_name = "DOSSIER", env = "BAN_DATA_DIR", default_value = "data/ban")]
    dir: PathBuf,
    /// Dossier de publication de la BAN, qui contient csv/ et csv-with-ids/
    /// (un miroir, par exemple).
    #[arg(long, value_name = "URL", env = "BAN_BASE_URL", default_value = source::DEFAULT_BASE_URL)]
    base_url: String,
    /// Prend les CSV avec les identifiants BAN (csv-with-ids/ au lieu de
    /// csv/), pour la propriété banId.
    ///
    /// Fichiers deux fois plus gros (France entière : ≈ 1,9 Go au lieu de
    /// ≈ 1 Go), index de 902 Mo au lieu de 444, construction en 50 s et
    /// 4,2 Go de mémoire en pointe au lieu de 33 s et 3,3 Go. Variable :
    /// BAN_WITH_IDS=1.
    #[arg(long, env = "BAN_WITH_IDS", value_parser = boolean)]
    with_ids: bool,
    /// France entière (france) ou départements (46, 2A, 971…), séparés par
    /// des virgules.
    ///
    /// Chaque zone a son fichier d'adresses et son fichier de lieux-dits.
    #[arg(long, value_name = "ZONES", env = "BAN_AREAS", value_delimiter = ',', default_value = "france")]
    area: Vec<String>,
    /// Sans les lieux-dits. Variable : BAN_NO_LIEUX_DITS=1.
    #[arg(long, env = "BAN_NO_LIEUX_DITS", value_parser = boolean)]
    no_lieux_dits: bool,
    /// URL complètes des fichiers de la BAN, séparées par des virgules, à la
    /// place de --base-url et --area.
    #[arg(long = "url", value_name = "URLS", env = "BAN_URLS", value_delimiter = ',')]
    urls: Vec<String>,
    /// Adresse du communes.json du découpage administratif (population et
    /// codes postaux des communes).
    ///
    /// Par défaut, celui d'Etalab sur unpkg.com, mais seulement avec la BAN
    /// d'adresse.data.gouv.fr : avec --base-url ou --url, il faut le donner
    /// ici. Un communes.json donné par --url ou --add-url en tient lieu.
    #[arg(long, value_name = "URL", env = "BAN_COMMUNES_URL")]
    communes_url: Option<String>,
    /// Sans le découpage administratif : ni population ni code postal
    /// officiel des communes. Variable : BAN_NO_COMMUNES=1.
    #[arg(long, env = "BAN_NO_COMMUNES", value_parser = boolean)]
    no_communes: bool,
    /// Fichiers supplémentaires (URL complètes, séparées par des virgules).
    #[arg(long = "add-url", value_name = "URLS", env = "BAN_ADD_URLS", value_delimiter = ',')]
    add_urls: Vec<String>,
    /// Tient aussi l'historique des adresses disparues (et des lieux-dits,
    /// sauf --no-lieux-dits), et l'indexe : le géocodage direct trouve les
    /// adresses et les lieux-dits que la BAN ne publie plus.
    ///
    /// Comme history, pour les zones de --area, à chaque mise à jour. La
    /// première fois, toutes les publications archivées depuis 2019 sont
    /// téléchargées une à une : pour la France entière, ≈ 138 Go et
    /// 6 heures (ensuite, les seules nouvelles publications).
    /// Variable : BAN_HISTORY=1.
    #[arg(long, env = "BAN_HISTORY", value_parser = boolean)]
    history: bool,
    /// Dossier de l'historique (avec --history), propre à une source et à
    /// des zones.
    #[arg(long, value_name = "DOSSIER", env = "BAN_HISTORY_DIR", default_value = "data/historique")]
    history_dir: PathBuf,
    /// Dossier des publications archivées de la BAN (avec --history).
    #[arg(long, value_name = "URL", env = "BAN_ARCHIVE_URL", default_value = history::DEFAULT_ARCHIVE_URL)]
    archive_url: String,
    /// Prend un index déjà construit, publié chaque semaine avec banlite, au
    /// lieu de télécharger la BAN et de construire l'index.
    ///
    /// France entière : ≈ 260 Mo à télécharger au lieu de ≈ 1 Go, et aucune
    /// construction (ni ses 3,3 Go de mémoire). Avec --history, l'index qui
    /// a les adresses disparues, sans parcourir les publications archivées.
    /// Aucun index n'est publié avec les identifiants BAN (--with-ids), ni
    /// pour des départements (--area). Un index est publié pour un format
    /// d'index : après un changement de format, c'est un autre fichier.
    /// Variable : BAN_PREBUILT=1.
    #[arg(long, env = "BAN_PREBUILT", value_parser = boolean)]
    prebuilt: bool,
    /// Dossier des index déjà construits (avec --prebuilt) : un miroir, par
    /// exemple.
    #[arg(long, value_name = "URL", env = "BAN_PREBUILT_URL", default_value = source::DEFAULT_PREBUILT_URL)]
    prebuilt_url: String,
}

impl SourceArgs {
    fn source(&self) -> Result<Source> {
        let flavor = if self.with_ids { Flavor::WithIds } else { Flavor::Csv };
        if self.prebuilt {
            if !self.urls.is_empty() || !self.add_urls.is_empty() || self.communes_url.is_some() || self.no_lieux_dits || self.no_communes {
                anyhow::bail!(
                    "--prebuilt prend l'index tel qu'il est publié : il ne va pas avec --url, --add-url, --communes-url, --no-lieux-dits ni --no-communes"
                );
            }
            return Source::prebuilt(&self.prebuilt_url, flavor, &self.area, self.history);
        }
        let source = if self.urls.is_empty() { Source::ban(&self.base_url, flavor, &self.area, !self.no_lieux_dits)? } else { Source::from_urls(&self.urls)? };
        let mut source = source.with_urls(&self.add_urls)?;
        if self.history {
            if !self.urls.is_empty() {
                anyhow::bail!("--history suit les zones de --area : il ne va pas avec --url");
            }
            source = source.with_history(&self.archive_url, &self.area, !self.no_lieux_dits, &self.history_dir);
        }
        if self.no_communes {
            return Ok(source);
        }
        match &self.communes_url {
            Some(url) => source.with_urls(std::slice::from_ref(url)),
            // Un miroir ou des fichiers donnés un à un ne dépendent pas
            // d'unpkg.com ; un communes.json déjà donné par --url ou
            // --add-url tient lieu de celui-ci.
            None if self.urls.is_empty() && self.base_url.trim_end_matches('/') == source::DEFAULT_BASE_URL => {
                source.with_default_url(source::DEFAULT_COMMUNES_URL)
            }
            None => Ok(source),
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Télécharge les fichiers de la BAN et communes.json.
    ///
    /// Par défaut : adresses et lieux-dits de la France entière, sans les
    /// identifiants BAN (≈ 1 Go ; --with-ids pour les avoir), et le
    /// communes.json du découpage administratif. Seuls les fichiers absents ou changés sont téléchargés
    /// (versions comparées par requêtes HEAD : ETag, date, taille), et un
    /// téléchargement interrompu reprend où il s'était arrêté (coupures et
    /// erreurs 429/5xx retentées jusqu'à 5 fois). Affiche le
    /// chemin de chaque fichier présent.
    #[command(after_help = "Exemples :
  banlite download
  banlite download --area 46,2A --dir /srv/ban
  banlite download --with-ids --no-lieux-dits")]
    Download {
        /// Télécharge même les fichiers déjà à jour.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Indique si une nouvelle version de la BAN est publiée, sans rien
    /// télécharger.
    ///
    /// Compare les versions publiées (requêtes HEAD) à celles du dossier de
    /// téléchargement ou, avec --index, à celles des fichiers dont l'index est
    /// issu, et affiche l'état de chaque fichier. Code de sortie : 0 à jour,
    /// 3 mise à jour disponible, 1 erreur. Avec --history, signale aussi
    /// une publication archivée plus récente que l'historique ; avec
    /// --index, un fichier dont l'index est issu et qui n'est plus demandé
    /// (update le reconstruirait). Avec --prebuilt, c'est l'index
    /// déjà construit qui est comparé : à celui de --index, dont l'archive
    /// ne reste pas dans le dossier de téléchargement.
    #[command(after_help = "Exemples :
  banlite check --index data/france.bin
  banlite check --index data/france.bin || banlite update -o data/france.bin")]
    Check {
        /// Compare aux fichiers dont est issu cet index (construit par
        /// update) plutôt qu'aux fichiers téléchargés.
        #[arg(long, value_name = "INDEX", env = "BAN_INDEX")]
        index: Option<PathBuf>,
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Télécharge ce qui a changé et reconstruit l'index si nécessaire.
    ///
    /// Comme download suivi de build, mais l'index n'est reconstruit que s'il
    /// n'est pas issu exactement des fichiers présents, ou si ce programme ne
    /// sait pas le lire (format d'une autre version). Les versions des
    /// fichiers dont il est issu sont gardées à côté de lui, dans
    /// INDEX.source.json. L'index est remplacé d'un coup : un serveur qui l'a
    /// ouvert continue de servir l'ancien jusqu'à son redémarrage.
    /// Construction de la France entière : 33 s et 3,3 Go de mémoire en
    /// pointe (50 s et 4,2 Go avec --with-ids).
    ///
    /// Avec --prebuilt, l'index déjà construit est téléchargé et mis en
    /// place, s'il n'est pas déjà là dans sa dernière version : ni CSV, ni
    /// construction.
    #[command(after_help = "Exemples :
  banlite update -o data/france.bin
  banlite update -o data/france.bin --prebuilt
  BAN_AREAS=46 banlite update -o data/lot.bin
  banlite update -o /srv/ban/france.bin && systemctl restart banlite")]
    Update {
        /// Fichier d'index à créer ou à mettre à jour.
        #[arg(short, long, value_name = "INDEX", env = "BAN_INDEX")]
        output: PathBuf,
        /// Retélécharge tout et reconstruit l'index.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Constitue l'historique des adresses et des lieux-dits disparus de
    /// la BAN.
    ///
    /// Parcourt dans l'ordre les publications archivées de la BAN (une par
    /// mois depuis juillet 2019, une par semaine depuis 2024) et tient à
    /// jour DOSSIER/historique.csv.gz : les adresses d'une publication
    /// absentes de la suivante, avec les dates de leur première et de leur
    /// dernière publication. Une adresse qui revient en est retirée. Une
    /// adresse est reconnue à sa commune, au nom de sa voie, à son numéro et
    /// à son indice. Un appel suivant reprend après la dernière publication
    /// traitée ; une publication identique à la précédente n'est pas
    /// téléchargée, et une publication défectueuse (illisible, ou moins de
    /// la moitié des adresses de la précédente) est écartée. Depuis 2019,
    /// France entière : 178 publications et ≈ 138 Go à télécharger en
    /// 6 heures, 2 Go de disque occupés à la fois.
    ///
    /// Les lieux-dits, que la BAN retire quand une commune publie ses
    /// propres adresses, ont le même historique à part, dans
    /// DOSSIER/lieux-dits/historique.csv.gz (publiés depuis décembre 2019).
    #[command(after_help = "Exemples :
  banlite history --area 46 --dir data/historique-46
  banlite history --since 2024-01-01
  banlite history --until 2019-12-31    # un premier essai, à poursuivre ensuite")]
    History {
        /// Dossier de l'historique : historique.csv.gz, son état, et la
        /// dernière publication traitée. Propre à une source et à des zones.
        #[arg(long, value_name = "DOSSIER", env = "BAN_HISTORY_DIR", default_value = "data/historique")]
        dir: PathBuf,
        /// Dossier des publications archivées, un sous-dossier AAAA-MM-JJ
        /// par publication (un miroir, par exemple).
        #[arg(long, value_name = "URL", env = "BAN_ARCHIVE_URL", default_value = history::DEFAULT_ARCHIVE_URL)]
        archive_url: String,
        /// France entière (france) ou départements (46, 2A, 971…), séparés
        /// par des virgules.
        #[arg(long, value_name = "ZONES", env = "BAN_AREAS", value_delimiter = ',', default_value = "france")]
        area: Vec<String>,
        /// Première publication à prendre (par défaut la plus ancienne).
        /// Sans effet sur un historique déjà commencé.
        #[arg(long, value_name = "AAAA-MM-JJ", value_parser = date)]
        since: Option<String>,
        /// Dernière publication à prendre (par défaut la plus récente).
        #[arg(long, value_name = "AAAA-MM-JJ", value_parser = date)]
        until: Option<String>,
        /// Sans l'historique des lieux-dits (DOSSIER/lieux-dits), que la
        /// BAN retire quand une commune publie ses propres adresses.
        /// Variable : BAN_NO_LIEUX_DITS=1.
        #[arg(long, env = "BAN_NO_LIEUX_DITS", value_parser = boolean)]
        no_lieux_dits: bool,
    },
    /// Construit l'index à partir de fichiers locaux.
    ///
    /// Les fichiers sont reconnus à leur en-tête : CSV d'adresses de la BAN
    /// (adresses-*.csv[.gz]), de lieux-dits (lieux-dits-*.csv[.gz]), avec ou
    /// sans identifiants BAN, historiques des adresses et des lieux-dits
    /// disparus (historique.csv.gz et lieux-dits/historique.csv.gz, voir
    /// history) et, par son extension .json, le communes.json du découpage
    /// administratif (population, codes postaux).
    /// Seules les adresses sont indispensables. L'index existant est remplacé
    /// d'un coup.
    ///
    /// Avec un historique, le géocodage direct trouve aussi les adresses et
    /// les lieux-dits que la BAN ne publie plus, signalés par la propriété
    /// last_published, et les voies sous leur ancien nom ; le géocodage
    /// inverse ne change pas.
    #[command(after_help = "Exemple :
  banlite build -o data/france.bin data/ban/adresses-france.csv.gz \\
      data/ban/lieux-dits-beta-france.csv.gz data/ban/communes.json")]
    Build {
        /// Fichier d'index à écrire.
        #[arg(short, long, value_name = "INDEX")]
        output: PathBuf,
        /// Fichiers d'entrée : CSV d'adresses, de lieux-dits, communes.json.
        #[arg(required = true, value_name = "FICHIERS")]
        inputs: Vec<PathBuf>,
    },
    /// Géocode une adresse (recherche directe) et affiche les résultats.
    ///
    /// Un résultat JSON par ligne : les propriétés de l'API (label, score,
    /// id, type…), puis lon et lat. Les durées d'ouverture de l'index et de
    /// recherche s'affichent sur la sortie d'erreur.
    #[command(after_help = "Exemples :
  banlite search data/france.bin \"8 bd du port amiens\"
  banlite search data/france.bin \"rue du temple\" --lat 44.44 --lon 1.44 -l 1
  banlite search data/france.bin \"paris\" --type municipality
  banlite search data/france.bin \"36 rue du te\" --autocomplete --citycode 75056")]
    Search {
        /// Fichier d'index (construit par build ou update).
        index: PathBuf,
        /// Adresse à chercher, en texte libre.
        #[arg(value_name = "ADRESSE")]
        query: String,
        /// Nombre de résultats au plus.
        #[arg(short, long, value_name = "N", default_value_t = 5)]
        limit: usize,
        /// Latitude du point de référence (WGS84) : à score voisin, les
        /// résultats proches passent devant. Va avec --lon.
        #[arg(long, requires = "lon", allow_hyphen_values = true, value_parser = latitude)]
        lat: Option<f64>,
        /// Longitude du point de référence (WGS84). Va avec --lat.
        #[arg(long, requires = "lat", allow_hyphen_values = true, value_parser = longitude)]
        lon: Option<f64>,
        /// Ne garde que ce type de résultat.
        #[arg(long = "type", value_name = "TYPE", value_parser = KINDS)]
        kind: Option<String>,
        /// Ne garde que les résultats de ce code postal.
        #[arg(long, value_name = "CODE")]
        postcode: Option<String>,
        /// Ne garde que les résultats de cette commune, par son code INSEE :
        /// aussi celui d'une ancienne commune, ou de Paris, Lyon ou Marseille
        /// entière (75056, 69123, 13055).
        #[arg(long, value_name = "CODE_INSEE")]
        citycode: Option<String>,
        /// Adresses que la BAN ne publie plus, si l'index a été construit
        /// avec un historique : avec les actuelles (include), sans elles
        /// (exclude) ou elles seules (only).
        #[arg(long, value_name = "CHOIX", value_parser = HISTORIES, default_value = "include")]
        history: String,
        /// Complète le dernier mot comme un préfixe (saisie en cours).
        #[arg(long)]
        autocomplete: bool,
        /// Répète la recherche N fois et affiche sa durée moyenne à chaud.
        #[arg(long, value_name = "N", default_value_t = 1)]
        repeat: u32,
    },
    /// Géocodage inverse : ce qui est le plus proche d'un point.
    ///
    /// Un résultat JSON par ligne, comme search, avec la distance en mètres.
    /// Par défaut, les numéros les plus proches. Une voie ou une commune est
    /// trouvée par son point d'adresse le plus proche, puis donnée à sa propre
    /// position, distance comprise ; un lieu-dit, par sa position.
    #[command(after_help = "Exemples :
  banlite reverse data/france.bin --lat 49.8974 --lon 2.2901
  banlite reverse data/france.bin --lat 48.8566 --lon 2.3522 --type street -l 3
  banlite reverse data/france.bin --lat 48.8566 --lon 2.3522 --type municipality \\
      --citycode 75056")]
    Reverse {
        /// Fichier d'index (construit par build ou update).
        index: PathBuf,
        /// Latitude du point (WGS84).
        #[arg(long, allow_hyphen_values = true, value_parser = latitude)]
        lat: f64,
        /// Longitude du point (WGS84).
        #[arg(long, allow_hyphen_values = true, value_parser = longitude)]
        lon: f64,
        /// Nombre de résultats au plus.
        #[arg(short, long, value_name = "N", default_value_t = 1)]
        limit: usize,
        /// Type de résultat (housenumber par défaut).
        #[arg(long = "type", value_name = "TYPE", value_parser = KINDS)]
        kind: Option<String>,
        /// Ne garde que les résultats de ce code postal.
        #[arg(long, value_name = "CODE")]
        postcode: Option<String>,
        /// Ne garde que les résultats de cette commune, par son code INSEE
        /// (comme pour search).
        #[arg(long, value_name = "CODE_INSEE")]
        citycode: Option<String>,
    },
    /// Sert l'API HTTP compatible addok.
    ///
    /// Points d'entrée : /search, /reverse, /search/csv, /reverse/csv et
    /// /health, décrits dans docs/API.md. L'index est projeté en mémoire
    /// (mmap) : ≈ 60 Mo propres au processus, plus les pages lues de l'index,
    /// en cache disque partagé. Le serveur s'arrête proprement sur SIGINT ou
    /// SIGTERM.
    ///
    /// Avec --sleep-after-hours, l'index est libéré après une période sans
    /// requête, et rouvert à la requête suivante. Avec --update-every-days,
    /// le serveur met à jour lui-même les données et l'index (comme update,
    /// avec les options de la source des données) et bascule sur le nouvel
    /// index sans interrompre le service. Avec --prebuilt, il télécharge le
    /// nouvel index déjà construit au lieu de le construire.
    #[command(after_help = "Exemples :
  banlite serve data/france.bin
  banlite serve data/france.bin --addr 0.0.0.0:8080 --threads 4
  banlite serve data/france.bin --sleep-after-hours 3 --update-every-days 7
  curl 'http://127.0.0.1:7979/search?q=8+bd+du+port+amiens&limit=1'")]
    Serve {
        /// Fichier d'index (construit par build ou update).
        #[arg(env = "BAN_INDEX")]
        index: PathBuf,
        /// Adresse et port d'écoute.
        #[arg(long, value_name = "ADRESSE:PORT", env = "BAN_ADDR", default_value = "127.0.0.1:7979")]
        addr: SocketAddr,
        /// Threads de traitement, au moins 1 (par défaut : un par cœur).
        #[arg(long, value_name = "N", env = "BAN_THREADS")]
        threads: Option<NonZeroUsize>,
        /// Met l'index en veille après ce nombre d'heures sans requête (0 :
        /// jamais).
        ///
        /// En veille, l'index n'occupe plus de mémoire : sa projection est
        /// défaite, ses pages quittent le cache disque et la mémoire libre est
        /// rendue au système. Le port reste ouvert, et la requête suivante
        /// rouvre l'index en le relisant d'un trait (France entière sur SSD :
        /// ≈ 0,1 s pour cette requête, puis ≈ 1 ms). /health ne réveille pas
        /// l'index. Décimales admises (0.5 : 30 minutes).
        #[arg(long, value_name = "HEURES", env = "BAN_SLEEP_AFTER_HOURS", default_value_t = 0.0, value_parser = non_negative)]
        sleep_after_hours: f64,
        /// Cherche une nouvelle version de la BAN tous les N jours (0 :
        /// jamais).
        ///
        /// Comme update : télécharge les fichiers changés dans --dir,
        /// reconstruit l'index s'il y a du nouveau, puis le sert à la place de
        /// l'ancien, sans interrompre les requêtes. La construction se fait
        /// dans le serveur : pour la France entière, 34 s et 3,7 Go de
        /// mémoire en pointe (50 s et 4,9 Go avec --with-ids), rendus
        /// ensuite. Première vérification N jours
        /// après le démarrage ; après un échec, nouvel essai une heure plus
        /// tard. Décimales admises (0.5 : 12 heures).
        #[arg(long, value_name = "JOURS", env = "BAN_UPDATE_EVERY_DAYS", default_value_t = 0.0, value_parser = non_negative)]
        update_every_days: f64,
        #[command(flatten)]
        source: SourceArgs,
    },
    /// Vérifie qu'un serveur répond (sonde de vie).
    ///
    /// Interroge /health à l'adresse donnée et affiche « ok ». Code de
    /// sortie : 0 si le serveur répond, 1 sinon. C'est le HEALTHCHECK de
    /// l'image Docker ; la sonde ne réveille pas un index en veille.
    #[command(after_help = "Exemples :
  banlite health
  banlite health --addr 127.0.0.1:8080")]
    Health {
        /// Adresse et port du serveur, comme pour serve (0.0.0.0 : la boucle
        /// locale).
        #[arg(long, value_name = "ADRESSE:PORT", env = "BAN_ADDR", default_value = "127.0.0.1:7979")]
        addr: SocketAddr,
    },
    /// Génère les jeux de requêtes d'évaluation du banc d'essai.
    ///
    /// Tire des adresses des CSV de la BAN et en décline chacune en une
    /// requête par jeu (adresse complète, sans code postal, avec faute de
    /// frappe, inverse…), avec la réponse attendue. Le fichier TSV produit
    /// sert au banc d'essai (banlite-bench quality) pour évaluer de la
    /// même façon ce moteur et addok.
    #[command(after_help = "Exemple :
  banlite gen-queries -o bench/queries/france.tsv --step 5000 data/ban/adresses-france.csv.gz")]
    GenQueries {
        /// Fichier TSV à écrire.
        #[arg(short, long, value_name = "FICHIER")]
        output: PathBuf,
        /// Tire une adresse sur N.
        #[arg(long, value_name = "N", default_value_t = 2000)]
        step: usize,
        /// Graine du tirage : même graine, mêmes requêtes.
        #[arg(long, value_name = "GRAINE", default_value_t = 42)]
        seed: u64,
        /// CSV d'adresses de la BAN.
        #[arg(required = true, value_name = "FICHIERS")]
        inputs: Vec<PathBuf>,
    },
}

fn parse_kind(kind: Option<&str>) -> Result<Option<Kind>> {
    kind.map(|k| Kind::parse(k).with_context(|| format!("type inconnu : {k}"))).transpose()
}

fn open(path: &Path) -> Result<(Engine, Duration)> {
    let t = Instant::now();
    let engine = Engine::open(path)?;
    Ok((engine, t.elapsed()))
}

/// Booléen d'une variable d'environnement : 1, true, yes, on ou oui ; 0,
/// false, no, off, non, ou rien. Toute autre valeur est refusée : une faute
/// de frappe n'active pas une option.
fn boolean(s: &str) -> Result<bool, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "oui" => Ok(true),
        "0" | "false" | "no" | "off" | "non" | "" => Ok(false),
        _ => Err("booléen attendu : 1, true, yes ou on ; 0, false, no ou off".into()),
    }
}

/// Nombre décimal positif ou nul (heures, jours).
fn non_negative(s: &str) -> Result<f64, String> {
    match s.trim().replace(',', ".").parse::<f64>() {
        Ok(v) if (0.0..1e6).contains(&v) => Ok(v),
        _ => Err("nombre positif attendu, décimales admises (0.5)".into()),
    }
}

/// Date de publication de la BAN.
fn date(s: &str) -> Result<String, String> {
    if history::is_date(s) { Ok(s.to_string()) } else { Err("date AAAA-MM-JJ attendue".to_string()) }
}

/// Latitude en degrés, de -90 à 90.
fn latitude(s: &str) -> Result<f64, String> {
    coordinate(s, 90.0)
}

/// Longitude en degrés, de -180 à 180.
fn longitude(s: &str) -> Result<f64, String> {
    coordinate(s, 180.0)
}

fn coordinate(s: &str, max: f64) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if v.abs() <= max => Ok(v),
        _ => Err(format!("nombre de -{max} à {max} attendu (degrés décimaux)")),
    }
}

/// Sonde de vie : `GET /health` doit répondre 200 en moins de 3 secondes.
fn health(mut addr: SocketAddr) -> Result<()> {
    // Un serveur à l'écoute sur toutes les interfaces se joint par la boucle
    // locale.
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() { Ipv4Addr::LOCALHOST.into() } else { Ipv6Addr::LOCALHOST.into() });
    }
    let timeout = Duration::from_secs(3);
    let mut conn = TcpStream::connect_timeout(&addr, timeout).with_context(|| format!("connexion à {addr}"))?;
    conn.set_read_timeout(Some(timeout))?;
    conn.set_write_timeout(Some(timeout))?;
    conn.write_all(b"GET /health HTTP/1.0\r\n\r\n").with_context(|| format!("requête à {addr}"))?;
    // « HTTP/1.x 200 » : 12 octets.
    let mut status = [0u8; 12];
    conn.read_exact(&mut status).with_context(|| format!("réponse de {addr}"))?;
    if !status.ends_with(b" 200") {
        anyhow::bail!("{addr} : réponse inattendue ({})", String::from_utf8_lossy(&status));
    }
    Ok(())
}

/// Durée d'un nombre d'unités (heures, jours) ; None pour 0 (désactivé).
fn duration(units: f64, unit_secs: f64) -> Option<Duration> {
    (units > 0.0).then(|| Duration::from_secs_f64(units * unit_secs).max(Duration::from_secs(1)))
}

fn print_build(s: &BuildStats, output: &Path, took: Duration) {
    if s.skipped > 0 {
        eprintln!("{} lignes ignorées (coordonnées, numéro, code postal ou nom de voie invalides)", s.skipped);
    }
    println!(
        "{} adresses, {} voies, {} lieux-dits, {} communes, {} termes → {} ({:.1} Mo) en {took:.1?}",
        s.addresses,
        s.streets,
        s.localities,
        s.municipalities,
        s.terms,
        output.display(),
        s.bytes as f64 / 1e6,
    );
    if s.historical + s.historical_localities + s.former_names + s.historical_skipped > 0 {
        println!(
            "historique : {} adresses et {} lieux-dits disparus, {} anciens noms donnés à des voies actuelles, {} lignes écartées (brèves, commune inconnue ou illisibles)",
            s.historical, s.historical_localities, s.former_names, s.historical_skipped
        );
    }
}

/// « adresses » ou « lieux-dits », selon ce que suit un parcours.
fn history_noun(kind: history::Kind) -> &'static str {
    match kind {
        history::Kind::Addresses => "adresses",
        history::Kind::Places => "lieux-dits",
    }
}

fn mb(n: u64) -> String {
    format!("{:.1} Mo", n as f64 / 1e6)
}

/// Affiche l'avancement d'un téléchargement sur la sortie d'erreur : sur une
/// seule ligne réécrite dans un terminal, tous les 10 % dans un journal.
fn progress() -> impl FnMut(Event) {
    let tty = std::io::stderr().is_terminal();
    let mut last_step = 0;
    move |e| match e {
        Event::Unavailable { name } => eprintln!("{name} : absent de la source, ignoré"),
        Event::UpToDate { name } => eprintln!("{name} : déjà à jour"),
        Event::Removed { name } => eprintln!("{name} : retiré de la source, supprimé"),
        Event::History(e) => match e {
            history::Event::Publications { kind, available, pending } => {
                eprintln!("historique des {} : {available} publications archivées, {pending} à traiter", history_noun(*kind))
            }
            history::Event::Missing { kind, date } => eprintln!("{date} : pas de fichier des {}, ignorée", history_noun(*kind)),
            history::Event::Unchanged { date } => eprintln!("{date} : identique à la précédente"),
            history::Event::Faulty { date, reason } => eprintln!("{date} : publication défectueuse, écartée ({reason})"),
            history::Event::Folded { kind: history::Kind::Addresses, date, step } => eprintln!(
                "{date} : {} adresses, {} disparues, {} revenues, {} dans l'historique ({:.1?})",
                step.addresses, step.gone, step.back, step.total, step.elapsed
            ),
            history::Event::Folded { kind: history::Kind::Places, date, step } => eprintln!(
                "{date} : {} lieux-dits, {} disparus, {} revenus, {} dans l'historique ({:.1?})",
                step.addresses, step.gone, step.back, step.total, step.elapsed
            ),
            // Ses téléchargements arrivent comme ceux des autres fichiers.
            history::Event::Download { .. } => {}
        },
        Event::Start { name, total, resumed_from } => {
            last_step = 0;
            let size = total.map(|t| format!(" ({})", mb(t))).unwrap_or_default();
            if resumed_from > 0 {
                eprintln!("{name}{size} : reprise à {}", mb(resumed_from));
            } else {
                eprintln!("{name}{size} : téléchargement");
            }
        }
        Event::Progress { name, done, total } => {
            let pct = total.filter(|&t| t > 0).map(|t| done * 100 / t);
            if tty {
                let pct = pct.map(|p| format!(" {p:>3} %")).unwrap_or_default();
                eprint!("\r  {name}{pct} {}\x1b[K", mb(done));
            } else if let Some(p) = pct
                && p / 10 > last_step
            {
                last_step = p / 10;
                eprintln!("  {name} {p} %");
            }
        }
        Event::Retry { name, error } => eprintln!("\n{name} : {error:#}, nouvelle tentative"),
        Event::Done { name } => {
            if tty {
                eprintln!();
            }
            eprintln!("{name} : téléchargé");
        }
    }
}

/// Résultat affiché par `search` et `reverse` : ses propriétés, puis sa
/// position (la géométrie GeoJSON de l'API, absente des propriétés).
#[derive(serde::Serialize)]
struct Printed<'a> {
    #[serde(flatten)]
    hit: &'a Hit,
    lon: f64,
    lat: f64,
}

/// Un résultat JSON par ligne.
fn print_hits(hits: &[Hit]) -> Result<()> {
    for hit in hits {
        println!("{}", serde_json::to_string(&Printed { hit, lon: hit.lon, lat: hit.lat })?);
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::from_arg_matches(&command().get_matches()).unwrap_or_else(|e| e.exit());
    match cli.cmd {
        Cmd::Build { output, inputs } => {
            let t = Instant::now();
            let s = build(&inputs, &output)?;
            print_build(&s, &output, t.elapsed());
        }
        Cmd::Download { source, force } => {
            let src = source.source()?;
            if src.history.is_some() {
                eprintln!("--history : download ne prend pas les publications archivées ; l'historique se constitue avec history ou update");
            }
            let files = Client::new().download(&src, &source.dir, force, &mut progress())?;
            for f in &files {
                println!("{}", f.path.display());
            }
        }
        Cmd::History { dir, archive_url, area, since, until, no_lieux_dits } => {
            let request =
                history::Request { archive_url: &archive_url, areas: &area, since: since.as_deref(), until: until.as_deref(), lieux_dits: !no_lieux_dits };
            let mut show = progress();
            let summary = history::update(&Client::new(), &request, &dir, &mut |e| match e {
                history::Event::Download { event, .. } => show(event),
                e => show(Event::History(&e)),
            })?;
            match summary.publications.as_slice() {
                [] => eprintln!("aucune publication à traiter"),
                [first, .., last] => {
                    eprintln!("historique du {first} au {last} : {} adresses disparues, {} adresses courantes", summary.gone, summary.addresses)
                }
                [only] => eprintln!("historique commencé au {only} : {} adresses courantes", summary.addresses),
            }
            println!("{}", summary.path.display());
            if let Some(places) = summary.places.filter(|p| p.path.exists()) {
                if let [first, .., last] = places.publications.as_slice() {
                    eprintln!("lieux-dits du {first} au {last} : {} disparus, {} courants", places.gone, places.addresses);
                }
                println!("{}", places.path.display());
            }
        }
        Cmd::Check { source, index } => {
            let reference = match &index {
                Some(index) => Manifest::load(&source::index_manifest_path(index))?,
                None => Manifest::load(&source.dir.join(source::MANIFEST))?,
            };
            let client = Client::new();
            let src = source.source()?;
            let checks = client.check(&src, &reference)?;
            let mut changed = checks.iter().any(|c| c.changed());
            for c in &checks {
                let state = match (&c.remote, &c.local, c.changed()) {
                    (None, _, false) => "absent de la source".to_string(),
                    (None, _, true) => "retiré de la source".to_string(),
                    (Some(_), None, _) => "absent localement".to_string(),
                    (Some(r), Some(_), true) => {
                        format!("nouvelle version{}", r.last_modified.as_deref().map(|d| format!(" du {d}")).unwrap_or_default())
                    }
                    (Some(_), Some(_), false) => "à jour".to_string(),
                };
                println!("{} : {state}", c.file.name);
            }
            // L'historique : une publication archivée plus récente que la
            // dernière prise en compte, par l'index ou par le dossier.
            if let Some(h) = &src.history {
                let latest = history::publications(&client, h.archive_url.trim_end_matches('/'))?.pop();
                let known = match &index {
                    Some(_) => reference.files.get(history::HISTORY).and_then(|v| v.etag.as_deref()?.split('/').next().map(str::to_string)),
                    None => history::last_publication(&h.dir)?,
                };
                let state = match (&latest, &known) {
                    (Some(l), Some(k)) if l > k => format!("nouvelle publication du {l}"),
                    (Some(_), None) => "absent localement".to_string(),
                    _ => "à jour".to_string(),
                };
                changed |= state != "à jour";
                println!("historique : {state}");
            }
            // Un fichier dont l'index est issu et qui n'est plus demandé :
            // update reconstruirait l'index sans lui.
            if index.is_some() {
                for name in reference.files.keys() {
                    let tracked = src.history.as_ref().is_some_and(|h| name == history::HISTORY || (h.lieux_dits && name == history::PLACES_DIR));
                    let wanted = tracked || src.files.iter().any(|f| f.name == *name);
                    if !wanted {
                        changed = true;
                        println!("{name} : n'est plus demandé");
                    }
                }
            }
            if changed {
                std::process::exit(UPDATE_AVAILABLE);
            }
        }
        Cmd::Update { output, source, force } => {
            let t = Instant::now();
            let up = source::update(&Client::new(), &source.source()?, &source.dir, &output, force, &mut progress())?;
            match (&up.built, &up.prebuilt) {
                (Some(s), _) => print_build(s, &output, t.elapsed()),
                (None, Some(p)) => {
                    let published = p.version.last_modified.as_deref().map(|d| format!(" publié le {d}")).unwrap_or_default();
                    println!("index déjà construit{published} → {} ({}) en {:.1?}", output.display(), mb(p.bytes), t.elapsed());
                }
                (None, None) if source.prebuilt => println!("{} est déjà le dernier index publié", output.display()),
                (None, None) => println!("{} est déjà issu de la dernière version des données", output.display()),
            }
        }
        Cmd::Search { index, query, limit, lat, lon, kind, postcode, citycode, history, autocomplete, repeat } => {
            let (geo, opened) = open(&index)?;
            let q = Query {
                text: &query,
                limit,
                point: lon.zip(lat),
                postcode: postcode.as_deref(),
                citycode: citycode.as_deref(),
                kind: parse_kind(kind.as_deref())?,
                autocomplete,
                history: History::parse(&history).with_context(|| format!("choix inconnu : {history}"))?,
            };
            let t = Instant::now();
            let mut hits = geo.search(&q);
            let first = t.elapsed();
            let t = Instant::now();
            for _ in 1..repeat {
                hits = geo.search(&q);
            }
            print_hits(&hits)?;
            eprint!("ouverture {opened:.1?}, recherche {first:.1?}");
            if repeat > 1 {
                eprint!(", puis {:.1?} à chaud", t.elapsed() / (repeat - 1));
            }
            eprintln!();
        }
        Cmd::Reverse { index, lat, lon, limit, kind, postcode, citycode } => {
            let (geo, opened) = open(&index)?;
            let t = Instant::now();
            let q = ReverseQuery { lon, lat, limit, kind: parse_kind(kind.as_deref())?, postcode: postcode.as_deref(), citycode: citycode.as_deref() };
            let hits = geo.reverse(&q);
            let took = t.elapsed();
            print_hits(&hits)?;
            eprintln!("ouverture {opened:.1?}, recherche {took:.1?}");
        }
        Cmd::Serve { index, addr, threads, sleep_after_hours, update_every_days, source } => {
            let t = Instant::now();
            let live = Arc::new(LiveIndex::open(&index)?.with_log(|msg| eprintln!("{msg}")));
            eprintln!("index ouvert en {:.1?}", t.elapsed());
            if let Some(idle) = duration(sleep_after_hours, 3600.0) {
                eprintln!("veille après {sleep_after_hours} h sans requête");
                live.spawn_sleeper(idle);
            }
            if let Some(every) = duration(update_every_days, 86_400.0) {
                eprintln!("mise à jour des données tous les {update_every_days} j");
                live.spawn_updater(Client::new(), source.source()?, source.dir.clone(), every, |msg| eprintln!("{msg}"));
            }
            let mut rt = tokio::runtime::Builder::new_multi_thread();
            if let Some(n) = threads {
                rt.worker_threads(n.get());
            }
            rt.enable_all().build()?.block_on(banlite::server::serve(live, addr))?;
        }
        Cmd::Health { addr } => {
            health(addr)?;
            println!("ok");
        }
        Cmd::GenQueries { output, step, seed, inputs } => {
            if step == 0 {
                anyhow::bail!("--step doit valoir au moins 1");
            }
            let n = queries::generate(&inputs, &output, step, seed)?;
            println!("{n} requêtes écrites dans {}", output.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// URL des fichiers que téléchargerait `download` avec ces options.
    fn urls(args: &[&str]) -> Result<Vec<String>> {
        let cli = Cli::from_arg_matches(&command().try_get_matches_from(["banlite", "download"].iter().chain(args))?)?;
        let Cmd::Download { source, .. } = cli.cmd else { unreachable!("sous-commande download") };
        Ok(source.source()?.files.into_iter().map(|f| f.url).collect())
    }

    #[test]
    fn cli_is_consistent() {
        command().debug_assert();
        for sub in command().get_subcommands() {
            assert!(sub.get_about().is_some() && sub.get_after_help().is_some(), "{}", sub.get_name());
            for arg in sub.get_arguments() {
                assert!(arg.get_help().is_some(), "{} --{}", sub.get_name(), arg.get_id());
            }
        }
    }

    #[test]
    fn communes_source() {
        let unpkg = source::DEFAULT_COMMUNES_URL.to_string();
        assert!(urls(&[]).unwrap().contains(&unpkg));
        // Sans les identifiants BAN par défaut ; --with-ids pour les avoir.
        assert!(urls(&[]).unwrap()[0].ends_with("/csv/adresses-france.csv.gz"));
        assert!(urls(&["--with-ids"]).unwrap()[0].ends_with("/csv-with-ids/adresses-with-ids-france.csv.gz"));
        assert!(!urls(&["--no-communes"]).unwrap().contains(&unpkg));
        // Un miroir ou des fichiers donnés un à un ne dépendent pas d'unpkg.com.
        assert!(!urls(&["--base-url", "http://miroir/latest"]).unwrap().contains(&unpkg));
        let mirror = urls(&["--base-url", "http://miroir/latest", "--communes-url", "http://miroir/communes.json"]).unwrap();
        assert!(mirror.contains(&"http://miroir/communes.json".to_string()) && !mirror.contains(&unpkg));
        assert_eq!(urls(&["--url", "https://x/a.csv.gz"]).unwrap(), ["https://x/a.csv.gz"]);
        // Un communes.json donné par --url ou --add-url remplace celui par défaut.
        assert_eq!(urls(&["--url", "https://x/a.csv.gz,https://x/communes.json"]).unwrap(), ["https://x/a.csv.gz", "https://x/communes.json"]);
        let added = urls(&["--add-url", "https://x/communes.json"]).unwrap();
        assert!(added.contains(&"https://x/communes.json".to_string()) && !added.contains(&unpkg));
    }

    #[test]
    fn booleans() {
        for yes in ["1", "true", "TRUE", "yes", "on", "oui", " On "] {
            assert_eq!(boolean(yes), Ok(true), "{yes}");
        }
        for no in ["0", "false", "no", "off", "non", "Non", ""] {
            assert_eq!(boolean(no), Ok(false), "{no}");
        }
        // Une faute de frappe n'active rien : elle est refusée.
        for wrong in ["nope", "2", "vrai ?"] {
            assert!(boolean(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn prebuilt_source() {
        let v = banlite::format::VERSION;
        assert_eq!(urls(&["--prebuilt"]).unwrap(), [format!("{}/france-v{v}.bin.gz", source::DEFAULT_PREBUILT_URL)]);
        assert_eq!(
            urls(&["--prebuilt", "--prebuilt-url", "http://miroir/index/", "--with-ids", "--history", "--area", "46,2A"]).unwrap(),
            [format!("http://miroir/index/46-2A-with-ids-history-v{v}.bin.gz")]
        );
        // L'index publié se prend tel quel.
        for with in [&["--no-communes"][..], &["--no-lieux-dits"], &["--url", "https://x/a.csv.gz"], &["--add-url", "https://x/b.csv.gz"]] {
            assert!(urls(&[&["--prebuilt"], with].concat()).is_err(), "{with:?}");
        }
        assert!(urls(&["--prebuilt", "--area", "../x"]).is_err());
    }
}
