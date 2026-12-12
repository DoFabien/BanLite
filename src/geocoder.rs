//! Point d'entrée du moteur : l'index ouvert et les types de résultats
//! communs au géocodage direct (`search`) et inverse (`reverse`).

use crate::build::NO_OLD;
use crate::format::IndexFile;
use crate::geo::from_micro;
use crate::index::{Index, KIND_LOCALITY, KIND_MUNICIPALITY, KIND_STREET};
use crate::territory;
use anyhow::Result;
use levenshtein_automata::LevenshteinAutomatonBuilder;
use serde::Serialize;

/// Taille des blocs de termes consécutifs dont on garde la fréquence maximale.
pub(crate) const DF_BLOCK: usize = 256;

/// Moteur de géocodage : l'index ouvert et des tables calculées une fois à
/// l'ouverture. Emprunte le fichier d'index ; partageable entre threads.
pub struct Geocoder<'a> {
    /// Index ouvert.
    pub idx: Index<'a>,
    /// Constructeurs d'automates de Levenshtein (distance 1 et 2, avec
    /// transpositions), coûteux à créer : faits une fois au démarrage.
    pub(crate) lev: [LevenshteinAutomatonBuilder; 2],
    /// Plus grande fréquence (df) de chaque bloc de DF_BLOCK termes : donne
    /// vite la complétion la plus fréquente d'un préfixe, quelle que soit la
    /// taille de sa plage.
    pub(crate) block_max_df: Vec<u32>,
    /// Numéros de commune triés par code INSEE (en minuscules), pour résoudre
    /// le filtre `citycode` par dichotomie.
    pub(crate) com_by_insee: Vec<u32>,
    /// De même pour les anciennes communes.
    pub(crate) old_by_insee: Vec<u32>,
}

impl<'a> Geocoder<'a> {
    /// Prépare le moteur sur un fichier d'index ouvert ; erreur si une section
    /// manque ou si l'index est incohérent (cf. [`Index::new`]).
    pub fn new(file: &'a IndexFile) -> Result<Self> {
        let idx = Index::new(file)?;
        let n = idx.terms.len();
        let block_max_df =
            (0..n.div_ceil(DF_BLOCK)).map(|b| (b * DF_BLOCK..n.min((b + 1) * DF_BLOCK)).map(|t| idx.df(t as u32)).max().unwrap_or(0) as u32).collect();
        let mut com_by_insee: Vec<u32> = (0..idx.com_insee.len() as u32).collect();
        com_by_insee.sort_by_cached_key(|&c| idx.com_insee.get(c as usize).to_ascii_lowercase());
        let mut old_by_insee: Vec<u32> = (0..idx.old_insee.len() as u32).collect();
        old_by_insee.sort_by_cached_key(|&c| idx.old_insee.get(c as usize).to_ascii_lowercase());
        Ok(Self { idx, lev: [LevenshteinAutomatonBuilder::new(1, true), LevenshteinAutomatonBuilder::new(2, true)], block_max_df, com_by_insee, old_by_insee })
    }
}

/// Type de résultat, nommé comme le `type` d'addok.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Numéro (et indice de répétition) dans une voie.
    Housenumber,
    /// Voie.
    Street,
    /// Lieu-dit.
    Locality,
    /// Commune.
    Municipality,
}

impl Kind {
    /// Type nommé comme chez addok (`housenumber`, `street`, `locality`,
    /// `municipality`) ; None pour un autre nom.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "housenumber" => Some(Self::Housenumber),
            "street" => Some(Self::Street),
            "locality" => Some(Self::Locality),
            "municipality" => Some(Self::Municipality),
            _ => None,
        }
    }

    /// Nom du type, comme chez addok : l'inverse de [`parse`](Self::parse).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Housenumber => "housenumber",
            Self::Street => "street",
            Self::Locality => "locality",
            Self::Municipality => "municipality",
        }
    }
}

/// Place de l'historique dans une recherche, pour un index construit avec
/// les adresses et les lieux-dits que la BAN ne publie plus. Sans historique
/// dans l'index,
/// `Include` et `Exclude` reviennent au même et `Only` ne trouve rien.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum History {
    /// Adresses actuelles et adresses disparues, les actuelles devant à
    /// texte égal.
    #[default]
    Include,
    /// Adresses actuelles seules. Les anciens noms des voies actuelles
    /// mènent toujours à elles.
    Exclude,
    /// Adresses, voies et lieux-dits disparus seuls.
    Only,
}

impl History {
    /// Valeur nommée comme dans l'API (`include`, `exclude`, `only`) ; None
    /// pour un autre nom.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "include" => Some(Self::Include),
            "exclude" => Some(Self::Exclude),
            "only" => Some(Self::Only),
            _ => None,
        }
    }

    /// Nom de la valeur : l'inverse de [`parse`](Self::parse).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Include => "include",
            Self::Exclude => "exclude",
            Self::Only => "only",
        }
    }
}

/// Résultat, avec les propriétés GeoJSON d'addok (API Adresse). `lon` et
/// `lat` ne sont pas des propriétés : ils donnent la géométrie.
#[derive(Clone, Debug, Serialize)]
pub struct Hit {
    /// Libellé complet ("36 Rue du Temple 75004 Paris") ; le nom seul pour une
    /// commune, ou quand il est celui de la ville.
    pub label: String,
    /// Pertinence dans [0, 1] : score textuel combiné à l'importance et à la
    /// proximité du point de référence ; en inverse, selon la distance seule
    /// (0,5 à 100 m).
    pub score: f32,
    /// Numéro et indice accolés, dans la casse de la BAN ("6A", "38bis"),
    /// pour un numéro.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub housenumber: Option<String>,
    /// Identifiant addok : clé de la voie ("75104_9191"), suivie pour un
    /// numéro du numéro sur 5 chiffres et de l'indice en minuscules
    /// ("75104_9191_00036_bis") ; identifiant du lieu-dit ; code INSEE d'une
    /// commune.
    pub id: String,
    /// Identifiant BAN (UUID), si l'index le connaît.
    #[serde(rename = "banId", skip_serializing_if = "Option::is_none")]
    pub ban_id: Option<String>,
    /// Nom de la voie, du lieu-dit ou de la commune ; précédé du numéro pour
    /// un numéro ("36 Rue du Temple").
    pub name: String,
    /// Code postal sur 5 chiffres. Pour une commune, le premier de sa liste
    /// officielle (index construit avec `communes.json`), sauf filtre sur le
    /// code postal.
    pub postcode: String,
    /// Code INSEE de la commune, ou de l'arrondissement municipal ("75104").
    pub citycode: String,
    /// Coordonnées dans la projection légale du territoire (Lambert-93 en
    /// métropole), en mètres ; None hors des territoires connus.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Ordonnée, comme `x`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Population, pour une commune.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub population: Option<u32>,
    /// Commune ; « Paris » pour un arrondissement, nommé dans `district`.
    pub city: String,
    /// Arrondissement municipal ("Paris 4e Arrondissement"), hors entité
    /// commune.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub district: Option<String>,
    /// Code INSEE de l'ancienne commune (déléguée ou associée).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldcitycode: Option<String>,
    /// Nom de l'ancienne commune.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldcity: Option<String>,
    /// « 75, Paris, Île-de-France ».
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Type de résultat (propriété `type`).
    #[serde(rename = "type")]
    pub kind: Kind,
    /// Importance de l'entité dans [0, 1] (celle de la voie pour un numéro).
    pub importance: f32,
    /// Nom de la voie, pour un numéro.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub street: Option<String>,
    /// Distance en mètres au point de référence, s'il y en a un (entière,
    /// tronquée, comme addok).
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "whole_meters")]
    pub distance: Option<f64>,
    /// Pour une adresse que la BAN ne publie plus (index construit avec un
    /// historique) : date `AAAA-MM-JJ` de la dernière publication où elle
    /// figure ; pour une voie disparue, celle de sa dernière adresse ; pour
    /// un lieu-dit disparu, la sienne. Absent pour une adresse actuelle :
    /// c'est ce qui les distingue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_published: Option<String>,
    /// Longitude en degrés (WGS84).
    #[serde(skip)]
    pub lon: f64,
    /// Latitude en degrés (WGS84).
    #[serde(skip)]
    pub lat: f64,
}

fn whole_meters<S: serde::Serializer>(d: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.serialize_u64(crate::geo::addok_whole_meters(*d)),
        None => s.serialize_none(),
    }
}

/// UUID sous sa forme textuelle ; None pour l'identifiant nul (inconnu).
fn uuid(b: &[u8; 16]) -> Option<String> {
    if b.iter().all(|&x| x == 0) {
        return None;
    }
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Some(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

/// Date AAAAMMJJ de l'index, sous sa forme `AAAA-MM-JJ`.
fn date(d: u32) -> String {
    format!("{:04}-{:02}-{:02}", d / 10_000, d / 100 % 100, d % 100)
}

/// Filtres d'une requête, résolus une fois plutôt que pour chaque entrée
/// des listes : le code postal en entier, le code INSEE en numéros de commune.
#[derive(Default)]
pub(crate) struct Filter {
    kind: Option<u8>,
    postcode: Option<u32>,
    /// Code INSEE : commune (ou ville entière de ses arrondissements), et
    /// ancienne commune de même code, comme addok qui les cherche toutes.
    citycode: bool,
    commune: Option<u32>,
    old: Option<u32>,
    /// Entités de l'historique seules (true) ou écartées (false).
    pub history: Option<bool>,
    /// Un filtre ne peut rien accepter (code postal invalide, code INSEE inconnu).
    pub rejects_all: bool,
}

impl Hit {
    /// Place le résultat : position et coordonnées projetées.
    pub fn locate(&mut self, lon: f64, lat: f64) {
        (self.lon, self.lat) = (lon, lat);
        let xy = territory::project(&self.citycode, lon, lat);
        (self.x, self.y) = (xy.map(|p| p.0), xy.map(|p| p.1));
    }
}

impl Geocoder<'_> {
    pub(crate) fn filter(&self, kind: Option<Kind>, postcode: Option<&str>, citycode: Option<&str>, history: History) -> Filter {
        let idx = &self.idx;
        // Sans historique dans l'index, il n'y a rien à écarter, ni à garder.
        let has_history = idx.n_current() < idx.n_entities();
        let history = match history {
            History::Include => None,
            History::Exclude => has_history.then_some(false),
            History::Only => Some(true),
        };
        let postcode = postcode.map(|pc| pc.parse::<u32>().ok());
        let find = |sorted: &[u32], pool: &crate::format::StrPool, cc: &str| {
            let lower = |s: &str| s.bytes().map(|b| b.to_ascii_lowercase()).collect::<Vec<u8>>();
            let cc = lower(cc);
            sorted.binary_search_by(|&c| lower(pool.get(c as usize)).cmp(&cc)).ok().map(|i| sorted[i])
        };
        let commune = citycode.map(|cc| find(&self.com_by_insee, &idx.com_insee, cc));
        let old = citycode.and_then(|cc| find(&self.old_by_insee, &idx.old_insee, cc));
        Filter {
            kind: kind.map(|k| match k {
                Kind::Municipality => KIND_MUNICIPALITY,
                Kind::Locality => KIND_LOCALITY,
                Kind::Street | Kind::Housenumber => KIND_STREET,
            }),
            postcode: postcode.flatten(),
            citycode: citycode.is_some(),
            commune: commune.flatten(),
            old,
            history,
            rejects_all: postcode == Some(None) || (commune == Some(None) && old.is_none()) || (history == Some(true) && !has_history),
        }
    }

    /// L'entité passe-t-elle les filtres ?
    pub(crate) fn accepts(&self, f: &Filter, e: usize) -> bool {
        let idx = &self.idx;
        !f.rejects_all
            && f.history.is_none_or(|h| idx.historical(e).is_some() == h)
            && f.kind.is_none_or(|k| idx.ent_kind[e] == k)
            && f.postcode.is_none_or(|pc| idx.ent_postcode[e] == pc)
            && (!f.citycode || {
                let c = idx.ent_commune[e];
                // Une commune n'est pas dans la ville de ses arrondissements :
                // seules ses voies et lieux-dits le sont.
                let parent = if idx.ent_kind[e] == KIND_MUNICIPALITY { c } else { idx.com_parent[c as usize] };
                f.commune.is_some_and(|f| c == f || parent == f) || f.old.is_some_and(|o| idx.ent_old[e] == o)
            })
    }

    /// Commune d'une voie, pour l'inverse : la sienne, ou la ville entière
    /// de ses arrondissements si c'est elle que désigne le filtre `citycode`
    /// (une commune n'est pas dans la ville de ses arrondissements, voir
    /// `accepts`). None si les filtres l'écartent.
    pub(crate) fn street_municipality(&self, f: &Filter, street: usize) -> Option<usize> {
        let idx = &self.idx;
        let c = idx.ent_commune[street];
        let parent = idx.com_parent[c as usize];
        let m = if parent != c && f.commune == Some(parent) { idx.first_municipality(parent) } else { idx.municipality(c, idx.ent_postcode[street]) };
        m.filter(|&m| self.accepts(f, m))
    }

    /// Résultat pour une voie, un lieu-dit ou une commune, trouvé avec les
    /// filtres `f`.
    pub(crate) fn entity_hit(&self, e: usize, score: f32, f: &Filter) -> Hit {
        self.hit(e, score, f, true)
    }

    /// Comme [`Self::entity_hit`] ; sans son libellé si `label` est faux,
    /// pour une adresse, qui compose le sien.
    fn hit(&self, e: usize, score: f32, f: &Filter, label: bool) -> Hit {
        let idx = &self.idx;
        let commune = idx.ent_commune[e] as usize;
        let parent = idx.com_parent[commune] as usize;
        let name = idx.ent_name.get(e).to_string();
        let kind = match idx.ent_kind[e] {
            KIND_MUNICIPALITY => Kind::Municipality,
            KIND_LOCALITY => Kind::Locality,
            _ => Kind::Street,
        };
        let municipality = kind == Kind::Municipality;
        // Une commune a pour code postal le premier de sa liste officielle,
        // quel que soit celui de l'entité trouvée, comme chez addok ; sauf si
        // la requête filtre sur un code postal : c'est alors celui demandé
        // (celui de l'entité), et non un autre qui le contredirait.
        let postcode = match idx.com_postcode.map(|p| p[commune]) {
            Some(pc) if municipality && pc != 0 && f.postcode.is_none() => pc,
            _ => idx.ent_postcode[e],
        };
        let postcode = format!("{postcode:05}");
        // Dans un arrondissement, la commune est la ville entière.
        let (city, district) = if !municipality && parent != commune {
            (idx.com_name.get(parent).to_string(), Some(idx.com_name.get(commune).to_string()))
        } else {
            (idx.com_name.get(commune).to_string(), None)
        };
        let old = idx.ent_old[e] as usize;
        let has_old = idx.ent_old[e] != NO_OLD;
        let citycode = idx.com_insee.get(commune).to_string();
        let mut hit = Hit {
            // Comme addok-france : le nom seul quand c'est celui de la ville.
            label: match label {
                false => String::new(),
                true if municipality || name == city => name.clone(),
                true => format!("{name} {postcode} {city}"),
            },
            score,
            housenumber: None,
            id: idx.ent_key.get(e).to_string(),
            ban_id: idx.ent_ban.and_then(|b| uuid(&b[e])),
            name,
            postcode,
            context: territory::context(&citycode),
            citycode,
            x: None,
            y: None,
            population: municipality.then(|| idx.com_pop[commune]).filter(|&p| p > 0),
            city,
            district,
            oldcitycode: has_old.then(|| idx.old_insee.get(old).to_string()),
            oldcity: has_old.then(|| idx.old_name.get(old).to_string()),
            kind,
            importance: idx.ent_importance[e],
            street: None,
            distance: None,
            // Voie de l'historique : la date de sa dernière adresse ;
            // lieu-dit : la sienne.
            last_published: idx
                .historical(e)
                .and_then(|_| idx.addresses(e).filter_map(|a| idx.last_published(a)).max().or(idx.locality_last_published(e)))
                .map(date),
            lon: 0.0,
            lat: 0.0,
        };
        hit.locate(from_micro(idx.ent_lon[e]), from_micro(idx.ent_lat[e]));
        hit
    }

    /// Résultat pour le point d'adresse `a` de la voie `e`.
    pub(crate) fn address_hit(&self, e: usize, a: usize, score: f32) -> Hit {
        let idx = &self.idx;
        // Une voie : les filtres ne changent rien à son résultat.
        let mut hit = self.hit(e, score, &Filter::default(), false);
        let b = idx.block(e);
        let i = a - b.base;
        let rep = idx.rep(b.rep_rank(i));
        let num = b.num(i);
        // Numéro et indice accolés, dans la casse de la BAN ("6A", "38bis") ;
        // l'identifiant BAN met l'indice en minuscules.
        let (housenumber, id) = if rep.is_empty() {
            (num.to_string(), format!("{}_{num:05}", hit.id))
        } else {
            (format!("{num}{rep}"), format!("{}_{num:05}_{}", hit.id, rep.to_lowercase()))
        };
        hit.kind = Kind::Housenumber;
        hit.street = Some(std::mem::take(&mut hit.name));
        hit.name = format!("{housenumber} {}", hit.street.as_deref().unwrap_or_default());
        // Code postal et commune toujours : avec son numéro, le nom n'est
        // plus celui de la commune, même pour « Le Bourg » au Bourg.
        hit.label = [hit.name.as_str(), hit.postcode.as_str(), hit.city.as_str()].join(" ");
        hit.id = id;
        hit.ban_id = idx.adr_ban.and_then(|ids| uuid(&ids[a]));
        hit.last_published = idx.last_published(a).map(date);
        hit.housenumber = Some(housenumber);
        hit.locate(from_micro(b.lon(i)), from_micro(b.lat(i)));
        hit
    }
}
