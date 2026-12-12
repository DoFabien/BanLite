//! Génération de jeux de requêtes d'évaluation à partir de la BAN : chaque
//! adresse tirée donne une requête par jeu (variante de saisie), avec la
//! réponse attendue. Le fichier TSV produit sert à évaluer de la même façon
//! notre moteur et addok.

use anyhow::Result;
use banlite::build::for_each_record;
use std::fmt::Write as _;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub const HEADER: &str = "set\tendpoint\tq\tlat\tlon\tautocomplete\texp_type\texp_id\texp_lon\texp_lat";

/// Générateur pseudo-aléatoire déterministe (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Abréviations des types de voie de la DGFiP (cadastre, DVF).
const DGFIP: &[(&str, &str)] = &[
    ("avenue", "AV"),
    ("boulevard", "BD"),
    ("chemin", "CHE"),
    ("route", "RTE"),
    ("place", "PL"),
    ("impasse", "IMP"),
    ("allée", "ALL"),
    ("allee", "ALL"),
    ("faubourg", "FG"),
    ("square", "SQ"),
    ("lotissement", "LOT"),
    ("résidence", "RES"),
    ("residence", "RES"),
    ("hameau", "HAM"),
    ("cours", "CRS"),
];

const STREET_TYPES: &[&str] = &[
    "rue",
    "avenue",
    "boulevard",
    "chemin",
    "route",
    "place",
    "impasse",
    "allée",
    "allee",
    "square",
    "quai",
    "cours",
    "lotissement",
    "résidence",
    "hameau",
    "passage",
];

fn strip_accents(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ÿ' => 'y',
            'À' | 'Â' | 'Ä' => 'A',
            'Ç' => 'C',
            'É' | 'È' | 'Ê' | 'Ë' => 'E',
            'Î' | 'Ï' => 'I',
            'Ô' | 'Ö' => 'O',
            'Ù' | 'Û' | 'Ü' => 'U',
            _ => c,
        })
        .collect()
}

/// Introduit une faute de frappe (substitution, suppression, insertion ou
/// inversion) dans un mot d'au moins 5 lettres, choisi au hasard.
fn typo(text: &str, rng: &mut Rng) -> String {
    let words: Vec<&str> = text.split(' ').collect();
    let eligible: Vec<usize> = (0..words.len()).filter(|&i| words[i].chars().filter(|c| c.is_alphabetic()).count() >= 5).collect();
    if eligible.is_empty() {
        return text.to_string();
    }
    let wi = eligible[rng.below(eligible.len())];
    let mut chars: Vec<char> = words[wi].chars().collect();
    let pos = 1 + rng.below(chars.len() - 1);
    let letter = (b'a' + rng.below(26) as u8) as char;
    match rng.below(4) {
        0 => chars[pos] = letter,
        1 => {
            chars.remove(pos);
        }
        2 => chars.insert(pos, letter),
        _ => chars.swap(pos - 1, pos),
    }
    let mut out: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    out[wi] = chars.into_iter().collect();
    out.join(" ")
}

fn first_word(voie: &str) -> (&str, &str) {
    voie.split_once(' ').unwrap_or((voie, ""))
}

fn standard_rep(rep: &str) -> bool {
    let r = rep.trim().to_lowercase();
    r.is_empty() || matches!(r.as_str(), "bis" | "ter" | "quater" | "quinquies") || (r.len() == 1 && r.as_bytes()[0].is_ascii_lowercase())
}

struct Address {
    id: String,
    num: String,
    voie: String,
    cp: String,
    insee: String,
    commune: String,
    acheminement: String,
    lon: f64,
    lat: f64,
}

#[allow(clippy::too_many_arguments)]
fn line(out: &mut String, set: &str, endpoint: &str, q: &str, point: Option<(f64, f64)>, auto: bool, exp: (&str, &str, f64, f64)) {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let (lat, lon) = point.map_or((String::new(), String::new()), |(lon, lat)| (format!("{lat:.6}"), format!("{lon:.6}")));
    let _ = writeln!(out, "{set}\t{endpoint}\t{}\t{lat}\t{lon}\t{}\t{}\t{}\t{:.6}\t{:.6}", clean(q), auto as u8, exp.0, exp.1, exp.2, exp.3);
}

pub fn generate(inputs: &[PathBuf], output: &Path, step: usize, seed: u64) -> Result<usize> {
    let mut rng = Rng(seed);
    let mut picked: Vec<Address> = Vec::new();
    let mut i = 0usize;
    for path in inputs {
        for_each_record(path, |c, rec| {
            i += 1;
            if !i.is_multiple_of(step) || !standard_rep(&rec[c.rep]) || rec[c.nom_voie].is_empty() || rec[c.code_postal].is_empty() {
                return Ok(());
            }
            let (Ok(lon), Ok(lat)) = (rec[c.lon].parse::<f64>(), rec[c.lat].parse::<f64>()) else { return Ok(()) };
            let rep = rec[c.rep].trim();
            picked.push(Address {
                id: rec[c.id].to_lowercase(),
                num: if rep.is_empty() { rec[c.numero].to_string() } else { format!("{} {rep}", &rec[c.numero]) },
                voie: rec[c.nom_voie].to_string(),
                cp: rec[c.code_postal].to_string(),
                insee: rec[c.code_insee].to_string(),
                commune: rec[c.nom_commune].to_string(),
                acheminement: rec[c.libelle_acheminement].to_string(),
                lon,
                lat,
            });
            Ok(())
        })?;
    }

    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    let mut count = 0;
    for (k, a) in picked.iter().enumerate() {
        let hn = ("housenumber", a.id.as_str(), a.lon, a.lat);
        let (num, voie, cp, com) = (&a.num, &a.voie, &a.cp, &a.commune);
        let mut add = |set: &str, q: &str, point, auto, exp| {
            line(&mut out, set, "search", q, point, auto, exp);
            count += 1;
        };
        add("complete", &format!("{num} {voie} {cp} {com}"), None, false, hn);
        add("postale", &format!("{num} {voie} {cp} {}", a.acheminement), None, false, hn);
        add("sans_cp", &format!("{num} {voie} {}", a.acheminement).to_lowercase(), None, false, hn);
        add("faute_voie", &format!("{num} {} {cp} {com}", typo(voie, &mut rng)), None, false, hn);
        add("faute_commune", &format!("{num} {voie} {}", typo(com, &mut rng)), None, false, hn);
        let (first, rest) = first_word(voie);
        let lower = first.to_lowercase();
        let abbr = DGFIP.iter().find(|(full, _)| *full == lower).map_or(first.to_string(), |(_, ab)| ab.to_string());
        let dgfip = strip_accents(&format!("{num} {abbr} {rest} {cp} {com}")).to_uppercase().replace(['-', '\''], " ");
        add("dgfip", &dgfip, None, false, hn);
        if STREET_TYPES.contains(&lower.as_str()) && !rest.is_empty() {
            add("sans_type", &format!("{num} {rest} {cp} {com}"), None, false, hn);
        }
        // Identifiant BAN : commune_voie_numéro[_indice].
        let street_id = a.id.split('_').take(2).collect::<Vec<_>>().join("_");
        add("voie", &format!("{voie} {cp} {com}"), None, false, ("street", &street_id, a.lon, a.lat));
        add("commune", com, None, false, ("municipality", &a.insee, a.lon, a.lat));
        // Point proche (≤ 3 km) et requête sans localité : la proximité doit départager.
        let (r, th) = (3000.0 * rng.unit().sqrt(), std::f64::consts::TAU * rng.unit());
        let near = (a.lon + r * th.cos() / (111_320.0 * a.lat.to_radians().cos()), a.lat + r * th.sin() / 110_540.0);
        add("proximite", &format!("{num} {voie}"), Some(near), false, hn);
        // Point éloigné : le texte, qui nomme la commune, doit l'emporter.
        let far = &picked[(k + picked.len() / 2) % picked.len()];
        add("point_eloigne", &format!("{num} {voie} {com}"), Some((far.lon, far.lat)), false, hn);
        let cut = com.chars().count().div_ceil(2).max(3);
        add("autocompletion", &format!("{num} {voie} {cp} {}", com.chars().take(cut).collect::<String>()), None, true, hn);
        // Inverse : point d'adresse décalé de moins de 15 m.
        let (r, th) = (15.0 * rng.unit().sqrt(), std::f64::consts::TAU * rng.unit());
        let jitter = (a.lon + r * th.cos() / (111_320.0 * a.lat.to_radians().cos()), a.lat + r * th.sin() / 110_540.0);
        line(&mut out, "inverse", "reverse", "", Some(jitter), false, hn);
        count += 1;
    }
    let mut w = BufWriter::new(std::fs::File::create(output)?);
    w.write_all(out.as_bytes())?;
    w.flush()?;
    Ok(count)
}
