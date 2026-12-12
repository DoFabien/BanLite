//! Rattachement territorial d'un code INSEE : contexte (département, région)
//! et coordonnées projetées dans la projection légale du territoire, comme les
//! champs `context`, `x` et `y` de l'API Adresse (addok).

/// Code du département d'une commune : 3 chiffres outre-mer (971…989).
pub fn department(insee: &str) -> &str {
    let n = if insee.starts_with("97") || insee.starts_with("98") { 3 } else { 2 };
    insee.get(..n).unwrap_or(insee)
}

/// Contexte d'une commune : « 75, Paris, Île-de-France », ou « 971,
/// Guadeloupe » outre-mer (département et région confondus).
pub fn context(insee: &str) -> Option<String> {
    let dep = department(insee);
    let i = DEPARTMENTS.binary_search_by(|d| d.0.cmp(dep)).ok()?;
    let (code, name, region) = DEPARTMENTS[i];
    Some(match region {
        "" => format!("{code}, {name}"),
        r => format!("{code}, {name}, {r}"),
    })
}

/// Départements et collectivités : (code, nom, région), triés par code ;
/// région vide outre-mer. Repris de l'export addok de la BAN.
const DEPARTMENTS: [(&str, &str, &str); 109] = [
    ("01", "Ain", "Auvergne-Rhône-Alpes"),
    ("02", "Aisne", "Hauts-de-France"),
    ("03", "Allier", "Auvergne-Rhône-Alpes"),
    ("04", "Alpes-de-Haute-Provence", "Provence-Alpes-Côte d'Azur"),
    ("05", "Hautes-Alpes", "Provence-Alpes-Côte d'Azur"),
    ("06", "Alpes-Maritimes", "Provence-Alpes-Côte d'Azur"),
    ("07", "Ardèche", "Auvergne-Rhône-Alpes"),
    ("08", "Ardennes", "Grand Est"),
    ("09", "Ariège", "Occitanie"),
    ("10", "Aube", "Grand Est"),
    ("11", "Aude", "Occitanie"),
    ("12", "Aveyron", "Occitanie"),
    ("13", "Bouches-du-Rhône", "Provence-Alpes-Côte d'Azur"),
    ("14", "Calvados", "Normandie"),
    ("15", "Cantal", "Auvergne-Rhône-Alpes"),
    ("16", "Charente", "Nouvelle-Aquitaine"),
    ("17", "Charente-Maritime", "Nouvelle-Aquitaine"),
    ("18", "Cher", "Centre-Val de Loire"),
    ("19", "Corrèze", "Nouvelle-Aquitaine"),
    ("21", "Côte-d'Or", "Bourgogne-Franche-Comté"),
    ("22", "Côtes-d'Armor", "Bretagne"),
    ("23", "Creuse", "Nouvelle-Aquitaine"),
    ("24", "Dordogne", "Nouvelle-Aquitaine"),
    ("25", "Doubs", "Bourgogne-Franche-Comté"),
    ("26", "Drôme", "Auvergne-Rhône-Alpes"),
    ("27", "Eure", "Normandie"),
    ("28", "Eure-et-Loir", "Centre-Val de Loire"),
    ("29", "Finistère", "Bretagne"),
    ("2A", "Corse-du-Sud", "Corse"),
    ("2B", "Haute-Corse", "Corse"),
    ("30", "Gard", "Occitanie"),
    ("31", "Haute-Garonne", "Occitanie"),
    ("32", "Gers", "Occitanie"),
    ("33", "Gironde", "Nouvelle-Aquitaine"),
    ("34", "Hérault", "Occitanie"),
    ("35", "Ille-et-Vilaine", "Bretagne"),
    ("36", "Indre", "Centre-Val de Loire"),
    ("37", "Indre-et-Loire", "Centre-Val de Loire"),
    ("38", "Isère", "Auvergne-Rhône-Alpes"),
    ("39", "Jura", "Bourgogne-Franche-Comté"),
    ("40", "Landes", "Nouvelle-Aquitaine"),
    ("41", "Loir-et-Cher", "Centre-Val de Loire"),
    ("42", "Loire", "Auvergne-Rhône-Alpes"),
    ("43", "Haute-Loire", "Auvergne-Rhône-Alpes"),
    ("44", "Loire-Atlantique", "Pays de la Loire"),
    ("45", "Loiret", "Centre-Val de Loire"),
    ("46", "Lot", "Occitanie"),
    ("47", "Lot-et-Garonne", "Nouvelle-Aquitaine"),
    ("48", "Lozère", "Occitanie"),
    ("49", "Maine-et-Loire", "Pays de la Loire"),
    ("50", "Manche", "Normandie"),
    ("51", "Marne", "Grand Est"),
    ("52", "Haute-Marne", "Grand Est"),
    ("53", "Mayenne", "Pays de la Loire"),
    ("54", "Meurthe-et-Moselle", "Grand Est"),
    ("55", "Meuse", "Grand Est"),
    ("56", "Morbihan", "Bretagne"),
    ("57", "Moselle", "Grand Est"),
    ("58", "Nièvre", "Bourgogne-Franche-Comté"),
    ("59", "Nord", "Hauts-de-France"),
    ("60", "Oise", "Hauts-de-France"),
    ("61", "Orne", "Normandie"),
    ("62", "Pas-de-Calais", "Hauts-de-France"),
    ("63", "Puy-de-Dôme", "Auvergne-Rhône-Alpes"),
    ("64", "Pyrénées-Atlantiques", "Nouvelle-Aquitaine"),
    ("65", "Hautes-Pyrénées", "Occitanie"),
    ("66", "Pyrénées-Orientales", "Occitanie"),
    ("67", "Bas-Rhin", "Grand Est"),
    ("68", "Haut-Rhin", "Grand Est"),
    ("69", "Rhône", "Auvergne-Rhône-Alpes"),
    ("70", "Haute-Saône", "Bourgogne-Franche-Comté"),
    ("71", "Saône-et-Loire", "Bourgogne-Franche-Comté"),
    ("72", "Sarthe", "Pays de la Loire"),
    ("73", "Savoie", "Auvergne-Rhône-Alpes"),
    ("74", "Haute-Savoie", "Auvergne-Rhône-Alpes"),
    ("75", "Paris", "Île-de-France"),
    ("76", "Seine-Maritime", "Normandie"),
    ("77", "Seine-et-Marne", "Île-de-France"),
    ("78", "Yvelines", "Île-de-France"),
    ("79", "Deux-Sèvres", "Nouvelle-Aquitaine"),
    ("80", "Somme", "Hauts-de-France"),
    ("81", "Tarn", "Occitanie"),
    ("82", "Tarn-et-Garonne", "Occitanie"),
    ("83", "Var", "Provence-Alpes-Côte d'Azur"),
    ("84", "Vaucluse", "Provence-Alpes-Côte d'Azur"),
    ("85", "Vendée", "Pays de la Loire"),
    ("86", "Vienne", "Nouvelle-Aquitaine"),
    ("87", "Haute-Vienne", "Nouvelle-Aquitaine"),
    ("88", "Vosges", "Grand Est"),
    ("89", "Yonne", "Bourgogne-Franche-Comté"),
    ("90", "Territoire de Belfort", "Bourgogne-Franche-Comté"),
    ("91", "Essonne", "Île-de-France"),
    ("92", "Hauts-de-Seine", "Île-de-France"),
    ("93", "Seine-Saint-Denis", "Île-de-France"),
    ("94", "Val-de-Marne", "Île-de-France"),
    ("95", "Val-d'Oise", "Île-de-France"),
    ("971", "Guadeloupe", ""),
    ("972", "Martinique", ""),
    ("973", "Guyane", ""),
    ("974", "La Réunion", ""),
    ("975", "Saint-Pierre-et-Miquelon", ""),
    ("976", "Mayotte", ""),
    ("977", "Saint-Barthélemy", ""),
    ("978", "Saint-Martin", ""),
    ("984", "Terres australes et antarctiques françaises", ""),
    ("986", "Wallis et Futuna", ""),
    ("987", "Polynésie française", ""),
    ("988", "Nouvelle-Calédonie", ""),
    ("989", "Île de Clipperton", ""),
];

/// Coordonnées projetées (x, y) en mètres dans la projection légale du
/// territoire : Lambert-93 en métropole, UTM outre-mer. Arrondies au
/// centimètre, comme dans la BAN. None hors des territoires connus, ou
/// pour un point que la projection ne sait pas placer.
pub fn project(insee: &str, lon: f64, lat: f64) -> Option<(f64, f64)> {
    let dep = department(insee);
    let (x, y) = match dep {
        "971" | "972" | "977" | "978" => utm(lon, lat, 20, true),
        "973" => utm(lon, lat, 22, true),
        "974" => utm(lon, lat, 40, false),
        "975" => utm(lon, lat, 21, true),
        "976" => utm(lon, lat, 38, false),
        // Polynésie : le fuseau UTM de chaque archipel (5 à 7 sud).
        "987" => utm(lon, lat, (((lon + 180.0) / 6.0).floor() as i64).rem_euclid(60) as u32 + 1, false),
        // Lambert Nouvelle-Calédonie (EPSG:3163).
        "988" => lcc(lon, lat, [-20.0 - 2.0 / 3.0, -22.0 - 1.0 / 3.0, -21.5, 166.0], (400_000.0, 300_000.0)),
        d if d.len() == 2 && DEPARTMENTS.binary_search_by(|known| known.0.cmp(d)).is_ok() => lcc(lon, lat, [49.0, 44.0, 46.5, 3.0], (700_000.0, 6_600_000.0)),
        _ => return None,
    };
    let cm = |v: f64| (v * 100.0).round() / 100.0;
    (x.is_finite() && y.is_finite()).then(|| (cm(x), cm(y)))
}

/// Demi-grand axe et excentricité de l'ellipsoïde GRS80 (RGF93 et les
/// repères ultramarins, confondus ici avec WGS84).
const A: f64 = 6_378_137.0;
const F: f64 = 1.0 / 298.257_222_101;

/// Conique conforme de Lambert sécante : `p` = (parallèles 1 et 2, latitude
/// et longitude d'origine), en degrés ; Lambert-93 (EPSG:2154) en métropole.
fn lcc(lon: f64, lat: f64, p: [f64; 4], (x0, y0): (f64, f64)) -> (f64, f64) {
    let e = (2.0 * F - F * F).sqrt();
    let rad = f64::to_radians;
    let m = |phi: f64| phi.cos() / (1.0 - (e * phi.sin()).powi(2)).sqrt();
    let t = |phi: f64| (std::f64::consts::FRAC_PI_4 - phi / 2.0).tan() / ((1.0 - e * phi.sin()) / (1.0 + e * phi.sin())).powf(e / 2.0);
    let (p1, p2, p0) = (rad(p[0]), rad(p[1]), rad(p[2]));
    let n = (m(p1).ln() - m(p2).ln()) / (t(p1).ln() - t(p2).ln());
    let big_f = m(p1) / (n * t(p1).powf(n));
    let rho = |phi: f64| A * big_f * t(phi).powf(n);
    let theta = n * rad(lon - p[3]);
    (x0 + rho(rad(lat)) * theta.sin(), y0 + rho(p0) - rho(rad(lat)) * theta.cos())
}

/// UTM (Mercator transverse, série de Krüger à l'ordre 6, précise au
/// millimètre dans un fuseau).
fn utm(lon: f64, lat: f64, zone: u32, north: bool) -> (f64, f64) {
    let n = F / (2.0 - F);
    let (n2, n3, n4) = (n * n, n * n * n, n * n * n * n);
    let big_a = A / (1.0 + n) * (1.0 + n2 / 4.0 + n4 / 64.0);
    let alpha = [
        n / 2.0 - 2.0 * n2 / 3.0 + 5.0 * n3 / 16.0 + 41.0 * n4 / 180.0,
        13.0 * n2 / 48.0 - 3.0 * n3 / 5.0 + 557.0 * n4 / 1440.0,
        61.0 * n3 / 240.0 - 103.0 * n4 / 140.0,
        49561.0 * n4 / 161280.0,
    ];
    let e = (2.0 * F - F * F).sqrt();
    let phi = lat.to_radians();
    let lambda = (lon - (zone as f64 * 6.0 - 183.0)).to_radians();
    let t = (phi.sin().atanh() - e * (e * phi.sin()).atanh()).sinh();
    let xi = t.atan2(lambda.cos());
    let eta = (lambda.sin() / (1.0 + t * t).sqrt()).atanh();
    let (mut x, mut y) = (eta, xi);
    for (j, a) in alpha.iter().enumerate() {
        let k = 2.0 * (j + 1) as f64;
        x += a * (k * xi).cos() * (k * eta).sinh();
        y += a * (k * xi).sin() * (k * eta).cosh();
    }
    let k0 = 0.9996;
    (500_000.0 + k0 * big_a * x, if north { 0.0 } else { 10_000_000.0 } + k0 * big_a * y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts() {
        assert_eq!(context("75104").as_deref(), Some("75, Paris, Île-de-France"));
        assert_eq!(context("2A004").as_deref(), Some("2A, Corse-du-Sud, Corse"));
        assert_eq!(context("97411").as_deref(), Some("974, La Réunion"));
        assert!(DEPARTMENTS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn projections() {
        // Valeurs de la BAN (x, y du CSV pour les lon, lat du CSV).
        let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.2 && (a.1 - b.1).abs() < 0.2;
        assert!(near(project("01002", 5.423847, 46.009913).unwrap(), (887525.42, 6548453.08)));
        assert!(near(project("80021", 2.2901, 49.897447).unwrap(), (648953.73, 6977867.69)));
        assert!(near(project("2A004", 8.715325, 41.93368).unwrap(), (1174621.08, 6109740.66)));
        // Polynésie, jusqu'à l'antiméridien : un fuseau UTM de 1 à 60.
        let (x, _) = project("98735", -149.57, -17.53).unwrap();
        assert!((100_000.0..900_000.0).contains(&x), "{x}");
        assert!(project("98735", 180.0, -17.5).is_some_and(|(x, y)| x.is_finite() && y.is_finite()));
        // Ni Lambert-93 pour un département inconnu, ni résultat non fini.
        assert_eq!(project("00123", 2.0, 46.0), None);
        assert_eq!(project("99999", 2.0, 46.0), None);
        assert_eq!(project("75104", f64::NAN, 46.0), None);
    }
}
