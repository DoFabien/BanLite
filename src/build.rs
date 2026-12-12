//! Construction de l'index à partir des CSV de la BAN : adresses
//! (adresses-XX.csv[.gz]) et, facultativement, lieux-dits
//! (lieux-dits-beta-XX.csv[.gz]), reconnus à leur en-tête. Les variantes
//! « with-ids » de ces fichiers apportent les identifiants BAN (`banId`).
//! Un `communes.json` du découpage administratif d'Etalab, facultatif,
//! apporte la population des communes.
//!
//! Un historique des adresses disparues (`historique.csv.gz`, que tient
//! `banlite history`), facultatif lui aussi, ajoute les adresses que la BAN
//! ne publie plus. Celles dont la porte existe toujours sous un autre nom de
//! voie donnent à la voie actuelle son ancien nom, comme nom secondaire. Les
//! autres forment des voies à part, rangées après toutes les autres et
//! absentes de l'index spatial : le géocodage inverse ne les voit pas.

use crate::addr;
use crate::format::{PoolBuilder, Writer};
use crate::geo::{LocalMetric, to_micro};
use crate::index::{FIELD_SEC, FIELDS, HIST_SHADOW, KIND_LOCALITY, KIND_MUNICIPALITY, KIND_STREET, idf};
use crate::kdtree;
use crate::normalize::{canonical_rep, expansion, tokens};
use crate::varint;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

/// Bilan d'une construction d'index.
#[derive(Debug)]
pub struct BuildStats {
    /// Points d'adresse.
    pub addresses: usize,
    /// Voies : une par clé de voie et code postal.
    pub streets: usize,
    /// Entités communes : une par (commune, code postal), plus Paris, Lyon et
    /// Marseille entières.
    pub municipalities: usize,
    /// Lieux-dits.
    pub localities: usize,
    /// Termes distincts du dictionnaire.
    pub terms: usize,
    /// Lignes ignorées : coordonnées, numéro ou code postal illisibles, nom
    /// vide.
    pub skipped: usize,
    /// Adresses disparues indexées, d'après l'historique : elles ne
    /// comptent pas dans `addresses`, ni leurs voies dans `streets`.
    pub historical: usize,
    /// Lieux-dits disparus indexés, d'après l'historique des lieux-dits :
    /// ils ne comptent pas dans `localities`.
    pub historical_localities: usize,
    /// Anciens noms donnés à des voies actuelles, d'après l'historique.
    pub former_names: usize,
    /// Adresses et lieux-dits de l'historique écartés : publiés moins de
    /// trois semaines, d'une commune inconnue des adresses actuelles, ou
    /// illisibles.
    pub historical_skipped: usize,
    /// Taille du fichier d'index, en octets.
    pub bytes: u64,
}

struct Entity {
    kind: u8,
    name: String,
    key: String,
    commune: u32,
    postcode: u32,
    /// Ancienne commune (commune déléguée ou associée), ou NO_OLD.
    old: u32,
    /// Anciennes communes distinctes des adresses d'une voie (NO_OLD compris).
    olds: Vec<u32>,
    /// « (ancienne commune) » ajouté au nom affiché, hors jetons du nom : le
    /// nom de l'ancienne commune est déjà un nom secondaire.
    suffix: String,
    /// Identifiant BAN du toponyme (0 : inconnu).
    ban: u128,
    /// Noms secondaires : anciennes communes, libellés d'acheminement
    /// (repris par l'entité commune). Deux ou trois au plus, et des millions
    /// de voies : une liste, bien plus légère qu'un ensemble.
    alt: Vec<String>,
    /// Lieux-dits des adresses d'une voie (propres à la voie).
    places: BTreeSet<String>,
    /// Anciens noms de la voie, d'après l'historique. À part des autres
    /// noms secondaires : ils ne comptent pas dans la fréquence des termes.
    former: BTreeSet<String>,
    /// Position propre (lieux-dits) ; celle d'une voie vient de ses adresses.
    pos: Option<(i32, i32)>,
    /// Lieu-dit de l'historique : date (AAAAMMJJ) de sa dernière
    /// publication. 0 sinon ; une voie de l'historique tient la sienne de
    /// ses adresses.
    last: u32,
}

struct Row {
    ent: u32,
    num: u16,
    rep: u16,
    lon: i32,
    lat: i32,
    /// Rang de lecture de la ligne, qui retrouve son identifiant BAN dans
    /// `Collector::adr_ban` (à part : un u128 doublerait la taille de Row).
    src: u32,
}

/// Pas d'ancienne commune.
pub const NO_OLD: u32 = u32::MAX;

/// Une adresse de l'historique publiée moins longtemps (en jours, de sa
/// première à sa dernière publication) est écartée : une erreur vite
/// corrigée plus souvent qu'une adresse qui a existé.
const MIN_HISTORY_DAYS: i64 = 21;
/// Une adresse disparue est la même porte qu'une adresse actuelle de même
/// commune, de même numéro et de même indice à moins de cette distance (en
/// mètres) : sa voie a changé de nom, ou de graphie.
const SAME_DOOR_M: f64 = 30.0;
/// Jusqu'à cette distance, c'est encore la même porte si le nom d'une des
/// deux voies contient tous les mots de l'autre (« Lieu Dit Conte » devenu
/// « Conte », « Escazals » devenu « Route d'Escazals ») : l'adresse a été
/// replacée en même temps que renommée.
const RELATED_DOOR_M: f64 = 300.0;
/// Pour une voie disparue d'une seule adresse dont le nom n'a rien de
/// celui de la voie actuelle, la porte doit être celle-là même, à quelques
/// mètres près.
const SAME_POINT_M: f64 = 5.0;

/// Date `AAAA-MM-JJ` : sa forme entière AAAAMMJJ, et son rang en jours.
fn parse_date(s: &str) -> Option<(u32, i64)> {
    let mut parts = s.trim().splitn(3, '-').map(|p| p.parse::<u32>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y > 9999 {
        return None;
    }
    // Jours depuis une origine fixe (calendrier grégorien, année de mars à
    // février) : seule la différence entre deux dates sert.
    let (y2, m2) = if m <= 2 { (i64::from(y) - 1, i64::from(m) + 9) } else { (i64::from(y), i64::from(m) - 3) };
    let days = 365 * y2 + y2.div_euclid(4) - y2.div_euclid(100) + y2.div_euclid(400) + (153 * m2 + 2) / 5 + i64::from(d);
    Some((y * 10_000 + m * 100 + d, days))
}

/// Communes découpées en arrondissements municipaux : (code INSEE, nom,
/// codes des arrondissements, position de l'entité commune). La BAN ne
/// connaît que les arrondissements ; addok ajoute la commune entière, à la
/// position reprise ici de son export.
type Plm = (&'static str, &'static str, std::ops::RangeInclusive<u32>, (f64, f64));
const PLM: [Plm; 3] = [
    ("75056", "Paris", 75101..=75120, (2.347, 48.859)),
    ("69123", "Lyon", 69381..=69389, (4.835, 45.758)),
    ("13055", "Marseille", 13201..=13216, (5.405, 43.282)),
];

/// Identifiant BAN (UUID) en entier ; 0 si absent ou invalide.
fn parse_uuid(s: &str) -> u128 {
    let hex: String = s.chars().filter(|&c| c != '-').collect();
    if hex.len() == 32 { u128::from_str_radix(&hex, 16).unwrap_or(0) } else { 0 }
}

/// Ouvre un CSV BAN, compressé ou non.
pub fn open_csv(path: &Path) -> Result<csv::Reader<Box<dyn Read>>> {
    let file = File::open(path).with_context(|| format!("ouverture de {}", path.display()))?;
    let reader: Box<dyn Read> = if path.extension().is_some_and(|e| e == "gz") {
        Box::new(flate2::read::MultiGzDecoder::new(BufReader::with_capacity(1 << 20, file)))
    } else {
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    Ok(csv::ReaderBuilder::new().delimiter(b';').from_reader(reader))
}

/// Itère sur les lignes d'un CSV BAN. Les quelques octets UTF-8 invalides de
/// la BAN sont remplacés au lieu de faire échouer la lecture.
pub fn for_each_record(path: &Path, mut f: impl FnMut(&Columns, &csv::StringRecord) -> Result<()>) -> Result<()> {
    let mut rdr = open_csv(path)?;
    let cols = Columns::from_headers(rdr.headers()?)?;
    for_each_row(&mut rdr, path, |rec| f(&cols, rec))
}

pub(crate) fn for_each_row(rdr: &mut csv::Reader<Box<dyn Read>>, path: &Path, mut f: impl FnMut(&csv::StringRecord) -> Result<()>) -> Result<()> {
    for rec in rdr.byte_records() {
        let rec = rec.with_context(|| format!("lecture de {}", path.display()))?;
        f(&csv::StringRecord::from_byte_record_lossy(rec))?;
    }
    Ok(())
}

/// Colonne propre au fichier des adresses disparues (`banlite history`) :
/// date de la première publication où l'adresse figure.
pub const FIRST_PUBLICATION: &str = "premiere_publication";
/// De même : date de la dernière publication où l'adresse figure.
pub const LAST_PUBLICATION: &str = "derniere_publication";

/// Positions des colonnes utiles dans l'en-tête BAN.
pub struct Columns {
    /// `id` : identifiant de l'adresse ("75104_9191_00036_bis").
    pub id: usize,
    /// `numero` : numéro dans la voie.
    pub numero: usize,
    /// `rep` : indice de répétition ("bis", "A").
    pub rep: usize,
    /// `nom_voie` : nom de la voie, ou du lieu-dit qui en tient lieu.
    pub nom_voie: usize,
    /// `code_postal`.
    pub code_postal: usize,
    /// `code_insee` : code de la commune (de l'arrondissement à Paris, Lyon,
    /// Marseille).
    pub code_insee: usize,
    /// `nom_commune`.
    pub nom_commune: usize,
    /// `code_insee_ancienne_commune` : commune déléguée ou associée.
    pub code_ancienne_commune: usize,
    /// `nom_ancienne_commune`.
    pub nom_ancienne_commune: usize,
    /// `lon` : longitude en degrés (WGS84).
    pub lon: usize,
    /// `lat` : latitude en degrés (WGS84).
    pub lat: usize,
    /// `libelle_acheminement` : localité de distribution du courrier.
    pub libelle_acheminement: usize,
    /// Complément : lieu-dit ou hameau de l'adresse.
    pub nom_ld: usize,
    /// Identifiants BAN (adresse, toponyme, commune), dans les fichiers « with-ids ».
    pub ban: Option<[usize; 3]>,
}

impl Columns {
    /// Repère les colonnes dans l'en-tête ; erreur s'il en manque une, hors
    /// identifiants BAN.
    pub fn from_headers(h: &csv::StringRecord) -> Result<Self> {
        let col = |name: &str| h.iter().position(|c| c == name).with_context(|| format!("colonne {name} absente du CSV"));
        Ok(Self {
            id: col("id")?,
            numero: col("numero")?,
            rep: col("rep")?,
            nom_voie: col("nom_voie")?,
            code_postal: col("code_postal")?,
            code_insee: col("code_insee")?,
            nom_commune: col("nom_commune")?,
            code_ancienne_commune: col("code_insee_ancienne_commune")?,
            nom_ancienne_commune: col("nom_ancienne_commune")?,
            lon: col("lon")?,
            lat: col("lat")?,
            libelle_acheminement: col("libelle_acheminement")?,
            nom_ld: col("nom_ld")?,
            ban: (|| Some([col("id_ban_adresse").ok()?, col("id_ban_toponyme").ok()?, col("id_ban_commune").ok()?]))(),
        })
    }
}

/// Positions des colonnes du CSV des lieux-dits.
struct LocalityColumns {
    id: usize,
    nom: usize,
    code_postal: usize,
    code_insee: usize,
    nom_commune: usize,
    code_ancienne_commune: usize,
    nom_ancienne_commune: usize,
    lon: usize,
    lat: usize,
    /// Identifiants BAN (toponyme, commune), dans les fichiers « with-ids ».
    ban: Option<[usize; 2]>,
}

impl LocalityColumns {
    /// None si l'en-tête n'est pas celui des lieux-dits.
    fn from_headers(h: &csv::StringRecord) -> Option<Self> {
        let col = |name: &str| h.iter().position(|c| c == name);
        Some(Self {
            nom: col("nom_lieu_dit")?,
            id: col("id")?,
            code_postal: col("code_postal")?,
            code_insee: col("code_insee")?,
            nom_commune: col("nom_commune")?,
            code_ancienne_commune: col("code_insee_ancienne_commune")?,
            nom_ancienne_commune: col("nom_ancienne_commune")?,
            lon: col("lon")?,
            lat: col("lat")?,
            ban: (|| Some([col("id_ban_toponyme")?, col("id_ban_commune")?]))(),
        })
    }
}

/// Clé de voie : l'identifiant BAN sans le numéro ni l'indice ("75104_9191").
pub fn street_key(id: &str) -> &str {
    match id.match_indices('_').nth(1) {
        Some((i, _)) => &id[..i],
        None => id,
    }
}

/// Longitude en degrés ; au-delà de 180, ce n'en est pas une (coordonnées
/// projetées par erreur, par exemple).
fn parse_lon(s: &str) -> Option<i32> {
    s.parse::<f64>().ok().filter(|v| v.abs() <= 180.0).map(to_micro)
}

/// Latitude en degrés, pôles exclus : au-delà, ce n'en est pas une.
fn parse_lat(s: &str) -> Option<i32> {
    s.parse::<f64>().ok().filter(|v| v.abs() < 90.0).map(to_micro)
}

/// Accumulateur des lignes BAN, regroupées par voie et par commune.
#[derive(Default)]
struct Collector {
    com_index: HashMap<String, u32>,
    com_insee: Vec<String>,
    com_names: Vec<String>,
    com_ban: Vec<u128>,
    old_index: HashMap<String, u32>,
    old_insee: Vec<String>,
    old_names: Vec<String>,
    /// Commune où chaque ancienne commune a été lue en premier.
    old_parent: Vec<u32>,
    /// Historique : voies des adresses disparues (une par commune, code
    /// postal et nom normalisé), leurs adresses (`ent` et `src` propres à
    /// l'historique) et la date de dernière publication de chacune, par
    /// rang de lecture.
    hist_ents: Vec<Entity>,
    hist_index: HashMap<String, u32>,
    hist_rows: Vec<Row>,
    hist_last: Vec<u32>,
    hist_skipped: usize,
    /// Noms des voies et des lieux-dits actuels, par commune : calculés au
    /// premier lieu-dit de l'historique.
    current_names: Option<HashSet<(u32, String)>>,
    /// Un identifiant BAN de voie, de lieu-dit ou de commune est connu.
    has_ban: bool,
    /// Identifiants BAN des adresses, par rang de lecture (vide si aucune
    /// adresse n'en a).
    adr_ban: Vec<u128>,
    ents: Vec<Entity>,
    ent_index: HashMap<String, u32>,
    rep_index: HashMap<String, u16>,
    reps: Vec<String>,
    rows: Vec<Row>,
    lookup: String,
    skipped: usize,
}

impl Collector {
    fn commune(&mut self, insee: &str, name: &str) -> u32 {
        if let Some(&i) = self.com_index.get(insee) {
            return i;
        }
        let i = self.com_insee.len() as u32;
        self.com_insee.push(insee.to_string());
        self.com_names.push(name.to_string());
        self.com_ban.push(0);
        self.com_index.insert(insee.to_string(), i);
        i
    }

    /// Ancienne commune (code INSEE, nom) d'une ligne de la commune
    /// `commune`, ou NO_OLD si absente.
    fn old_commune(&mut self, insee: &str, name: &str, commune: u32) -> u32 {
        if insee.is_empty() || name.is_empty() {
            return NO_OLD;
        }
        if let Some(&i) = self.old_index.get(insee) {
            return i;
        }
        let i = self.old_insee.len() as u32;
        self.old_insee.push(insee.to_string());
        self.old_names.push(name.to_string());
        self.old_parent.push(commune);
        self.old_index.insert(insee.to_string(), i);
        i
    }

    /// Numéro provisoire d'un indice de répétition. Le champ rep de la BAN
    /// contient des espaces parasites ("bis "). Sa casse est gardée ("6A"),
    /// comme dans les réponses d'addok.
    fn rep(&mut self, rep: &str) -> Result<u16> {
        let rep = rep.trim();
        if let Some(&r) = self.rep_index.get(rep) {
            return Ok(r);
        }
        let r = u16::try_from(self.reps.len() + 1).context("trop d'indices de répétition distincts")?;
        self.reps.push(rep.to_string());
        self.rep_index.insert(rep.to_string(), r);
        Ok(r)
    }

    /// Identifiant BAN d'une commune, s'il est donné.
    fn commune_ban(&mut self, commune: u32, ban: u128) {
        if ban != 0 {
            self.com_ban[commune as usize] = ban;
            self.has_ban = true;
        }
    }

    fn add_locality(&mut self, c: &LocalityColumns, rec: &csv::StringRecord) {
        let (Some(lon), Some(lat), Ok(postcode)) = (parse_lon(&rec[c.lon]), parse_lat(&rec[c.lat]), rec[c.code_postal].parse::<u32>()) else {
            self.skipped += 1;
            return;
        };
        if rec[c.nom].trim().is_empty() {
            self.skipped += 1;
            return;
        }
        let commune = self.commune(&rec[c.code_insee], &rec[c.nom_commune]);
        let old = self.old_commune(&rec[c.code_ancienne_commune], &rec[c.nom_ancienne_commune], commune);
        let alt = std::iter::once(&rec[c.nom_ancienne_commune]).filter(|s| !s.is_empty()).map(str::to_string).collect();
        let ban = c.ban.map_or(0, |[t, com]| {
            self.commune_ban(commune, parse_uuid(&rec[com]));
            parse_uuid(&rec[t])
        });
        self.has_ban |= ban != 0;
        self.ents.push(Entity {
            kind: KIND_LOCALITY,
            name: rec[c.nom].to_string(),
            key: rec[c.id].to_string(),
            commune,
            postcode,
            old,
            olds: vec![old],
            suffix: String::new(),
            ban,
            alt,
            places: BTreeSet::new(),
            former: BTreeSet::new(),
            pos: Some((lon, lat)),
            last: 0,
        });
    }

    fn add(&mut self, c: &Columns, rec: &csv::StringRecord) -> Result<()> {
        let parsed = (parse_lon(&rec[c.lon]), parse_lat(&rec[c.lat]), rec[c.numero].parse::<u16>(), rec[c.code_postal].parse::<u32>());
        let (Some(lon), Some(lat), Ok(num), Ok(postcode)) = parsed else {
            self.skipped += 1;
            return Ok(());
        };
        if rec[c.nom_voie].trim().is_empty() {
            self.skipped += 1;
            return Ok(());
        }
        let commune = self.commune(&rec[c.code_insee], &rec[c.nom_commune]);
        let old = self.old_commune(&rec[c.code_ancienne_commune], &rec[c.nom_ancienne_commune], commune);
        let [ban, street_ban, com_ban] = c.ban.map_or([0; 3], |cols| cols.map(|i| parse_uuid(&rec[i])));
        self.commune_ban(commune, com_ban);
        // Celui de l'adresse est noté à part, dans adr_ban.
        self.has_ban |= street_ban != 0;
        let key = street_key(&rec[c.id]);
        self.lookup.clear();
        self.lookup.push_str(key);
        self.lookup.push('|');
        self.lookup.push_str(&rec[c.code_postal]);
        let ent = match self.ent_index.get(&self.lookup) {
            Some(&e) => e,
            None => {
                let e = self.ents.len() as u32;
                self.ents.push(Entity {
                    kind: KIND_STREET,
                    name: rec[c.nom_voie].to_string(),
                    key: key.to_string(),
                    commune,
                    postcode,
                    old,
                    olds: Vec::new(),
                    suffix: String::new(),
                    ban: street_ban,
                    alt: Vec::new(),
                    places: BTreeSet::new(),
                    former: BTreeSet::new(),
                    pos: None,
                    last: 0,
                });
                self.ent_index.insert(self.lookup.clone(), e);
                e
            }
        };
        let e = &mut self.ents[ent as usize];
        // Première ancienne commune et premier identifiant connus de la voie.
        if e.old == NO_OLD {
            e.old = old;
        }
        if !e.olds.contains(&old) {
            e.olds.push(old);
        }
        if e.ban == 0 {
            e.ban = street_ban;
        }
        for field in [c.nom_ancienne_commune, c.libelle_acheminement] {
            if !rec[field].is_empty() && !e.alt.iter().any(|a| a == &rec[field]) {
                e.alt.push(rec[field].to_string());
            }
        }
        let place = &rec[c.nom_ld];
        if !place.is_empty() && !e.places.contains(place) && !place.eq_ignore_ascii_case(&rec[c.nom_voie]) {
            e.places.insert(place.to_string());
        }
        let rep = self.rep(&rec[c.rep])?;
        let src = u32::try_from(self.rows.len()).context("trop d'adresses")?;
        if ban != 0 {
            // Entrées sans identifiant (autres fichiers, lignes sans) : 0.
            self.adr_ban.resize(self.rows.len(), 0);
            self.adr_ban.push(ban);
        }
        self.rows.push(Row { ent, num, rep, lon, lat, src });
        Ok(())
    }

    /// Ajoute une adresse disparue ; `dates` : colonnes de sa première et de
    /// sa dernière publication. À appeler une fois toutes les adresses
    /// actuelles lues : sa commune doit être connue d'elles, sous son code
    /// ou comme ancienne commune (elle est alors placée dans la commune
    /// nouvelle). Les adresses publiées trop brièvement sont écartées.
    fn add_history(&mut self, c: &Columns, dates: (usize, usize), rec: &csv::StringRecord) -> Result<()> {
        let parsed = (parse_lon(&rec[c.lon]), parse_lat(&rec[c.lat]), rec[c.numero].parse::<u16>(), rec[c.code_postal].parse::<u32>());
        let (Some(lon), Some(lat), Ok(num), Ok(postcode)) = parsed else {
            self.hist_skipped += 1;
            return Ok(());
        };
        let (Some((_, since)), Some((last, until))) = (parse_date(&rec[dates.0]), parse_date(&rec[dates.1])) else {
            self.hist_skipped += 1;
            return Ok(());
        };
        let name = tokens(&rec[c.nom_voie]).join(" ");
        let insee = &rec[c.code_insee];
        let place = match self.com_index.get(insee) {
            Some(&commune) => Some((commune, self.old_index.get(&rec[c.code_ancienne_commune]).copied().unwrap_or(NO_OLD))),
            None => self.old_index.get(insee).map(|&old| (self.old_parent[old as usize], old)),
        };
        let Some((commune, old)) = place.filter(|_| !name.is_empty() && until - since >= MIN_HISTORY_DAYS) else {
            self.hist_skipped += 1;
            return Ok(());
        };
        self.lookup.clear();
        self.lookup.push_str(&format!("{commune}|{postcode}|{name}"));
        let ent = match self.hist_index.get(&self.lookup) {
            Some(&e) => e,
            None => {
                let e = self.hist_ents.len() as u32;
                self.hist_ents.push(Entity {
                    kind: KIND_STREET,
                    name: rec[c.nom_voie].to_string(),
                    key: street_key(&rec[c.id]).to_string(),
                    commune,
                    postcode,
                    old,
                    olds: Vec::new(),
                    suffix: String::new(),
                    ban: 0,
                    alt: Vec::new(),
                    places: BTreeSet::new(),
                    former: BTreeSet::new(),
                    pos: None,
                    last: 0,
                });
                self.hist_index.insert(self.lookup.clone(), e);
                e
            }
        };
        // Comme pour une adresse actuelle : trouvée aussi par le nom de son
        // ancienne commune et par son libellé d'acheminement ; et par celui
        // de sa commune d'alors, si elle a fusionné depuis.
        let merged = (!self.com_index.contains_key(insee)).then_some(c.nom_commune);
        for field in [Some(c.nom_ancienne_commune), Some(c.libelle_acheminement), merged].into_iter().flatten() {
            let alt = &mut self.hist_ents[ent as usize].alt;
            if !rec[field].is_empty() && !alt.iter().any(|a| a == &rec[field]) {
                alt.push(rec[field].to_string());
            }
        }
        let place = &rec[c.nom_ld];
        if !place.is_empty() && !place.eq_ignore_ascii_case(&rec[c.nom_voie]) {
            self.hist_ents[ent as usize].places.insert(place.to_string());
        }
        let rep = self.rep(&rec[c.rep])?;
        let src = u32::try_from(self.hist_last.len()).context("trop d'adresses")?;
        self.hist_rows.push(Row { ent, num, rep, lon, lat, src });
        self.hist_last.push(last);
        Ok(())
    }

    /// Ajoute un lieu-dit disparu, comme [`Self::add_history`] une adresse.
    /// Il n'a pas disparu si une voie ou un lieu-dit actuel de sa commune
    /// porte son nom : la commune en a fait une voie, ou l'a gardé.
    fn add_gone_locality(&mut self, c: &LocalityColumns, dates: (usize, usize), rec: &csv::StringRecord) {
        let parsed = (parse_lon(&rec[c.lon]), parse_lat(&rec[c.lat]), rec[c.code_postal].parse::<u32>());
        let dates = (parse_date(&rec[dates.0]), parse_date(&rec[dates.1]));
        let ((Some(lon), Some(lat), Ok(postcode)), (Some((_, since)), Some((last, until)))) = (parsed, dates) else {
            self.hist_skipped += 1;
            return;
        };
        let name = tokens(&rec[c.nom]).join(" ");
        let insee = &rec[c.code_insee];
        let place = match self.com_index.get(insee) {
            Some(&commune) => Some((commune, self.old_index.get(&rec[c.code_ancienne_commune]).copied().unwrap_or(NO_OLD))),
            None => self.old_index.get(insee).map(|&old| (self.old_parent[old as usize], old)),
        };
        let Some((commune, old)) = place.filter(|_| !name.is_empty() && until - since >= MIN_HISTORY_DAYS) else {
            self.hist_skipped += 1;
            return;
        };
        let ents = &self.ents;
        let names = self.current_names.get_or_insert_with(|| ents.iter().map(|e| (e.commune, tokens(&e.name).join(" "))).collect());
        let key = format!("lieu-dit|{commune}|{name}");
        if names.contains(&(commune, name)) || self.hist_index.contains_key(&key) {
            return;
        }
        // Trouvé aussi par le nom de son ancienne commune, ou de sa commune
        // d'alors si elle a fusionné depuis.
        let merged = (!self.com_index.contains_key(insee)).then_some(c.nom_commune);
        let mut alt: Vec<String> =
            [Some(c.nom_ancienne_commune), merged].into_iter().flatten().map(|field| &rec[field]).filter(|s| !s.is_empty()).map(str::to_string).collect();
        alt.dedup();
        self.hist_index.insert(key, self.hist_ents.len() as u32);
        self.hist_ents.push(Entity {
            kind: KIND_LOCALITY,
            name: rec[c.nom].to_string(),
            key: rec[c.id].to_string(),
            commune,
            postcode,
            old,
            olds: vec![old],
            suffix: String::new(),
            ban: 0,
            alt,
            places: BTreeSet::new(),
            former: BTreeSet::new(),
            pos: Some((lon, lat)),
            last,
        });
    }

    /// Rapproche l'historique des adresses actuelles, puis dit de chaque
    /// voie restante de l'historique si elle existe toujours : une voie
    /// actuelle de sa commune porte son nom, ou vient de le recevoir comme
    /// ancien nom. Renvoie ces drapeaux et le nombre d'anciens noms donnés à
    /// des voies actuelles.
    ///
    /// Une adresse disparue dont la porte existe toujours (même commune,
    /// même numéro, même indice, à moins de `SAME_DOOR_M`, ou de
    /// `RELATED_DOOR_M` sous un nom apparenté) n'a pas disparu si le nom de
    /// sa voie, lui, n'existe plus : la voie a changé de nom. Quand c'est le
    /// cas de la majorité des adresses d'une voie de l'historique, vers une
    /// même voie actuelle, celle-ci reçoit l'ancien nom et ces adresses ne
    /// sont pas indexées une seconde fois. Sous un nom apparenté, elles ne
    /// le sont jamais : les mots de l'ancien nom mènent déjà à l'adresse
    /// actuelle.
    fn settle_history(&mut self) -> (Vec<bool>, usize) {
        /// Porte actuelle d'une adresse disparue : sa voie, et si c'est la
        /// même à coup sûr (au même point, ou sous un nom apparenté).
        #[derive(Clone, Copy)]
        struct Door {
            street: u32,
            related: bool,
            sure: bool,
        }
        let Self { rows, ents, reps, hist_ents, hist_rows, .. } = self;
        if hist_rows.is_empty() {
            // Au plus des lieux-dits, qui n'ont pas d'adresses à rapprocher.
            return (vec![false; hist_ents.len()], 0);
        }
        // "bis" et "B" désignent le même indice. La classe 0 est l'absence
        // d'indice, qu'elle soit notée par une chaîne vide ou par le numéro 0.
        let mut classes: HashMap<String, u16> = HashMap::from([(String::new(), 0)]);
        let mut class = vec![0u16];
        for rep in reps.iter() {
            let next = classes.len() as u16;
            class.push(*classes.entry(canonical_rep(rep)).or_insert(next));
        }
        // Adresses actuelles par (commune, numéro, indice), sans toucher à
        // leur ordre : l'index des adresses actuelles ne dépend pas de
        // l'historique.
        let key = |r: &Row, ents: &[Entity]| (ents[r.ent as usize].commune, r.num, class[r.rep as usize]);
        let mut order: Vec<u32> = (0..rows.len() as u32).collect();
        order.sort_unstable_by_key(|&i| key(&rows[i as usize], ents));
        let words = |name: &str| {
            let mut t = tokens(name);
            t.sort_unstable();
            t.dedup();
            t
        };
        let contains = |a: &[String], b: &[String]| b.iter().all(|t| a.binary_search(t).is_ok());
        // Voies de l'historique dont une voie actuelle de la commune porte
        // le nom : elles n'ont pas été renommées, des adresses en sont
        // parties. Leur nom reste le leur.
        let names: HashSet<(u32, String)> = ents.iter().filter(|e| e.kind == KIND_STREET).map(|e| (e.commune, tokens(&e.name).join(" "))).collect();
        let alive: Vec<bool> = hist_ents.iter().map(|e| names.contains(&(e.commune, tokens(&e.name).join(" ")))).collect();
        drop(names);
        let doors: Vec<Option<Door>> = hist_rows
            .iter()
            .map(|h| {
                let k = key(h, hist_ents);
                let metric = LocalMetric::new(h.lon, h.lat);
                let from = order.partition_point(|&i| key(&rows[i as usize], ents) < k);
                let mut near: Vec<(f64, u32)> = order[from..]
                    .iter()
                    .map(|&i| &rows[i as usize])
                    .take_while(|r| key(r, ents) == k)
                    .map(|r| (metric.approx_m(r.lon, r.lat), r.ent))
                    .filter(|&(d, _)| d <= RELATED_DOOR_M)
                    .collect();
                near.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                // La plus proche, à défaut la plus proche de nom apparenté.
                if let Some(&(d, street)) = near.first().filter(|n| n.0 <= SAME_DOOR_M) {
                    return Some(Door { street, related: false, sure: d <= SAME_POINT_M });
                }
                let name = (!near.is_empty() && !alive[h.ent as usize]).then(|| words(&hist_ents[h.ent as usize].name))?;
                near.iter()
                    .map(|&(_, street)| (street, words(&ents[street as usize].name)))
                    .find(|(_, other)| contains(&name, other) || contains(other, &name))
                    .map(|(street, _)| Door { street, related: true, sure: true })
            })
            .collect();
        drop(order);
        // Par voie de l'historique : ses adresses, et ses portes retrouvées
        // dans chaque voie actuelle (nombre, dont une à coup sûr).
        let mut total = vec![0u32; hist_ents.len()];
        let mut found: HashMap<(u32, u32), (u32, bool)> = HashMap::new();
        for (h, door) in hist_rows.iter().zip(&doors) {
            total[h.ent as usize] += 1;
            if let Some(door) = door {
                let f = found.entry((h.ent, door.street)).or_default();
                *f = (f.0 + 1, f.1 || door.sure);
            }
        }
        let mut renamed: Vec<Option<u32>> = vec![None; hist_ents.len()];
        let mut found: Vec<_> = found.into_iter().collect();
        found.sort_unstable_by_key(|&(k, _)| k);
        let mut former_names = 0;
        for ((h, street), (n, sure)) in found {
            if !alive[h as usize] && n * 2 > total[h as usize] && (n >= 2 || sure) {
                renamed[h as usize] = Some(street);
                former_names += usize::from(ents[street as usize].former.insert(hist_ents[h as usize].name.clone()));
            }
        }
        let mut door = doors.iter();
        hist_rows.retain(|h| match door.next().expect("une porte par adresse") {
            Some(door) => !door.related && renamed[h.ent as usize] != Some(door.street),
            None => true,
        });
        // Les voies de l'historique qui gardent des adresses, et ses
        // lieux-dits, renumérotés.
        let mut kept: Vec<bool> = hist_ents.iter().map(|e| e.kind == KIND_LOCALITY).collect();
        hist_rows.iter().for_each(|h| kept[h.ent as usize] = true);
        let mut new_id = vec![0u32; hist_ents.len()];
        let mut n = 0;
        for (old, &k) in kept.iter().enumerate() {
            new_id[old] = n;
            n += u32::from(k);
        }
        hist_rows.iter_mut().for_each(|h| h.ent = new_id[h.ent as usize]);
        let mut k = kept.iter();
        hist_ents.retain(|_| *k.next().expect("un drapeau par voie"));
        // La voie existe toujours : sous ce nom, ou sous un autre qu'elle
        // vient de recevoir.
        let shadow = renamed.iter().zip(&alive).zip(&kept).filter(|&(_, &k)| k).map(|((r, &alive), _)| alive || r.is_some()).collect();
        (shadow, former_names)
    }
}

/// Population et premier code postal officiel des communes et arrondissements
/// municipaux, d'après le `communes.json` du découpage administratif d'Etalab.
fn read_communes(path: &Path) -> Result<HashMap<String, (u32, u32)>> {
    #[derive(serde::Deserialize)]
    struct Commune {
        code: String,
        #[serde(rename = "type")]
        kind: String,
        population: Option<u32>,
        #[serde(rename = "codesPostaux", default)]
        postcodes: Vec<String>,
    }
    let file = BufReader::new(File::open(path).with_context(|| format!("ouverture de {}", path.display()))?);
    let communes: Vec<Commune> = serde_json::from_reader(file).with_context(|| format!("lecture de {}", path.display()))?;
    // Un même code peut aussi désigner une commune déléguée : la commune
    // actuelle (ou l'arrondissement) prime.
    Ok(communes
        .into_iter()
        .filter(|c| c.kind == "commune-actuelle" || c.kind == "arrondissement-municipal")
        .map(|c| {
            let postcode = c.postcodes.iter().filter_map(|p| p.parse().ok()).min().unwrap_or(0);
            (c.code, (c.population.unwrap_or(0), postcode))
        })
        .collect())
}

/// Nom suivi de son ancienne commune entre parenthèses, comme dans l'export
/// addok de la BAN : toujours pour un lieu-dit qui en a une ; pour une voie
/// d'une seule ancienne commune, quand une voie homonyme de la même commune
/// en a une autre (ou aucune).
fn disambiguate_names(ents: &mut [Entity], old_names: &[String]) {
    // Seules comptent les communes qui ont des anciennes communes.
    let n_communes = ents.iter().map(|e| e.commune as usize + 1).max().unwrap_or(0);
    let mut has_old = vec![false; n_communes];
    for e in ents.iter().filter(|e| e.old != NO_OLD) {
        has_old[e.commune as usize] = true;
    }
    let mut olds_by_name: HashMap<(u32, String), Vec<u32>> = HashMap::new();
    for e in ents.iter().filter(|e| e.kind == KIND_STREET && has_old[e.commune as usize]) {
        let olds = olds_by_name.entry((e.commune, e.name.to_lowercase())).or_default();
        for &o in &e.olds {
            if !olds.contains(&o) {
                olds.push(o);
            }
        }
    }
    for e in ents.iter_mut() {
        let suffixed = e.old != NO_OLD
            && match e.kind {
                KIND_LOCALITY => true,
                KIND_STREET => e.olds.len() == 1 && olds_by_name[&(e.commune, e.name.to_lowercase())].len() > 1,
                _ => false,
            };
        let suffix = if suffixed { format!(" ({})", old_names[e.old as usize]) } else { String::new() };
        if !e.name.ends_with(&suffix) {
            e.suffix = suffix;
        }
        e.olds = Vec::new();
    }
}

/// Construit l'index `out` à partir de fichiers BAN : CSV d'adresses et de
/// lieux-dits, compressés (`.gz`) ou non, `communes.json` (extension
/// `.json`) et historique des adresses disparues (reconnu à sa colonne
/// `derniere_publication`). L'index est écrit d'un coup, par renommage d'un fichier
/// temporaire : un serveur qui a ouvert l'ancien continue de le servir. Le
/// dossier de `out` est créé au besoin. Erreur, sans rien écrire, si les
/// fichiers ne contiennent aucune adresse valide.
pub fn build(inputs: &[PathBuf], out: &Path) -> Result<BuildStats> {
    // Avant la lecture des fichiers : pas d'échec à l'écriture, une minute
    // plus tard, pour un dossier absent.
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("création de {}", dir.display()))?;
    }
    let mut col = Collector::default();
    let mut communes = HashMap::new();
    let mut histories = Vec::new();
    for path in inputs {
        if path.extension().is_some_and(|e| e == "json") {
            communes.extend(read_communes(path)?);
            continue;
        }
        let mut rdr = open_csv(path)?;
        let headers = rdr.headers()?.clone();
        if headers.is_empty() {
            // Fichier vide, sans même un en-tête : la BAN en publie un pour
            // les lieux-dits de Paris, qui n'en a pas.
            continue;
        }
        if headers.iter().any(|h| h == LAST_PUBLICATION) {
            // Lu après toutes les adresses actuelles, auxquelles il se
            // rapporte, où qu'il soit dans la liste.
            histories.push(path);
        } else if let Some(lc) = LocalityColumns::from_headers(&headers) {
            for_each_row(&mut rdr, path, |rec| {
                col.add_locality(&lc, rec);
                Ok(())
            })?;
        } else {
            let c = Columns::from_headers(&headers)?;
            for_each_row(&mut rdr, path, |rec| col.add(&c, rec))?;
        }
    }
    if col.rows.is_empty() {
        bail!("aucune adresse valide dans les fichiers donnés ({} lignes ignorées)", col.skipped);
    }
    for path in histories {
        let mut rdr = open_csv(path)?;
        let headers = rdr.headers()?.clone();
        let date = |name: &str| headers.iter().position(|h| h == name).with_context(|| format!("colonne {name} absente de {}", path.display()));
        let dates = (date(FIRST_PUBLICATION)?, date(LAST_PUBLICATION)?);
        if let Some(lc) = LocalityColumns::from_headers(&headers) {
            for_each_row(&mut rdr, path, |rec| {
                col.add_gone_locality(&lc, dates, rec);
                Ok(())
            })?;
        } else {
            let c = Columns::from_headers(&headers)?;
            for_each_row(&mut rdr, path, |rec| col.add_history(&c, dates, rec))?;
        }
    }
    let (hist_shadow, former_names) = col.settle_history();
    // Paris, Lyon, Marseille : la commune entière, parente de ses arrondissements.
    let mut plm = Vec::new();
    for (code, name, arr, pos) in PLM {
        let children: Vec<u32> = (0..col.com_insee.len() as u32).filter(|&c| col.com_insee[c as usize].parse().is_ok_and(|n| arr.contains(&n))).collect();
        if !children.is_empty() {
            plm.push((col.commune(code, name), children, pos));
        }
    }
    let Collector { com_insee, com_names, com_ban, old_insee, old_names, has_ban, adr_ban, ents: mut streets, reps, mut rows, skipped, .. } = col;
    let Collector { hist_ents, hist_rows, hist_last, hist_skipped, .. } = col;
    disambiguate_names(&mut streets, &old_names);
    // Les voies et les adresses de l'historique à la suite des actuelles :
    // elles ne comptent ni dans les communes (position, importance), ni
    // dans l'index spatial.
    let (n_current, n_current_rows) = (streets.len(), rows.len());
    let n_hist = hist_ents.len();
    u32::try_from(n_current_rows + hist_rows.len()).ok().context("trop d'adresses")?;
    streets.extend(hist_ents);
    rows.extend(hist_rows.into_iter().map(|r| Row { ent: r.ent + n_current as u32, src: r.src + n_current_rows as u32, ..r }));
    let mut com_parent: Vec<u32> = (0..com_insee.len() as u32).collect();
    for (parent, children, _) in &plm {
        for &c in children {
            com_parent[c as usize] = *parent;
        }
    }
    let com_pop: Vec<u32> = com_insee.iter().map(|c| communes.get(c).map_or(0, |c| c.0)).collect();
    let com_postcode: Vec<u32> = com_insee.iter().map(|c| communes.get(c).map_or(0, |c| c.1)).collect();
    let n_localities = streets[..n_current].iter().filter(|e| e.kind == KIND_LOCALITY).count();
    let n_hist_localities = streets[n_current..].iter().filter(|e| e.kind == KIND_LOCALITY).count();

    // Indices de répétition renumérotés par ordre alphabétique, l'absence
    // d'indice ("") en premier : les numéros d'une voie sont ainsi triés
    // "12", "12 bis", "12 ter".
    let mut sorted_reps: Vec<String> = std::iter::once(String::new()).chain(reps.iter().cloned()).collect();
    sorted_reps.sort_unstable();
    sorted_reps.dedup();
    let rep_id: HashMap<&str, u16> = sorted_reps.iter().enumerate().map(|(i, r)| (r.as_str(), i as u16)).collect();
    // Les numéros provisoires commencent à 1 (0 n'est pas attribué).
    let new_rep: Vec<u16> = std::iter::once(0).chain(reps.iter().map(|r| rep_id[r.as_str()])).collect();
    for r in &mut rows {
        r.rep = new_rep[r.rep as usize];
    }

    // Une entité commune par (commune, code postal), au barycentre de ses
    // adresses, avec les noms secondaires de toutes ses voies.
    struct Muni {
        lon: f64,
        lat: f64,
        n: u64,
        alt: BTreeSet<String>,
    }
    let mut munis: HashMap<(u32, u32), Muni> = HashMap::new();
    let mut com_count = vec![0u64; com_names.len()];
    let mut street_count = vec![0u64; streets.len()];
    for r in &rows[n_current_rows..] {
        street_count[r.ent as usize] += 1;
    }
    for r in &rows[..n_current_rows] {
        let e = &streets[r.ent as usize];
        com_count[e.commune as usize] += 1;
        street_count[r.ent as usize] += 1;
        let m = munis.entry((e.commune, e.postcode)).or_insert_with(|| Muni { lon: 0.0, lat: 0.0, n: 0, alt: BTreeSet::new() });
        m.lon += r.lon as f64;
        m.lat += r.lat as f64;
        m.n += 1;
    }
    for e in &streets[..n_current] {
        if let Some(m) = munis.get_mut(&(e.commune, e.postcode)) {
            m.alt.extend(e.alt.iter().cloned());
        }
    }
    // Commune entière de Paris, Lyon, Marseille : au plus petit code postal
    // de ses arrondissements, aussi importante qu'eux tous réunis.
    for (parent, children, (lon, lat)) in &plm {
        let postcode = munis.keys().filter(|(c, _)| children.contains(c)).map(|&(_, p)| p).min();
        if let Some(postcode) = postcode {
            com_count[*parent as usize] = children.iter().map(|&c| com_count[c as usize]).sum();
            munis.insert((*parent, postcode), Muni { lon: to_micro(*lon) as f64, lat: to_micro(*lat) as f64, n: 1, alt: BTreeSet::new() });
        }
    }
    let mut munis: Vec<_> = munis.into_iter().collect();
    munis.sort_unstable_by_key(|&(k, _)| k);

    // Importance : taille de la voie et de la commune (en nombre d'adresses),
    // à défaut de population. Sert à départager les homonymes. Une voie reste
    // toujours moins importante que sa commune, un lieu-dit (sans adresse)
    // que les voies de sa commune.
    let max_street = street_count[..n_current].iter().copied().max().unwrap_or(1).max(1) as f32;
    let max_com = com_count.iter().copied().max().unwrap_or(1).max(1) as f32;
    let norm = |v: u64, max: f32| ((1.0 + v as f32).ln() / (1.0 + max).ln()).min(1.0);
    let com_importance = |c: u32| norm(com_count[c as usize], max_com);
    let street_importance: Vec<f32> = streets.iter().zip(&street_count).map(|(e, &n)| com_importance(e.commune) * (0.5 + 0.4 * norm(n, max_street))).collect();

    // Numérotation par rang statique : les communes d'abord, triées par
    // (commune, code postal) pour la recherche dichotomique, puis les voies par
    // importance décroissante. Les listes d'entités étant triées par numéro,
    // tronquer une liste trop longue garde ainsi les entités les plus importantes.
    // Les voies de l'historique viennent après toutes les autres.
    let n_munis = munis.len();
    let mut street_order: Vec<usize> = (0..streets.len()).collect();
    street_order.sort_by(|&a, &b| (a >= n_current).cmp(&(b >= n_current)).then(street_importance[b].total_cmp(&street_importance[a])).then(a.cmp(&b)));
    let mut new_id = vec![0u32; streets.len()];
    for (rank, &old) in street_order.iter().enumerate() {
        new_id[old] = u32::try_from(n_munis + rank)?;
    }
    for r in &mut rows {
        r.ent = new_id[r.ent as usize];
    }
    let n_ents = n_munis + streets.len();
    // Première voie de l'historique, et ses drapeaux dans l'ordre final.
    let first_hist = n_ents - n_hist;
    let mut hist_flags = vec![0u8; n_hist];
    for (i, &shadow) in hist_shadow.iter().enumerate() {
        hist_flags[new_id[n_current + i] as usize - first_hist] = if shadow { HIST_SHADOW } else { 0 };
    }
    let (mut ents, mut ent_importance) = (Vec::with_capacity(n_ents), Vec::with_capacity(n_ents));
    let (mut ent_lon, mut ent_lat) = (Vec::with_capacity(n_ents), Vec::with_capacity(n_ents));
    for ((commune, postcode), m) in munis {
        ents.push(Entity {
            kind: KIND_MUNICIPALITY,
            name: com_names[commune as usize].clone(),
            key: com_insee[commune as usize].clone(),
            commune,
            postcode,
            old: NO_OLD,
            olds: Vec::new(),
            suffix: String::new(),
            ban: com_ban[commune as usize],
            alt: m.alt.into_iter().collect(),
            places: BTreeSet::new(),
            former: BTreeSet::new(),
            pos: None,
            last: 0,
        });
        ent_importance.push(com_importance(commune));
        ent_lon.push((m.lon / m.n as f64).round() as i32);
        ent_lat.push((m.lat / m.n as f64).round() as i32);
    }
    let mut streets: Vec<Option<Entity>> = streets.into_iter().map(Some).collect();
    for &old in &street_order {
        ents.push(streets[old].take().expect("chaque voie est placée une fois"));
        ent_importance.push(street_importance[old]);
    }

    // Les adresses actuelles puis celles de l'historique, dont les voies
    // ont les plus grands numéros : triées à part, l'ordre des premières
    // (entre lignes d'une même adresse, que la BAN répète parfois) ne
    // dépend pas des secondes.
    let (current, historical) = rows.split_at_mut(n_current_rows);
    current.sort_unstable_by_key(|r| (r.ent, r.num, r.rep));
    historical.sort_unstable_by_key(|r| (r.ent, r.num, r.rep));
    let mut ent_addr = vec![0u32; ents.len() + 1];
    for r in &rows {
        ent_addr[r.ent as usize + 1] += 1;
    }
    for i in 0..ents.len() {
        ent_addr[i + 1] += ent_addr[i];
    }

    // Position d'une voie : le barycentre de ses adresses, comme addok.
    for e in n_munis..ents.len() {
        if let Some((lon, lat)) = ents[e].pos {
            ent_lon.push(lon);
            ent_lat.push(lat);
            continue;
        }
        let pts = &rows[ent_addr[e] as usize..ent_addr[e + 1] as usize];
        let n = pts.len() as f64;
        let (mx, my) = pts.iter().fold((0.0, 0.0), |(x, y), r| (x + r.lon as f64, y + r.lat as f64));
        ent_lon.push((mx / n).round() as i32);
        ent_lat.push((my / n).round() as i32);
    }

    // Trois index inversés par terme : nom (de voie, ou de commune pour une
    // entité commune), localité (commune et code postal) et noms secondaires
    // (anciennes communes, acheminement, hors jetons déjà présents ailleurs).
    // Dans un arrondissement de Paris, Lyon ou Marseille, la localité est la
    // ville entière, et le nom de l'arrondissement un nom secondaire : on
    // écrit « rue Victor Hugo Lyon », rarement « Lyon 2e Arrondissement ».
    // Sans cela, ces mots omis pesaient contre la voie, et Chazelles-sur-Lyon
    // passait devant Lyon.
    let com_tokens: Vec<Vec<String>> = com_names.iter().map(|n| tokens(n)).collect();
    // La quatrième liste : les jetons des anciens noms d'une voie, absents
    // des trois autres. Des noms secondaires, comptés à part.
    let fields = |e: &Entity| -> [Vec<String>; 4] {
        let (commune, parent) = (e.commune as usize, com_parent[e.commune as usize] as usize);
        let mut city = if e.kind != KIND_MUNICIPALITY { com_tokens[parent].clone() } else { Vec::new() };
        city.push(format!("{:05}", e.postcode));
        city.sort_unstable();
        city.dedup();
        let mut name = tokens(&e.name);
        name.sort_unstable();
        name.dedup();
        let mut sec: Vec<String> = e.alt.iter().chain(&e.places).flat_map(|a| tokens(a)).collect();
        if e.kind != KIND_MUNICIPALITY && parent != commune {
            sec.extend(com_tokens[commune].iter().cloned());
        }
        sec.sort_unstable();
        sec.dedup();
        sec.retain(|t| city.binary_search(t).is_err() && name.binary_search(t).is_err());
        let mut former: Vec<String> = e.former.iter().flat_map(|a| tokens(a)).collect();
        former.sort_unstable();
        former.dedup();
        // Ni ceux qui abrègent un mot de la voie ("Pas du Caire" pour
        // "Passage du Caire") : la requête développe déjà l'abréviation, et
        // le mot compterait pour un nom secondaire plutôt que pour le nom.
        let known = |t: &str| [&name, &city, &sec].iter().any(|f| f.binary_search_by(|x| x.as_str().cmp(t)).is_ok());
        former.retain(|t| !known(t) && !expansion(t).is_some_and(known));
        [name, city, sec, former]
    };
    // Par terme : ses entités par catégorie, et le nombre de celles qui ne
    // l'ont que par un ancien nom. Les noms ne sont découpés qu'ici : les
    // termes de chaque entité sont gardés sous un numéro provisoire (numéro
    // << 2 | liste, dans l'ordre de `fields`) pour les poids et l'index
    // direct, plus bas.
    let mut term_no: HashMap<String, u32> = HashMap::new();
    let mut postings: Vec<([Vec<u32>; 3], u32)> = Vec::new();
    let (mut ent_off, mut ent_codes) = (vec![0usize], Vec::<u32>::new());
    for (i, e) in ents.iter().enumerate() {
        for (field, toks) in fields(e).into_iter().enumerate() {
            for t in toks {
                let next = u32::try_from(postings.len()).ok().filter(|n| *n < 1 << 30).context("trop de termes")?;
                let no = *term_no.entry(t).or_insert(next);
                if no == next {
                    postings.push(Default::default());
                }
                let p = &mut postings[no as usize];
                p.0[field.min(FIELD_SEC)].push(i as u32);
                p.1 += u32::from(field > FIELD_SEC);
                ent_codes.push(no << 2 | field as u32);
            }
        }
        ent_off.push(ent_codes.len());
    }
    let codes_of = |i: usize| &ent_codes[ent_off[i]..ent_off[i + 1]];
    // Les poids ne comptent ni les voies de l'historique, ni les anciens
    // noms : avec ou sans historique, une adresse actuelle a le même score.
    // Les listes sont triées, les voies de l'historique à la fin.
    let n = first_hist as f32;
    let from_history = |(lists, former): &([Vec<u32>; 3], u32)| {
        lists.iter().map(|l| l.len() - l.partition_point(|&e| (e as usize) < first_hist)).sum::<usize>() + *former as usize
    };
    let weights: Vec<f32> = postings.iter().map(|p| idf(n, p.0.iter().map(Vec::len).sum::<usize>() - from_history(p))).collect();
    // Listes 0 et 1 de `fields` : le nom et la localité, sommés dans leur ordre.
    let sum = |i: usize, list: u32| codes_of(i).iter().filter(|&&c| c & 3 == list).map(|&c| weights[(c >> 2) as usize]).sum::<f32>();
    let ent_name_w: Vec<f32> = (0..ents.len()).map(|i| sum(i, 0)).collect();
    let ent_city_w: Vec<f32> = (0..ents.len()).map(|i| sum(i, 1)).collect();
    // Les termes dans l'ordre du FST, et le numéro définitif de chacun.
    let mut sorted: Vec<(String, u32)> = term_no.into_iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut final_no = vec![0u32; sorted.len()];
    let terms: Vec<(String, [Vec<u32>; 3], u32)> = sorted
        .into_iter()
        .enumerate()
        .map(|(i, (t, no))| {
            final_no[no as usize] = i as u32;
            let p = std::mem::take(&mut postings[no as usize]);
            let from_history = from_history(&p) as u32;
            (t, p.0, from_history)
        })
        .collect();
    drop(postings);
    let mut fst_builder = fst::MapBuilder::memory();
    let mut post_off: [Vec<u32>; 3] = [vec![0], vec![0], vec![0]];
    let mut post_ids: [Vec<u32>; 3] = Default::default();
    for (i, (t, lists, _)) in terms.iter().enumerate() {
        fst_builder.insert(t, i as u64)?;
        for f in 0..3 {
            post_ids[f].extend_from_slice(&lists[f]);
            post_off[f].push(u32::try_from(post_ids[f].len())?);
        }
    }

    // Index direct : termes de chaque entité (numéro de terme << 2 | catégorie),
    // triés et codés en varint par différence. Sert à vérifier une plage de
    // termes (autocomplétion) sur un candidat sans parcourir les listes.
    let (mut fwd_off, mut fwd) = (vec![0u32], Vec::new());
    let mut codes: Vec<u32> = Vec::new();
    for i in 0..ents.len() {
        codes.clear();
        codes.extend(codes_of(i).iter().map(|&c| final_no[(c >> 2) as usize] << 2 | c & 3));
        codes.sort_unstable();
        let mut prev = 0;
        for &c in &codes {
            varint::encode(c - prev, &mut fwd);
            prev = c;
        }
        fwd_off.push(u32::try_from(fwd.len())?);
    }

    // Indices de répétition rangés par fréquence dans les blocs : l'absence
    // d'indice (0) puis les plus courants ont les rangs les plus petits, donc
    // les largeurs les plus étroites.
    let mut rep_freq = vec![0u64; sorted_reps.len()];
    for r in &rows {
        rep_freq[r.rep as usize] += 1;
    }
    let mut rep_rank: Vec<u16> = (0..u16::try_from(sorted_reps.len())?).collect();
    rep_rank.sort_by_key(|&id| (id != 0, std::cmp::Reverse(rep_freq[id as usize]), id));
    if rep_rank.len() > 1 << 15 {
        bail!("trop d'indices de répétition distincts");
    }
    let mut rank_of = vec![0u16; rep_rank.len()];
    for (rank, &id) in rep_rank.iter().enumerate() {
        rank_of[id as usize] = rank as u16;
    }

    // Points d'adresse : un bloc compressé par voie, et l'index spatial des
    // voies, sans celles de l'historique.
    let count: Vec<u32> = (0..n_ents).map(|e| if e < first_hist { ent_addr[e + 1] - ent_addr[e] } else { 0 }).collect();
    let pos: Vec<(i32, i32)> = ent_lon.iter().copied().zip(ent_lat.iter().copied()).collect();
    let street_box: Vec<[i32; 4]> = (0..n_ents)
        .map(|e| {
            rows[ent_addr[e] as usize..ent_addr[e + 1] as usize]
                .iter()
                .fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |b, r| [b[0].min(r.lon), b[1].min(r.lat), b[2].max(r.lon), b[3].max(r.lat)])
        })
        .collect();
    let spatial = addr::build_spatial(&count, &pos, &street_box);
    // Blocs rangés dans le fichier selon la courbe de Hilbert, comme l'index
    // spatial : les voies proches sur le terrain sont proches dans le fichier.
    // Un géocodage inverse lit ainsi peu de pages, et les voies d'une même
    // ville restent groupées (mesuré : 18 à 28 % de débit en plus qu'en ordre
    // d'importance avec 200 à 300 Mo de mémoire, autant sans limite).
    let (mut adr_off, mut adr_blk) = (vec![0u32; n_ents], Vec::new());
    let mut pts = Vec::new();
    // Un lieu-dit de l'historique, comme un lieu-dit actuel, n'a pas de bloc.
    let hist_streets = (first_hist..n_ents).filter(|&e| ent_addr[e] < ent_addr[e + 1]);
    for e in spatial.streets.iter().map(|&e| e as usize).chain(hist_streets) {
        adr_off[e] = u32::try_from(adr_blk.len())?;
        pts.clear();
        pts.extend(rows[ent_addr[e] as usize..ent_addr[e + 1] as usize].iter().map(|r| addr::Point {
            num: r.num,
            rep: rank_of[r.rep as usize],
            lon: r.lon,
            lat: r.lat,
        }));
        addr::encode_block(&pts, ent_lon[e], ent_lat[e], &mut adr_blk);
    }
    adr_blk.extend_from_slice(&[0; addr::PADDING]);
    // Les lieux-dits, sans points d'adresse, ont leur propre arbre (sur
    // ent_lon/ent_lat) ; ceux de l'historique n'y sont pas : le géocodage
    // inverse ne rend que l'actuel.
    let localities: Vec<u32> = (0..first_hist as u32).filter(|&e| ents[e as usize].kind == KIND_LOCALITY).collect();
    let loc_kd = kdtree::build_subset(localities, &ent_lon, &ent_lat);

    let pool = |items: &mut dyn Iterator<Item = &str>| {
        let mut p = PoolBuilder::new();
        for s in items {
            p.push(s);
        }
        p
    };
    let mut w = Writer::default();
    w.add_pool("com_insee", pool(&mut com_insee.iter().map(String::as_str)));
    w.add_pool("com_name", pool(&mut com_names.iter().map(String::as_str)));
    w.add("com_parent", &com_parent);
    w.add("com_pop", &com_pop);
    if !communes.is_empty() {
        w.add("com_postcode", &com_postcode);
    }
    w.add_pool("old_insee", pool(&mut old_insee.iter().map(String::as_str)));
    w.add_pool("old_name", pool(&mut old_names.iter().map(String::as_str)));
    w.add("ent_old", &ents.iter().map(|e| e.old).collect::<Vec<u32>>());
    // Identifiants BAN (16 octets chacun), seulement s'ils sont connus : ceux
    // des entités (celui d'une commune est celui de ses entités), et à part
    // ceux des adresses, dans l'ordre des points d'adresse.
    let uuid = |u: u128| u.to_be_bytes();
    if has_ban {
        w.add("ent_ban", &ents.iter().map(|e| uuid(e.ban)).collect::<Vec<[u8; 16]>>());
    }
    if !adr_ban.is_empty() {
        w.add("adr_ban", &rows.iter().map(|r| uuid(adr_ban.get(r.src as usize).copied().unwrap_or(0))).collect::<Vec<[u8; 16]>>());
    }
    w.add("ent_kind", &ents.iter().map(|e| e.kind).collect::<Vec<u8>>());
    let names: Vec<std::borrow::Cow<str>> =
        ents.iter().map(|e| if e.suffix.is_empty() { e.name.as_str().into() } else { format!("{}{}", e.name, e.suffix).into() }).collect();
    w.add_pool("ent_name", pool(&mut names.iter().map(|n| n.as_ref())));
    w.add_pool("ent_key", pool(&mut ents.iter().map(|e| e.key.as_str())));
    w.add("ent_commune", &ents.iter().map(|e| e.commune).collect::<Vec<u32>>());
    w.add("ent_postcode", &ents.iter().map(|e| e.postcode).collect::<Vec<u32>>());
    w.add("ent_name_w", &ent_name_w);
    w.add("ent_city_w", &ent_city_w);
    w.add("ent_importance", &ent_importance);
    w.add("ent_lon", &ent_lon);
    w.add("ent_lat", &ent_lat);
    w.add("ent_addr", &ent_addr);
    w.add("adr_off", &adr_off);
    w.add_bytes("adr_blk", adr_blk);
    w.add("rep_rank", &rep_rank);
    w.add("rev_streets", &spatial.streets);
    w.add("rev_leaf", &spatial.leaf_off);
    w.add("rev_box", &spatial.boxes);
    w.add("loc_kd", &loc_kd);
    w.add_pool("reps", pool(&mut sorted_reps.iter().map(String::as_str)));
    w.add_bytes("terms.fst", fst_builder.into_inner()?);
    // Dictionnaire des termes écrits à l'envers (tous ASCII) : recherche
    // approchée par la fin du mot.
    let mut reversed: Vec<(Vec<u8>, u64)> = terms.iter().enumerate().map(|(i, (t, ..))| (t.bytes().rev().collect(), i as u64)).collect();
    reversed.sort_unstable();
    w.add_bytes("terms_rev.fst", fst::Map::from_iter(reversed)?.into_fst().into_inner());
    w.add("fwd.off", &fwd_off);
    w.add_bytes("fwd.bytes", fwd);
    for (f, name) in FIELDS.iter().enumerate() {
        w.add(&format!("{name}.off"), &post_off[f]);
        w.add(&format!("{name}.ids"), &post_ids[f]);
    }
    // Historique : un drapeau par voie, la date de dernière publication de
    // chaque adresse (les dernières de leur numérotation), et par terme le
    // nombre de ses entités qui en viennent.
    let hist_rows = &rows[ent_addr[first_hist] as usize..];
    if n_hist > 0 || former_names > 0 {
        w.add("hist_flags", &hist_flags);
        w.add("hist_df", &terms.iter().map(|t| t.2).collect::<Vec<u32>>());
        w.add("hist_last", &hist_rows.iter().map(|r| hist_last[r.src as usize - n_current_rows]).collect::<Vec<u32>>());
        w.add("hist_ent_last", &ents[first_hist..].iter().map(|e| e.last).collect::<Vec<u32>>());
    }
    let bytes = w.write(out)?;

    Ok(BuildStats {
        addresses: rows.len() - hist_rows.len(),
        historical: hist_rows.len(),
        historical_localities: n_hist_localities,
        former_names,
        historical_skipped: hist_skipped,
        streets: ents.len() - n_munis - n_localities - n_hist,
        municipalities: n_munis,
        localities: n_localities,
        terms: terms.len(),
        skipped,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::parse_date;

    #[test]
    fn dates() {
        assert_eq!(parse_date("2024-02-29").map(|d| d.0), Some(20240229));
        assert_eq!(parse_date(" 2019-07-01 ").map(|d| d.0), Some(20190701));
        for bad in ["", "2024", "2024-13-01", "2024-00-10", "2024-01-32", "01/02/2024", "2024-01-02-03"] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
        let days = |a: &str, b: &str| parse_date(b).unwrap().1 - parse_date(a).unwrap().1;
        assert_eq!(days("2019-07-01", "2019-07-22"), 21);
        assert_eq!(days("2023-12-31", "2024-01-01"), 1);
        assert_eq!(days("2024-02-28", "2024-03-01"), 2);
        assert_eq!(days("2023-02-28", "2023-03-01"), 1);
        assert_eq!(days("2019-07-01", "2026-12-09"), 2718);
    }
}
