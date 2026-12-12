use banlite::build::build;
#[cfg(feature = "server")]
use banlite::csv_api::{self, CsvRequest};
use banlite::format::IndexFile;
use banlite::geocoder::{Geocoder, Kind};
use banlite::reverse::ReverseQuery;
use banlite::search::Query;
#[cfg(feature = "server")]
use banlite::server::Params;
use std::io::Write;

const CSV: &str = "\
id;id_fantoir;numero;rep;nom_voie;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;x;y;lon;lat;type_position;alias;nom_ld;libelle_acheminement;nom_afnor;source_position;source_nom_voie;certification_commune;cad_parcelles
75104_9191_00036;75104_9191;36;;Rue du Temple;75004;75104;Paris 4e Arrondissement;;;0;0;2.354278;48.859641;parcelle;;;PARIS;RUE DU TEMPLE;commune;commune;1;
75104_9191_00036_bis;75104_9191;36;bis;Rue du Temple;75004;75104;Paris 4e Arrondissement;;;0;0;2.354300;48.859700;parcelle;;;PARIS;RUE DU TEMPLE;commune;commune;1;
75104_9191_00038;75104_9191;38;;Rue du Temple;75004;75104;Paris 4e Arrondissement;;;0;0;2.354400;48.859800;parcelle;;;PARIS;RUE DU TEMPLE;commune;commune;1;
46042_3530_00005;46042_3530;5;;Rue du Temple;46000;46042;Cahors;;;0;0;1.443004;44.444288;entrée;;;CAHORS;RUE DU TEMPLE;commune;commune;1;
46251_0100_00001;46251_0100;1;;Avenue du Général de Gaulle;46400;46251;Saint-Céré;;;0;0;1.892166;44.857813;entrée;;;ST CERE;AVENUE DU GENERAL DE GAULLE;commune;commune;1;
46251_0200_00007_ter;46251_0200;7;ter;Chemin de la Bouygue;46400;46251;Saint-Céré;46999;Bournac-le-Vieux;0;0;1.880000;44.860000;entrée;;Le Bournac;ST CERE;CHEMIN DE LA BOUYGUE;commune;commune;1;
46251_0200_00009_a;46251_0200;9;A;Chemin de la Bouygue;46400;46251;Saint-Céré;46999;Bournac-le-Vieux;0;0;1.880100;44.860100;entrée;;;ST CERE;CHEMIN DE LA BOUYGUE;commune;commune;1;
";

const LIEUX_DITS: &str = "\
id;nom_lieu_dit;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;x;y;lon;lat;source_position;source_nom_voie
46251_B012;Les Pradelles;46400;46251;Saint-Céré;46999;Bournac-le-Vieux;0;0;1.900000;44.850000;cadastre;cadastre
46251_B013;Sans Position;46400;46251;Saint-Céré;;;;;;;cadastre;cadastre
";

#[test]
fn build_then_search() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("adresses.csv");
    std::fs::File::create(&csv).unwrap().write_all(CSV.as_bytes()).unwrap();
    let ld = dir.path().join("lieux-dits.csv");
    std::fs::File::create(&ld).unwrap().write_all(LIEUX_DITS.as_bytes()).unwrap();
    let out = dir.path().join("index.bin");
    let stats = build(&[csv, ld], &out).unwrap();
    assert_eq!((stats.addresses, stats.streets, stats.localities, stats.municipalities), (7, 4, 1, 4));
    assert_eq!(stats.skipped, 1);

    let file = IndexFile::open(&out).unwrap();
    let geo = Geocoder::new(&file).unwrap();
    let search = |q: &str| geo.search(&Query { limit: 1, ..Query::new(q) });
    let top = |q: &str| search(q).into_iter().next().expect(q);

    assert_eq!(top("36 rue du temple 75004 paris").id, "75104_9191_00036");
    assert_eq!(top("36 bis rue du temple paris").id, "75104_9191_00036_bis");
    assert_eq!(top("36bis r. du temple paris").id, "75104_9191_00036_bis");
    // Numéro absent : on retombe sur la voie.
    let h = top("99 rue du temple paris");
    assert_eq!((h.kind, h.id.as_str()), (Kind::Street, "75104_9191"));
    // Le nom de commune départage deux voies homonymes.
    assert_eq!(top("5 rue du temple cahors").id, "46042_3530_00005");
    // Libellé d'acheminement abrégé et abréviations.
    assert_eq!(top("1 av du gal de gaulle st cere").id, "46251_0100_00001");
    assert_eq!(top("saint-céré").kind, Kind::Municipality);
    // Abréviations DGFiP : CHE pour chemin, T pour ter.
    assert_eq!(top("7T CHE DE LA BOUYGUE 46400 ST CERE").id, "46251_0200_00007_ter");
    // Lieu-dit de l'adresse (nom_ld) et lieux-dits sans adresse.
    assert_eq!(top("7 ter chemin de la bouygue le bournac").id, "46251_0200_00007_ter");
    let h = top("les pradelles saint-céré");
    assert_eq!((h.kind, h.id.as_str()), (Kind::Locality, "46251_B012"));
    // Un lieu-dit d'une ancienne commune la porte entre parenthèses, comme
    // dans l'export addok, sans que ce suffixe pèse sur le score du nom.
    assert_eq!(h.label, "Les Pradelles (Bournac-le-Vieux) 46400 Saint-Céré");
    assert!(h.score > 0.85, "{h:?}");
    let only_streets = Query { limit: 5, kind: Some(Kind::Street), ..Query::new("les pradelles saint-céré") };
    assert!(geo.search(&only_streets).iter().all(|h| h.kind == Kind::Street));
    assert!(search("").is_empty());
    // Fautes de frappe.
    assert_eq!(top("36 rue du tmeple 75004 paris").id, "75104_9191_00036");
    assert_eq!(top("5 rue du temple cahros").id, "46042_3530_00005");
    // Sans localité, le point de référence départage les homonymes.
    let near_cahors = Query { limit: 1, point: Some((1.44, 44.44)), ..Query::new("5 rue du temple") };
    assert_eq!(geo.search(&near_cahors)[0].citycode, "46042");
    let near_paris = Query { limit: 1, point: Some((2.35, 48.86)), ..Query::new("rue du temple") };
    assert_eq!(geo.search(&near_paris)[0].citycode, "75104");
    // Filtres.
    let filtered = Query { limit: 5, citycode: Some("46042"), ..Query::new("rue du temple") };
    assert!(geo.search(&filtered).iter().all(|h| h.citycode == "46042"));
    // Autocomplétion du dernier mot.
    let auto = Query { limit: 1, autocomplete: true, ..Query::new("36 rue du temple 75004 pa") };
    assert_eq!(geo.search(&auto)[0].id, "75104_9191_00036");
    // Le mot en cours de saisie est un préfixe ("ca" → cahors), et une
    // abréviation qui n'en est pas un préfixe reste comprise ("st" → saint).
    let auto = |q: &'static str| geo.search(&Query { limit: 1, autocomplete: true, ..Query::new(q) }).remove(0);
    assert_eq!(auto("5 rue du temple ca").id, "46042_3530_00005");
    assert_eq!(auto("1 avenue du general de gaulle 46400 st").id, "46251_0100_00001");
    // Un terme ne satisfait qu'un mot de la requête : un mot ajouté qui ne
    // fait que répéter (par faute ou complétion) un autre n'augmente pas le score.
    let full = search("36 rue du temple paris")[0].score;
    assert!(search("36 rue du temple paris pari")[0].score <= full);
    assert!(auto("36 rue du temple te").score <= full);
    // Un numéro est demandé : sans numéro dans la requête, aucun résultat.
    assert!(geo.search(&Query { kind: Some(Kind::Housenumber), ..Query::new("rue du temple paris") }).is_empty());

    // Inverse.
    let rev = geo.reverse(&ReverseQuery { lon: 2.354279, lat: 48.859642, limit: 2, kind: None, postcode: None, citycode: None });
    assert_eq!(rev[0].id, "75104_9191_00036");
    assert!(rev[0].distance.unwrap() < 1.0);
    let streets = geo.reverse(&ReverseQuery { lon: 1.443, lat: 44.444, limit: 2, kind: Some(Kind::Street), postcode: None, citycode: None });
    assert_eq!(streets[0].id, "46042_3530");
    let munis = geo.reverse(&ReverseQuery { lon: 1.892, lat: 44.857, limit: 1, kind: Some(Kind::Municipality), postcode: None, citycode: None });
    assert_eq!(munis[0].citycode, "46251");
    let places = geo.reverse(&ReverseQuery { lon: 1.9001, lat: 44.8501, limit: 3, kind: Some(Kind::Locality), postcode: None, citycode: None });
    assert_eq!((places.len(), places[0].id.as_str()), (1, "46251_B012"));
    let filtered = geo.reverse(&ReverseQuery { lon: 2.354279, lat: 48.859642, limit: 1, kind: None, postcode: Some("46000"), citycode: None });
    assert_eq!(filtered[0].citycode, "46042");

    // Propriétés d'addok : numéro et indice accolés dans la casse de la BAN,
    // arrondissement dans `district`, contexte, coordonnées Lambert-93.
    let h = top("36 bis rue du temple paris");
    assert_eq!((h.housenumber.as_deref(), h.name.as_str(), h.street.as_deref()), (Some("36bis"), "36bis Rue du Temple", Some("Rue du Temple")));
    assert_eq!((h.city.as_str(), h.district.as_deref(), h.label.as_str()), ("Paris", Some("Paris 4e Arrondissement"), "36bis Rue du Temple 75004 Paris"));
    assert_eq!(h.context.as_deref(), Some("75, Paris, Île-de-France"));
    assert!((h.x.unwrap() - 652_625.92).abs() < 0.02 && (h.y.unwrap() - 6_862_378.69).abs() < 0.02, "{h:?}");
    let h = top("9a chemin de la bouygue st cere");
    assert_eq!((h.housenumber.as_deref(), h.id.as_str()), (Some("9A"), "46251_0200_00009_a"));
    assert_eq!((h.oldcitycode.as_deref(), h.oldcity.as_deref()), (Some("46999"), Some("Bournac-le-Vieux")));
    // La commune entière de Paris, et le filtre sur son code ou sur celui
    // d'une ancienne commune.
    let paris = geo.search(&Query { limit: 1, kind: Some(Kind::Municipality), ..Query::new("paris") });
    assert_eq!((paris[0].id.as_str(), paris[0].city.as_str(), paris[0].district.as_deref()), ("75056", "Paris", None));
    let in_paris = Query { limit: 5, citycode: Some("75056"), ..Query::new("rue du temple") };
    assert!(geo.search(&in_paris).iter().all(|h| h.citycode == "75104"));
    let in_old = Query { limit: 5, citycode: Some("46999"), ..Query::new("chemin de la bouygue") };
    assert_eq!(geo.search(&in_old)[0].citycode, "46251");
    // Une commune une seule fois, sans les identifiants BAN absents du CSV.
    assert!(top("saint-céré").ban_id.is_none());

    // Un point hors bornes ne trouve rien en inverse, et est ignoré en direct.
    for (lon, lat) in [(2.0, 120.0), (200.0, 48.0), (f64::NAN, 48.0)] {
        assert!(geo.reverse(&ReverseQuery { lon, lat, limit: 1, kind: None, postcode: None, citycode: None }).is_empty(), "{lon} {lat}");
        let with_point = geo.search(&Query { limit: 1, point: Some((lon, lat)), ..Query::new("5 rue du temple cahors") });
        assert_eq!((with_point[0].id.as_str(), with_point[0].distance), ("46042_3530_00005", None), "{lon} {lat}");
    }
}

/// Sans adresse valide, pas d'index : il serait inutilisable. Le dossier de
/// sortie est créé au besoin.
#[test]
fn build_checks_its_inputs_and_output() {
    let dir = tempfile::tempdir().unwrap();
    let header_only = dir.path().join("vide.csv");
    std::fs::write(&header_only, CSV.lines().next().unwrap()).unwrap();
    let out = dir.path().join("index.bin");
    let error = build(std::slice::from_ref(&header_only), &out).unwrap_err();
    assert!(error.to_string().contains("aucune adresse"), "{error:#}");
    assert!(!out.exists());

    let csv = dir.path().join("adresses.csv");
    std::fs::write(&csv, CSV).unwrap();
    let nested = dir.path().join("a/b/index.bin");
    assert_eq!(build(&[csv], &nested).unwrap().addresses, 7);
    assert!(IndexFile::open(&nested).is_ok());
}

#[test]
fn labels_coordinates_and_merged_communes() {
    // Une voie du nom de sa commune ; une latitude qui n'en est pas une ; et,
    // dans l'historique, une adresse d'une commune fusionnée depuis.
    const MORE: &str = "\
46033_0001_00005;46033_0001;5;;Le Bourg;46130;46033;Le Bourg;;;0;0;1.910000;44.710000;entrée;;;LE BOURG;LE BOURG;commune;commune;1;
46033_0001_00007;46033_0001;7;;Le Bourg;46130;46033;Le Bourg;;;0;0;1.910000;120.5;entrée;;;LE BOURG;LE BOURG;commune;commune;1;
";
    const HISTORY: &str = "\
id;numero;rep;nom_voie;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;lon;lat;nom_ld;libelle_acheminement;premiere_publication;derniere_publication
46999_0300_00002;2;;Impasse des Tilleuls;46400;46999;Bournac-le-Vieux;;;1.8805;44.8605;;BOURNAC;2019-12-01;2020-06-01
46251_0400_00004;4;;Rue des Remparts;46400;46251;Saint-Céré;46999;Bournac-le-Vieux;1.8806;44.8606;;ST CERE;2019-12-01;2020-06-01
";
    let dir = tempfile::tempdir().unwrap();
    let (csv, history, out) = (dir.path().join("adresses.csv"), dir.path().join("historique.csv"), dir.path().join("index.bin"));
    std::fs::write(&csv, format!("{CSV}{MORE}")).unwrap();
    std::fs::write(&history, HISTORY).unwrap();
    let stats = build(&[csv, history], &out).unwrap();
    assert_eq!((stats.addresses, stats.skipped), (8, 1));
    let file = IndexFile::open(&out).unwrap();
    let geo = Geocoder::new(&file).unwrap();
    let top = |q: &str| geo.search(&Query { limit: 1, ..Query::new(q) }).into_iter().next().unwrap_or_else(|| panic!("rien pour {q}"));

    // Le numéro, la voie, le code postal et la commune, même homonymes.
    let hit = top("5 le bourg");
    assert_eq!((hit.id.as_str(), hit.label.as_str(), hit.name.as_str()), ("46033_0001_00005", "5 Le Bourg 46130 Le Bourg", "5 Le Bourg"));
    assert_eq!(top("36 rue du temple paris").label, "36 Rue du Temple 75004 Paris");
    let near = geo.reverse(&ReverseQuery { lon: 1.91, lat: 44.71, limit: 1, kind: None, postcode: None, citycode: None });
    assert_eq!(near[0].label, "5 Le Bourg 46130 Le Bourg");

    // L'adresse disparue se trouve par le nom de sa commune d'alors, par
    // celui de son ancienne commune, et par son libellé d'acheminement.
    for q in ["2 impasse des tilleuls bournac le vieux", "2 impasse des tilleuls bournac", "2 impasse des tilleuls saint cere"] {
        let hit = top(q);
        assert_eq!((hit.id.as_str(), hit.last_published.as_deref()), ("46999_0300_00002", Some("2020-06-01")), "{q}");
    }
    assert_eq!(top("4 rue des remparts bournac le vieux").id, "46251_0400_00004");
    // Les communes, elles, ne doivent rien à l'historique.
    let towns = geo.search(&Query { limit: 5, kind: Some(Kind::Municipality), ..Query::new("bournac") });
    assert!(towns.iter().all(|h| h.last_published.is_none()), "{towns:?}");
}

/// Une seconde adresse à Cahors, sous son autre code postal.
#[cfg(feature = "server")]
const CAHORS_46090: &str =
    "46042_3600_00002;46042_3600;2;;Rue de Laroque;46090;46042;Cahors;;;0;0;1.420000;44.460000;entrée;;;CAHORS;RUE DE LAROQUE;commune;commune;1;\n";

/// Découpage administratif : le premier code postal officiel d'une commune
/// est celui qu'elle affiche.
#[cfg(feature = "server")]
const COMMUNES: &str = r#"[
  {"code": "46042", "nom": "Cahors", "type": "commune-actuelle", "population": 19405, "codesPostaux": ["46000", "46090"]},
  {"code": "75056", "nom": "Paris", "type": "commune-actuelle", "population": 2133111, "codesPostaux": ["75001", "75004"]},
  {"code": "75104", "nom": "Paris 4e Arrondissement", "type": "arrondissement-municipal", "population": 28324, "codesPostaux": ["75004"]}
]"#;

#[test]
#[cfg(feature = "server")]
fn filters_reverse_and_csv() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, content: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    };
    let inputs = [write("adresses.csv", &format!("{CSV}{CAHORS_46090}")), write("communes.json", COMMUNES)];
    let out = dir.path().join("index.bin");
    build(&inputs, &out).unwrap();
    let file = IndexFile::open(&out).unwrap();
    let geo = Geocoder::new(&file).unwrap();

    // Une commune affiche son premier code postal officiel, sauf si la
    // requête filtre sur un autre : c'est alors celui-là.
    let cahors = |postcode| geo.search(&Query { limit: 1, kind: Some(Kind::Municipality), postcode, ..Query::new("cahors") });
    assert_eq!(cahors(None)[0].postcode, "46000");
    assert_eq!(cahors(Some("46090"))[0].postcode, "46090");
    let rev = |kind, postcode, citycode| geo.reverse(&ReverseQuery { lon: 2.354279, lat: 48.859642, limit: 3, kind: Some(kind), postcode, citycode });
    let cahors_rev = geo.reverse(&ReverseQuery { lon: 1.42, lat: 44.46, limit: 1, kind: Some(Kind::Municipality), postcode: Some("46090"), citycode: None });
    assert_eq!(cahors_rev[0].postcode, "46090");

    // Inverse filtré sur Paris entière : la ville, comme en direct.
    let paris = rev(Kind::Municipality, None, Some("75056"));
    assert_eq!((paris.len(), paris[0].id.as_str()), (1, "75056"));
    assert_eq!(rev(Kind::Municipality, None, Some("75104"))[0].id, "75104");
    assert_eq!(rev(Kind::Municipality, None, None)[0].id, "75104");
    for postcode in [Some("75004"), Some("75001")] {
        let direct = geo.search(&Query { limit: 1, kind: Some(Kind::Municipality), postcode, citycode: Some("75056"), ..Query::new("paris") });
        let inverse = rev(Kind::Municipality, postcode, Some("75056"));
        assert_eq!(direct.first().map(|h| &h.id), inverse.first().map(|h| &h.id), "{postcode:?}");
    }

    // Voies et communes : distance, score et ordre se rapportent tous à la
    // position du résultat.
    for kind in [Kind::Street, Kind::Municipality] {
        let hits = geo.reverse(&ReverseQuery { lon: 1.6, lat: 44.6, limit: 5, kind: Some(kind), postcode: None, citycode: None });
        assert!(hits.len() > 1, "{kind:?}");
        for w in hits.windows(2) {
            assert!(w[0].distance <= w[1].distance && w[0].score >= w[1].score, "{kind:?} {w:?}");
        }
        for h in &hits {
            let d = banlite::geo::haversine_m(1.6, 44.6, h.lon, h.lat);
            assert!((h.distance.unwrap() - d).abs() < 1e-6 && (h.score - (100.0 / (100.0 + d)) as f32).abs() < 1e-6, "{h:?}");
        }
    }

    // CSV d'une colonne aux fins de ligne Windows, ou d'un ancien Mac : le
    // séparateur n'est pas le \r.
    let csv = |file: &str, params: &[(&str, &str)]| {
        let params = Params::new(params.iter().map(|&(k, v)| (k.to_string(), v.to_string())).collect());
        csv_api::geocode(&geo, &CsvRequest { params, file: Some(("a.csv".into(), file.as_bytes().to_vec())) }, false, 2).unwrap().body
    };
    const BOM: &[u8] = b"\xef\xbb\xbf";
    for file in ["adresse\r\n36 rue du temple paris\r\n5 rue du temple cahors\r\n", "adresse\r36 rue du temple paris\r5 rue du temple cahors\r"] {
        let body = csv(file, &[]);
        let text = std::str::from_utf8(body.strip_prefix(BOM).unwrap()).unwrap();
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert!(lines[0].starts_with("adresse|latitude|longitude|result_label|"), "{text:?}");
        assert_eq!(lines.len(), 4, "{text:?}");
        assert!(lines[1].starts_with("36 rue du temple paris|48.8596") && lines[2].contains("|46042_3530_00005|"), "{text:?}");
    }
    // Fichier d'Excel : fins de ligne Windows et dernière colonne entre
    // guillemets, avec des virgules. Le séparateur est la virgule, comme
    // pour le même fichier aux fins de ligne Unix.
    let excel = "nom,adresse\r\nMairie,\"36, rue du Temple, Paris\"\r\nPalais,\"5, rue du Temple, Cahors\"\r\nAutre,\"36, rue du Temple, Paris\"\r\n";
    for file in [excel.to_string(), excel.replace('\r', "")] {
        let body = csv(&file, &[("columns", "adresse")]);
        let text = std::str::from_utf8(body.strip_prefix(BOM).unwrap()).unwrap();
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert!(lines[0].starts_with("nom,adresse,latitude,longitude,result_label,"), "{text:?}");
        assert_eq!(lines.len(), 5, "{text:?}");
        assert!(lines[1].starts_with("Mairie,\"36, rue du Temple, Paris\",48.8596") && lines[2].contains(",46042_3530_00005,"), "{text:?}");
    }
    // Un seul BOM, quel que soit l'encodage UTF-8 demandé.
    for encoding in ["utf-8-sig", "utf-8"] {
        let body = csv("adresse\n5 rue du temple cahors\n", &[("with_bom", "1"), ("encoding", encoding)]);
        assert!(body.starts_with(BOM) && !body[3..].starts_with(BOM), "{encoding}");
    }
    assert!(!csv("adresse\n5 rue du temple cahors\n", &[("encoding", "utf-8")]).starts_with(BOM));

    // Une ligne est un dictionnaire : un nom de colonne répété garde sa
    // dernière valeur présente, une ligne trop courte est complétée, et une
    // colonne de résultat déjà dans le fichier est remplie à sa place.
    let text = |file: &str, params: &[(&str, &str)]| String::from_utf8(csv(file, params)).unwrap();
    let out = text(
        "a,ville,a,result_id\n5 rue du temple,cahors,ignoré,x\n36 rue du temple,paris\n",
        &[("encoding", "utf-8"), ("delimiter", ","), ("columns", "a"), ("columns", "ville")],
    );
    let lines: Vec<&str> = out.split("\r\n").collect();
    assert!(lines[0].starts_with("a,ville,a,result_id,latitude,"), "{out:?}");
    // « ignoré cahors » ne trouve pas la rue ; la colonne répétée s'écrit deux fois.
    assert!(lines[1].starts_with("ignoré,cahors,ignoré,") && !lines[1].contains("46042_3530_00005"), "{out:?}");
    assert!(lines[2].starts_with("36 rue du temple,paris,36 rue du temple,75104_9191_00036,48.8596"), "{out:?}");

    // Des lignes bien plus courtes que l'en-tête : refus, plutôt qu'une
    // réponse (et une mémoire) en lignes × colonnes.
    let wide = format!("{}\n{}", vec!["c"; 4_000].join(","), "x\n".repeat(2_600));
    let params = Params::new(vec![("columns".to_string(), "c".to_string())]);
    let refused = csv_api::geocode(&geo, &CsvRequest { params, file: Some(("a.csv".into(), wide.into_bytes())) }, false, 2);
    assert!(refused.is_err_and(|e| e.title.starts_with("Too many missing cells")));
}
