//! Outils géographiques. Les coordonnées sont stockées en micro-degrés (i32).

const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Degrés en micro-degrés, arrondis au plus proche.
pub fn to_micro(deg: f64) -> i32 {
    (deg * 1e6).round() as i32
}

/// Micro-degrés en degrés.
pub fn from_micro(v: i32) -> f64 {
    v as f64 / 1e6
}

/// Vrai pour un point WGS84 en degrés : longitude dans [-180, 180], latitude
/// dans [-90, 90] ; faux aussi pour NaN et l'infini.
pub fn is_valid_point(lon: f64, lat: f64) -> bool {
    lon.abs() <= 180.0 && lat.abs() <= 90.0
}

/// Distance orthodromique en mètres entre deux points (degrés).
pub fn haversine_m(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    // L'arrondi peut donner a > 1 entre deux points diamétralement opposés.
    2.0 * EARTH_RADIUS_M * a.min(1.0).sqrt().asin()
}

/// Rayon terrestre des distances d'addok (6367 km).
const ADDOK_EARTH_RADIUS_M: f64 = 6_367_000.0;

/// Distance en mètres entiers telle qu'addok la donne : sur son rayon
/// terrestre (la formule de haversine est proportionnelle au rayon), tronquée.
pub fn addok_whole_meters(m: f64) -> u64 {
    (m.max(0.0) * (ADDOK_EARTH_RADIUS_M / EARTH_RADIUS_M)) as u64
}

/// Longueur d'un micro-degré de latitude (rayon terrestre moyen).
const MICRO_DEGREE_M: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0 * 1e-6;

/// Métrique plane locale autour d'un point de référence (projection
/// équirectangulaire) : rapide, monotone avec la vraie distance à courte
/// portée, et utilisable comme borne inférieure sur une boîte englobante.
#[derive(Clone, Copy)]
pub struct LocalMetric {
    lon: f64,
    lat: f64,
    cos_lat: f64,
    /// Sinus de la latitude, signé, calculé une fois pour `approx_m`.
    sin_lat: f64,
}

impl LocalMetric {
    /// Métrique centrée sur le point de référence (micro-degrés).
    pub fn new(lon_micro: i32, lat_micro: i32) -> Self {
        let (sin_lat, cos_lat) = from_micro(lat_micro).to_radians().sin_cos();
        Self { lon: lon_micro as f64, lat: lat_micro as f64, cos_lat, sin_lat }
    }

    /// Carré de la distance en micro-degrés « de latitude ».
    pub fn dist2(&self, lon: i32, lat: i32) -> f64 {
        let dx = (lon as f64 - self.lon) * self.cos_lat;
        let dy = lat as f64 - self.lat;
        dx * dx + dy * dy
    }

    /// Distance approchée en mètres, sans trigonométrie : la longitude est
    /// corrigée par le cosinus de la latitude moyenne, développé au premier
    /// ordre autour du point de référence. Erreur < 1 % sur la France.
    pub fn approx_m(&self, lon: i32, lat: i32) -> f64 {
        let dlat = lat as f64 - self.lat;
        let cos_mid = self.cos_lat - self.sin_lat * (dlat / 2.0 * 1e-6).to_radians();
        let dx = (lon as f64 - self.lon) * cos_mid;
        (dx * dx + dlat * dlat).sqrt() * MICRO_DEGREE_M
    }

    /// Borne inférieure de dist2 pour tout point de la boîte.
    pub fn box_dist2(&self, min_lon: i32, min_lat: i32, max_lon: i32, max_lat: i32) -> f64 {
        let dx = (min_lon as f64 - self.lon).max(self.lon - max_lon as f64).max(0.0) * self.cos_lat;
        let dy = (min_lat as f64 - self.lat).max(self.lat - max_lat as f64).max(0.0);
        dx * dx + dy * dy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approx_close_to_haversine() {
        let pairs = [((2.3522, 48.8566), (1.4442, 44.4475)), ((7.75, 48.58), (-1.55, 43.48)), ((1.62, 44.80), (1.63, 44.805))];
        for ((lon1, lat1), (lon2, lat2)) in pairs {
            let m = LocalMetric::new(to_micro(lon1), to_micro(lat1));
            let (exact, approx) = (haversine_m(lon1, lat1, lon2, lat2), m.approx_m(to_micro(lon2), to_micro(lat2)));
            assert!((approx - exact).abs() / exact < 0.01, "{exact} vs {approx}");
        }
    }

    #[test]
    fn haversine_paris_cahors() {
        let d = haversine_m(2.3522, 48.8566, 1.4405, 44.4475);
        assert!((d - 495_000.0).abs() < 5_000.0, "{d}");
    }

    #[test]
    fn haversine_antipodes() {
        let d = haversine_m(2.0, 45.0, -178.0, -45.0);
        assert!(d.is_finite() && (d - std::f64::consts::PI * EARTH_RADIUS_M).abs() < 1.0, "{d}");
    }
}
