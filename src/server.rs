//! API HTTP compatible avec celle d'addok (API Adresse) : `/search`,
//! `/reverse`, `/search/csv` et `/reverse/csv`, mêmes paramètres, mêmes
//! réponses GeoJSON, mêmes erreurs. Une requête prend quelques centaines de
//! microsecondes de calcul : elle est traitée directement sur les threads du
//! runtime ; un fichier CSV l'est sur des threads de calcul.

use crate::csv_api::{self, CsvError, CsvRequest};
use crate::engine::LiveIndex;
use crate::geocoder::{History, Hit, Kind};
use crate::reverse::ReverseQuery;
use crate::search::Query;
use anyhow::Result;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Multipart, Query as UrlParams, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use serde_json::{Map, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::Semaphore;

const DEFAULT_LIMIT: usize = 5;
/// Résultats au plus par requête (addok n'en fixe pas, l'API Adresse
/// publique plafonne bien plus bas).
const MAX_LIMIT: usize = 100;
/// Longueur maximale de `q`, en caractères, comme addok (QUERY_MAX_LENGTH).
pub const MAX_QUERY_LEN: usize = 200;
/// Taille maximale d'un fichier CSV envoyé (celle de l'API Adresse).
const MAX_CSV_BYTES: usize = 50 << 20;
/// Filtres d'addok, dans l'ordre de sa configuration.
pub const FILTERS: [&str; 3] = ["type", "citycode", "postcode"];
/// Paramètre propre à ce moteur : place de l'historique dans le géocodage
/// direct (`include`, `exclude` ou `only`).
pub const HISTORY: &str = "history";
/// Description de l'erreur pour une autre valeur.
pub const HISTORY_VALUES: &str = "The value must be \"include\", \"exclude\" or \"only\".";

/// Index servi, partagé par les requêtes.
type Geo = Arc<LiveIndex>;

/// État partagé par les requêtes.
#[derive(Clone)]
struct App {
    geo: Geo,
    /// Un fichier CSV à la fois : chacun occupe déjà tous les threads du
    /// runtime, les suivants attendent leur tour.
    csv_jobs: Arc<Semaphore>,
}

/// Routes de l'API : `/search`, `/reverse`, `/search/csv`, `/reverse/csv`
/// (avec ou sans `/` final) et `/health` ; en-têtes CORS d'addok, erreurs
/// 404 et 405 au format de falcon. L'index peut être mis en veille ou
/// rechargé pendant le service (voir [`LiveIndex`]) ; `/health` ne le
/// réveille pas. Un index en veille qui ne peut être rouvert donne des
/// erreurs 503. Les fichiers CSV sont géocodés l'un après l'autre, chacun
/// sur autant de threads que le runtime tokio en a.
pub fn router(geo: Geo) -> Router {
    Router::new()
        .route("/search", get(search).options(allow_get))
        .route("/search/", get(search).options(allow_get))
        .route("/reverse", get(reverse).options(allow_get))
        .route("/reverse/", get(reverse).options(allow_get))
        .route("/search/csv", post(search_csv).options(allow_post))
        .route("/search/csv/", post(search_csv).options(allow_post))
        .route("/reverse/csv", post(reverse_csv).options(allow_post))
        .route("/reverse/csv/", post(reverse_csv).options(allow_post))
        .route("/health", get(|| async { "ok" }))
        .route("/health/", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(MAX_CSV_BYTES))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "404 Not Found", None) })
        .method_not_allowed_fallback(|| async { error(StatusCode::METHOD_NOT_ALLOWED, "405 Method Not Allowed", None) })
        .layer(axum::middleware::map_response(cors))
        .with_state(App { geo, csv_jobs: Arc::new(Semaphore::new(1)) })
}

/// Requête préalable des navigateurs (CORS) : comme falcon, 200 et la méthode permise.
async fn allow_get() -> Response {
    (StatusCode::OK, [(header::ALLOW, "GET"), (header::CONTENT_TYPE, "application/json")]).into_response()
}

async fn allow_post() -> Response {
    (StatusCode::OK, [(header::ALLOW, "POST"), (header::CONTENT_TYPE, "application/json")]).into_response()
}

/// En-têtes CORS d'addok, sur toutes les réponses.
async fn cors(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("X-Requested-With"));
    r
}

/// Sert l'API sur `addr` jusqu'à Ctrl-C (SIGINT) ou SIGTERM, en laissant
/// les requêtes en cours se terminer. À exécuter dans un runtime tokio.
pub async fn serve(geo: Geo, addr: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("à l'écoute sur http://{addr}");
    axum::serve(listener, router(geo)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

/// Arrêt propre sur Ctrl-C (SIGINT) ou SIGTERM (systemd, Docker) : les
/// requêtes en cours se terminent.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// Paramètres de la requête, lus comme falcon (le cadre d'addok) : une valeur
/// vide vaut une absence, et pour un paramètre répété la dernière l'emporte.
pub struct Params(Vec<(String, String)>);

impl Params {
    /// Paramètres (nom, valeur) dans l'ordre reçu, sans les valeurs vides.
    pub fn new(pairs: Vec<(String, String)>) -> Self {
        Self(pairs.into_iter().filter(|(_, v)| !v.is_empty()).collect())
    }

    /// Dernière valeur d'un paramètre.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Toutes les valeurs d'un paramètre répété (`columns=a&columns=b`) ;
    /// comme falcon, une valeur n'est pas découpée sur ses virgules.
    pub fn list(&self, name: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }

    /// Ajoute un paramètre, sauf si sa valeur est vide.
    pub fn push(&mut self, name: String, value: String) {
        if !value.is_empty() {
            self.0.push((name, value));
        }
    }

    /// Entier (int() de Python) ; Err : réponse d'erreur de falcon.
    pub fn int(&self, name: &str) -> Result<Option<i64>, Response> {
        self.get(name).map(|v| v.trim().replace('_', "").parse::<i64>().map_err(|_| invalid(name, "The value must be an integer."))).transpose()
    }

    /// Booléen, avec les seules valeurs admises par falcon.
    pub fn bool(&self, name: &str) -> Result<Option<bool>, Response> {
        match self.get(name) {
            None => Ok(None),
            Some("true" | "True" | "t" | "yes" | "y" | "1" | "on") => Ok(Some(true)),
            Some("false" | "False" | "f" | "no" | "n" | "0" | "off") => Ok(Some(false)),
            Some(_) => Err(invalid(name, "The value of the parameter must be \"true\" or \"false\".")),
        }
    }

    /// Place de l'historique (`history`), `include` par défaut ; None :
    /// valeur inconnue.
    pub fn history(&self) -> Option<History> {
        self.get(HISTORY).map_or(Some(History::Include), |h| History::parse(h.trim()))
    }

    /// Point (lon, lat) : `lat` et le premier de `lon`, `lng`, `long`.
    /// Une valeur invalide annule le point, comme addok.
    fn point(&self) -> Option<(f64, f64)> {
        let lat = self.get("lat")?;
        let lon = ["lon", "lng", "long"].iter().find_map(|k| self.get(k))?;
        let (lon, lat) = (python_float(lon)?, python_float(lat)?);
        crate::geo::is_valid_point(lon, lat).then_some((lon, lat))
    }

    /// Filtres présents, tels que reçus.
    fn filters(&self) -> Map<String, Value> {
        FILTERS.iter().filter_map(|&f| Some((f.to_string(), Value::String(self.get(f)?.to_string())))).collect()
    }
}

/// float() de Python : espaces tolérés autour.
pub fn python_float(s: &str) -> Option<f64> {
    s.trim().parse().ok()
}

/// Corps d'erreur de falcon : `title`, et `description` s'il y en a une.
pub fn error(status: StatusCode, title: &str, description: Option<&str>) -> Response {
    #[derive(Serialize)]
    struct Error<'a> {
        title: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<&'a str>,
    }
    json(status, &Error { title, description })
}

/// Index en veille qui n'a pu être rouvert (fichier supprimé ou abîmé).
fn unavailable(e: &anyhow::Error) -> Response {
    eprintln!("index illisible : {e:#}");
    error(StatusCode::SERVICE_UNAVAILABLE, "503 Service Unavailable", None)
}

fn invalid(name: &str, why: &str) -> Response {
    let description = format!("The \"{name}\" parameter is invalid. {why}");
    error(StatusCode::BAD_REQUEST, "Invalid parameter", Some(&description))
}

fn json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let body = serde_json::to_vec(body).expect("sérialisation JSON");
    // Les erreurs de falcon n'indiquent pas de jeu de caractères.
    let content_type = if status.is_success() { "application/json; charset=utf-8" } else { "application/json" };
    (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

#[derive(Serialize)]
struct Geometry {
    #[serde(rename = "type")]
    kind: &'static str,
    coordinates: [f64; 2],
}

#[derive(Serialize)]
struct Feature {
    #[serde(rename = "type")]
    kind: &'static str,
    geometry: Geometry,
    properties: Hit,
}

#[derive(Serialize)]
struct FeatureCollection {
    #[serde(rename = "type")]
    kind: &'static str,
    version: &'static str,
    features: Vec<Feature>,
    attribution: &'static str,
    licence: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    filters: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    center: Option<[f64; 2]>,
    limit: usize,
}

fn collection(hits: Vec<Hit>, query: Option<String>, filters: Map<String, Value>, center: Option<[f64; 2]>, limit: usize) -> Response {
    let features =
        hits.into_iter().map(|h| Feature { kind: "Feature", geometry: Geometry { kind: "Point", coordinates: [h.lon, h.lat] }, properties: h }).collect();
    let body =
        FeatureCollection { kind: "FeatureCollection", version: "draft", features, attribution: "BAN", licence: "ETALAB-2.0", query, filters, center, limit };
    json(StatusCode::OK, &body)
}

/// Requête de géocodage direct (`q` déjà contrôlé). None : un filtre ne peut
/// rien accepter (type inconnu), la réponse est vide, comme chez addok.
pub fn search_query<'q>(
    text: &'q str,
    limit: usize,
    autocomplete: bool,
    point: Option<(f64, f64)>,
    history: History,
    filter: &impl Fn(&str) -> Option<&'q str>,
) -> Option<Query<'q>> {
    let kind = match filter("type").map(str::trim) {
        None => None,
        Some(k) => Some(Kind::parse(k)?),
    };
    Some(Query {
        text: text.trim(),
        limit,
        point,
        postcode: filter("postcode").map(str::trim).filter(|s| !s.is_empty()),
        citycode: filter("citycode").map(str::trim).filter(|s| !s.is_empty()),
        kind,
        autocomplete,
        history,
    })
}

/// `q` trop long : l'erreur d'addok.
pub fn too_long(q: &str) -> Option<String> {
    let n = q.chars().count();
    (n > MAX_QUERY_LEN).then(|| format!("Query too long, {n} chars, limit is {MAX_QUERY_LEN}"))
}

async fn search(State(App { geo, .. }): State<App>, UrlParams(p): UrlParams<Vec<(String, String)>>) -> Response {
    let p = Params::new(p);
    let Some(text) = p.get("q") else {
        return error(StatusCode::BAD_REQUEST, "Missing query", None);
    };
    if let Some(msg) = too_long(text) {
        return error(StatusCode::PAYLOAD_TOO_LARGE, &msg, None);
    }
    let limit = match p.int("limit") {
        Ok(l) => l.filter(|&l| l != 0).map_or(DEFAULT_LIMIT, |l| l.clamp(1, MAX_LIMIT as i64) as usize),
        Err(r) => return r,
    };
    let autocomplete = match p.bool("autocomplete") {
        Ok(a) => a.unwrap_or(true),
        Err(r) => return r,
    };
    let Some(history) = p.history() else {
        return invalid(HISTORY, HISTORY_VALUES);
    };
    let point = p.point();
    // addok n'écrit le centre que si lon et lat sont non nuls.
    let center = point.filter(|&(lon, lat)| lon != 0.0 && lat != 0.0).map(|(lon, lat)| [lon, lat]);
    let hits = match geo.with(|e| search_query(text, limit, autocomplete, point, history, &|f| p.get(f)).map_or_else(Vec::new, |q| e.search(&q))) {
        Ok(hits) => hits,
        Err(e) => return unavailable(&e),
    };
    // Rappelé avec les filtres, s'il a été donné.
    let mut filters = p.filters();
    if p.get(HISTORY).is_some() {
        filters.insert(HISTORY.to_string(), Value::String(history.as_str().to_string()));
    }
    collection(hits, Some(text.to_string()), filters, center, limit)
}

/// Requête de géocodage inverse ; None : type inconnu, réponse vide.
pub fn reverse_query<'q>(lon: f64, lat: f64, limit: usize, filter: &impl Fn(&str) -> Option<&'q str>) -> Option<ReverseQuery<'q>> {
    let kind = match filter("type").map(str::trim) {
        None => None,
        Some(k) => Some(Kind::parse(k)?),
    };
    Some(ReverseQuery {
        lon,
        lat,
        limit,
        kind,
        postcode: filter("postcode").map(str::trim).filter(|s| !s.is_empty()),
        citycode: filter("citycode").map(str::trim).filter(|s| !s.is_empty()),
    })
}

async fn reverse(State(App { geo, .. }): State<App>, UrlParams(p): UrlParams<Vec<(String, String)>>) -> Response {
    let p = Params::new(p);
    let Some((lon, lat)) = p.point() else {
        return error(StatusCode::BAD_REQUEST, "Invalid args", None);
    };
    let limit = match p.int("limit") {
        Ok(l) => l.filter(|&l| l != 0).map_or(1, |l| l.clamp(1, MAX_LIMIT as i64) as usize),
        Err(r) => return r,
    };
    let hits = match geo.with(|e| reverse_query(lon, lat, limit, &|f| p.get(f)).map_or_else(Vec::new, |q| e.reverse(&q))) {
        Ok(hits) => hits,
        Err(e) => return unavailable(&e),
    };
    collection(hits, None, p.filters(), None, limit)
}

/// Lit un envoi multipart : le fichier `data` et les autres champs, ajoutés
/// aux paramètres de l'URL (falcon les confond).
async fn read_upload(url: Vec<(String, String)>, mut form: Multipart) -> Result<CsvRequest, Response> {
    let mut params = Params::new(url);
    let mut file = None;
    let bad = |e: axum::extract::multipart::MultipartError| error(e.status(), &e.body_text(), None);
    while let Some(field) = form.next_field().await.map_err(bad)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "data" && field.file_name().is_some() {
            let filename = field.file_name().unwrap_or_default().to_string();
            file = Some((filename, field.bytes().await.map_err(bad)?.to_vec()));
        } else {
            let value = field.text().await.map_err(bad)?;
            params.push(name, value);
        }
    }
    Ok(CsvRequest { params, file })
}

async fn geocode_csv(app: App, url: Vec<(String, String)>, form: Multipart, reverse: bool) -> Response {
    let req = match read_upload(url, form).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    // Le tour est rendu à la fin du calcul, même si le client est parti.
    let Ok(turn) = app.csv_jobs.acquire_owned().await else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "503 Service Unavailable", None);
    };
    let engine = match app.geo.get() {
        Ok(engine) => engine,
        Err(e) => return unavailable(&e),
    };
    // Autant de threads que le runtime (`serve --threads`).
    let threads = tokio::runtime::Handle::current().metrics().num_workers();
    let done = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        csv_api::geocode(engine.geocoder(), &req, reverse, threads)
    })
    .await;
    match done {
        Ok(Ok(out)) => {
            let disposition = content_disposition(&out.stem);
            let content_type = format!("text/csv; charset={}", out.charset);
            let headers = [(header::CONTENT_TYPE, content_type), (header::CONTENT_DISPOSITION, disposition)];
            (StatusCode::OK, headers, out.body).into_response()
        }
        Ok(Err(CsvError { status, title, description })) => error(status, &title, description.as_deref()),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "500 Internal Server Error", None),
    }
}

/// En-tête `Content-Disposition` du fichier géocodé. Ni guillemet, ni barre,
/// ni caractère de contrôle dans le nom ; s'il n'est pas en ASCII, un nom de
/// repli puis le nom exact en UTF-8 (`filename*`, RFC 6266).
fn content_disposition(stem: &str) -> String {
    let stem: String = stem.chars().filter(|c| !matches!(c, '"' | '\\' | '/') && !c.is_control()).collect();
    let name = format!("{stem}.geocoded.csv");
    if name.is_ascii() {
        return format!("attachment; filename=\"{name}\"");
    }
    let fallback: String = name.chars().map(|c| if c.is_ascii() { c } else { '_' }).collect();
    let mut exact = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            exact.push(b as char);
        } else {
            exact.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{exact}")
}

async fn search_csv(State(app): State<App>, UrlParams(url): UrlParams<Vec<(String, String)>>, form: Multipart) -> Response {
    geocode_csv(app, url, form, false).await
}

async fn reverse_csv(State(app): State<App>, UrlParams(url): UrlParams<Vec<(String, String)>>, form: Multipart) -> Response {
    geocode_csv(app, url, form, true).await
}
