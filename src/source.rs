//! Téléchargement des CSV de la BAN depuis leur source (par défaut
//! adresse.data.gouv.fr) et détection des mises à jour sans rien télécharger.
//!
//! Chaque fichier distant est identifié par sa [`Version`] (ETag, date de
//! modification, taille), lue par une simple requête HEAD. Le dossier de
//! téléchargement garde dans `manifest.json` la version de chaque fichier
//! présent ; un index construit par [`update`] garde à côté de lui
//! (`<index>.source.json`) celle des fichiers dont il est issu. Savoir s'il
//! existe une mise à jour revient donc à quelques requêtes HEAD.
//!
//! [`Source::prebuilt`] prend à la place un index déjà construit, publié
//! compressé : [`update`] le télécharge et le met en place, sans les CSV ni
//! la construction.
//!
//! Le serveur de la BAN accepte les requêtes partielles (`Range`) mais ignore
//! `If-None-Match` et `If-Range` : les versions sont comparées ici, et une
//! reprise n'est acceptée que si l'ETag de la réponse est celui du début du
//! téléchargement.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Dossier de la dernière BAN publiée (sous-dossiers `csv/`, `csv-with-ids/`).
pub const DEFAULT_BASE_URL: &str = "https://adresse.data.gouv.fr/data/ban/adresses/latest";
/// Découpage administratif d'Etalab (population et codes postaux des
/// communes), en version figée : son format est celui que lit `build`.
pub const DEFAULT_COMMUNES_URL: &str = "https://unpkg.com/@etalab/decoupage-administratif@6.1.0/data/communes.json";
/// Dossier des index déjà construits ([`Source::prebuilt`]) : ceux de la
/// France entière, publiés chaque semaine avec banlite.
pub const DEFAULT_PREBUILT_URL: &str = "https://github.com/DoFabien/banlite/releases/download/data";
/// Versions des fichiers présents dans le dossier de téléchargement.
pub const MANIFEST: &str = "manifest.json";

/// Tentatives par requête : coupures réseau et erreurs passagères du
/// serveur (429, 5xx) sont retentées après 2, 4, 8 puis 16 s, ou le délai
/// demandé par `Retry-After` (60 s au plus).
const ATTEMPTS: u32 = 5;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Un fichier à récupérer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    /// URL HTTP(S) du fichier.
    pub url: String,
    /// Nom du fichier local (dernier segment de l'URL).
    pub name: String,
    /// Absent de la source (404) : ignoré au lieu de faire échouer.
    pub optional: bool,
}

/// Les fichiers qui composent les données.
#[derive(Clone, Debug)]
pub struct Source {
    /// Fichiers dans l'ordre de téléchargement, de noms locaux distincts.
    pub files: Vec<RemoteFile>,
    /// Historique des adresses disparues à tenir avec ces fichiers, et à
    /// indexer avec eux ([`update`]).
    pub history: Option<HistorySource>,
    /// Le seul fichier est un index déjà construit, compressé (gzip) :
    /// [`update`] le met en place au lieu de construire l'index
    /// ([`Source::prebuilt`]).
    pub prebuilt: bool,
}

/// Où trouver et où ranger l'historique des adresses disparues (voir
/// [`history`](crate::history)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySource {
    /// Dossier des publications archivées de la BAN.
    pub archive_url: String,
    /// Zones suivies : `france` ou des départements, celles des fichiers.
    pub areas: Vec<String>,
    /// Suit aussi les lieux-dits disparus.
    pub lieux_dits: bool,
    /// Dossier de l'historique, propre à cette source et à ces zones.
    pub dir: PathBuf,
}

/// Les deux publications des CSV de la BAN.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flavor {
    /// `csv/` : adresses-XX.csv.gz, lieux-dits-XX-beta.csv.gz
    /// (lieux-dits-beta-france.csv.gz pour la France entière).
    #[default]
    Csv,
    /// `csv-with-ids/` : les mêmes avec les identifiants BAN (banId), deux
    /// fois plus gros.
    WithIds,
}

/// Nom du fichier de lieux-dits d'une zone : la BAN nomme autrement celui de
/// la France entière.
fn lieux_dits_name(ids: &str, area: &str) -> String {
    if area == "france" { format!("lieux-dits{ids}-beta-france.csv.gz") } else { format!("lieux-dits{ids}-{area}-beta.csv.gz") }
}

impl Source {
    /// Fichiers de la BAN publiés sous `base_url` : adresses de la France
    /// entière (`france`) ou de départements (`46`, `2A`, `971`…) et, si
    /// demandé, lieux-dits. Ces derniers sont facultatifs : les publications
    /// les plus anciennes n'en ont pas.
    pub fn ban(base_url: &str, flavor: Flavor, areas: &[String], lieux_dits: bool) -> Result<Self> {
        let base = base_url.trim_end_matches('/');
        let (dir, ids) = match flavor {
            Flavor::Csv => ("csv", ""),
            Flavor::WithIds => ("csv-with-ids", "-with-ids"),
        };
        let mut urls = Vec::new();
        for area in areas.iter().map(|a| a.trim()) {
            check_area(area)?;
            urls.push((format!("{base}/{dir}/adresses{ids}-{area}.csv.gz"), false));
            if lieux_dits {
                urls.push((format!("{base}/{dir}/{}", lieux_dits_name(ids, area)), true));
            }
        }
        Self::new(urls)
    }

    /// Les seuls fichiers de lieux-dits de [`Source::ban`], pour les mêmes
    /// zones, obligatoires.
    pub fn lieux_dits(base_url: &str, flavor: Flavor, areas: &[String]) -> Result<Self> {
        let files = Self::ban(base_url, flavor, areas, true)?.files;
        Self::new(files.into_iter().filter(|f| f.optional).map(|f| (f.url, false)).collect())
    }

    /// Index déjà construit, publié sous `base_url` sous le nom
    /// [`prebuilt_name`] : celui de ces zones, avec ou sans les identifiants
    /// BAN, avec ou sans les adresses disparues (`history`). [`update`] le
    /// télécharge et le met en place : ni CSV, ni construction, ni parcours
    /// des publications archivées.
    pub fn prebuilt(base_url: &str, flavor: Flavor, areas: &[String], history: bool) -> Result<Self> {
        let url = format!("{}/{}", base_url.trim_end_matches('/'), prebuilt_name(flavor, areas, history)?);
        Ok(Self { prebuilt: true, ..Self::new(vec![(url, false)])? })
    }

    /// Ajoute des fichiers donnés par leur URL complète, obligatoires.
    /// Erreur pour un index déjà construit, qui est un fichier à lui seul.
    pub fn with_urls(self, urls: &[String]) -> Result<Self> {
        if self.prebuilt && !urls.is_empty() {
            bail!("un index déjà construit ne prend pas d'autres fichiers");
        }
        let mut all: Vec<_> = self.files.into_iter().map(|f| (f.url, f.optional)).collect();
        all.extend(urls.iter().map(|u| (u.trim().to_string(), false)));
        Ok(Self { history: self.history, prebuilt: self.prebuilt, ..Self::new(all)? })
    }

    /// Tient aussi l'historique des adresses disparues : [`update`] le met à
    /// jour depuis les publications archivées sous `archive_url`, pour les
    /// zones `areas`, dans `dir`, et l'indexe avec les fichiers ; avec
    /// `lieux_dits`, celui des lieux-dits disparus aussi. La première fois,
    /// toutes les publications depuis 2019 sont téléchargées une à une
    /// (France entière : ≈ 138 Go) ; ensuite, seulement les nouvelles. Sans
    /// effet sur un index déjà construit, qui a ou non les siennes.
    pub fn with_history(mut self, archive_url: &str, areas: &[String], lieux_dits: bool, dir: &Path) -> Self {
        self.history = Some(HistorySource { archive_url: archive_url.to_string(), areas: areas.to_vec(), lieux_dits, dir: dir.to_path_buf() });
        self
    }

    /// Ajoute un fichier obligatoire, sauf si la source en a déjà un du même
    /// nom : celui-là, donné explicitement, en tient lieu.
    pub fn with_default_url(self, url: &str) -> Result<Self> {
        let name = file_name(url)?;
        if self.files.iter().any(|f| f.name == name) {
            return Ok(self);
        }
        self.with_urls(&[url.to_string()])
    }

    /// Fichiers donnés par leur URL complète, tous obligatoires.
    pub fn from_urls(urls: &[String]) -> Result<Self> {
        Self::new(urls.iter().map(|u| (u.trim().to_string(), false)).collect())
    }

    fn new(urls: Vec<(String, bool)>) -> Result<Self> {
        if urls.is_empty() {
            bail!("aucun fichier à télécharger");
        }
        let mut files: Vec<RemoteFile> = Vec::new();
        for (url, optional) in urls {
            let name = file_name(&url)?;
            if files.iter().any(|f| f.name == name) {
                bail!("deux fichiers s'appelleraient {name}");
            }
            files.push(RemoteFile { url, name, optional });
        }
        Ok(Self { files, history: None, prebuilt: false })
    }
}

fn check_area(area: &str) -> Result<()> {
    if area.is_empty() || !area.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("zone invalide : {area:?} (france ou numéro de département)");
    }
    Ok(())
}

/// Nom sous lequel un index est publié : ses zones, ses variantes, puis la
/// version du format que lit ce programme, comme
/// `france-with-ids-history-v4.bin.gz`. Un programme d'un autre format
/// cherche donc un autre fichier.
pub fn prebuilt_name(flavor: Flavor, areas: &[String], history: bool) -> Result<String> {
    let areas: Vec<&str> = areas.iter().map(|a| a.trim()).collect();
    areas.iter().try_for_each(|a| check_area(a))?;
    if areas.is_empty() {
        bail!("aucune zone");
    }
    let ids = if flavor == Flavor::WithIds { "-with-ids" } else { "" };
    let history = if history { "-history" } else { "" };
    Ok(format!("{}{ids}{history}-v{}.bin.gz", areas.join("-"), crate::format::VERSION))
}

/// Nom local d'une URL : son dernier segment, sans paramètres.
fn file_name(url: &str) -> Result<String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("URL non HTTP : {url}");
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    let name = path.rsplit('/').next().unwrap_or("");
    if name.is_empty() || name.starts_with('.') || name.contains('\\') || name == MANIFEST || name.ends_with(".part") {
        bail!("impossible de tirer un nom de fichier de {url}");
    }
    Ok(name.to_string())
}

/// Version d'un fichier distant, telle que l'annoncent ses en-têtes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// URL du fichier : une autre URL est une autre version.
    pub url: String,
    /// En-tête `ETag`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// En-tête `Last-Modified`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Taille en octets (`Content-Length`, ou total de `Content-Range`) ;
    /// celle du fichier reçu après un téléchargement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl Version {
    /// Même contenu ? L'ETag fait foi s'il est connu des deux côtés ; sinon la
    /// date, qui doit alors être connue, et la taille si elle l'est des deux
    /// côtés (certains serveurs ne la donnent pas en réponse à HEAD). Dans le
    /// doute, non.
    pub fn same_as(&self, other: &Version) -> bool {
        if self.url != other.url {
            return false;
        }
        match (&self.etag, &other.etag) {
            (Some(a), Some(b)) => a == b,
            _ => {
                self.last_modified.is_some()
                    && self.last_modified == other.last_modified
                    && (self.size.is_none() || other.size.is_none() || self.size == other.size)
            }
        }
    }

    fn from_response<B>(url: &str, resp: &ureq::http::Response<B>) -> Self {
        let h = resp.headers();
        let text = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        // Une réponse partielle donne la taille totale dans Content-Range.
        let size = match text("content-range") {
            Some(range) => range.rsplit('/').next().and_then(|t| t.parse().ok()),
            None => text("content-length").and_then(|l| l.parse().ok()),
        };
        Self { url: url.to_string(), etag: text("etag"), last_modified: text("last-modified"), size }
    }
}

/// Versions de fichiers, par nom : celles du dossier de téléchargement, ou
/// celles dont un index est issu.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Version de chaque fichier, par nom local.
    pub files: BTreeMap<String, Version>,
}

impl Manifest {
    /// Lit un manifeste ; vide s'il n'existe pas.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("lecture de {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("lecture de {}", path.display())),
        }
    }

    /// Écrit le manifeste d'un coup (fichier temporaire puis renommage).
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = with_suffix(path, ".tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?).with_context(|| format!("écriture de {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("écriture de {}", path.display()))
    }

    /// Mêmes fichiers, dans la même version ?
    pub fn same_as(&self, other: &Manifest) -> bool {
        self.files.len() == other.files.len() && self.files.iter().all(|(name, v)| other.files.get(name).is_some_and(|o| v.same_as(o)))
    }
}

/// Manifeste des fichiers dont est issu l'index `index`.
pub fn index_manifest_path(index: &Path) -> PathBuf {
    with_suffix(index, ".source.json")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Étapes d'un téléchargement, pour en afficher l'avancement.
#[derive(Debug)]
pub enum Event<'a> {
    /// Fichier facultatif absent de la source.
    Unavailable {
        /// Nom local du fichier.
        name: &'a str,
    },
    /// Déjà présent dans la même version.
    UpToDate {
        /// Nom local du fichier.
        name: &'a str,
    },
    /// Début ou reprise du transfert d'un fichier.
    Start {
        /// Nom local du fichier.
        name: &'a str,
        /// Taille totale, si le serveur l'annonce.
        total: Option<u64>,
        /// Octets déjà reçus lors d'une tentative précédente (0 : depuis le
        /// début).
        resumed_from: u64,
    },
    /// Avancement : tous les 8 Mio environ, et à la fin du transfert.
    Progress {
        /// Nom local du fichier.
        name: &'a str,
        /// Octets reçus, reprise comprise.
        done: u64,
        /// Taille totale, si le serveur l'annonce.
        total: Option<u64>,
    },
    /// Étape de la mise à jour de l'historique des adresses disparues,
    /// hormis ses téléchargements, qui sont des étapes comme les autres.
    History(&'a crate::history::Event<'a>),
    /// Fichier facultatif disparu de la source : retiré du dossier et du
    /// manifeste.
    Removed {
        /// Nom local du fichier.
        name: &'a str,
    },
    /// Erreur passagère (réseau, 429, 5xx) : nouvelle tentative après une
    /// pause.
    Retry {
        /// Nom local du fichier.
        name: &'a str,
        /// Erreur de la tentative échouée.
        error: &'a anyhow::Error,
    },
    /// Fichier reçu en entier et mis en place.
    Done {
        /// Nom local du fichier.
        name: &'a str,
    },
}

/// État d'un fichier par rapport à une référence (dossier ou index).
#[derive(Clone, Debug)]
pub struct FileCheck {
    /// Fichier de la source.
    pub file: RemoteFile,
    /// Version publiée ; `None` pour un fichier facultatif absent.
    pub remote: Option<Version>,
    /// Version de la référence.
    pub local: Option<Version>,
}

impl FileCheck {
    /// Différent de la référence : autre version, fichier absent de la
    /// référence, ou fichier facultatif disparu de la source.
    pub fn changed(&self) -> bool {
        match (&self.remote, &self.local) {
            (Some(r), Some(l)) => !r.same_as(l),
            (None, None) => false,
            _ => true,
        }
    }
}

/// Client HTTP (proxy pris dans `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`).
#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// Client avec des délais de 30 s pour se connecter, de 60 s pour la
    /// réponse et entre deux lectures.
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(concat!("banlite/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build();
        Self { agent: config.into() }
    }

    /// Version publiée d'un fichier, sans le télécharger ; `None` s'il
    /// n'existe pas (404, 410). Les erreurs passagères sont retentées.
    pub fn head(&self, url: &str) -> Result<Option<Version>> {
        retrying(&mut (), |_| self.head_once(url), |_, _| {})
    }

    /// Texte d'une page (la liste des publications archivées, par exemple).
    /// Les erreurs passagères sont retentées.
    pub fn text(&self, url: &str) -> Result<String> {
        retrying(
            &mut (),
            |_| {
                let resp = self.agent.get(url).call().with_context(|| format!("GET {url}"))?;
                match resp.status().as_u16() {
                    200..=299 => resp.into_body().read_to_string().with_context(|| format!("lecture de {url}")),
                    s => Err(status_error(&format!("GET {url}"), &resp, s)),
                }
            },
            |_, _| {},
        )
    }

    fn head_once(&self, url: &str) -> Result<Option<Version>> {
        let resp = self.agent.head(url).call().with_context(|| format!("HEAD {url}"))?;
        match resp.status().as_u16() {
            200..=299 => Ok(Some(Version::from_response(url, &resp))),
            404 | 410 => Ok(None),
            s => Err(status_error(&format!("HEAD {url}"), &resp, s)),
        }
    }

    /// Version publiée d'un fichier de la source ; erreur si ce fichier,
    /// obligatoire, manque.
    fn remote(&self, file: &RemoteFile, progress: &mut dyn FnMut(Event)) -> Result<Option<Version>> {
        let v = retrying(progress, |_| self.head_once(&file.url), |p, e| p(Event::Retry { name: &file.name, error: e }))?;
        if v.is_none() && !file.optional {
            bail!("{} introuvable", file.url);
        }
        Ok(v)
    }

    /// Compare la source à une référence : le manifeste du dossier de
    /// téléchargement ou celui d'un index. Ne télécharge rien.
    pub fn check(&self, source: &Source, reference: &Manifest) -> Result<Vec<FileCheck>> {
        source
            .files
            .iter()
            .map(|f| Ok(FileCheck { file: f.clone(), remote: self.remote(f, &mut |_| {})?, local: reference.files.get(&f.name).cloned() }))
            .collect()
    }

    /// Télécharge dans `dir` les fichiers absents ou dont une nouvelle version
    /// est publiée (tous avec `force`) et renvoie les fichiers présents. Un
    /// téléchargement interrompu reprend où il s'était arrêté.
    pub fn download(&self, source: &Source, dir: &Path, force: bool, progress: &mut dyn FnMut(Event)) -> Result<Vec<Fetched>> {
        fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
        let manifest_path = dir.join(MANIFEST);
        let mut manifest = Manifest::load(&manifest_path)?;
        let mut fetched = Vec::new();
        for file in &source.files {
            let name = file.name.as_str();
            let Some(remote) = self.remote(file, progress)? else {
                // Disparu de la source : il ne doit plus compter comme présent,
                // sinon `check` signalerait une mise à jour sans fin.
                if manifest.files.remove(name).is_some() {
                    for path in [dir.join(name), with_suffix(&dir.join(name), ".part"), with_suffix(&dir.join(name), ".part.json")] {
                        match fs::remove_file(&path) {
                            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                                return Err(e).with_context(|| format!("suppression de {}", path.display()));
                            }
                            _ => {}
                        }
                    }
                    manifest.save(&manifest_path)?;
                    progress(Event::Removed { name });
                } else {
                    progress(Event::Unavailable { name });
                }
                continue;
            };
            let path = dir.join(name);
            let present =
                manifest.files.get(name).filter(|local| local.same_as(&remote) && fs::metadata(&path).is_ok_and(|m| local.size.is_none_or(|s| s == m.len())));
            if let (Some(local), false) = (present, force) {
                progress(Event::UpToDate { name });
                fetched.push(Fetched { name: name.to_string(), path, version: local.clone(), downloaded: false });
                continue;
            }
            let version = self.fetch(file, &remote, &path, progress)?;
            manifest.files.insert(name.to_string(), version.clone());
            manifest.save(&manifest_path)?;
            progress(Event::Done { name });
            fetched.push(Fetched { name: name.to_string(), path, version, downloaded: true });
        }
        Ok(fetched)
    }

    /// Télécharge un fichier ; après une coupure, la tentative suivante
    /// reprend où la précédente s'était arrêtée.
    fn fetch(&self, file: &RemoteFile, remote: &Version, dest: &Path, progress: &mut dyn FnMut(Event)) -> Result<Version> {
        retrying(progress, |p| self.fetch_once(file, remote, dest, p), |p, e| p(Event::Retry { name: &file.name, error: e }))
    }

    /// Une tentative : le contenu s'écrit dans `<nom>.part`, avec sa version
    /// dans `<nom>.part.json`, puis remplace le fichier une fois complet.
    fn fetch_once(&self, file: &RemoteFile, remote: &Version, dest: &Path, progress: &mut dyn FnMut(Event)) -> Result<Version> {
        let part = with_suffix(dest, ".part");
        let part_meta = with_suffix(dest, ".part.json");
        let name = file.name.as_str();

        // Reprise possible si le début déjà reçu est celui de la version publiée.
        let mut from = match (fs::metadata(&part), read_version(&part_meta)) {
            (Ok(m), Some(v)) if v.same_as(remote) && remote.size.is_none_or(|s| m.len() <= s) => m.len(),
            _ => 0,
        };
        let (resp, version) = loop {
            let mut req = self.agent.get(&file.url);
            if from > 0 {
                req = req.header("Range", format!("bytes={from}-"));
            }
            let resp = req.call().with_context(|| format!("GET {}", file.url))?;
            let version = Version::from_response(&file.url, &resp);
            match resp.status().as_u16() {
                // Reprise refusée par le serveur, ou fichier changé entre-temps :
                // on repart du début.
                206 if from > 0 && (!version.same_as(remote) || range_start(&resp) != Some(from)) => from = 0,
                206 if from > 0 => break (resp, version),
                200 => {
                    from = 0;
                    break (resp, version);
                }
                // Déjà complet : la plage demandée commence à la fin.
                416 if from > 0 && remote.size == Some(from) => {
                    return finish(&part, &part_meta, dest, from, remote.clone());
                }
                // Plage refusée : on repart du début.
                416 if from > 0 => from = 0,
                s => return Err(status_error(&format!("GET {}", file.url), &resp, s)),
            }
        };

        let mut out = if from > 0 {
            OpenOptions::new().append(true).open(&part)
        } else {
            fs::write(&part_meta, serde_json::to_vec(&version)?).with_context(|| format!("écriture de {}", part_meta.display()))?;
            File::create(&part)
        }
        .with_context(|| format!("écriture de {}", part.display()))?;

        let total = version.size;
        progress(Event::Start { name, total, resumed_from: from });
        let mut reader = resp.into_body().into_reader();
        let mut buf = vec![0u8; 1 << 20];
        let mut done = from;
        let mut reported = done;
        loop {
            let n = reader.read(&mut buf).with_context(|| format!("lecture de {}", file.url))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).with_context(|| format!("écriture de {}", part.display()))?;
            done += n as u64;
            if done - reported >= 8 << 20 {
                progress(Event::Progress { name, done, total });
                reported = done;
            }
        }
        out.sync_all()?;
        drop(out);
        progress(Event::Progress { name, done, total });
        if let Some(t) = total
            && done != t
        {
            // Connexion close trop tôt : la tentative suivante reprend à `done`.
            return Err(Transient { message: format!("{} : {done} octets reçus sur {t}", file.url), retry_after: None }.into());
        }
        finish(&part, &part_meta, dest, done, version)
    }
}

/// Fichier complet : il remplace l'ancien.
fn finish(part: &Path, part_meta: &Path, dest: &Path, size: u64, mut version: Version) -> Result<Version> {
    fs::rename(part, dest).with_context(|| format!("écriture de {}", dest.display()))?;
    let _ = fs::remove_file(part_meta);
    version.size = Some(size);
    Ok(version)
}

fn read_version(path: &Path) -> Option<Version> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn range_start<B>(resp: &ureq::http::Response<B>) -> Option<u64> {
    let range = resp.headers().get("content-range")?.to_str().ok()?;
    range.strip_prefix("bytes ")?.split('-').next()?.parse().ok()
}

/// Erreur passagère du serveur ou du transfert, à retenter.
#[derive(Debug)]
struct Transient {
    message: String,
    /// Délai demandé par le serveur (`Retry-After` en secondes).
    retry_after: Option<Duration>,
}

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Transient {}

/// Erreur d'un statut HTTP inattendu : passagère pour 408, 425, 429 et les
/// erreurs 500, 502, 503 et 504, définitive sinon.
fn status_error<B>(what: &str, resp: &ureq::http::Response<B>, status: u16) -> anyhow::Error {
    let message = format!("{what} : statut {status}");
    if matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504) {
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok())
            .map(|s: u64| Duration::from_secs(s).min(MAX_RETRY_AFTER));
        Transient { message, retry_after }.into()
    } else {
        anyhow::anyhow!(message)
    }
}

/// Une nouvelle tentative a-t-elle du sens ? Oui pour une coupure ou un délai
/// dépassé (transport), une réponse incomplète, un 429 ou un 5xx passager.
fn transient(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.is::<Transient>() || c.is::<std::io::Error>() || c.downcast_ref::<ureq::Error>().is_some_and(|u| !matches!(u, ureq::Error::StatusCode(_))))
}

/// Appelle `f` jusqu'à ATTEMPTS fois tant que l'erreur est passagère, en
/// prévenant `on_retry` avant chaque pause. `ctx` (l'avancement) est prêté
/// tour à tour à l'un et à l'autre.
fn retrying<C: ?Sized, T>(ctx: &mut C, mut f: impl FnMut(&mut C) -> Result<T>, mut on_retry: impl FnMut(&mut C, &anyhow::Error)) -> Result<T> {
    let mut attempt = 1;
    loop {
        match f(ctx) {
            Err(e) if attempt < ATTEMPTS && transient(&e) => {
                on_retry(ctx, &e);
                let pause = e.chain().find_map(|c| c.downcast_ref::<Transient>()?.retry_after).unwrap_or(Duration::from_secs(1 << attempt));
                std::thread::sleep(pause);
                attempt += 1;
            }
            r => return r,
        }
    }
}

/// Fichier présent dans le dossier de téléchargement.
#[derive(Clone, Debug)]
pub struct Fetched {
    /// Nom local du fichier.
    pub name: String,
    /// Chemin du fichier dans le dossier de téléchargement.
    pub path: PathBuf,
    /// Version présente.
    pub version: Version,
    /// Téléchargé par cet appel (sinon, déjà présent dans cette version).
    pub downloaded: bool,
}

/// Résultat de [`update`].
#[derive(Debug)]
pub struct Updated {
    /// Fichiers présents, dans l'ordre de la source (sans les facultatifs
    /// absents). Aucun pour un index déjà construit : son archive ne reste
    /// pas.
    pub files: Vec<Fetched>,
    /// Statistiques de construction si l'index a été reconstruit.
    pub built: Option<crate::build::BuildStats>,
    /// L'index déjà construit mis en place, s'il y en a eu un nouveau
    /// ([`Source::prebuilt`]).
    pub prebuilt: Option<Prebuilt>,
}

impl Updated {
    /// L'index a-t-il été remplacé, construit ici ou déjà construit ?
    pub fn changed(&self) -> bool {
        self.built.is_some() || self.prebuilt.is_some()
    }
}

/// Index déjà construit mis en place par [`update`].
#[derive(Clone, Debug)]
pub struct Prebuilt {
    /// Version du fichier publié (sa date est celle de sa publication).
    pub version: Version,
    /// Taille de l'index, une fois décompressé, en octets.
    pub bytes: u64,
}

/// Met l'index `index` à jour : télécharge ce qui a changé dans `dir`, puis
/// reconstruit l'index s'il n'est pas issu exactement de ces fichiers, si ce
/// programme ne sait pas le lire (format d'une autre version), ou avec
/// `force`. L'index est remplacé d'un coup : un serveur qui l'a ouvert
/// continue de servir l'ancien.
///
/// Si la source a un historique ([`Source::with_history`]), il est mis à
/// jour lui aussi, puis indexé avec les fichiers ; `force` ne le reprend
/// pas depuis le début.
///
/// Si la source est un index déjà construit ([`Source::prebuilt`]), il est
/// téléchargé dans `dir` et décompressé à la place de `index`, sauf s'il y
/// est déjà dans cette version ; son archive ne reste pas dans `dir`.
pub fn update(client: &Client, source: &Source, dir: &Path, index: &Path, force: bool, progress: &mut dyn FnMut(Event)) -> Result<Updated> {
    if source.prebuilt {
        return update_prebuilt(client, source, dir, index, force, progress);
    }
    let files = client.download(source, dir, force, progress)?;
    let mut current = Manifest { files: files.iter().map(|f| (f.name.clone(), f.version.clone())).collect() };
    let mut history = Vec::new();
    if let Some(h) = &source.history {
        let request = crate::history::Request { archive_url: &h.archive_url, areas: &h.areas, since: None, until: None, lieux_dits: h.lieux_dits };
        let summary = crate::history::update(client, &request, &h.dir, &mut |e| match e {
            crate::history::Event::Download { event, .. } => progress(event),
            e => progress(Event::History(&e)),
        })?;
        // Sa version : sa dernière publication et son nombre d'adresses ;
        // de même pour les lieux-dits, sous le nom de leur sous-dossier.
        let tracks = [(crate::history::HISTORY.to_string(), Some(&summary)), (crate::history::PLACES_DIR.to_string(), summary.places.as_deref())];
        for (name, track) in tracks {
            let Some(track) = track.filter(|t| t.path.exists()) else { continue };
            let etag = format!("{}/{}", track.publications.last().map_or("", String::as_str), track.gone);
            current.files.insert(name, Version { url: h.archive_url.clone(), etag: Some(etag), last_modified: None, size: None });
            history.push(track.path.clone());
        }
    }
    let built_from_path = index_manifest_path(index);
    let built_from = Manifest::load(&built_from_path)?;
    if !force && current.same_as(&built_from) && readable(index).is_ok() {
        return Ok(Updated { files, built: None, prebuilt: None });
    }
    let paths: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).chain(history).collect();
    let stats = crate::build::build(&paths, index)?;
    current.save(&built_from_path)?;
    Ok(Updated { files, built: Some(stats), prebuilt: None })
}

/// Ce programme sait-il lire cet index ? Non pour un fichier abîmé ou d'un
/// format d'une autre version.
fn readable(index: &Path) -> Result<()> {
    crate::index::Index::new(&crate::format::IndexFile::open(index)?).map(drop)
}

/// [`update`] pour un index déjà construit.
fn update_prebuilt(client: &Client, source: &Source, dir: &Path, index: &Path, force: bool, progress: &mut dyn FnMut(Event)) -> Result<Updated> {
    let [file] = source.files.as_slice() else { bail!("un index déjà construit est un fichier à lui seul") };
    let Some(published) = client.remote(&RemoteFile { optional: true, ..file.clone() }, progress)? else {
        bail!(
            "{} introuvable : aucun index publié pour ces zones et ces options, ou pour ce format d'index (version {}). À défaut, l'index se construit à partir de la BAN.",
            file.url,
            crate::format::VERSION
        );
    };
    let built_from_path = index_manifest_path(index);
    let in_place = Manifest::load(&built_from_path)?.files.get(&file.name).is_some_and(|v| v.same_as(&published));
    if !force && in_place && readable(index).is_ok() {
        return Ok(Updated { files: Vec::new(), built: None, prebuilt: None });
    }
    // Avant de télécharger : sans dossier où le mettre, l'index ne serait
    // pas écrit.
    if let Some(parent) = index.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("création de {}", parent.display()))?;
    }
    let fetched = client.download(source, dir, force, progress)?;
    let packed = fetched.first().with_context(|| format!("{} introuvable", file.url))?;
    let unpacked = unpack(&packed.path, index);
    // L'archive a servi : elle quitte le dossier et son manifeste. Abîmée,
    // elle sera ainsi téléchargée de nouveau à l'essai suivant.
    let manifest_path = dir.join(MANIFEST);
    let mut manifest = Manifest::load(&manifest_path)?;
    manifest.files.remove(&packed.name);
    manifest.save(&manifest_path)?;
    fs::remove_file(&packed.path).with_context(|| format!("suppression de {}", packed.path.display()))?;
    let bytes = unpacked?;
    Manifest { files: BTreeMap::from([(packed.name.clone(), packed.version.clone())]) }.save(&built_from_path)?;
    Ok(Updated { files: Vec::new(), built: None, prebuilt: Some(Prebuilt { version: packed.version.clone(), bytes }) })
}

/// Décompresse l'index publié `packed` (gzip) à la place de `index`, d'un
/// coup, et renvoie sa taille. Erreur, sans toucher à l'index en place, si
/// l'archive est abîmée (somme de contrôle) ou si ce programme ne sait pas
/// lire l'index qu'elle contient.
fn unpack(packed: &Path, index: &Path) -> Result<u64> {
    let mut name = index.file_name().context("chemin d'index sans nom de fichier")?.to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = index.with_file_name(name);
    let write = || -> Result<u64> {
        let input = File::open(packed).with_context(|| format!("ouverture de {}", packed.display()))?;
        // Comme pour les CSV : une archive en plusieurs membres (pigz, bgzip)
        // se lit en entier.
        let mut input = flate2::read::MultiGzDecoder::new(std::io::BufReader::with_capacity(1 << 20, input));
        let mut out = File::create(&tmp).with_context(|| format!("création de {}", tmp.display()))?;
        let bytes = std::io::copy(&mut input, &mut out).with_context(|| format!("décompression de {}", packed.display()))?;
        out.sync_all().with_context(|| format!("écriture de {}", tmp.display()))?;
        drop(out);
        readable(&tmp).with_context(|| format!("{} ne contient pas un index que ce programme sait lire", packed.display()))?;
        fs::rename(&tmp, index).with_context(|| format!("écriture de {}", index.display()))?;
        Ok(bytes)
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(etag: Option<&str>, lm: Option<&str>, size: Option<u64>) -> Version {
        Version { url: "u".into(), etag: etag.map(Into::into), last_modified: lm.map(Into::into), size }
    }

    #[test]
    fn versions() {
        assert!(v(Some("a"), None, None).same_as(&v(Some("a"), Some("x"), Some(1))));
        assert!(!v(Some("a"), Some("x"), Some(1)).same_as(&v(Some("b"), Some("x"), Some(1))));
        assert!(v(None, Some("x"), Some(1)).same_as(&v(Some("b"), Some("x"), Some(1))));
        assert!(!v(None, Some("x"), Some(1)).same_as(&v(None, Some("x"), Some(2))));
        assert!(!v(None, None, Some(1)).same_as(&v(None, None, Some(1))));
        assert!(v(None, Some("x"), None).same_as(&v(None, Some("x"), Some(1))));
    }

    #[test]
    fn ban_files() {
        let s = Source::ban("https://h/", Flavor::Csv, &["france".into()], true).unwrap();
        let names: Vec<_> = s.files.iter().map(|f| (f.url.as_str(), f.name.as_str(), f.optional)).collect();
        assert_eq!(
            names,
            [
                ("https://h/csv/adresses-france.csv.gz", "adresses-france.csv.gz", false),
                ("https://h/csv/lieux-dits-beta-france.csv.gz", "lieux-dits-beta-france.csv.gz", true)
            ]
        );
        let ids = Source::ban("https://h", Flavor::WithIds, &["46".into()], true).unwrap().with_urls(&["https://u/c.json".into()]).unwrap();
        let urls: Vec<_> = ids.files.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(
            urls,
            ["https://h/csv-with-ids/adresses-with-ids-46.csv.gz", "https://h/csv-with-ids/lieux-dits-with-ids-46-beta.csv.gz", "https://u/c.json"]
        );
        assert!(Source::ban("https://h", Flavor::Csv, &["../x".into()], false).is_err());
        assert!(Source::from_urls(&["https://h/a.csv?x=1".into()]).is_ok_and(|s| s.files[0].name == "a.csv"));
        assert!(Source::from_urls(&["https://h/".into()]).is_err());
        assert!(Source::from_urls(&["https://h/a/x.gz".into(), "https://h/b/x.gz".into()]).is_err());
        assert!(Source::from_urls(&["file:///etc/passwd".into()]).is_err());
        // Un fichier par défaut cède la place à un fichier de même nom déjà donné.
        let own = Source::from_urls(&["https://h/a.csv.gz".into(), "https://m/communes.json".into()]).unwrap();
        let s = own.clone().with_default_url(DEFAULT_COMMUNES_URL).unwrap();
        assert_eq!(s.files, own.files);
        let s = Source::from_urls(&["https://h/a.csv.gz".into()]).unwrap().with_default_url(DEFAULT_COMMUNES_URL).unwrap();
        assert_eq!(s.files.last().map(|f| (f.url.as_str(), f.optional)), Some((DEFAULT_COMMUNES_URL, false)));
    }
}
