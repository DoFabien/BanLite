//! Géocodage inverse : plus proches points d'adresse par l'index spatial des voies.

use crate::geo::{LocalMetric, from_micro, haversine_m, is_valid_point, to_micro};
use crate::geocoder::{Filter, Geocoder, History, Hit, Kind};
use crate::kdtree;

/// Points examinés au plus, par résultat demandé, pour trouver des voies ou
/// des communes distinctes : une commune dense compte des dizaines de
/// milliers de points.
const SCAN_PER_STREET: usize = 2_000;
const SCAN_PER_MUNICIPALITY: usize = 50_000;
/// Distance (m) à laquelle le score d'un résultat inverse tombe à 0,5.
const HALF_SCORE_M: f64 = 100.0;

/// Score d'un résultat inverse, selon sa distance (m) au point demandé.
fn score(dist: f64) -> f32 {
    (HALF_SCORE_M / (HALF_SCORE_M + dist)) as f32
}

/// Requête de géocodage inverse.
pub struct ReverseQuery<'q> {
    /// Longitude du point, en degrés (de -180 à 180).
    pub lon: f64,
    /// Latitude du point, en degrés (de -90 à 90).
    pub lat: f64,
    /// Nombre maximal de résultats.
    pub limit: usize,
    /// Type de résultat cherché ; des numéros par défaut.
    pub kind: Option<Kind>,
    /// Filtre sur le code postal.
    pub postcode: Option<&'q str>,
    /// Filtre sur le code INSEE, comme [`Query::citycode`](crate::search::Query::citycode).
    pub citycode: Option<&'q str>,
}

impl Geocoder<'_> {
    /// Résultats les plus proches du point, par distance croissante : numéros,
    /// voies ou communes distinctes (trouvées par leurs points d'adresse les
    /// plus proches, puis données à leur propre position), ou lieux-dits.
    /// Score et distance se rapportent à la position du résultat. Le nombre
    /// de points examinés est borné : avec des filtres sélectifs, ou pour des
    /// voies ou des communes d'une zone dense, il peut y avoir moins de
    /// `limit` résultats. Rien pour un point hors bornes (latitude au-delà de
    /// ±90, longitude au-delà de ±180).
    pub fn reverse(&self, q: &ReverseQuery) -> Vec<Hit> {
        let idx = &self.idx;
        if q.limit == 0 || !is_valid_point(q.lon, q.lat) {
            return Vec::new();
        }
        // Code postal et INSEE : sur la voie (ou la commune, le lieu-dit) du résultat.
        let filter = self.filter(None, q.postcode, q.citycode, History::Include);
        if filter.rejects_all {
            return Vec::new();
        }
        let metric = LocalMetric::new(to_micro(q.lon), to_micro(q.lat));
        if q.kind == Some(Kind::Locality) {
            return self.nearest_localities(q, &filter, &metric);
        }
        let kind = q.kind.unwrap_or(Kind::Housenumber);
        let max_scan = q.limit.saturating_mul(if kind == Kind::Municipality { SCAN_PER_MUNICIPALITY } else { SCAN_PER_STREET });
        // (entité ou point d'adresse, voie) déjà retenus
        let mut seen: Vec<usize> = Vec::new();
        let mut hits = Vec::new();
        let mut scanned = 0;
        idx.nearest_addresses(&metric, |a, street, _, _| {
            scanned += 1;
            let key = match kind {
                _ if kind != Kind::Municipality && !self.accepts(&filter, street) => None,
                Kind::Housenumber => Some(a),
                Kind::Street => Some(street),
                // Traité à part (nearest_localities) : pas de lieu-dit dans cet arbre.
                Kind::Locality => None,
                // Une commune une seule fois, quel que soit le code postal.
                Kind::Municipality => self.street_municipality(&filter, street).filter(|&m| !seen.iter().any(|&s| idx.ent_commune[s] == idx.ent_commune[m])),
            };
            if let Some(key) = key.filter(|k| !seen.contains(k)) {
                seen.push(key);
                let mut hit = match kind {
                    Kind::Housenumber => self.address_hit(street, a, 0.0),
                    _ => self.entity_hit(key, 0.0, &filter),
                };
                // Voie ou commune trouvée par son point d'adresse le plus
                // proche, mais donnée comme addok à sa propre position :
                // distance et score se rapportent à celle-ci. Un numéro est
                // donné à la position de son point.
                let d = haversine_m(q.lon, q.lat, hit.lon, hit.lat);
                (hit.distance, hit.score) = (Some(d), score(d));
                hits.push(hit);
            }
            hits.len() < q.limit && scanned < max_scan
        });
        // Les voies et communes retenues sont classées, comme chez addok, par
        // la distance à leur position. Les numéros le sont déjà, à
        // l'approximation près de la métrique locale : le tri, stable, ne
        // corrige que ses écarts loin du point.
        hits.sort_by(|a, b| a.distance.unwrap_or(0.0).total_cmp(&b.distance.unwrap_or(0.0)));
        hits
    }

    /// Lieux-dits les plus proches : ils n'ont pas de points d'adresse et
    /// forment leur propre arbre k-d, sur la position de l'entité.
    fn nearest_localities(&self, q: &ReverseQuery, filter: &Filter, metric: &LocalMetric) -> Vec<Hit> {
        let idx = &self.idx;
        let mut hits = Vec::new();
        let mut scanned = 0;
        kdtree::nearest(idx.loc_kd, idx.ent_lon, idx.ent_lat, metric, |e, _| {
            let e = e as usize;
            scanned += 1;
            if !self.accepts(filter, e) {
                return scanned < q.limit.saturating_mul(SCAN_PER_STREET);
            }
            let dist = haversine_m(q.lon, q.lat, from_micro(idx.ent_lon[e]), from_micro(idx.ent_lat[e]));
            let mut hit = self.entity_hit(e, score(dist), filter);
            hit.distance = Some(dist);
            hits.push(hit);
            hits.len() < q.limit
        });
        hits
    }
}
