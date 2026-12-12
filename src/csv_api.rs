//! Géocodage d'un fichier CSV (`/search/csv`, `/reverse/csv`), à l'identique
//! du module addok-csv de l'API Adresse : détection du séparateur comme
//! `csv.Sniffer` de Python, mêmes colonnes ajoutées, mêmes erreurs, même
//! écriture (guillemets, fins de ligne, encodage, BOM).

use crate::geocoder::{Geocoder, History, Hit};
use crate::server::{FILTERS, HISTORY, HISTORY_VALUES, Params, python_float, reverse_query, search_query, too_long};
use axum::http::StatusCode;
use std::collections::HashMap;

/// Colonnes ajoutées par `/search/csv`, puis par `/reverse/csv`, puis par les deux.
const SEARCH_HEADERS: [&str; 7] = ["latitude", "longitude", "result_label", "result_score", "result_type", "result_id", "result_housenumber"];
const REVERSE_HEADERS: [&str; 7] = ["result_latitude", "result_longitude", "result_label", "result_distance", "result_type", "result_id", "result_housenumber"];
const EXTRA_HEADERS: [&str; 9] = [
    "result_name",
    "result_street",
    "result_postcode",
    "result_city",
    "result_context",
    "result_citycode",
    "result_oldcitycode",
    "result_oldcity",
    "result_district",
];
const MISSING_DELIMITER: &str = "Unable to detect delimiter, please add one with \"delimiter\" parameter.";
/// Taille de l'extrait analysé pour deviner le format (addok-csv).
const SNIFF_BYTES: usize = 4096;
/// Cellules absentes tolérées dans tout le fichier : une ligne plus courte
/// que l'en-tête est complétée de cellules vides dans la réponse. Sans
/// limite, quelques Ko (un en-tête de milliers de colonnes, des milliers de
/// lignes d'une cellule) donneraient une réponse de plusieurs Go.
const MAX_MISSING_CELLS: usize = 10_000_000;
const TOO_MANY_MISSING_CELLS: &str = "Too many missing cells: rows are much shorter than the header.";

/// Fichier envoyé à géocoder, avec ses paramètres.
pub struct CsvRequest {
    /// Paramètres de l'URL et champs du formulaire : `columns` (colonnes qui
    /// forment la requête, toutes par défaut), `result_columns`, `delimiter`,
    /// `quote`, `encoding`, `with_bom`, et les noms des colonnes qui portent
    /// les filtres (`type`, `citycode`, `postcode`) et le point de référence
    /// (`lat`, `lon`).
    pub params: Params,
    /// (nom du fichier envoyé, contenu)
    pub file: Option<(String, Vec<u8>)>,
}

/// Fichier géocodé.
pub struct CsvOutput {
    /// Contenu, dans l'encodage `charset`.
    pub body: Vec<u8>,
    /// Encodage, tel que demandé (`utf-8-sig` par défaut).
    pub charset: String,
    /// Nom du fichier envoyé, sans son extension.
    pub stem: String,
}

/// Erreur à rendre au format de falcon (cf. [`server::error`](crate::server::error)).
#[derive(Debug)]
pub struct CsvError {
    /// Statut HTTP : 400, ou 413 pour une requête trop longue.
    pub status: StatusCode,
    /// Titre de l'erreur.
    pub title: String,
    /// Détail, s'il y en a un.
    pub description: Option<String>,
}

/// Erreur 400 de falcon, avec le même texte en titre et en description.
fn bad(msg: &str) -> CsvError {
    CsvError { status: StatusCode::BAD_REQUEST, title: msg.to_string(), description: Some(msg.to_string()) }
}

/// Une ligne du fichier : ses cellules telles que lues (au plus une par
/// colonne de l'en-tête) et les colonnes de résultat que le géocodage lui
/// ajoute. Sa taille en mémoire suit celle de la ligne dans le fichier, non
/// le nombre de colonnes de l'en-tête.
struct Row {
    cells: Vec<String>,
    /// (clé, valeur) des colonnes de résultat.
    results: Vec<(usize, String)>,
}

/// Pas de colonne (dans `Table`).
const NO_COLUMN: usize = usize::MAX;

/// Colonnes du fichier vues comme un dictionnaire, à la manière du
/// `DictReader` de Python : chaque nom de colonne distinct a une clé, et un
/// nom répété dans l'en-tête garde la valeur de sa dernière colonne.
struct Table {
    /// Dernière colonne de l'en-tête de chaque clé, ou `NO_COLUMN`.
    last_column: Vec<usize>,
    /// Pour chaque colonne de l'en-tête, la précédente de même nom, ou
    /// `NO_COLUMN`.
    previous: Vec<usize>,
    /// Clés des colonnes de résultat.
    is_result: Vec<bool>,
}

impl Table {
    fn new(header_keys: &[usize], n_keys: usize, result_keys: impl Iterator<Item = usize>) -> Self {
        let mut last_column = vec![NO_COLUMN; n_keys];
        let previous = header_keys.iter().enumerate().map(|(i, &k)| std::mem::replace(&mut last_column[k], i)).collect();
        let mut is_result = vec![false; n_keys];
        result_keys.for_each(|k| is_result[k] = true);
        Self { last_column, previous, is_result }
    }

    /// Valeur d'une clé dans une ligne : le résultat du géocodage s'il y en
    /// a un, sinon la cellule de la dernière colonne de ce nom que la ligne
    /// atteint ; None si la ligne est trop courte, ou la clé hors du fichier.
    fn get<'r>(&self, row: &'r Row, key: usize) -> Option<&'r str> {
        if self.is_result[key]
            && let Some((_, value)) = row.results.iter().find(|(k, _)| *k == key)
        {
            return Some(value);
        }
        let mut column = self.last_column[key];
        while column != NO_COLUMN {
            if let Some(cell) = row.cells.get(column) {
                return Some(cell);
            }
            column = self.previous[column];
        }
        None
    }
}

/// Géocode chaque ligne du fichier, sur `threads` threads, et le renvoie
/// complété des colonnes de résultat (le meilleur résultat, ou rien). Avec
/// `reverse`, géocodage inverse du point des colonnes `latitude` (ou `lat`)
/// et `longitude` (ou `lon`, `lng`, `long`).
pub fn geocode(geo: &Geocoder, req: &CsvRequest, reverse: bool, threads: usize) -> Result<CsvOutput, CsvError> {
    let p = &req.params;
    let Some((filename, bytes)) = &req.file else {
        return Err(bad("Missing file"));
    };
    // Sans les espaces et sauts de ligne autour : le nom est repris dans
    // l'en-tête Content-Type de la réponse.
    let charset = p.get("encoding").unwrap_or("utf-8-sig").trim().to_string();
    let enc = Encoding::from_name(&charset).ok_or_else(|| bad(&format!("Unknown encoding {charset}")))?;
    let text = enc.decode(bytes).ok_or_else(|| bad(&format!("Unknown encoding {charset}")))?;
    // Fins de ligne d'un ancien Mac (\r seul) : addok les supprime et colle
    // toutes les lignes en une. On les traite comme des \n.
    let text = if text.contains('\r') && !text.contains('\n') { text.replace('\r', "\n") } else { text };
    // Le dialecte se devine sur le texte sans \r. addok-csv le devine sur le
    // texte brut : le \r d'une fin de ligne Windows y cache le guillemet qui
    // ferme la ligne et passe pour un séparateur, et un fichier d'Excel aux
    // adresses entre guillemets (« "36, rue du Temple" ») est lu comme une
    // seule colonne.
    let lf = text.replace('\r', "");
    // Chaque copie du fichier est lâchée dès qu'elle a servi : il en resterait
    // cinq en mémoire jusqu'à la réponse.
    drop(text);
    if lf.is_empty() {
        return Err(bad("Empty file"));
    }
    let mut dialect = Dialect::sniff(sample(&lf));
    // Fins de ligne normalisées en \r\n (RFC 4180), comme addok-csv.
    let content = lf.replace('\n', "\r\n");
    drop(lf);
    if let Some(d) = p.get("delimiter").and_then(|d| d.chars().next()) {
        dialect.delimiter = d;
    }
    if let Some(q) = p.get("quote").and_then(|q| q.chars().next()) {
        dialect.quotechar = q;
    }
    // Un fichier d'une colonne donne un « séparateur » absurde : une lettre
    // (ou un \r demandé par `delimiter`). On en prend un absent du contenu.
    if dialect.delimiter.is_alphanumeric() || dialect.delimiter == '\r' {
        dialect.delimiter = "|~^°".chars().find(|&c| !content.contains(c)).ok_or_else(|| bad(MISSING_DELIMITER))?;
    }

    let mut records = dialect.read(&content).into_iter();
    let content_len = content.len();
    drop(content);
    let header = records.next().unwrap_or_default();
    // Une ligne est un dictionnaire : un nom de colonne répété garde la
    // dernière valeur, écrite dans chacune de ses colonnes.
    let mut keys: Vec<String> = Vec::new();
    let mut key_of: HashMap<String, usize> = HashMap::new();
    let mut key = |name: &str| -> usize {
        *key_of.entry(name.to_string()).or_insert_with(|| {
            keys.push(name.to_string());
            keys.len() - 1
        })
    };
    let header_keys: Vec<usize> = header.iter().map(|h| key(h)).collect();
    // Les colonnes de l'adresse : sans objet pour le géocodage inverse.
    let columns: Vec<&str> = match p.list("columns") {
        _ if reverse => Vec::new(),
        c if c.is_empty() => header.iter().map(String::as_str).collect(),
        c => c,
    };
    for c in &columns {
        if !header.iter().any(|h| h == c) {
            let names: Vec<String> = header.iter().map(|h| format!("'{}'", h.replace('\'', "\\'"))).collect();
            return Err(bad(&format!("Cannot found column '{c}' in columns [{}]", names.join(", "))));
        }
    }
    // Colonnes de résultat, éventuellement restreintes (result_columns, de l'API Adresse).
    let wanted = p.list("result_columns");
    let base = if reverse { &REVERSE_HEADERS } else { &SEARCH_HEADERS };
    let mut fieldnames: Vec<String> = header.clone();
    for h in base.iter().chain(&EXTRA_HEADERS) {
        if !fieldnames.iter().any(|f| f == h) && (wanted.is_empty() || wanted.contains(h)) {
            fieldnames.push(h.to_string());
        }
    }
    let out_keys: Vec<usize> = fieldnames.iter().map(|f| key(f)).collect();
    let column_keys: Vec<usize> = columns.iter().map(|c| key(c)).collect();
    let filter_keys: Vec<(&str, usize)> = FILTERS.iter().filter_map(|&f| p.get(f).map(|col| (f, key(col)))).collect();
    // Une valeur pour tout le fichier, pas une colonne comme les filtres.
    // Le géocodage inverse l'ignore, comme /reverse.
    let history = match p.history() {
        Some(h) => h,
        None if reverse => History::default(),
        None => {
            return Err(CsvError {
                status: StatusCode::BAD_REQUEST,
                title: "Invalid parameter".to_string(),
                description: Some(format!("The \"{HISTORY}\" parameter is invalid. {HISTORY_VALUES}")),
            });
        }
    };
    let point_keys = (p.get("lat").map(&mut key), p.get("lon").map(&mut key));
    let reverse_keys = (["latitude", "lat"].map(|c| key_of.get(c).copied()), ["longitude", "lon", "lng", "long"].map(|c| key_of.get(c).copied()));
    let result_key: HashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let result_keys = base.iter().chain(&EXTRA_HEADERS).filter_map(|h| result_key.get(h).copied());
    let table = Table::new(&header_keys, keys.len(), result_keys);

    let rows: Vec<Row> = records
        .filter(|r| !r.is_empty())
        .map(|mut cells| {
            cells.truncate(header_keys.len());
            Row { cells, results: Vec::new() }
        })
        .collect();
    let missing = rows.iter().fold(0usize, |n, r| n.saturating_add(header_keys.len() - r.cells.len()));
    if missing > MAX_MISSING_CELLS {
        return Err(bad(TOO_MANY_MISSING_CELLS));
    }
    let query = |row: &Row| column_keys.iter().map(|&k| table.get(row, k).unwrap_or("")).collect::<Vec<_>>().join(" ");
    if !reverse && let Some(msg) = rows.iter().find_map(|r| too_long(&query(r))) {
        return Err(CsvError { status: StatusCode::PAYLOAD_TOO_LARGE, title: msg, description: None });
    }

    let geocode_row = |row: &mut Row| {
        let hit = {
            let row = &*row;
            let filters: Vec<(&str, Option<&str>)> = filter_keys.iter().map(|&(f, k)| (f, table.get(row, k))).collect();
            let filter_value = |f: &str| filters.iter().find(|(n, _)| *n == f).and_then(|&(_, v)| v).filter(|v| !v.is_empty());
            if reverse {
                // addok cherche la valeur telle quelle : une colonne de
                // filtre vide ou absente ne trouve rien.
                if filters.iter().any(|(_, v)| v.is_none_or(str::is_empty)) {
                    return;
                }
                // Première colonne remplie de chaque liste : une `latitude`
                // vide laisse la place à `lat` (addok s'arrête à la
                // première colonne présente, même vide).
                let first = |ks: &[Option<usize>]| ks.iter().flatten().filter_map(|&k| table.get(row, k)).find(|v| !v.trim().is_empty()).and_then(python_float);
                let (Some(lat), Some(lon)) = (first(&reverse_keys.0), first(&reverse_keys.1)) else { return };
                reverse_query(lon, lat, 1, &filter_value).and_then(|q| geo.reverse(&q).into_iter().next())
            } else {
                let q = query(row);
                let coordinate = |k: Option<usize>| k.and_then(|k| table.get(row, k)).filter(|v| !v.is_empty()).and_then(python_float);
                let point = coordinate(point_keys.1).zip(coordinate(point_keys.0));
                search_query(&q, 1, false, point, history, &filter_value).and_then(|q| geo.search(&q).into_iter().next())
            }
        };
        if let Some(h) = hit {
            for (name, value) in result_fields(&h, reverse) {
                if let Some(&k) = result_key.get(name) {
                    row.results.push((k, value));
                }
            }
        }
    };
    let rows = in_parallel(rows, threads, &geocode_row);

    let mut out = String::with_capacity(content_len * 2);
    // Un seul BOM : utf-8-sig (par défaut) en écrit déjà un, là où addok-csv
    // en écrit alors deux.
    if charset.to_ascii_lowercase().starts_with("utf-8")
        && p.bool("with_bom").map_err(|_| bad("Invalid with_bom"))?.unwrap_or(false)
        && !matches!(enc, Encoding::Utf8 { sig: true })
    {
        out.push('\u{feff}');
    }
    dialect.write_row(&mut out, fieldnames.iter().map(String::as_str));
    for row in &rows {
        dialect.write_row(&mut out, out_keys.iter().map(|&k| table.get(row, k).unwrap_or("")));
    }
    drop(rows);
    let body = enc.encode(&out).ok_or_else(|| bad("Wrong encoding"))?;
    let stem = match filename.rfind('.') {
        Some(i) if i > 0 => &filename[..i],
        _ => filename.as_str(),
    };
    // Le nom tel qu'il a été donné, sauf s'il ne tient pas dans un en-tête
    // ("utf 8") : alors son nom usuel.
    let charset = if charset.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)) { charset } else { enc.name().to_string() };
    Ok(CsvOutput { body, charset, stem: stem.to_string() })
}

/// Applique `f` à chaque ligne sur `threads` threads, par lots, et rend les
/// lignes dans l'ordre du fichier.
fn in_parallel<T: Send>(mut rows: Vec<T>, threads: usize, f: &(impl Fn(&mut T) + Sync)) -> Vec<T> {
    let threads = threads.max(1);
    let chunk = rows.len().div_ceil(threads * 4).max(64);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let chunks: Vec<std::sync::Mutex<&mut [T]>> = rows.chunks_mut(chunk).map(std::sync::Mutex::new).collect();
    std::thread::scope(|s| {
        for _ in 0..threads.min(chunks.len()) {
            s.spawn(|| {
                while let Some(c) = chunks.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    c.lock().expect("verrou de lot").iter_mut().for_each(f);
                }
            });
        }
    });
    drop(chunks);
    rows
}

/// Colonnes de résultat d'une réponse, comme addok-csv : le nom brut (celui
/// de la voie pour un numéro), sans `result_street` (absent des documents
/// addok de la BAN).
fn result_fields(h: &Hit, reverse: bool) -> Vec<(&'static str, String)> {
    let kind = h.kind.as_str();
    let opt = |v: &Option<String>| v.clone().unwrap_or_default();
    let mut f = if reverse {
        vec![
            ("result_latitude", py_float(h.lat)),
            ("result_longitude", py_float(h.lon)),
            ("result_label", h.label.clone()),
            ("result_distance", crate::geo::addok_whole_meters(h.distance.unwrap_or(0.0)).to_string()),
        ]
    } else {
        vec![
            ("latitude", py_float(h.lat)),
            ("longitude", py_float(h.lon)),
            ("result_label", h.label.clone()),
            ("result_score", py_float((h.score as f64 * 100.0).round() / 100.0)),
        ]
    };
    f.extend([
        ("result_type", kind.to_string()),
        ("result_id", h.id.clone()),
        ("result_housenumber", opt(&h.housenumber)),
        ("result_name", h.street.clone().unwrap_or_else(|| h.name.clone())),
        ("result_street", String::new()),
        ("result_postcode", h.postcode.clone()),
        ("result_city", h.city.clone()),
        ("result_context", opt(&h.context)),
        ("result_citycode", h.citycode.clone()),
        ("result_oldcitycode", opt(&h.oldcitycode)),
        ("result_oldcity", opt(&h.oldcity)),
        ("result_district", opt(&h.district)),
    ]);
    f
}

/// repr() d'un flottant Python : « 45.0 » et non « 45 ».
fn py_float(v: f64) -> String {
    let s = format!("{v}");
    if s.contains(['.', 'e', 'i', 'N']) { s } else { s + ".0" }
}

/// Les 4096 premiers octets du texte, sans couper un caractère.
fn sample(text: &str) -> &str {
    let mut end = text.len().min(SNIFF_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Encodages acceptés (noms normalisés comme le fait Python).
#[derive(Clone, Copy)]
enum Encoding {
    Utf8 { sig: bool },
    Latin1,
    Cp1252,
    Ascii,
}

/// Octets 0x80 à 0x9F de cp1252 (0 : non défini).
const CP1252: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
    0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
];

impl Encoding {
    fn from_name(name: &str) -> Option<Self> {
        let n = name.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        Some(match n.as_str() {
            "utf-8" | "utf8" | "u8" | "utf" | "cp65001" => Self::Utf8 { sig: false },
            "utf-8-sig" | "utf8-sig" => Self::Utf8 { sig: true },
            "latin-1" | "latin1" | "latin" | "l1" | "iso-8859-1" | "iso8859-1" | "8859" | "cp819" | "iso-ir-100" => Self::Latin1,
            "cp1252" | "windows-1252" | "1252" => Self::Cp1252,
            "ascii" | "us-ascii" | "646" => Self::Ascii,
            _ => return None,
        })
    }

    /// Nom usuel, pour l'en-tête `Content-Type`.
    fn name(self) -> &'static str {
        match self {
            Self::Utf8 { sig: false } => "utf-8",
            Self::Utf8 { sig: true } => "utf-8-sig",
            Self::Latin1 => "iso-8859-1",
            Self::Cp1252 => "windows-1252",
            Self::Ascii => "us-ascii",
        }
    }

    fn decode(self, b: &[u8]) -> Option<String> {
        match self {
            Self::Utf8 { sig } => {
                let b = if sig { b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b) } else { b };
                String::from_utf8(b.to_vec()).ok()
            }
            Self::Latin1 => Some(b.iter().map(|&c| c as char).collect()),
            Self::Cp1252 => b
                .iter()
                .map(|&c| match c {
                    0x80..=0x9F => char::from_u32(CP1252[c as usize - 0x80] as u32).filter(|&ch| ch != '\0'),
                    _ => Some(c as char),
                })
                .collect(),
            Self::Ascii => b.is_ascii().then(|| String::from_utf8_lossy(b).into_owned()),
        }
    }

    fn encode(self, s: &str) -> Option<Vec<u8>> {
        match self {
            Self::Utf8 { sig } => Some(if sig { [b"\xef\xbb\xbf".as_slice(), s.as_bytes()].concat() } else { s.as_bytes().to_vec() }),
            Self::Latin1 => s.chars().map(|c| u8::try_from(c as u32).ok()).collect(),
            Self::Cp1252 => s
                .chars()
                .map(|c| match c as u32 {
                    v @ (0..0x80 | 0xA0..0x100) => Some(v as u8),
                    v => CP1252.iter().position(|&x| x != 0 && x as u32 == v).map(|i| 0x80 + i as u8),
                })
                .collect(),
            Self::Ascii => s.is_ascii().then(|| s.as_bytes().to_vec()),
        }
    }
}

/// Format d'un CSV, comme un dialecte du module csv de Python.
#[derive(Debug, PartialEq)]
pub struct Dialect {
    /// Séparateur de champs.
    pub delimiter: char,
    /// Guillemet, doublé à l'intérieur d'un champ.
    pub quotechar: char,
    /// Espaces ignorés en début de champ.
    pub skipinitialspace: bool,
    /// Fin de ligne écrite : `\r\n`, ou `\n` pour le dialecte « unix ».
    pub lineterminator: &'static str,
    /// Tous les champs entre guillemets (dialecte « unix » de Python, retenu
    /// quand le format n'a pas pu être deviné).
    pub quote_all: bool,
}

/// Caractère de mot au sens de \w (Unicode).
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Séparateur possible dans les motifs de csv.Sniffer : [^\w\n"'].
fn delim_class(c: char) -> bool {
    !is_word(c) && c != '\n' && c != '"' && c != '\''
}

impl Dialect {
    /// csv.Sniffer().sniff(), puis le dialecte « unix » en cas d'échec ;
    /// les guillemets doublés sont toujours admis.
    pub fn sniff(sample: &str) -> Self {
        let (quote, mut delim, mut skip) = guess_quote_and_delimiter(sample);
        if delim.is_none() {
            (delim, skip) = guess_delimiter(sample);
        }
        match delim {
            Some(delimiter) => Self { delimiter, quotechar: quote.unwrap_or('"'), skipinitialspace: skip, lineterminator: "\r\n", quote_all: false },
            None => Self { delimiter: ',', quotechar: '"', skipinitialspace: false, lineterminator: "\n", quote_all: true },
        }
    }

    /// Lecteur de Python (non strict) : enregistrements, lignes vides comprises
    /// (vecteurs vides).
    pub fn read(&self, s: &str) -> Vec<Vec<String>> {
        #[derive(PartialEq)]
        enum St {
            StartRecord,
            StartField,
            InField,
            InQuoted,
            QuoteInQuoted,
            /// Après un \r : le \n qui suit termine la même ligne.
            EatLf,
        }
        let (mut records, mut fields, mut field) = (Vec::new(), Vec::new(), String::new());
        let mut st = St::StartRecord;
        // Fin de ligne : un \r attend son \n.
        let eol = |c: char| if c == '\r' { St::EatLf } else { St::StartRecord };
        for c in s.chars() {
            if st == St::EatLf {
                st = St::StartRecord;
                if c == '\n' {
                    continue;
                }
            }
            if st == St::StartRecord {
                if c == '\n' || c == '\r' {
                    records.push(std::mem::take(&mut fields));
                    st = eol(c);
                    continue;
                }
                st = St::StartField;
            }
            match st {
                St::StartField => {
                    if c == '\n' || c == '\r' {
                        fields.push(std::mem::take(&mut field));
                        records.push(std::mem::take(&mut fields));
                        st = eol(c);
                    } else if c == self.quotechar {
                        st = St::InQuoted;
                    } else if c == ' ' && self.skipinitialspace {
                    } else if c == self.delimiter {
                        fields.push(std::mem::take(&mut field));
                    } else {
                        field.push(c);
                        st = St::InField;
                    }
                }
                St::InField => {
                    if c == '\n' || c == '\r' {
                        fields.push(std::mem::take(&mut field));
                        records.push(std::mem::take(&mut fields));
                        st = eol(c);
                    } else if c == self.delimiter {
                        fields.push(std::mem::take(&mut field));
                        st = St::StartField;
                    } else {
                        field.push(c);
                    }
                }
                St::InQuoted => {
                    if c == self.quotechar {
                        st = St::QuoteInQuoted;
                    } else {
                        field.push(c);
                    }
                }
                St::QuoteInQuoted => {
                    if c == self.quotechar {
                        field.push(c);
                        st = St::InQuoted;
                    } else if c == self.delimiter {
                        fields.push(std::mem::take(&mut field));
                        st = St::StartField;
                    } else if c == '\n' || c == '\r' {
                        fields.push(std::mem::take(&mut field));
                        records.push(std::mem::take(&mut fields));
                        st = eol(c);
                    } else {
                        field.push(c);
                        st = St::InField;
                    }
                }
                St::StartRecord | St::EatLf => unreachable!(),
            }
        }
        if matches!(st, St::StartField | St::InField | St::InQuoted | St::QuoteInQuoted) && (!field.is_empty() || !fields.is_empty() || st != St::StartField) {
            fields.push(field);
            records.push(fields);
        }
        records
    }

    /// Écrivain de Python : guillemets au besoin (ou partout), doublés à l'intérieur.
    pub fn write_row<'a>(&self, out: &mut String, fields: impl Iterator<Item = &'a str>) {
        let mut fields = fields.peekable();
        let first = fields.next();
        let single = first.is_some() && fields.peek().is_none();
        for (i, f) in first.into_iter().chain(fields).enumerate() {
            if i > 0 {
                out.push(self.delimiter);
            }
            let quote = self.quote_all || (single && f.is_empty()) || f.chars().any(|c| c == self.delimiter || c == self.quotechar || c == '\r' || c == '\n');
            if quote {
                out.push(self.quotechar);
                for c in f.chars() {
                    if c == self.quotechar {
                        out.push(c);
                    }
                    out.push(c);
                }
                out.push(self.quotechar);
            } else {
                out.push_str(f);
            }
        }
        out.push_str(self.lineterminator);
    }
}

/// Sniffer._guess_quote_and_delimiter : (guillemet, séparateur, espace après
/// le séparateur), d'après les champs entre guillemets.
fn guess_quote_and_delimiter(data: &str) -> (Option<char>, Option<char>, bool) {
    let d: Vec<char> = data.chars().collect();
    let n = d.len();
    let is_quote = |c: char| c == '"' || c == '\'';
    let line_start = |i: usize| i == 0 || d[i - 1] == '\n';
    let line_end = |i: usize| i == n || d[i] == '\n';
    // Correspondances : (guillemet, séparateur, espace).
    type M = (char, Option<char>, bool);
    let patterns: [&dyn Fn(usize) -> Option<(M, usize)>; 4] = [
        // ,"…",
        &|i| {
            let delim = d[i];
            if !delim_class(delim) {
                return None;
            }
            for space in [true, false] {
                let qi = i + 1 + space as usize;
                if (space && d.get(i + 1) != Some(&' ')) || qi >= n || !is_quote(d[qi]) {
                    continue;
                }
                let q = d[qi];
                if let Some(k) = (qi + 1..n.saturating_sub(1)).find(|&k| d[k] == q && d[k + 1] == delim) {
                    return Some(((q, Some(delim), space), k + 2));
                }
            }
            None
        },
        // "…",
        &|i| {
            if !line_start(i) || !is_quote(d[i]) {
                return None;
            }
            let q = d[i];
            let k = (i + 1..n.saturating_sub(1)).find(|&k| d[k] == q && delim_class(d[k + 1]))?;
            let space = d.get(k + 2) == Some(&' ');
            Some(((q, Some(d[k + 1]), space), k + 2 + space as usize))
        },
        // ,"…"
        &|i| {
            let delim = d[i];
            if !delim_class(delim) {
                return None;
            }
            for space in [true, false] {
                let qi = i + 1 + space as usize;
                if (space && d.get(i + 1) != Some(&' ')) || qi >= n || !is_quote(d[qi]) {
                    continue;
                }
                let q = d[qi];
                if let Some(k) = (qi + 1..n).find(|&k| d[k] == q && line_end(k + 1)) {
                    return Some(((q, Some(delim), space), k + 1));
                }
            }
            None
        },
        // "…"
        &|i| {
            if !line_start(i) || !is_quote(d[i]) {
                return None;
            }
            let q = d[i];
            let k = (i + 1..n).find(|&k| d[k] == q && line_end(k + 1))?;
            Some(((q, None, false), k + 1))
        },
    ];
    for pattern in patterns {
        let mut matches: Vec<M> = Vec::new();
        let mut i = 0;
        while i < n {
            match pattern(i) {
                Some((m, end)) => {
                    matches.push(m);
                    i = end.max(i + 1);
                }
                None => i += 1,
            }
        }
        if matches.is_empty() {
            continue;
        }
        // Le plus fréquent, le premier rencontré à égalité (max() de Python).
        let most = |items: Vec<char>| -> Option<(char, usize)> {
            let mut counts: Vec<(char, usize)> = Vec::new();
            for c in items {
                match counts.iter_mut().find(|(x, _)| *x == c) {
                    Some(e) => e.1 += 1,
                    None => counts.push((c, 1)),
                }
            }
            counts.into_iter().fold(None, |best: Option<(char, usize)>, x| if best.is_none_or(|b| x.1 > b.1) { Some(x) } else { best })
        };
        let quote = most(matches.iter().map(|m| m.0).collect()).map(|q| q.0);
        let spaces = matches.iter().filter(|m| m.1.is_some() && m.2).count();
        return match most(matches.iter().filter_map(|m| m.1).collect()) {
            Some(('\n', _)) | None => (quote, None, false),
            Some((delim, count)) => (quote, Some(delim), count == spaces),
        };
    }
    (None, None, false)
}

/// Sniffer._guess_delimiter : le caractère présent un même nombre de fois
/// sur (presque) toutes les lignes, par lots de 10 lignes.
fn guess_delimiter(data: &str) -> (Option<char>, bool) {
    let lines: Vec<&str> = data.split('\n').filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return (None, false);
    }
    let chunk = lines.len().min(10);
    // Par caractère : fréquence par ligne → nombre de lignes (ordre d'insertion).
    let mut char_freq: Vec<Vec<(usize, usize)>> = vec![Vec::new(); 127];
    let mut modes: Vec<(u8, (usize, usize))> = Vec::new();
    let mut delims: Vec<(u8, (usize, usize))> = Vec::new();
    let skip = |delim: char| lines[0].matches(delim).count() == lines[0].matches(&format!("{delim} ")).count();
    let (mut start, mut iteration) = (0, 0);
    while start < lines.len() {
        iteration += 1;
        for line in &lines[start..(start + chunk).min(lines.len())] {
            let mut counts = [0usize; 127];
            for c in line.chars() {
                if (c as u32) < 127 {
                    counts[c as usize] += 1;
                }
            }
            for (ch, freq) in char_freq.iter_mut().enumerate() {
                match freq.iter_mut().find(|(f, _)| *f == counts[ch]) {
                    Some(e) => e.1 += 1,
                    None => freq.push((counts[ch], 1)),
                }
            }
        }
        for (ch, items) in char_freq.iter().enumerate() {
            if items.len() == 1 && items[0].0 == 0 {
                continue;
            }
            // Fréquence la plus courante, et son nombre de lignes diminué de
            // celui des autres fréquences (consistance).
            let best = items.iter().fold(items[0], |b, &x| if x.1 > b.1 { x } else { b });
            let others: usize = items.iter().map(|x| x.1).sum::<usize>() - best.1;
            let entry = (best.0, best.1.saturating_sub(others));
            match modes.iter_mut().find(|(c, _)| *c as usize == ch) {
                Some(m) => m.1 = entry,
                None => modes.push((ch as u8, entry)),
            }
        }
        let total = (chunk * iteration).min(lines.len()) as f64;
        let mut consistency = 1.0;
        while delims.is_empty() && consistency >= 0.9 {
            for &(k, v) in &modes {
                if v.0 > 0 && v.1 > 0 && v.1 as f64 / total >= consistency {
                    delims.push((k, v));
                }
            }
            consistency -= 0.01;
        }
        if delims.len() == 1 {
            let d = delims[0].0 as char;
            return (Some(d), skip(d));
        }
        start += chunk;
    }
    if delims.is_empty() {
        return (None, false);
    }
    for p in [',', '\t', ';', ' ', ':'] {
        if delims.iter().any(|&(k, _)| k as char == p) {
            return (Some(p), skip(p));
        }
    }
    let d = delims.iter().max_by_key(|&&(k, v)| (v, k)).expect("au moins un séparateur").0 as char;
    (Some(d), skip(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_common_formats() {
        assert_eq!(Dialect::sniff("nom,adresse,cp\nA,8 bd du port,80000\nB,rue x,75004\n").delimiter, ',');
        assert_eq!(Dialect::sniff("id;latitude;longitude\n1;48.8566;2.3522\n").delimiter, ';');
        assert_eq!(Dialect::sniff("a\tb\n1\t2\n").delimiter, '\t');
        assert_eq!(Dialect::sniff("\"a\";\"b c\"\n\"1\";\"2\"\n").delimiter, ';');
        let d = Dialect::sniff("'a'|'b'\n'1'|'2'\n");
        assert_eq!((d.delimiter, d.quotechar), ('|', '\''));
    }

    #[test]
    fn reads_and_writes_like_python() {
        let d = Dialect { delimiter: ',', quotechar: '"', skipinitialspace: false, lineterminator: "\r\n", quote_all: false };
        let rows = d.read("a,\"b,c\",\"d\"\"e\"\r\n\r\nx,y\r\n");
        assert_eq!(rows, vec![vec!["a", "b,c", "d\"e"], vec![], vec!["x", "y"]]);
        let mut out = String::new();
        d.write_row(&mut out, ["a", "b,c", "d\"e", "75, Paris, Île-de-France"].into_iter());
        assert_eq!(out, "a,\"b,c\",\"d\"\"e\",\"75, Paris, Île-de-France\"\r\n");
    }

    #[test]
    fn python_float_repr() {
        assert_eq!(py_float(45.0), "45.0");
        assert_eq!(py_float(2.2901), "2.2901");
        assert_eq!(py_float(0.6), "0.6");
    }
}
