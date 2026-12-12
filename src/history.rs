//! Historique des adresses : celles que la BAN a publiées puis retirées.
//!
//! La BAN archive chacune de ses publications dans un dossier daté
//! (`2019-07-01/`, `2019-07-12/`…). [`update`] les parcourt dans l'ordre, de
//! la première à la dernière, et tient à jour dans un dossier le fichier
//! [`HISTORY`] : les adresses d'une publication absentes de la suivante, avec
//! les dates de la première et de la dernière publication où elles figurent.
//! Une adresse qui revient en est retirée : pour une adresse encore publiée,
//! seule compte sa dernière version, celle du fichier courant.
//!
//! D'une publication à l'autre, une adresse est reconnue à sa commune, au nom
//! normalisé de sa voie, à son numéro et à son indice de répétition, et non à
//! son identifiant, qui change quand le code de sa voie change. Une adresse
//! d'une commune fusionnée est aussi reconnue sous sa commune nouvelle, par
//! le code de son ancienne commune.
//!
//! Le travail est repris où il s'était arrêté : le dossier garde la dernière
//! publication traitée, l'état (`historique.json`) et la date de première
//! apparition de chaque adresse courante (`historique.vues`). Deux
//! publications au plus sont sur le disque à la fois.
//!
//! Les lieux-dits ont leur propre historique ([`Request::lieux_dits`]), tenu
//! de la même façon dans le sous-dossier [`PLACES_DIR`] : la BAN retire ceux
//! du cadastre quand une commune publie ses propres adresses, alors que des
//! actes, des fichiers et des habitants les emploient toujours. Un lieu-dit
//! est reconnu à sa commune et à son nom normalisé.

use crate::build::{FIRST_PUBLICATION, LAST_PUBLICATION, for_each_row, open_csv};
use crate::normalize::{canonical_rep, tokens};
use crate::source::{self, Client, Flavor, Source, Version};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Dossier des publications archivées de la BAN, un sous-dossier par date.
pub const DEFAULT_ARCHIVE_URL: &str = "https://adresse.data.gouv.fr/data/ban/adresses";
/// Nom du fichier des adresses disparues, dans le dossier de l'historique ;
/// de celui des lieux-dits disparus, dans son sous-dossier [`PLACES_DIR`].
pub const HISTORY: &str = "historique.csv.gz";
/// Sous-dossier de l'historique des lieux-dits : le même parcours, à part.
pub const PLACES_DIR: &str = "lieux-dits";
const STATE: &str = "historique.json";
const SEEN: &str = "historique.vues";
const SEEN_MAGIC: &[u8; 8] = b"BANVUES2";

/// Colonnes de [`HISTORY`] : celles d'un CSV d'adresses de la BAN que lit
/// `build`, puis les dates de première et de dernière publication.
const HEADER: [&str; 15] = [
    "id",
    "numero",
    "rep",
    "nom_voie",
    "code_postal",
    "code_insee",
    "nom_commune",
    "code_insee_ancienne_commune",
    "nom_ancienne_commune",
    "lon",
    "lat",
    "nom_ld",
    "libelle_acheminement",
    FIRST_PUBLICATION,
    LAST_PUBLICATION,
];
/// Colonnes de l'historique des lieux-dits : celles d'un CSV de lieux-dits
/// de la BAN, puis les mêmes dates.
const PLACES_HEADER: [&str; 11] = [
    "id",
    "nom_lieu_dit",
    "code_postal",
    "code_insee",
    "nom_commune",
    "code_insee_ancienne_commune",
    "nom_ancienne_commune",
    "lon",
    "lat",
    FIRST_PUBLICATION,
    LAST_PUBLICATION,
];

/// Ce que suit un parcours des publications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Les adresses (`adresses-XX.csv.gz`).
    Addresses,
    /// Les lieux-dits sans adresse (`lieux-dits-XX-beta.csv.gz`), que la
    /// BAN retire quand une commune publie ses propres adresses.
    Places,
}

impl Kind {
    /// Colonnes du fichier de l'historique ; les deux dernières sont les dates.
    fn header(self) -> &'static [&'static str] {
        match self {
            Kind::Addresses => &HEADER,
            Kind::Places => &PLACES_HEADER,
        }
    }
}

/// Colonnes d'un fichier de la BAN ou de l'historique : celles qui font la
/// clé d'une ligne, et celles que l'historique garde, dans son ordre.
struct Layout {
    insee: usize,
    old: usize,
    name: usize,
    /// Numéro et indice : adresses seulement.
    number: Option<(usize, usize)>,
    kept: Vec<usize>,
}

impl Layout {
    fn from_headers(kind: Kind, h: &csv::StringRecord) -> Result<Self> {
        let col = |name: &str| h.iter().position(|c| c == name).with_context(|| format!("colonne {name} absente du CSV"));
        let header = kind.header();
        Ok(Self {
            insee: col("code_insee")?,
            old: col("code_insee_ancienne_commune")?,
            name: col(if kind == Kind::Places { "nom_lieu_dit" } else { "nom_voie" })?,
            number: if kind == Kind::Places { None } else { Some((col("numero")?, col("rep")?)) },
            kept: header[..header.len() - 2].iter().map(|name| col(name)).collect::<Result<_>>()?,
        })
    }
}

/// Ce qu'il faut parcourir.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// Dossier des publications archivées ([`DEFAULT_ARCHIVE_URL`]).
    pub archive_url: &'a str,
    /// France entière (`france`) ou départements (`46`, `2A`…).
    pub areas: &'a [String],
    /// Première publication à prendre (`AAAA-MM-JJ`) ; par défaut la plus
    /// ancienne.
    pub since: Option<&'a str>,
    /// Dernière publication à prendre ; par défaut la plus récente.
    pub until: Option<&'a str>,
    /// Suit aussi les lieux-dits, dans le sous-dossier [`PLACES_DIR`].
    pub lieux_dits: bool,
}

/// Étapes du parcours, pour en afficher l'avancement.
#[derive(Debug)]
pub enum Event<'a> {
    /// Liste des publications lue.
    Publications {
        /// Ce qui est suivi.
        kind: Kind,
        /// Publications archivées à la source.
        available: usize,
        /// Publications restant à traiter.
        pending: usize,
    },
    /// Téléchargement d'un fichier d'une publication.
    Download {
        /// Date de la publication.
        date: &'a str,
        /// Étape du téléchargement.
        event: source::Event<'a>,
    },
    /// Publication sans fichier d'adresses, ou de lieux-dits : ignorée.
    Missing {
        /// Ce qui est suivi.
        kind: Kind,
        /// Date de la publication.
        date: &'a str,
    },
    /// Publication identique à la précédente (mêmes ETag) : rien à
    /// télécharger.
    Unchanged {
        /// Date de la publication.
        date: &'a str,
    },
    /// Publication défectueuse (illisible, ou tronquée : moins de la moitié
    /// des adresses de la précédente) : écartée.
    Faulty {
        /// Date de la publication.
        date: &'a str,
        /// Ce qui ne va pas.
        reason: &'a str,
    },
    /// Publication prise en compte.
    Folded {
        /// Ce qui est suivi.
        kind: Kind,
        /// Date de la publication.
        date: &'a str,
        /// Ce qu'elle a changé.
        step: Step,
    },
}

/// Effet d'une publication sur l'historique.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// Adresses distinctes de la publication.
    pub addresses: u64,
    /// Adresses de la publication précédente absentes de celle-ci, ajoutées
    /// à l'historique.
    pub gone: u64,
    /// Adresses de l'historique revenues dans cette publication, retirées.
    pub back: u64,
    /// Adresses dans l'historique après cette publication.
    pub total: u64,
    /// Durée du traitement, hors téléchargement.
    pub elapsed: Duration,
}

/// Résultat de [`update`].
#[derive(Clone, Debug)]
pub struct Summary {
    /// Le fichier des adresses disparues.
    pub path: PathBuf,
    /// Publications prises en compte par cet appel.
    pub folded: usize,
    /// Publications prises en compte depuis le début, dans l'ordre.
    pub publications: Vec<String>,
    /// Adresses distinctes de la dernière publication.
    pub addresses: u64,
    /// Adresses dans l'historique.
    pub gone: u64,
    /// Le même bilan pour les lieux-dits, s'ils sont suivis
    /// ([`Request::lieux_dits`]) : `addresses` et `gone` les comptent.
    pub places: Option<Box<Summary>>,
}

/// État du dossier, entre deux appels.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct State {
    archive_url: String,
    areas: Vec<String>,
    /// Publications prises en compte, dans l'ordre ; la dernière est gardée
    /// dans le sous-dossier de son nom.
    publications: Vec<String>,
    /// Fichiers de la dernière publication, avec leur version.
    files: BTreeMap<String, Version>,
    addresses: u64,
    gone: u64,
    /// Publications écartées depuis la dernière prise en compte : tant que
    /// leurs fichiers ne changent pas, elles ne sont pas retéléchargées.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    faulty: BTreeMap<String, Faulty>,
}

/// Publication écartée.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Faulty {
    files: BTreeMap<String, Version>,
    /// Son nombre d'adresses, si c'est lui qui l'a fait écarter.
    addresses: Option<u64>,
}

impl State {
    fn load(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).with_context(|| format!("lecture de {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("lecture de {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        let tmp = tmp_path(path);
        fs::write(&tmp, serde_json::to_vec_pretty(self)?).with_context(|| format!("écriture de {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

/// Dernière publication prise en compte par l'historique du dossier `dir` ;
/// `None` s'il n'est pas commencé.
pub fn last_publication(dir: &Path) -> Result<Option<String>> {
    Ok(State::load(&dir.join(STATE))?.and_then(|s| s.publications.last().cloned()))
}

/// Dates des publications archivées sous `archive_url`, dans l'ordre : les
/// liens de la page dont le dernier segment est une date `AAAA-MM-JJ`.
pub fn publications(client: &Client, archive_url: &str) -> Result<Vec<String>> {
    Ok(parse_publications(&client.text(archive_url)?))
}

fn parse_publications(html: &str) -> Vec<String> {
    let mut dates: Vec<String> = html
        .split("href=\"")
        .skip(1)
        .filter_map(|rest| {
            let href = rest.split('"').next()?;
            let last = href.trim_end_matches('/').rsplit('/').next()?;
            is_date(last).then(|| last.to_string())
        })
        .collect();
    dates.sort_unstable();
    dates.dedup();
    dates
}

/// Vrai pour une date `AAAA-MM-JJ` : c'est le nom d'une publication.
pub fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Clés des adresses : une adresse garde la sienne d'une publication à
/// l'autre tant que sa commune, les mots de sa voie, son numéro et son
/// indice ne changent pas (« Rue de l'Eglise » vaut « rue de l'église »,
/// « 12 bis » vaut « 12 B »).
/// 64 bits : sur 26 millions d'adresses, une collision reste improbable
/// (≈ 2 sur 100 000), et ne ferait qu'oublier une adresse disparue.
#[derive(Default)]
struct Keys {
    /// Dernier nom de voie lu et son hachage : les lignes d'une voie se
    /// suivent dans les fichiers.
    street: String,
    name: Option<u64>,
}

impl Keys {
    /// Clé de l'adresse d'une ligne et, pour une commune fusionnée, sa clé
    /// dans son ancienne commune. `None` sans nom de voie.
    fn of(&mut self, c: &Layout, rec: &csv::StringRecord) -> Option<(u64, Option<u64>)> {
        let street = &rec[c.name];
        if street != self.street {
            self.street.clear();
            self.street.push_str(street);
            let words = tokens(street);
            self.name = (!words.is_empty()).then(|| words.iter().fold(FNV_OFFSET, |h, w| fnv(fnv(h, w.as_bytes()), &[0xff])));
        }
        let name = self.name?;
        let key = |insee: &str| {
            let mut h = fnv(fnv(FNV_OFFSET, insee.trim().as_bytes()), &[0xff]);
            h = fnv(h, &name.to_le_bytes());
            let (number, rep) = c.number.map_or(("", String::new()), |(n, r)| (rec[n].trim().trim_start_matches('0'), canonical_rep(&rec[r])));
            h = fnv(fnv(h, number.as_bytes()), &[0xff]);
            h = fnv(h, rep.as_bytes());
            // Mélange final (MurmurHash3) : les bits de poids fort servent
            // à ranger les clés.
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            h ^ (h >> 33)
        };
        let old = rec[c.old].trim();
        Some((key(&rec[c.insee]), (!old.is_empty()).then(|| key(old))))
    }
}

/// Ensemble de clés trié, avec une table d'accès par leurs bits de poids
/// fort : quatre clés par case en moyenne, soit une recherche en un ou deux
/// accès mémoire, pour 8 octets par clé.
#[derive(Default)]
struct KeySet {
    keys: Vec<u64>,
    starts: Vec<u32>,
    shift: u32,
}

impl KeySet {
    fn new(mut keys: Vec<u64>) -> Result<Self> {
        keys.sort_unstable();
        keys.dedup();
        Self::from_sorted(keys)
    }

    fn from_sorted(keys: Vec<u64>) -> Result<Self> {
        if u32::try_from(keys.len()).is_err() {
            bail!("trop d'adresses : {}", keys.len());
        }
        let bits = (keys.len() / 4).next_power_of_two().trailing_zeros().max(1);
        let shift = 64 - bits;
        let mut starts = vec![0u32; (1usize << bits) + 1];
        for &k in &keys {
            starts[(k >> shift) as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        Ok(Self { keys, starts, shift })
    }

    fn find(&self, key: u64) -> Option<usize> {
        let b = (key >> self.shift) as usize;
        let (from, to) = (self.starts[b] as usize, self.starts[b + 1] as usize);
        self.keys[from..to].binary_search(&key).ok().map(|i| from + i)
    }

    fn contains(&self, key: u64) -> bool {
        self.find(key).is_some()
    }
}

/// Adresses de la dernière publication traitée, et pour chacune le rang
/// (dans `State::publications`) de sa première publication.
struct Seen {
    keys: KeySet,
    first: Vec<u16>,
}

impl Seen {
    fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("lecture de {}", path.display()))?;
        let damaged = || format!("{} abîmé : supprimez le dossier de l'historique pour repartir du début", path.display());
        let body = bytes.strip_prefix(SEEN_MAGIC).with_context(damaged)?;
        let (count, body) = body.split_first_chunk::<8>().with_context(damaged)?;
        let n = usize::try_from(u64::from_le_bytes(*count)).ok().filter(|n| n.checked_mul(10) == Some(body.len())).with_context(damaged)?;
        let (keys, first) = body.split_at(n * 8);
        let keys: Vec<u64> = keys.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
        if !keys.is_sorted() {
            bail!(damaged());
        }
        let first = first.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Ok(Self { keys: KeySet::from_sorted(keys)?, first })
    }

    /// Écrit le fichier à côté de `path`, sous un nom temporaire qu'il
    /// reste à renommer.
    fn write_tmp(&self, path: &Path) -> Result<PathBuf> {
        let tmp = tmp_path(path);
        let write = || -> std::io::Result<()> {
            let mut out = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            out.write_all(SEEN_MAGIC)?;
            out.write_all(&(self.keys.keys.len() as u64).to_le_bytes())?;
            for k in &self.keys.keys {
                out.write_all(&k.to_le_bytes())?;
            }
            for f in &self.first {
                out.write_all(&f.to_le_bytes())?;
            }
            out.into_inner()?.sync_all()
        };
        write().with_context(|| format!("écriture de {}", tmp.display()))?;
        Ok(tmp)
    }
}

/// Applique `f` à chaque ligne de fichiers d'adresses (ou de lieux-dits),
/// avec ses clés.
fn for_each_address(kind: Kind, files: &[PathBuf], mut f: impl FnMut(&Layout, &csv::StringRecord, u64, Option<u64>) -> Result<()>) -> Result<()> {
    let mut keys = Keys::default();
    for path in files {
        let mut rdr = open_csv(path)?;
        if kind == Kind::Places && rdr.headers()?.is_empty() {
            // Fichier vide, sans même un en-tête : celui des lieux-dits de
            // Paris depuis 2021. Un fichier d'adresses vide est un défaut.
            continue;
        }
        let cols = Layout::from_headers(kind, rdr.headers()?).with_context(|| format!("lecture de {}", path.display()))?;
        for_each_row(&mut rdr, path, |rec| match keys.of(&cols, rec) {
            Some((key, old)) => f(&cols, rec, key, old),
            None => Ok(()),
        })?;
    }
    Ok(())
}

/// Adresses d'une publication : leurs clés et, à part, celles de leurs
/// anciennes communes.
fn addresses(kind: Kind, files: &[PathBuf]) -> Result<(KeySet, KeySet)> {
    let (mut keys, mut olds) = (Vec::new(), Vec::new());
    for_each_address(kind, files, |_, _, key, old| {
        keys.push(key);
        olds.extend(old);
        Ok(())
    })?;
    Ok((KeySet::new(keys)?, KeySet::new(olds)?))
}

/// Prend en compte la publication `date`, dont les adresses sont `current`
/// et `olds` ([`addresses`]) : l'historique reçoit les adresses de la
/// publication précédente qui n'y sont plus et perd celles qui y reviennent.
///
/// L'état n'est enregistré qu'à la fin. Après une interruption, la
/// publication est reprise : rien n'est compté deux fois, une adresse déjà
/// dans l'historique n'y étant pas remise. Les deux fichiers sont écrits en
/// entier avant d'être mis en place l'un après l'autre : seule une
/// interruption entre ces deux renommages ferait dater de cette publication
/// les adresses qui y sont revenues.
fn fold(
    kind: Kind,
    dir: &Path,
    state: &mut State,
    seen: &mut Option<Seen>,
    date: &str,
    (current, olds): (KeySet, KeySet),
    versions: BTreeMap<String, Version>,
) -> Result<Step> {
    let rank = u16::try_from(state.publications.len()).ok().context("trop de publications")?;
    let present = |key: u64| current.contains(key) || olds.contains(key);
    let mut first: Vec<u16> = current.keys.iter().map(|&k| seen.as_ref().and_then(|s| Some(s.first[s.keys.find(k)?])).unwrap_or(rank)).collect();

    let history = dir.join(HISTORY);
    let tmp = tmp_path(&history);
    let gz = flate2::write::GzEncoder::new(
        BufWriter::with_capacity(1 << 20, File::create(&tmp).with_context(|| format!("écriture de {}", tmp.display()))?),
        flate2::Compression::default(),
    );
    let mut out = csv::WriterBuilder::new().delimiter(b';').from_writer(gz);
    let header = kind.header();
    out.write_record(header)?;
    let mut step = Step { addresses: current.keys.len() as u64, ..Step::default() };
    let mut written: HashSet<u64> = HashSet::new();

    // L'historique jusqu'ici, sans les adresses revenues.
    if history.exists() {
        let mut rdr = open_csv(&history)?;
        if rdr.headers()?.iter().ne(header.iter().copied()) {
            bail!("{} : colonnes inattendues", history.display());
        }
        let cols = Layout::from_headers(kind, rdr.headers()?)?;
        let mut keys = Keys::default();
        for_each_row(&mut rdr, &history, |rec| {
            let (key, _) = keys.of(&cols, rec).with_context(|| format!("{} : ligne sans nom de voie", history.display()))?;
            if present(key) {
                step.back += 1;
                // Revenue : elle garde la date de sa première publication.
                if let (Some(i), Ok(since)) = (current.find(key), state.publications.binary_search_by(|d| d.as_str().cmp(&rec[header.len() - 2]))) {
                    first[i] = first[i].min(since as u16);
                }
            } else if written.insert(key) {
                out.write_record(rec)?;
            }
            Ok(())
        })?;
    }
    // Les adresses de la publication précédente qui ne sont plus là.
    if let (Some(seen), Some(previous)) = (seen.as_ref(), state.publications.last()) {
        let previous_files: Vec<PathBuf> = state.files.keys().map(|name| dir.join(previous).join(name)).collect();
        for_each_address(kind, &previous_files, |c, rec, key, _| {
            if present(key) || !written.insert(key) {
                return Ok(());
            }
            // Un rang hors des publications connues ne peut venir que d'une
            // interruption : l'adresse date alors de la précédente.
            let since = seen.keys.find(key).and_then(|i| state.publications.get(seen.first[i] as usize)).unwrap_or(previous);
            out.write_record(c.kept.iter().map(|&i| &rec[i]).chain([since.as_str(), previous.as_str()]))?;
            step.gone += 1;
            Ok(())
        })?;
    }
    step.total = written.len() as u64;
    let file = out.into_inner().map_err(|e| e.into_error())?.finish()?.into_inner().map_err(|e| e.into_error())?;
    file.sync_all().with_context(|| format!("écriture de {}", tmp.display()))?;
    drop(file);

    // Mise en place : l'historique, les adresses vues, puis l'état.
    let new_seen = Seen { keys: current, first };
    let seen_path = dir.join(SEEN);
    let seen_tmp = new_seen.write_tmp(&seen_path)?;
    fs::rename(&tmp, &history).with_context(|| format!("écriture de {}", history.display()))?;
    fs::rename(&seen_tmp, &seen_path).with_context(|| format!("écriture de {}", seen_path.display()))?;
    *seen = Some(new_seen);
    let previous = state.publications.last().cloned();
    state.publications.push(date.to_string());
    state.files = versions;
    state.addresses = step.addresses;
    state.gone = step.total;
    state.faulty.clear();
    state.save(&dir.join(STATE))?;
    if let Some(previous) = previous {
        let _ = fs::remove_dir_all(dir.join(previous));
    }
    Ok(step)
}

/// Même contenu que le fichier de la publication précédente ? Par l'ETag
/// (une empreinte du contenu sur le serveur de la BAN) ; sans lui, par la
/// date et la taille.
fn same_content(a: &Version, b: &Version) -> bool {
    match (&a.etag, &b.etag) {
        (Some(x), Some(y)) => x == y,
        _ => a.last_modified.is_some() && a.last_modified == b.last_modified && a.size.is_some() && a.size == b.size,
    }
}

/// Fichiers de lieux-dits d'une publication et leur version, s'ils y sont
/// tous : un par zone, ou, tant que la BAN n'en publiait pas pour la France
/// entière (avant décembre 2023), ceux de tous ses départements, lus dans
/// la liste du dossier.
fn places(client: &Client, base: &str, areas: &[String]) -> Result<Option<(Source, Vec<Version>)>> {
    let versions = |source: Source| -> Result<Option<(Source, Vec<Version>)>> {
        let mut remote = Vec::new();
        for file in &source.files {
            remote.push(client.head(&file.url)?);
        }
        Ok(remote.into_iter().collect::<Option<Vec<Version>>>().map(|v| (source, v)))
    };
    if let Some(found) = versions(Source::lieux_dits(base, Flavor::Csv, areas)?)? {
        return Ok(Some(found));
    }
    let listing = format!("{base}/csv");
    if areas != ["france"] || client.head(&listing)?.is_none() {
        return Ok(None);
    }
    let urls = department_places(&client.text(&listing)?).into_iter().map(|name| format!("{listing}/{name}")).collect::<Vec<_>>();
    if urls.is_empty() { Ok(None) } else { versions(Source::from_urls(&urls)?) }
}

/// Noms des fichiers de lieux-dits par département (`lieux-dits-46-beta.csv.gz`)
/// dans la liste d'un dossier de publication, triés.
fn department_places(html: &str) -> Vec<String> {
    let mut names: Vec<String> = html
        .split("lieux-dits-")
        .skip(1)
        .filter_map(|rest| {
            let area = rest.split("-beta.csv.gz").next()?;
            (rest.len() > area.len() && (2..=3).contains(&area.len()) && area.chars().all(|c| c.is_ascii_alphanumeric()))
                .then(|| format!("lieux-dits-{area}-beta.csv.gz"))
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Met à jour l'historique du dossier `dir` : prend en compte, dans l'ordre,
/// chaque publication archivée plus récente que la dernière traitée.
///
/// Une publication dont tous les fichiers ont l'ETag de la précédente n'est
/// pas téléchargée ; une publication sans fichier d'adresses est ignorée.
/// L'archive compte des publications défectueuses (celle du 25 septembre
/// 2024 n'a ni en-tête ni la plupart des départements) : une publication
/// illisible, ou qui a moins de la moitié des adresses de la précédente, est
/// écartée, et le parcours continue. Si la suivante est aussi petite, c'est
/// que la source a vraiment rétréci : elle est prise.
/// Le dossier ne sert qu'à une source et à des zones données : erreur si
/// elles changent.
///
/// Avec [`Request::lieux_dits`], les lieux-dits sont suivis de même, à
/// part, dans le sous-dossier [`PLACES_DIR`] : un historique d'adresses
/// déjà constitué n'est pas refait.
pub fn update(client: &Client, request: &Request, dir: &Path, progress: &mut dyn FnMut(Event)) -> Result<Summary> {
    let mut summary = follow(client, request, Kind::Addresses, dir, progress)?;
    if request.lieux_dits {
        summary.places = Some(Box::new(follow(client, request, Kind::Places, &dir.join(PLACES_DIR), progress)?));
    }
    Ok(summary)
}

/// Le parcours des adresses, ou celui des lieux-dits, dans son dossier.
fn follow(client: &Client, request: &Request, kind: Kind, dir: &Path, progress: &mut dyn FnMut(Event)) -> Result<Summary> {
    fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    let archive = request.archive_url.trim_end_matches('/');
    let areas: Vec<String> = request.areas.iter().map(|a| a.trim().to_string()).collect();
    let state_path = dir.join(STATE);
    let mut state = match State::load(&state_path)? {
        Some(s) if s.archive_url != archive || s.areas != areas => {
            bail!(
                "{} contient l'historique de {} ({}) : prenez un autre dossier pour {} ({archive})",
                dir.display(),
                s.areas.join(","),
                s.archive_url,
                areas.join(",")
            )
        }
        Some(s) => s,
        None => State { archive_url: archive.to_string(), areas: areas.clone(), ..State::default() },
    };
    let mut seen = if state.publications.is_empty() { None } else { Some(Seen::load(&dir.join(SEEN))?) };

    let all = publications(client, archive)?;
    if all.is_empty() {
        bail!("aucune publication datée à {archive}");
    }
    let done = state.publications.last().cloned();
    let pending: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|d| done.as_deref().is_none_or(|l| *d > l) && request.since.is_none_or(|s| *d >= s) && request.until.is_none_or(|u| *d <= u))
        .collect();
    progress(Event::Publications { kind, available: all.len(), pending: pending.len() });

    let mut folded = 0;
    for date in pending {
        let base = format!("{archive}/{date}");
        let found = match kind {
            Kind::Addresses => {
                let source = Source::ban(&base, Flavor::Csv, &areas, false)?;
                let mut remote = Vec::new();
                for file in &source.files {
                    remote.push(client.head(&file.url)?);
                }
                remote.into_iter().collect::<Option<Vec<Version>>>().map(|v| (source, v))
            }
            Kind::Places => places(client, &base, &areas)?,
        };
        let Some((source, remote)) = found else {
            progress(Event::Missing { kind, date });
            continue;
        };
        let same = |old: &BTreeMap<String, Version>| {
            old.len() == source.files.len() && source.files.iter().zip(&remote).all(|(f, v)| old.get(&f.name).is_some_and(|old| same_content(old, v)))
        };
        if state.faulty.get(date).is_some_and(|f| same(&f.files)) {
            progress(Event::Faulty { date, reason: "déjà écartée, inchangée" });
            continue;
        }
        if let Some(previous) = state.publications.last()
            && same(&state.files)
        {
            // Mêmes fichiers : les adresses de la précédente figurent aussi
            // dans celle-ci, dont le dossier prend le nom.
            // Déjà renommé si une interruption a devancé l'état.
            let (from, to) = (dir.join(previous), dir.join(date));
            if from.exists() || !to.exists() {
                fs::rename(&from, &to).with_context(|| format!("renommage de {}", from.display()))?;
            }
            state.publications.push(date.to_string());
            state.faulty.clear();
            state.save(&state_path)?;
            progress(Event::Unchanged { date });
            continue;
        }
        // Les lieux-dits tiennent en quelques Mo, parfois en cent fichiers :
        // leurs téléchargements ne sont pas annoncés un à un.
        let fetched = client.download(&source, &dir.join(date), false, &mut |event| {
            if kind == Kind::Addresses {
                progress(Event::Download { date, event })
            }
        })?;
        let files: Vec<PathBuf> = fetched.iter().map(|f| f.path.clone()).collect();
        let versions = fetched.into_iter().map(|f| (f.name, f.version)).collect();
        let started = Instant::now();
        let read = addresses(kind, &files);
        let fault = match &read {
            Err(e) => Some((format!("{e:#}"), None)),
            Ok((current, _)) => {
                let n = current.keys.len() as u64;
                let confirmed = state.faulty.values().any(|f| f.addresses.is_some());
                (n * 2 < state.addresses && !confirmed).then(|| {
                    let what = if kind == Kind::Places { "lieux-dits" } else { "adresses" };
                    (format!("{n} {what}, contre {} dans la précédente", state.addresses), Some(n))
                })
            }
        };
        if let Some((reason, addresses)) = fault {
            let _ = fs::remove_dir_all(dir.join(date));
            state.faulty.insert(date.to_string(), Faulty { files: versions, addresses });
            state.save(&state_path)?;
            progress(Event::Faulty { date, reason: &reason });
            continue;
        }
        let mut step = fold(kind, dir, &mut state, &mut seen, date, read?, versions)?;
        step.elapsed = started.elapsed();
        folded += 1;
        progress(Event::Folded { kind, date, step });
    }
    Ok(Summary { path: dir.join(HISTORY), folded, publications: state.publications, addresses: state.addresses, gone: state.gone, places: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_dates() {
        let html = r#"<a href="/data/ban/adresses/2019-07-12">x</a><a href="2019-07-01/">y</a>
            <a href="/data/ban/adresses/latest">l</a><a href="/data/ban/adresses/2019-07-12/">bis</a><a href="/blog/2020-13">z</a>"#;
        assert_eq!(parse_publications(html), ["2019-07-01", "2019-07-12"]);
        assert!(is_date("2026-12-09") && !is_date("2026-12-9") && !is_date("latest") && !is_date("2026/12/09"));
    }

    #[test]
    fn key_sets() {
        for n in [0usize, 1, 3, 1000] {
            let keys: Vec<u64> = (0..n as u64).map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).collect();
            let set = KeySet::new(keys.clone()).unwrap();
            assert!(keys.iter().all(|&k| set.keys[set.find(k).unwrap()] == k), "{n}");
            assert!(!set.contains(12_345) && !set.contains(u64::MAX), "{n}");
        }
    }

    #[test]
    fn address_keys() {
        let headers = csv::StringRecord::from(HEADER.to_vec());
        let cols = Layout::from_headers(Kind::Addresses, &headers).unwrap();
        let mut keys = Keys::default();
        let mut key = |numero: &str, rep: &str, voie: &str, insee: &str, old: &str| {
            keys.of(&cols, &csv::StringRecord::from(vec!["", numero, rep, voie, "", insee, "", old, "", "", "", "", "", "", ""]))
        };
        let (a, none) = key("5", "bis", "Rue de l'Église", "46042", "").unwrap();
        assert_eq!(none, None);
        // La casse, les accents, la ponctuation, les zéros de tête et la
        // graphie de l'indice ne comptent pas.
        assert_eq!(key("05", "BIS", "RUE DE L EGLISE", "46042", "").unwrap().0, a);
        assert_eq!(key("5", "b", "Rue de l'Église", "46042", "").unwrap().0, a);
        for other in
            [key("6", "bis", "Rue de l'Église", "46042", ""), key("5", "", "Rue de l'Église", "46042", ""), key("5", "bis", "Rue de l'École", "46042", "")]
        {
            assert_ne!(other.unwrap().0, a);
        }
        // Commune fusionnée : la clé dans l'ancienne commune est celle d'avant.
        assert_eq!(key("5", "bis", "Rue de l'Église", "46900", "46042").unwrap(), (key("5", "bis", "Rue de l'Église", "46900", "").unwrap().0, Some(a)));
        assert_eq!(key("5", "", " - ", "46042", ""), None);
    }
}
