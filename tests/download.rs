//! Téléchargement depuis un petit serveur HTTP local qui se comporte comme
//! celui de la BAN : ETag, requêtes partielles, 404 pour un fichier de
//! lieux-dits absent.
#![cfg(feature = "download")]

use banlite::format::IndexFile;
use banlite::geocoder::Geocoder;
use banlite::search::Query;
use banlite::source::{self, Client, Event, Flavor, Manifest, Source};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const HEADER: &str = "id;id_fantoir;numero;rep;nom_voie;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;x;y;lon;lat;type_position;alias;nom_ld;libelle_acheminement;nom_afnor;source_position;source_nom_voie;certification_commune;cad_parcelles\n";
const V1: &str = "46042_3530_00005;46042_3530;5;;Rue du Temple;46000;46042;Cahors;;;0;0;1.443004;44.444288;entrée;;;CAHORS;RUE DU TEMPLE;commune;commune;1;\n";
const V2: &str = "46251_0100_00001;46251_0100;1;;Avenue du Général de Gaulle;46400;46251;Saint-Céré;;;0;0;1.892166;44.857813;entrée;;;ST CERE;AVENUE DU GENERAL DE GAULLE;commune;commune;1;\n";

fn gzip(rows: &[&str]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(HEADER.as_bytes()).unwrap();
    for r in rows {
        e.write_all(r.as_bytes()).unwrap();
    }
    e.finish().unwrap()
}

#[derive(Default)]
struct State {
    files: HashMap<String, (Vec<u8>, String)>,
    /// Requêtes GET reçues, avec leur en-tête Range.
    gets: Vec<(String, Option<String>)>,
    /// Réponses 503 à renvoyer avant de servir un chemin.
    unavailable: HashMap<String, u32>,
    /// GET à couper à mi-fichier, connexion fermée proprement.
    truncate: HashMap<String, u32>,
}

/// Serveur HTTP/1.1 minimal : une requête par connexion.
fn serve(state: Arc<Mutex<State>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let (method, path) = (parts.next().unwrap().to_string(), parts.next().unwrap().to_string());
            let mut range = None;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':')
                    && k.eq_ignore_ascii_case("range")
                {
                    range = Some(v.trim().to_string());
                }
            }
            let mut st = state.lock().unwrap();
            if method == "GET" {
                st.gets.push((path.clone(), range.clone()));
            }
            if let Some(n) = st.unavailable.get_mut(&path).filter(|n| **n > 0) {
                *n -= 1;
                write!(conn, "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                continue;
            }
            let truncate = method == "GET" && st.truncate.get_mut(&path).filter(|n| **n > 0).map(|n| *n -= 1).is_some();
            let Some((body, etag)) = st.files.get(&path).cloned() else {
                write!(conn, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                continue;
            };
            drop(st);
            let total = body.len();
            let from = range.and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
            let (status, extra, slice) = match from {
                Some(f) if f < total => ("206 Partial Content", format!("Content-Range: bytes {f}-{}/{total}\r\n", total - 1), &body[f..]),
                _ => ("200 OK", String::new(), &body[..]),
            };
            write!(
                conn,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"{etag}\"\r\nLast-Modified: Fri, 11 Dec 2026 01:50:19 GMT\r\n{extra}Connection: close\r\n\r\n",
                slice.len()
            )
            .unwrap();
            if method == "GET" {
                let _ = conn.write_all(if truncate { &slice[..slice.len() / 2] } else { slice });
            }
        }
    });
    format!("http://{addr}")
}

fn first_city(index: &std::path::Path, q: &str) -> String {
    let file = IndexFile::open(index).unwrap();
    let geo = Geocoder::new(&file).unwrap();
    geo.search(&Query { limit: 1, ..Query::new(q) }).into_iter().next().map(|h| h.city.to_string()).unwrap_or_default()
}

#[test]
fn download_check_update_resume() {
    let state = Arc::new(Mutex::new(State::default()));
    let v1 = gzip(&[V1]);
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (v1.clone(), "v1".into()));
    let base = serve(state.clone());

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ban");
    let index = tmp.path().join("index.bin");
    let src = Source::ban(&base, Flavor::Csv, &["46".into()], true).unwrap();
    let client = Client::new();
    let mut events = Vec::new();
    let mut log = |e: Event| events.push(format!("{e:?}"));

    // Premier téléchargement ; lieux-dits absents de la source.
    let files = client.download(&src, &dir, false, &mut log).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].downloaded);
    assert_eq!(std::fs::read(&files[0].path).unwrap(), v1);
    assert!(events.iter().any(|e| e.contains("Unavailable") && e.contains("lieux-dits-46-beta")));

    // Rien de nouveau : ni téléchargement, ni mise à jour signalée.
    let files = client.download(&src, &dir, false, &mut |_| {}).unwrap();
    assert!(!files[0].downloaded);
    assert_eq!(state.lock().unwrap().gets.len(), 1);
    let manifest = Manifest::load(&dir.join(source::MANIFEST)).unwrap();
    assert!(!client.check(&src, &manifest).unwrap().iter().any(|c| c.changed()));

    // Index construit une fois, puis laissé tel quel.
    let up = source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap();
    assert!(up.built.is_some());
    assert_eq!(first_city(&index, "rue du temple cahors"), "Cahors");
    assert!(source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap().built.is_none());
    // Index d'un format que ce programme ne lit pas (autre version) : reconstruit.
    std::fs::write(&index, b"ancien format").unwrap();
    assert!(source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap().built.is_some());
    assert_eq!(first_city(&index, "rue du temple cahors"), "Cahors");

    // Nouvelle version publiée : signalée par rapport à l'index.
    let v2 = gzip(&[V1, V2]);
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (v2.clone(), "v2".into()));
    let built_from = Manifest::load(&source::index_manifest_path(&index)).unwrap();
    assert!(client.check(&src, &built_from).unwrap()[0].changed());

    // Téléchargement interrompu de la v2 : il reprend à la moitié.
    let dest = dir.join("adresses-46.csv.gz");
    let half = v2.len() / 2;
    std::fs::write(dir.join("adresses-46.csv.gz.part"), &v2[..half]).unwrap();
    let remote = client.head(&format!("{base}/csv/adresses-46.csv.gz")).unwrap().unwrap();
    std::fs::write(dir.join("adresses-46.csv.gz.part.json"), serde_json::to_vec(&remote).unwrap()).unwrap();
    let up = source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap();
    assert!(up.files[0].downloaded && up.built.is_some());
    assert_eq!(state.lock().unwrap().gets.last().unwrap().1.as_deref(), Some(format!("bytes={half}-").as_str()));
    assert_eq!(std::fs::read(&dest).unwrap(), v2);
    assert!(!dir.join("adresses-46.csv.gz.part").exists() && !dir.join("adresses-46.csv.gz.part.json").exists());
    assert_eq!(first_city(&index, "avenue du general de gaulle saint cere"), "Saint-Céré");

    // Début d'une ancienne version : ignoré, le fichier repart de zéro.
    let v3 = gzip(&[V2]);
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (v3.clone(), "v3".into()));
    std::fs::write(dir.join("adresses-46.csv.gz.part"), &v2[..half]).unwrap();
    std::fs::write(dir.join("adresses-46.csv.gz.part.json"), serde_json::to_vec(&remote).unwrap()).unwrap();
    client.download(&src, &dir, false, &mut |_| {}).unwrap();
    assert_eq!(state.lock().unwrap().gets.last().unwrap().1, None);
    assert_eq!(std::fs::read(&dest).unwrap(), v3);
}

/// Index déjà construit : téléchargé et décompressé au lieu d'être
/// construit, puis remplacé quand un autre est publié.
#[test]
fn prebuilt_index() {
    let state = Arc::new(Mutex::new(State::default()));
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (gzip(&[V1]), "v1".into()));
    let base = serve(state.clone());
    let tmp = tempfile::tempdir().unwrap();
    let client = Client::new();
    let areas = ["46".to_string()];

    // Deux index construits ici, puis publiés compressés.
    let built = |rows: &[&str], etag: &str| {
        state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (gzip(rows), etag.into()));
        let index = tmp.path().join(format!("{etag}.bin"));
        source::update(&client, &Source::ban(&base, Flavor::Csv, &areas, false).unwrap(), &tmp.path().join("ban"), &index, false, &mut |_| {}).unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&std::fs::read(&index).unwrap()).unwrap();
        (std::fs::read(&index).unwrap(), gz.finish().unwrap())
    };
    let (v1, v1_gz) = built(&[V1], "v1");
    let (v2, v2_gz) = built(&[V1, V2], "v2");
    let name = source::prebuilt_name(Flavor::Csv, &areas, false).unwrap();
    assert_eq!(name, format!("46-v{}.bin.gz", banlite::format::VERSION));
    let path = format!("/index/{name}");
    let publish = |body: &[u8], etag: &str| state.lock().unwrap().files.insert(path.clone(), (body.to_vec(), etag.into()));
    let gets = || state.lock().unwrap().gets.iter().filter(|(p, _)| *p == path).count();

    let src = Source::prebuilt(&format!("{base}/index/"), Flavor::Csv, &areas, false).unwrap();
    assert!(src.prebuilt && src.files.len() == 1);
    let dir = tmp.path().join("dl");
    let index = tmp.path().join("index.bin");

    // Rien de publié sous ce nom : erreur qui le dit.
    let missing = source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap_err();
    assert!(format!("{missing:#}").contains("aucun index publié"), "{missing:#}");

    // Mis en place tel qu'il a été construit ; son archive ne reste pas.
    publish(&v1_gz, "a");
    let up = source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap();
    assert!(up.changed() && up.built.is_none());
    assert_eq!(up.prebuilt.as_ref().map(|p| p.bytes), Some(v1.len() as u64));
    assert_eq!(std::fs::read(&index).unwrap(), v1);
    assert!(!dir.join(&name).exists());
    assert!(Manifest::load(&dir.join(source::MANIFEST)).unwrap().files.is_empty());

    // Déjà en place : rien n'est téléchargé, et check ne signale rien.
    assert!(!source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap().changed());
    assert_eq!(gets(), 1);
    let built_from = || Manifest::load(&source::index_manifest_path(&index)).unwrap();
    assert!(!client.check(&src, &built_from()).unwrap()[0].changed());

    // Archive abîmée, ou qui n'est pas un index : erreur, l'index reste.
    publish(&v2_gz[..v2_gz.len() / 2], "b");
    assert!(client.check(&src, &built_from()).unwrap()[0].changed());
    assert!(source::update(&client, &src, &dir, &index, false, &mut |_| {}).is_err());
    assert!(!dir.join(&name).exists());
    publish(&gzip(&[V1]), "c");
    let not_an_index = source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap_err();
    assert!(format!("{not_an_index:#}").contains("sait lire"), "{not_an_index:#}");
    assert_eq!(std::fs::read(&index).unwrap(), v1);
    assert!(std::fs::read_dir(tmp.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));

    // Nouvel index publié : il remplace l'ancien.
    publish(&v2_gz, "d");
    assert!(source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap().prebuilt.is_some());
    assert_eq!(std::fs::read(&index).unwrap(), v2);
    assert_eq!(first_city(&index, "avenue du general de gaulle saint cere"), "Saint-Céré");
    // Index en place illisible : repris, même sans nouvelle publication.
    std::fs::write(&index, b"ancien format").unwrap();
    assert!(source::update(&client, &src, &dir, &index, false, &mut |_| {}).unwrap().changed());
    assert_eq!(std::fs::read(&index).unwrap(), v2);
}

/// Index servi : veille, réveil, et bascule sur l'index que reconstruit une
/// mise à jour périodique, sans toucher aux requêtes en cours.
#[test]
fn live_index_sleeps_wakes_and_follows_updates() {
    use banlite::engine::LiveIndex;
    use std::time::{Duration, Instant};

    let state = Arc::new(Mutex::new(State::default()));
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (gzip(&[V1]), "v1".into()));
    let base = serve(state.clone());
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ban");
    let index = tmp.path().join("index.bin");
    let src = || Source::ban(&base, Flavor::Csv, &["46".into()], true).unwrap();
    source::update(&Client::new(), &src(), &dir, &index, false, &mut |_| {}).unwrap();

    let live = Arc::new(LiveIndex::open(&index).unwrap());
    let top_id = |live: &LiveIndex, q: &str| live.with(|e| e.search(&Query { limit: 1, ..Query::new(q) }).into_iter().next().map(|h| h.id)).unwrap();
    let wait_for = |what: &str, cond: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !cond() {
            assert!(t.elapsed() < Duration::from_secs(30), "attente trop longue : {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    const V2_ID: &str = "46251_0100_00001";
    let v2 = "1 avenue du general de gaulle saint cere";
    assert_eq!(top_id(&live, "5 rue du temple cahors").as_deref(), Some("46042_3530_00005"));

    // Pas de veille tant qu'une requête tient l'index, et sans l'attendre.
    let held = live.get().unwrap();
    assert!(!live.sleep() && live.is_awake());
    assert_eq!(top_id(&live, "5 rue du temple cahors").as_deref(), Some("46042_3530_00005"));
    drop(held);

    // Veille, puis réveil à la requête suivante.
    assert!(live.sleep());
    assert!(!live.is_awake() && !live.sleep());
    assert_eq!(top_id(&live, "5 rue du temple cahors").as_deref(), Some("46042_3530_00005"));
    assert!(live.is_awake());

    // Mise à jour périodique : la nouvelle version publiée est servie, une
    // requête en cours garde l'ancien index.
    let in_flight = live.get().unwrap();
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = logs.clone();
    live.spawn_updater(Client::new(), src(), dir.clone(), Duration::from_millis(200), move |m| sink.lock().unwrap().push(m.to_string()));
    state.lock().unwrap().files.insert("/csv/adresses-46.csv.gz".into(), (gzip(&[V1, V2]), "v2".into()));
    wait_for("nouvel index servi", &|| top_id(&live, v2).as_deref() == Some(V2_ID));
    assert!(logs.lock().unwrap().iter().any(|m| m.contains("nouvel index")), "{:?}", logs.lock().unwrap());
    let old = in_flight.search(&Query { limit: 1, ..Query::new(v2) });
    assert!(old.first().is_none_or(|h| h.id != V2_ID));
    drop(in_flight);

    // Mise en veille automatique après une seconde sans requête.
    live.spawn_sleeper(Duration::from_secs(1));
    wait_for("mise en veille", &|| !live.is_awake());
    assert_eq!(top_id(&live, v2).as_deref(), Some(V2_ID));
}

#[test]
fn transient_errors_and_vanished_optional_file() {
    let state = Arc::new(Mutex::new(State::default()));
    let adresses = gzip(&[V1, V2]);
    let lieux_dits = b"id;nom_lieu_dit;code_postal;code_insee;nom_commune;lon;lat\n".to_vec();
    {
        let mut st = state.lock().unwrap();
        st.files.insert("/csv/adresses-46.csv.gz".into(), (adresses.clone(), "a1".into()));
        st.files.insert("/csv/lieux-dits-46-beta.csv.gz".into(), (lieux_dits, "l1".into()));
        // 503 au HEAD puis au GET, et un GET coupé à mi-fichier.
        st.unavailable.insert("/csv/adresses-46.csv.gz".into(), 2);
        st.truncate.insert("/csv/adresses-46.csv.gz".into(), 1);
    }
    let base = serve(state.clone());
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("ban");
    let src = Source::ban(&base, Flavor::Csv, &["46".into()], true).unwrap();
    let client = Client::new();

    let mut retries = 0;
    let files = client
        .download(&src, &dir, false, &mut |e| {
            if let Event::Retry { .. } = e {
                retries += 1
            }
        })
        .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(std::fs::read(dir.join("adresses-46.csv.gz")).unwrap(), adresses);
    assert!(retries >= 2, "{retries} nouvelles tentatives");
    // La coupure est reprise là où elle s'était arrêtée.
    let gets = state.lock().unwrap().gets.clone();
    assert!(gets.iter().any(|(p, r)| p == "/csv/adresses-46.csv.gz" && r.is_some()), "{gets:?}");

    // Les lieux-dits disparaissent de la source : retirés du dossier, et plus
    // signalés comme mise à jour.
    state.lock().unwrap().files.remove("/csv/lieux-dits-46-beta.csv.gz");
    let manifest = Manifest::load(&dir.join(source::MANIFEST)).unwrap();
    assert!(client.check(&src, &manifest).unwrap().iter().any(|c| c.changed()));
    let mut removed = Vec::new();
    let files = client
        .download(&src, &dir, false, &mut |e| {
            if let Event::Removed { name } = e {
                removed.push(name.to_string())
            }
        })
        .unwrap();
    assert_eq!(removed, ["lieux-dits-46-beta.csv.gz"]);
    assert_eq!(files.len(), 1);
    assert!(!dir.join("lieux-dits-46-beta.csv.gz").exists());
    let manifest = Manifest::load(&dir.join(source::MANIFEST)).unwrap();
    assert!(!manifest.files.contains_key("lieux-dits-46-beta.csv.gz"));
    assert!(!client.check(&src, &manifest).unwrap().iter().any(|c| c.changed()));

    // Une erreur définitive (fichier obligatoire introuvable) n'est pas retentée.
    let n = state.lock().unwrap().gets.len();
    let other = Source::from_urls(&[format!("{base}/interdit.csv.gz")]).unwrap();
    assert!(client.download(&other, &dir, false, &mut |_| {}).is_err());
    assert_eq!(state.lock().unwrap().gets.len(), n);
}

/// Une ligne d'adresse : identifiant, numéro, indice, voie, commune (code,
/// nom, code de l'ancienne commune ou rien), longitude.
fn address(id: &str, numero: &str, rep: &str, voie: &str, (insee, commune, old): (&str, &str, &str), lon: &str) -> String {
    let old_name = if old.is_empty() { "" } else { "Gesté" };
    format!("{id};;{numero};{rep};{voie};46000;{insee};{commune};{old};{old_name};0;0;{lon};44.4;entrée;;;;;commune;commune;1;\n")
}

/// Historique des adresses disparues, publication après publication, depuis
/// une archive locale : adresse déplacée ou réidentifiée (pas disparue), voie
/// renommée, adresse supprimée puis revenue, commune fusionnée, publication
/// vide, publication identique à la précédente, reprise. Puis l'index
/// construit avec cet historique.
#[test]
fn history_of_gone_addresses() {
    use banlite::geocoder::Kind;
    use banlite::history::{self, Request};
    use banlite::reverse::ReverseQuery;

    let (cahors, saint_cere) = (("46042", "Cahors", ""), ("46251", "Saint-Céré", ""));
    let temple = address("46042_3530_00005", "5", "", "Rue du Temple", cahors, "1.443004");
    // Autre identifiant, autre casse, autre position : la même adresse.
    let temple_moved = address("46042_x123_00005", "05", "", "RUE DU TEMPLE", cahors, "1.5");
    let temple_12 = address("46042_3530_00012", "12", "", "Rue du Temple", cahors, "1.4431");
    let gaulle = address("46251_0100_00001", "1", "", "Avenue du Général de Gaulle", saint_cere, "1.89");
    let gaulle_renamed = address("46251_0100_00001", "1", "", "Avenue Charles de Gaulle", saint_cere, "1.89");
    let lilas = address("46042_9999_00007_bis", "7", "bis", "Impasse des Lilas", cahors, "1.44");
    let vieille = address("46042_7000_00009", "9", "", "Rue Vieille", cahors, "1.46");
    let geste = address("46900_0010_00003", "3", "", "Rue des Lilas", ("46900", "Gesté", ""), "1.2");
    let geste_merged = address("46999_0010_00003", "3", "", "Rue des Lilas", ("46999", "Beaupré", "46900"), "1.2");
    let neuve = address("46042_0001_00002", "2", "", "Rue Neuve", cahors, "1.45");

    let state = Arc::new(Mutex::new(State::default()));
    let publish = |date: &str, rows: &[&String], etag: &str| {
        let rows: Vec<&str> = rows.iter().map(|r| r.as_str()).collect();
        state.lock().unwrap().files.insert(format!("/archive/{date}/csv/adresses-46.csv.gz"), (gzip(&rows), etag.into()));
    };
    publish("2019-12-01", &[&temple, &gaulle, &lilas, &geste, &vieille, &temple_12], "p0");
    publish("2020-01-01", &[&temple, &gaulle, &lilas, &geste, &vieille, &temple_12], "p1");
    publish("2020-02-01", &[&temple_moved, &gaulle_renamed, &geste], "p2");
    // 2020-03-01 : annoncée, sans fichier. 2020-04-01 : celle de février.
    publish("2020-04-01", &[&temple_moved, &gaulle_renamed, &geste], "p2");
    publish("2020-05-01", &[&temple_moved, &gaulle_renamed, &lilas, &geste_merged, &neuve], "p5");
    // Deux publications défectueuses : l'une sans en-tête, l'autre tronquée.
    let mut headless = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    headless.write_all(temple_moved.as_bytes()).unwrap();
    state.lock().unwrap().files.insert("/archive/2020-05-10/csv/adresses-46.csv.gz".into(), (headless.finish().unwrap(), "p5b".into()));
    publish("2020-05-20", &[&temple_moved], "p5c");
    publish("2020-06-01", &[&temple_moved, &gaulle_renamed, &lilas, &geste_merged], "p6");
    let dates = ["2019-12-01", "2020-01-01", "2020-02-01", "2020-03-01", "2020-04-01", "2020-05-01", "2020-05-10", "2020-05-20", "2020-06-01", "latest"];
    let listing: String = dates.map(|d| format!("<a href=\"/archive/{d}\">{d}</a>")).concat();
    state.lock().unwrap().files.insert("/archive".into(), (listing.into_bytes(), "liste".into()));
    let archive = format!("{}/archive", serve(state.clone()));

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("historique");
    let client = Client::new();
    let areas = ["46".to_string()];
    let run = |until: Option<&str>, areas: &[String]| {
        let mut events = Vec::new();
        let request = Request { archive_url: &archive, areas, since: None, until, lieux_dits: false };
        let summary = history::update(&client, &request, &dir, &mut |e| events.push(format!("{e:?}")));
        (summary, events)
    };
    // (numéro, voie, première publication, dernière publication) de chaque ligne.
    let gone = || -> Vec<(String, String, String, String)> {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(std::fs::File::open(dir.join(history::HISTORY)).unwrap()), &mut text).unwrap();
        let cell = |line: &str, i: usize| line.split(';').nth(i).unwrap().to_string();
        text.lines().skip(1).map(|l| (cell(l, 1), cell(l, 3), cell(l, 13), cell(l, 14))).collect()
    };
    let row = |n: &str, voie: &str, first: &str, last: &str| (n.to_string(), voie.to_string(), first.to_string(), last.to_string());
    let file_gets = || state.lock().unwrap().gets.iter().filter(|g| g.0.ends_with(".csv.gz")).count();
    let (old_gaulle, old_vieille, old_temple) = (
        row("1", "Avenue du Général de Gaulle", "2019-12-01", "2020-01-01"),
        row("9", "Rue Vieille", "2019-12-01", "2020-01-01"),
        row("12", "Rue du Temple", "2019-12-01", "2020-01-01"),
    );

    // Jusqu'à février : la voie renommée et les adresses supprimées, pas
    // l'adresse déplacée.
    let (summary, _) = run(Some("2020-02-01"), &areas);
    let summary = summary.unwrap();
    assert_eq!((summary.folded, summary.addresses, summary.gone), (3, 3, 4));
    assert_eq!(gone(), [old_gaulle.clone(), row("7", "Impasse des Lilas", "2019-12-01", "2020-01-01"), old_vieille.clone(), old_temple.clone()]);

    // La suite reprend en mars, sans rien retélécharger.
    let (summary, events) = run(None, &areas);
    let summary = summary.unwrap();
    assert_eq!(summary.publications, ["2019-12-01", "2020-01-01", "2020-02-01", "2020-04-01", "2020-05-01", "2020-06-01"]);
    assert_eq!((summary.folded, summary.addresses, summary.gone), (2, 4, 4));
    assert!(events.iter().any(|e| e.contains("Missing") && e.contains("2020-03-01")), "{events:?}");
    assert!(events.iter().any(|e| e.contains("Unchanged") && e.contains("2020-04-01")), "{events:?}");
    assert!(events.iter().any(|e| e.contains("Folded") && e.contains("2020-05-01") && e.contains("back: 1")), "{events:?}");
    assert!(events.iter().any(|e| e.contains("Faulty") && e.contains("2020-05-10") && e.contains("absente du CSV")), "{events:?}");
    assert!(events.iter().any(|e| e.contains("Faulty") && e.contains("2020-05-20") && e.contains("1 adresses, contre 5")), "{events:?}");
    assert_eq!(file_gets(), 7);
    // L'impasse est revenue ; la rue de la commune fusionnée n'a jamais
    // disparu ; la rue Neuve n'a paru qu'en mai, après une publication
    // identique à celle de février.
    assert_eq!(gone(), [old_gaulle, old_vieille, old_temple, row("2", "Rue Neuve", "2020-05-01", "2020-05-01")]);
    // Seule la dernière publication reste sur le disque.
    let kept: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).filter(|e| e.path().is_dir()).map(|e| e.file_name().into_string().unwrap()).collect();
    assert_eq!(kept, ["2020-06-01"]);

    // Plus rien à faire ; un dossier ne sert qu'à ses zones.
    assert_eq!(run(None, &areas).0.unwrap().folded, 0);
    assert_eq!(file_gets(), 7);
    assert!(run(None, &["75".to_string()]).0.is_err());

    // L'index, avec et sans l'historique (donné en premier : il est lu
    // après les adresses actuelles). La rue Neuve, publiée une seule fois,
    // est écartée ; l'avenue renommée, dont la porte est toujours là, donne
    // son ancien nom à la voie actuelle au lieu d'une adresse disparue.
    let current = dir.join("2020-06-01/adresses-46.csv.gz");
    let (plain, with_history) = (tmp.path().join("actuel.bin"), tmp.path().join("historique.bin"));
    let stats = banlite::build::build(std::slice::from_ref(&current), &plain).unwrap();
    assert_eq!((stats.addresses, stats.streets, stats.historical, stats.former_names), (4, 4, 0, 0));
    let stats = banlite::build::build(&[dir.join(history::HISTORY), current], &with_history).unwrap();
    assert_eq!((stats.addresses, stats.streets, stats.historical, stats.former_names, stats.historical_skipped), (4, 4, 2, 1, 1));

    // La mise à jour d'une source avec historique : elle le tient à jour
    // (rien de nouveau ici), l'indexe, et reconstruit l'index quand
    // l'historique change ou qu'on y renonce.
    let (data, updated) = (tmp.path().join("ban"), tmp.path().join("maj.bin"));
    let source = Source::ban(&format!("{archive}/2020-06-01"), Flavor::Csv, &areas, false).unwrap();
    let with = source.clone().with_history(&archive, &areas, false, &dir);
    let mut events = Vec::new();
    let up = source::update(&client, &with, &data, &updated, false, &mut |e| events.push(format!("{e:?}"))).unwrap();
    assert_eq!(up.built.map(|s| (s.addresses, s.historical, s.former_names)), Some((4, 2, 1)));
    assert!(events.iter().any(|e| e.contains("History") && e.contains("pending: 0")), "{events:?}");
    assert!(source::update(&client, &with, &data, &updated, false, &mut |_| {}).unwrap().built.is_none());
    assert_eq!(file_gets(), 8);
    assert_eq!(source::update(&client, &source, &data, &updated, false, &mut |_| {}).unwrap().built.map(|s| s.historical), Some(0));
    assert_eq!(source::update(&client, &with, &data, &updated, false, &mut |_| {}).unwrap().built.map(|s| s.historical), Some(2));
    // Une publication de plus : elle est téléchargée, et l'index refait.
    publish("2020-07-01", &[&temple_moved, &gaulle_renamed, &geste_merged], "p7");
    let list = |more: &[&str]| {
        let listing: String = [&dates[..], more].concat().iter().map(|d| format!("<a href=\"/archive/{d}\">{d}</a>")).collect();
        state.lock().unwrap().files.insert("/archive".into(), (listing.into_bytes(), more.concat()));
    };
    list(&["2020-07-01"]);
    let up = source::update(&client, &with, &data, &updated, false, &mut |_| {}).unwrap();
    assert_eq!(up.built.map(|s| s.historical), Some(3));
    // Une dernière publication tronquée est écartée, sans être
    // retéléchargée ensuite ; la suivante, aussi petite, est prise.
    publish("2020-08-01", &[&temple_moved], "p8");
    list(&["2020-07-01", "2020-08-01"]);
    let gets = file_gets();
    assert!(source::update(&client, &with, &data, &updated, false, &mut |_| {}).unwrap().built.is_none());
    assert_eq!(file_gets(), gets + 1);
    assert!(source::update(&client, &with, &data, &updated, false, &mut |_| {}).unwrap().built.is_none());
    assert_eq!(file_gets(), gets + 1);
    publish("2020-09-01", &[&temple_moved], "p9");
    list(&["2020-07-01", "2020-08-01", "2020-09-01"]);
    let (summary, events) = run(None, &areas);
    assert!(events.iter().any(|e| e.contains("Faulty") && e.contains("2020-08-01") && e.contains("déjà écartée")), "{events:?}");
    assert_eq!((summary.as_ref().unwrap().folded, summary.unwrap().publications.last().map(String::as_str)), (1, Some("2020-09-01")));
    // L'impasse, revenue en mai puis disparue en juillet, garde la date de
    // sa première publication.
    assert!(gone().contains(&row("7", "Impasse des Lilas", "2019-12-01", "2020-06-01")), "{:?}", gone());

    let (plain, with_history) = (IndexFile::open(&plain).unwrap(), IndexFile::open(&with_history).unwrap());
    let (plain, geo) = (Geocoder::new(&plain).unwrap(), Geocoder::new(&with_history).unwrap());
    let search = |q: &str| geo.search(&Query { limit: 5, ..Query::new(q) });
    let top = |q: &str| search(q).into_iter().next().map(|h| (h.label, h.kind, h.last_published)).unwrap();
    let last = Some("2020-01-01".to_string());
    // Adresse et voie disparues : trouvées, avec leur dernière publication.
    assert_eq!(top("9 rue vieille cahors"), ("9 Rue Vieille 46000 Cahors".to_string(), Kind::Housenumber, last.clone()));
    assert_eq!(top("rue vieille cahors"), ("Rue Vieille 46000 Cahors".to_string(), Kind::Street, last.clone()));
    assert!(plain.search(&Query::new("9 rue vieille cahors")).iter().all(|h| !h.label.contains("Vieille")));
    // Numéro disparu d'une voie qui existe toujours : l'adresse disparue
    // pour ce numéro, la voie actuelle seule pour son nom.
    assert_eq!(top("12 rue du temple cahors"), ("12 Rue du Temple 46000 Cahors".to_string(), Kind::Housenumber, last));
    assert_eq!(top("5 rue du temple cahors"), ("5 RUE DU TEMPLE 46000 Cahors".to_string(), Kind::Housenumber, None));
    let streets: Vec<_> =
        search("rue du temple cahors").into_iter().filter(|h| h.name.eq_ignore_ascii_case("rue du temple")).map(|h| h.last_published).collect();
    assert_eq!(streets, [None]);
    // Voie renommée : l'adresse actuelle, sous son nom actuel.
    assert_eq!(top("1 avenue du général de gaulle saint-céré"), ("1 Avenue Charles de Gaulle 46000 Saint-Céré".to_string(), Kind::Housenumber, None));
    // … un peu moins bien notée que sous son nom actuel.
    let score = |q: &str| search(q)[0].score;
    assert!(score("1 avenue du général de gaulle saint-céré") < score("1 avenue charles de gaulle saint-céré"));
    // Le géocodage inverse ignore l'historique : mêmes réponses qu'avec
    // l'index sans historique, à l'endroit même d'une adresse disparue.
    for kind in [Kind::Housenumber, Kind::Street, Kind::Municipality] {
        let query = ReverseQuery { lon: 1.46, lat: 44.4, limit: 10, kind: Some(kind), postcode: None, citycode: None };
        let labels = |g: &Geocoder| g.reverse(&query).into_iter().map(|h| (h.label, h.lon, h.lat, h.last_published)).collect::<Vec<_>>();
        assert!(!labels(&geo).is_empty() && labels(&geo) == labels(&plain), "{kind:?}");
    }
}

/// Historique des lieux-dits, à part de celui des adresses : fichiers par
/// département tant que la France entière n'a pas le sien, publication sans
/// lieux-dits, lieu-dit devenu une voie, lieu-dit trop bref. Puis l'index.
#[test]
fn history_of_gone_localities() {
    use banlite::geocoder::{History, Kind};
    use banlite::history::{self, Request};
    use banlite::reverse::ReverseQuery;

    let (cahors, saint_cere) = (("46042", "Cahors", ""), ("46251", "Saint-Céré", ""));
    let adresses =
        [address("46042_3530_00005", "5", "", "Rue du Temple", cahors, "1.443004"), address("46251_0200_00001", "1", "", "Mas Vieux", saint_cere, "1.89")];
    let locality =
        |id: &str, name: &str, insee: &str, commune: &str, lon: &str| format!("{id};{name};46000;{insee};{commune};;;0;0;{lon};44.4;cadastre;cadastre\n");
    let peyrolis = locality("46042_b001", "Peyrolis", "46042", "Cahors", "1.41");
    let combe = locality("46042_b002", "Combe Nègre", "46042", "Cahors", "1.42");
    let mas = locality("46251_b003", "Mas Vieux", "46251", "Saint-Céré", "1.89");
    let capo = locality("2a362_b096", "Capo di Fora", "2A362", "Zonza", "9.38");
    let bref = locality("46042_b004", "Pech Bref", "46042", "Cahors", "1.43");
    let lieux_dits = |rows: &[&String]| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b"id;nom_lieu_dit;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;x;y;lon;lat;source_position;source_nom_voie\n").unwrap();
        rows.iter().for_each(|r| e.write_all(r.as_bytes()).unwrap());
        e.finish().unwrap()
    };

    let state = Arc::new(Mutex::new(State::default()));
    let put = |path: String, body: Vec<u8>, etag: &str| {
        state.lock().unwrap().files.insert(path, (body, etag.into()));
    };
    let dates = ["2019-11-01", "2019-12-01", "2020-01-01", "2020-02-01", "2020-03-01", "2020-04-01"];
    for date in dates {
        put(format!("/archive/{date}/csv/adresses-france.csv.gz"), gzip(&adresses.each_ref().map(String::as_str)), "a");
    }
    // Novembre : pas encore de lieux-dits. Décembre et janvier : un fichier
    // par département, que seule la liste du dossier fait connaître.
    put("/archive/2019-11-01/csv".into(), b"<a href=\"adresses-france.csv.gz\">adresses-france.csv.gz</a>".to_vec(), "l0");
    for (date, etag) in [("2019-12-01", "d0"), ("2020-01-01", "d1")] {
        let names =
            ["adresses-46.csv.gz", "lieux-dits-46-beta.csv.gz", "lieux-dits-2A-beta.csv.gz", "lieux-dits-75-beta.csv.gz", "lieux-dits-with-ids-46-beta.csv.gz"];
        put(format!("/archive/{date}/csv"), names.map(|n| format!("<a href=\"/archive/{date}/csv/{n}\">{n}</a>")).concat().into_bytes(), etag);
        put(format!("/archive/{date}/csv/lieux-dits-46-beta.csv.gz"), lieux_dits(&[&peyrolis, &combe, &mas]), &format!("{etag}-46"));
        put(format!("/archive/{date}/csv/lieux-dits-2A-beta.csv.gz"), lieux_dits(&[&capo]), &format!("{etag}-2A"));
        // Paris n'a pas de lieux-dits : son fichier est vide, sans en-tête.
        put(
            format!("/archive/{date}/csv/lieux-dits-75-beta.csv.gz"),
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()).finish().unwrap(),
            "vide",
        );
    }
    // Ensuite, le fichier de la France entière.
    let france = |date: &str, rows: &[&String], etag: &str| put(format!("/archive/{date}/csv/lieux-dits-beta-france.csv.gz"), lieux_dits(rows), etag);
    france("2020-02-01", &[&combe, &mas], "f2");
    france("2020-03-01", &[&combe, &bref], "f3");
    france("2020-04-01", &[&combe], "f4");
    let listing: String = dates.map(|d| format!("<a href=\"/archive/{d}\">{d}</a>")).concat();
    put("/archive".into(), listing.into_bytes(), "liste");
    let archive = format!("{}/archive", serve(state.clone()));

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("historique");
    let client = Client::new();
    let areas = ["france".to_string()];
    let mut events = Vec::new();
    let request = Request { archive_url: &archive, areas: &areas, since: None, until: None, lieux_dits: true };
    let summary = history::update(&client, &request, &dir, &mut |e| events.push(format!("{e:?}"))).unwrap();
    // Les adresses n'ont pas bougé ; les lieux-dits ont leur propre suite.
    assert_eq!((summary.publications.len(), summary.gone), (6, 0));
    let places = summary.places.unwrap();
    assert_eq!(places.path, dir.join(history::PLACES_DIR).join(history::HISTORY));
    assert_eq!(places.publications, &dates[1..]);
    assert_eq!((places.folded, places.addresses, places.gone), (5, 1, 4));
    assert!(events.iter().any(|e| e.contains("Missing") && e.contains("Places") && e.contains("2019-11-01")), "{events:?}");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(std::fs::File::open(&places.path).unwrap()), &mut text).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some(
            "id;nom_lieu_dit;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;lon;lat;premiere_publication;derniere_publication"
        )
    );
    let mut gone: Vec<&str> = lines.collect();
    gone.sort_unstable();
    assert_eq!(
        gone,
        [
            "2a362_b096;Capo di Fora;46000;2A362;Zonza;;;9.38;44.4;2019-12-01;2020-01-01",
            "46042_b001;Peyrolis;46000;46042;Cahors;;;1.41;44.4;2019-12-01;2020-01-01",
            "46042_b004;Pech Bref;46000;46042;Cahors;;;1.43;44.4;2020-03-01;2020-03-01",
            "46251_b003;Mas Vieux;46000;46251;Saint-Céré;;;1.89;44.4;2019-12-01;2020-02-01",
        ]
    );
    // Chaque suite ne garde que sa dernière publication.
    assert!(dir.join("2020-04-01/adresses-france.csv.gz").exists());
    assert!(dir.join("lieux-dits/2020-04-01/lieux-dits-beta-france.csv.gz").exists());
    assert!(!dir.join("lieux-dits/2020-01-01").exists());
    // Rien de plus à faire ; sans les lieux-dits, leur historique reste là.
    let again = history::update(&client, &request, &dir, &mut |_| {}).unwrap();
    assert_eq!((again.folded, again.places.map(|p| (p.folded, p.gone))), (0, Some((0, 4))));
    assert!(history::update(&client, &Request { lieux_dits: false, ..request }, &dir, &mut |_| {}).unwrap().places.is_none());

    // L'index : Peyrolis, disparu, y entre. Pas le Mas Vieux, devenu une
    // voie ; ni le lieu-dit de Zonza, commune inconnue des adresses ; ni le
    // Pech Bref, publié une seule fois.
    let current = [dir.join("2020-04-01/adresses-france.csv.gz"), dir.join("lieux-dits/2020-04-01/lieux-dits-beta-france.csv.gz")];
    let (plain, with_history) = (tmp.path().join("actuel.bin"), tmp.path().join("historique.bin"));
    let empty = tmp.path().join("lieux-dits-75-beta.csv.gz");
    std::fs::write(&empty, flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()).finish().unwrap()).unwrap();
    let stats = banlite::build::build(&[current[0].clone(), current[1].clone(), empty], &plain).unwrap();
    assert_eq!((stats.localities, stats.historical_localities), (1, 0));
    let files = [places.path.clone(), summary.path.clone(), current[0].clone(), current[1].clone()];
    let stats = banlite::build::build(&files, &with_history).unwrap();
    assert_eq!((stats.addresses, stats.streets, stats.localities), (2, 2, 1));
    assert_eq!((stats.historical, stats.historical_localities, stats.historical_skipped), (0, 1, 2));

    // La mise à jour d'une source tient les deux historiques et les indexe.
    let (data, updated) = (tmp.path().join("ban"), tmp.path().join("maj.bin"));
    let source = Source::ban(&format!("{archive}/2020-04-01"), Flavor::Csv, &areas, true).unwrap().with_history(&archive, &areas, true, &dir);
    let up = source::update(&client, &source, &data, &updated, false, &mut |_| {}).unwrap();
    assert_eq!(up.built.map(|s| (s.localities, s.historical_localities)), Some((1, 1)));
    assert!(source::update(&client, &source, &data, &updated, false, &mut |_| {}).unwrap().built.is_none());

    let (plain, with_history) = (IndexFile::open(&plain).unwrap(), IndexFile::open(&with_history).unwrap());
    let (plain, geo) = (Geocoder::new(&plain).unwrap(), Geocoder::new(&with_history).unwrap());
    let top = |q: Query| geo.search(&q).into_iter().next().map(|h| (h.label, h.kind, h.last_published));
    let peyrolis = ("Peyrolis 46000 Cahors".to_string(), Kind::Locality, Some("2020-01-01".to_string()));
    assert_eq!(top(Query::new("peyrolis cahors")), Some(peyrolis.clone()));
    assert_eq!(top(Query { history: History::Only, ..Query::new("peyrolis cahors") }), Some(peyrolis));
    let current_only = Query { history: History::Exclude, ..Query::new("peyrolis cahors") };
    assert!(geo.search(&current_only).iter().all(|h| !h.label.contains("Peyrolis")));
    assert!(plain.search(&Query::new("peyrolis cahors")).iter().all(|h| !h.label.contains("Peyrolis")));
    // Face à un numéro, qu'il n'a jamais eu, le lieu-dit disparu cède plus
    // que le lieu-dit actuel.
    let score = |q: &str| geo.search(&Query::new(q))[0].score;
    assert!(score("12 peyrolis cahors") / score("peyrolis cahors") < score("12 combe nègre cahors") / score("combe nègre cahors"));
    // Un lieu-dit actuel n'a pas de date ; le Mas Vieux est la voie.
    assert_eq!(top(Query::new("combe nègre cahors")), Some(("Combe Nègre 46000 Cahors".to_string(), Kind::Locality, None)));
    assert_eq!(top(Query::new("mas vieux saint-céré")), Some(("Mas Vieux 46000 Saint-Céré".to_string(), Kind::Street, None)));
    // Le géocodage inverse ignore les lieux-dits disparus, là même où ils étaient.
    let query = ReverseQuery { lon: 1.41, lat: 44.4, limit: 10, kind: Some(Kind::Locality), postcode: None, citycode: None };
    let labels: Vec<String> = geo.reverse(&query).into_iter().map(|h| h.label).collect();
    assert_eq!(labels, ["Combe Nègre 46000 Cahors"]);
}
