//! L'API HTTP, requête par requête, sur le routeur lui-même (sans socket).
#![cfg(feature = "server")]

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use banlite::build::build;
use banlite::engine::LiveIndex;
use banlite::server::router;
use std::sync::Arc;
use tower::ServiceExt;

const CSV: &str = "\
id;id_fantoir;numero;rep;nom_voie;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;x;y;lon;lat;type_position;alias;nom_ld;libelle_acheminement;nom_afnor;source_position;source_nom_voie;certification_commune;cad_parcelles
46042_3530_00005;46042_3530;5;;Rue du Temple;46000;46042;Cahors;;;0;0;1.443004;44.444288;entrée;;;CAHORS;RUE DU TEMPLE;commune;commune;1;
80021_6590_00008;80021_6590;8;;Boulevard du Port;80000;80021;Amiens;;;0;0;2.2901;49.897447;entrée;;;AMIENS;BOULEVARD DU PORT;commune;commune;1;
";

struct Reply {
    status: StatusCode,
    content_type: String,
    disposition: String,
    body: String,
}

async fn send(app: &axum::Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let text = |name| response.headers().get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
    let (status, content_type, disposition) = (response.status(), text(header::CONTENT_TYPE), text(header::CONTENT_DISPOSITION));
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply { status, content_type, disposition, body: String::from_utf8_lossy(&body).into_owned() }
}

async fn get(app: &axum::Router, uri: &str) -> Reply {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

/// Envoi multipart du fichier `data`, sous le nom `filename`.
async fn post_csv(app: &axum::Router, uri: &str, filename: &str, file: &str) -> Reply {
    let body = format!("--X\r\nContent-Disposition: form-data; name=\"data\"; filename=\"{filename}\"\r\nContent-Type: text/csv\r\n\r\n{file}\r\n--X--\r\n");
    let request = Request::post(uri).header(header::CONTENT_TYPE, "multipart/form-data; boundary=X").body(Body::from(body)).unwrap();
    send(app, request).await
}

#[tokio::test]
async fn api() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("adresses.csv");
    std::fs::write(&csv, CSV).unwrap();
    let index = dir.path().join("index.bin");
    build(&[csv], &index).unwrap();
    let app = router(Arc::new(LiveIndex::open(&index).unwrap()));

    // Sonde de vie, avec ou sans barre finale.
    for uri in ["/health", "/health/"] {
        let r = get(&app, uri).await;
        assert_eq!((r.status, r.body.as_str()), (StatusCode::OK, "ok"), "{uri}");
    }

    // Géocodage direct et inverse.
    for uri in ["/search?q=8+bd+du+port+amiens&limit=1", "/search/?q=8+bd+du+port+amiens"] {
        let r = get(&app, uri).await;
        assert_eq!((r.status, r.content_type.as_str()), (StatusCode::OK, "application/json; charset=utf-8"), "{uri}");
        assert!(r.body.contains(r#""id":"80021_6590_00008""#) && r.body.contains(r#""coordinates":[2.2901,49.897447]"#), "{}", r.body);
    }
    let r = get(&app, "/reverse?lat=44.4443&lon=1.4430").await;
    assert!(r.status == StatusCode::OK && r.body.contains(r#""id":"46042_3530_00005""#), "{}", r.body);

    // Erreurs au format de falcon.
    for (uri, status, title) in [
        ("/search", StatusCode::BAD_REQUEST, "Missing query"),
        ("/search?q=a&limit=x", StatusCode::BAD_REQUEST, "Invalid parameter"),
        ("/reverse?lat=120&lon=2", StatusCode::BAD_REQUEST, "Invalid args"),
        ("/ailleurs", StatusCode::NOT_FOUND, "404 Not Found"),
    ] {
        let r = get(&app, uri).await;
        assert!(r.status == status && r.body.contains(title) && r.content_type == "application/json", "{uri} : {} {}", r.status, r.body);
    }
    let r = send(&app, Request::post("/search").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);

    // Fichier CSV : colonnes de résultat ajoutées, nom de fichier repris.
    let r = post_csv(&app, "/search/csv/?encoding=utf-8", "mes adresses.csv", "adresse\n8 bd du port amiens\n").await;
    assert_eq!((r.status, r.content_type.as_str()), (StatusCode::OK, "text/csv; charset=utf-8"), "{}", r.body);
    assert_eq!(r.disposition, "attachment; filename=\"mes adresses.geocoded.csv\"");
    assert!(r.body.contains("|80021_6590_00008|"), "{}", r.body);
    // Un encodage suivi d'un saut de ligne ne casse pas l'en-tête de la réponse.
    let r = post_csv(&app, "/search/csv?encoding=utf-8%0A", "a.csv", "adresse\n8 bd du port amiens\n").await;
    assert_eq!((r.status, r.content_type.as_str()), (StatusCode::OK, "text/csv; charset=utf-8"), "{}", r.body);
    // Inverse : un point hors bornes reste sans résultat.
    let r = post_csv(&app, "/reverse/csv", "p.csv", "latitude,longitude\n44.4443,1.4430\n120,2\n").await;
    let lines: Vec<&str> = r.body.trim_start_matches('\u{feff}').split("\r\n").collect();
    assert!(r.status == StatusCode::OK && lines[1].contains(",46042_3530_00005,"), "{}", r.body);
    assert!(lines[2].starts_with("120,2,,"), "{}", r.body);
    // Ni `columns` ni `history` ne comptent pour l'inverse ; une `latitude`
    // vide laisse la place à `lat`.
    let r = post_csv(&app, "/reverse/csv?columns=absente&history=hier", "p.csv", "latitude,lat,lon\n,44.4443,1.4430\n").await;
    assert!(r.status == StatusCode::OK && r.body.contains(",46042_3530_00005,"), "{} {}", r.status, r.body);
    let r = post_csv(&app, "/search/csv?columns=absente", "a.csv", "adresse\nx\n").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // Nom de fichier hors ASCII : un repli, puis le nom exact ; ni barre ni
    // guillemet. Un encodage au nom à espace : son nom usuel dans l'en-tête.
    let r = post_csv(&app, "/search/csv?encoding=utf%208", "relevé\\été.csv", "adresse\n8 bd du port amiens\n").await;
    assert_eq!((r.status, r.content_type.as_str()), (StatusCode::OK, "text/csv; charset=utf-8"), "{}", r.body);
    assert_eq!(r.disposition, "attachment; filename=\"relev__t_.geocoded.csv\"; filename*=UTF-8''relev%C3%A9%C3%A9t%C3%A9.geocoded.csv");
    let r = post_csv(&app, "/search/csv?encoding=klingon", "a.csv", "adresse\nx\n").await;
    assert!(r.status == StatusCode::BAD_REQUEST && r.body.contains("Unknown encoding klingon"), "{}", r.body);
}

/// Le paramètre `history` : adresses actuelles, disparues, ou les deux.
#[tokio::test]
async fn history_parameter() {
    const HISTORY: &str = "\
id;numero;rep;nom_voie;code_postal;code_insee;nom_commune;code_insee_ancienne_commune;nom_ancienne_commune;lon;lat;nom_ld;libelle_acheminement;premiere_publication;derniere_publication
46042_7000_00009;9;;Rue Vieille;46000;46042;Cahors;;;1.46;44.45;;CAHORS;2019-12-01;2020-01-01
46042_3530_00012;12;;Rue du Temple;46000;46042;Cahors;;;1.4431;44.4443;;CAHORS;2019-12-01;2020-01-01
";
    let dir = tempfile::tempdir().unwrap();
    let (csv, history) = (dir.path().join("adresses.csv"), dir.path().join("historique.csv"));
    std::fs::write(&csv, CSV).unwrap();
    std::fs::write(&history, HISTORY).unwrap();
    let (plain, index) = (dir.path().join("actuel.bin"), dir.path().join("index.bin"));
    build(std::slice::from_ref(&csv), &plain).unwrap();
    build(&[csv, history], &index).unwrap();
    let app = router(Arc::new(LiveIndex::open(&index).unwrap()));
    let (current, gone, gone_number) = (r#""id":"46042_3530_00005""#, r#""label":"9 Rue Vieille 46000 Cahors""#, r#""id":"46042_3530_00012""#);
    let dated = r#""last_published":"2020-01-01""#;

    // Par défaut, les deux : l'adresse disparue est datée, et le paramètre
    // n'est rappelé avec les filtres que s'il est donné.
    let r = get(&app, "/search?q=9+rue+vieille+cahors&limit=1").await;
    assert!(r.body.contains(gone) && r.body.contains(dated) && !r.body.contains(r#""history""#), "{}", r.body);
    let r = get(&app, "/search?q=9+rue+vieille+cahors&limit=1&history=include").await;
    assert!(r.body.contains(gone) && r.body.contains(r#""filters":{"history":"include"}"#), "{}", r.body);
    let r = get(&app, "/search?q=rue+du+temple+cahors&limit=10").await;
    assert!(r.body.contains(current) || r.body.contains(r#""id":"46042_3530""#), "{}", r.body);

    // Sans l'historique : rien de daté.
    for q in ["9+rue+vieille+cahors", "12+rue+du+temple+cahors", "rue+du+temple+cahors"] {
        let r = get(&app, &format!("/search?q={q}&limit=10&history=exclude")).await;
        assert!(r.status == StatusCode::OK && !r.body.contains("last_published") && !r.body.contains(gone), "{q} : {}", r.body);
    }
    let r = get(&app, "/search?q=5+rue+du+temple+cahors&limit=1&history=exclude").await;
    assert!(r.body.contains(current) && r.body.contains(r#""filters":{"history":"exclude"}"#), "{}", r.body);

    // L'historique seul : que du daté, et l'adresse actuelle n'y est pas.
    let r = get(&app, "/search?q=12+rue+du+temple+cahors&limit=10&history=only").await;
    assert!(r.body.contains(gone_number) && r.body.contains(dated) && !r.body.contains(current), "{}", r.body);
    assert_eq!(r.body.matches(r#""type":"Feature""#).count(), r.body.matches("last_published").count(), "{}", r.body);
    let r = get(&app, "/search?q=5+rue+du+temple+cahors&limit=10&history=only&type=housenumber").await;
    assert!(r.status == StatusCode::OK && r.body.contains(r#""features":[]"#), "{}", r.body);

    // Valeur inconnue ; le géocodage inverse ne connaît pas l'historique.
    let r = get(&app, "/search?q=cahors&history=hier").await;
    assert!(r.status == StatusCode::BAD_REQUEST && r.body.contains("Invalid parameter") && r.body.contains("history"), "{}", r.body);
    let r = get(&app, "/reverse?lat=44.45&lon=1.46&history=only").await;
    assert!(r.status == StatusCode::OK && r.body.contains(current), "{}", r.body);

    // CSV : une valeur pour tout le fichier.
    let file = "adresse\n9 rue vieille cahors\n5 rue du temple cahors\n";
    let r = post_csv(&app, "/search/csv/?history=only", "a.csv", file).await;
    assert!(r.status == StatusCode::OK && r.body.contains("9 Rue Vieille 46000 Cahors") && !r.body.contains("46042_3530_00005"), "{}", r.body);
    let r = post_csv(&app, "/search/csv/?history=exclude", "a.csv", file).await;
    assert!(r.status == StatusCode::OK && !r.body.contains("9 Rue Vieille 46000 Cahors") && r.body.contains("46042_3530_00005"), "{}", r.body);
    let r = post_csv(&app, "/search/csv/?history=hier", "a.csv", file).await;
    assert!(r.status == StatusCode::BAD_REQUEST && r.body.contains("history"), "{}", r.body);

    // Index construit sans historique : rien à écarter, rien à garder.
    let app = router(Arc::new(LiveIndex::open(&plain).unwrap()));
    let r = get(&app, "/search?q=5+rue+du+temple+cahors&limit=1&history=exclude").await;
    assert!(r.body.contains(current), "{}", r.body);
    let r = get(&app, "/search?q=5+rue+du+temple+cahors&limit=1&history=only").await;
    assert!(r.status == StatusCode::OK && r.body.contains(r#""features":[]"#), "{}", r.body);
}
