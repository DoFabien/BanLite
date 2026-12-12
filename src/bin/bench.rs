//! Banc d'essai HTTP commun à notre moteur et à addok (même API).
//!
//! - `quality` : rejoue un jeu de requêtes (cf. `banlite gen-queries`) et
//!   mesure, par jeu, le taux de bonnes réponses et l'erreur de position ;
//! - `load` : rejoue les requêtes en boucle avec N connexions simultanées et
//!   mesure le débit et les latences.
//!
//! Le client HTTP/1.1 (keep-alive) est volontairement minimal pour peser le
//! moins possible dans les mesures.

use anyhow::{Context, Result, bail};
use banlite::geo::haversine_m;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Banc d'essai HTTP des géocodeurs : ce moteur et addok, qui ont la même
/// API.
///
/// Les requêtes viennent d'un fichier TSV : bench/queries/france.tsv, produit
/// par banlite gen-queries, ou bench/queries/dvf.tsv, produit par
/// bench/scripts/dvf_queries.py. La méthode et les résultats sont décrits dans
/// docs/RAPPORT.md.
#[derive(Parser)]
#[command(
    name = "banlite-bench",
    after_help = "Exemples :
  banlite-bench quality --addr 127.0.0.1:7979 --queries bench/queries/france.tsv
  banlite-bench load --addr 127.0.0.1:7979 --queries bench/queries/france.tsv --concurrency 64"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Affiche l'aide.
    #[arg(short, long, global = true, action = clap::ArgAction::HelpLong, display_order = 1000)]
    help: Option<bool>,
}

/// La CLI, avec l'habillage de l'aide en français.
fn command() -> clap::Command {
    const TEMPLATE: &str = "{before-help}{about-with-newline}\nUtilisation : {usage}\n\n{all-args}{after-help}\n";
    let fr = |c: clap::Command| c.help_template(TEMPLATE).subcommand_help_heading("Commandes").subcommand_value_name("COMMANDE");
    fr(Cli::command()).disable_help_flag(true).disable_help_subcommand(true).mut_subcommands(fr)
}

#[derive(Subcommand)]
enum Cmd {
    /// Exactitude : taux de bonnes réponses et erreur de position, par jeu.
    ///
    /// Rejoue chaque requête une fois et compare le premier résultat à la
    /// réponse attendue : même identifiant et même type ; pour l'inverse, au
    /// moins aussi proche du point interrogé que l'adresse d'origine ; pour un
    /// corpus sans identifiant, à moins de 100 m de la position attendue. Le
    /// tableau (Markdown) va sur la sortie standard, les latences sur la
    /// sortie d'erreur.
    #[command(after_help = "Exemple :
  banlite-bench quality --addr 127.0.0.1:7979 --queries bench/queries/france.tsv --sets commune,inverse \\
      --out resultats.tsv")]
    Quality {
        /// Adresse du serveur (hôte:port), par exemple 127.0.0.1:7878.
        #[arg(long, value_name = "HOTE:PORT")]
        addr: String,
        /// Fichier TSV des requêtes (bench/queries/france.tsv, dvf.tsv…).
        #[arg(long, value_name = "FICHIER")]
        queries: PathBuf,
        /// Connexions simultanées, au moins 1.
        #[arg(long, value_name = "N", default_value = "8")]
        threads: NonZeroUsize,
        /// Jeux à évaluer, séparés par des virgules (première colonne du
        /// fichier : commune, proximite, inverse…), tous par défaut.
        #[arg(long, value_name = "JEUX")]
        sets: Option<String>,
        /// Fichier TSV des réponses, requête par requête.
        #[arg(long, value_name = "FICHIER")]
        out: Option<PathBuf>,
    },
    /// Débit et latences sous charge.
    ///
    /// Rejoue les requêtes en boucle avec N connexions simultanées, après une
    /// chauffe, puis affiche le débit et les latences (p50, p90, p99, max).
    #[command(after_help = "Exemple :
  banlite-bench load --addr 127.0.0.1:7979 --queries bench/queries/france.tsv --concurrency 64 \\
      --duration 20 --warmup 3")]
    Load {
        /// Adresse du serveur (hôte:port), par exemple 127.0.0.1:7878.
        #[arg(long, value_name = "HOTE:PORT")]
        addr: String,
        /// Fichier TSV des requêtes (bench/queries/france.tsv, dvf.tsv…).
        #[arg(long, value_name = "FICHIER")]
        queries: PathBuf,
        /// Connexions simultanées, au moins 1.
        #[arg(long, value_name = "N", default_value = "16")]
        concurrency: NonZeroUsize,
        /// Durée de la mesure, en secondes, au moins 1.
        #[arg(long, value_name = "SECONDES", default_value = "30")]
        duration: std::num::NonZeroU64,
        /// Durée de chauffe préalable, en secondes.
        #[arg(long, value_name = "SECONDES", default_value_t = 5)]
        warmup: u64,
        /// Jeux à rejouer (séparés par des virgules), tous par défaut.
        #[arg(long, value_name = "JEUX")]
        sets: Option<String>,
    },
}

/// Corpus sans identifiant attendu : erreur de position tolérée.
const MAX_ERROR_M: f64 = 100.0;

struct Case {
    set: String,
    path: String,
    exp_type: String,
    exp_id: String,
    exp_lon: f64,
    exp_lat: f64,
    /// Inverse : point interrogé (lon, lat).
    reverse_point: Option<(f64, f64)>,
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn load_cases(path: &PathBuf, sets: Option<&str>) -> Result<Vec<Case>> {
    let wanted: Option<Vec<&str>> = sets.map(|s| s.split(',').collect());
    let text = std::fs::read_to_string(path).with_context(|| format!("lecture de {}", path.display()))?;
    let mut cases = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 10 {
            bail!("ligne invalide : {line}");
        }
        if wanted.as_ref().is_some_and(|w| !w.contains(&f[0])) {
            continue;
        }
        let point = if f[3].is_empty() { String::new() } else { format!("&lat={}&lon={}", f[3], f[4]) };
        let path = match f[1] {
            "reverse" => format!("/reverse?limit=1{point}"),
            _ => format!("/search?limit=1&autocomplete={}&q={}{point}", f[5], encode(f[2])),
        };
        let reverse_point = (f[1] == "reverse").then(|| Ok::<_, anyhow::Error>((f[4].parse()?, f[3].parse()?))).transpose()?;
        cases.push(Case {
            reverse_point,
            set: f[0].to_string(),
            path,
            exp_type: f[6].to_string(),
            exp_id: f[7].to_lowercase(),
            exp_lon: f[8].parse()?,
            exp_lat: f[9].parse()?,
        });
    }
    Ok(cases)
}

/// Connexion HTTP/1.1 persistante, rétablie en cas d'erreur.
struct Client {
    addr: String,
    conn: Option<BufReader<TcpStream>>,
}

impl Client {
    fn new(addr: &str) -> Self {
        Self { addr: addr.to_string(), conn: None }
    }

    /// Une seule nouvelle tentative, et seulement sur erreur de transport
    /// (connexion fermée par le serveur) : une réponse d'erreur HTTP est
    /// renvoyée telle quelle.
    fn get(&mut self, path: &str) -> Result<Vec<u8>> {
        let (status, body) = match self.try_get(path) {
            Ok(r) => r,
            Err(_) => {
                self.drop_conn();
                self.try_get(path)?
            }
        };
        if !status.contains(" 200 ") {
            bail!("{}", status.trim());
        }
        Ok(body)
    }

    /// Ferme la connexion par un RST (SO_LINGER à 0) : sans cela, un serveur
    /// sans keep-alive (gunicorn) laisse une connexion en TIME_WAIT par
    /// requête et les ports éphémères s'épuisent au-delà de ~500 req/s.
    fn drop_conn(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = socket2::SockRef::from(conn.get_ref()).set_linger(Some(Duration::ZERO));
        }
    }

    /// Ligne de statut et corps de la réponse.
    fn try_get(&mut self, path: &str) -> Result<(String, Vec<u8>)> {
        if self.conn.is_none() {
            let s = TcpStream::connect(&self.addr)?;
            s.set_nodelay(true)?;
            s.set_read_timeout(Some(Duration::from_secs(30)))?;
            self.conn = Some(BufReader::new(s));
        }
        let conn = self.conn.as_mut().expect("connexion ouverte ci-dessus");
        write!(conn.get_mut(), "GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", self.addr)?;
        let mut status = String::new();
        conn.read_line(&mut status)?;
        if !status.starts_with("HTTP/1.1 ") {
            bail!("réponse invalide : {status:?}");
        }
        let (mut len, mut chunked, mut close) = (None, false, false);
        loop {
            let mut h = String::new();
            if conn.read_line(&mut h)? == 0 {
                bail!("connexion fermée au milieu des en-têtes");
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let (k, v) = h.split_once(':').unwrap_or((h, ""));
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = Some(v.trim().parse::<usize>()?),
                "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
                "connection" => close = v.to_ascii_lowercase().contains("close"),
                _ => {}
            }
        }
        let mut body = Vec::new();
        if chunked {
            loop {
                let mut size = String::new();
                conn.read_line(&mut size)?;
                // Taille en hexadécimal, éventuellement suivie d'extensions ";…".
                let n = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16)?;
                if n == 0 {
                    // Fin : en-têtes de fin éventuels, jusqu'à une ligne vide.
                    loop {
                        let mut line = String::new();
                        if conn.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
                            break;
                        }
                    }
                    break;
                }
                let mut chunk = vec![0; n + 2];
                conn.read_exact(&mut chunk)?;
                body.extend_from_slice(&chunk[..n]);
            }
        } else if let Some(n) = len {
            body.resize(n, 0);
            conn.read_exact(&mut body)?;
        } else {
            conn.read_to_end(&mut body)?;
            close = true;
        }
        if close {
            self.drop_conn();
        }
        Ok((status, body))
    }
}

struct Answer {
    id: String,
    kind: String,
    score: f64,
    lon: f64,
    lat: f64,
}

fn first_answer(body: &[u8]) -> Result<Option<Answer>> {
    let v: Value = serde_json::from_slice(body)?;
    let Some(f) = v["features"].get(0) else { return Ok(None) };
    let p = &f["properties"];
    let c = &f["geometry"]["coordinates"];
    Ok(Some(Answer {
        id: p["id"].as_str().unwrap_or("").to_lowercase(),
        kind: p["type"].as_str().unwrap_or("").to_string(),
        score: p["score"].as_f64().unwrap_or(0.0),
        lon: c[0].as_f64().unwrap_or(0.0),
        lat: c[1].as_f64().unwrap_or(0.0),
    }))
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

#[derive(Default)]
struct SetStats {
    n: usize,
    found: usize,
    correct: usize,
    errors: usize,
    dist: Vec<f64>,
    lat_ms: Vec<f64>,
}

fn quality(addr: &str, queries: &PathBuf, threads: usize, sets: Option<&str>, out: Option<&PathBuf>) -> Result<()> {
    let cases = load_cases(queries, sets)?;
    if cases.is_empty() {
        bail!("aucune requête à évaluer");
    }
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, Result<Option<Answer>>, f64)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut client = Client::new(addr);
                    let mut local = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(case) = cases.get(i) else { break };
                        let t = Instant::now();
                        let answer = client.get(&case.path).and_then(|b| first_answer(&b));
                        local.push((i, answer, t.elapsed().as_secs_f64() * 1e3));
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("thread de mesure")).collect()
    });
    // Dans l'ordre du corpus : deux exécutions se comparent ligne à ligne.
    results.sort_unstable_by_key(|r| r.0);

    let mut stats: BTreeMap<&str, SetStats> = BTreeMap::new();
    let mut lines = String::from("set\tpath\texp_id\tgot_id\tgot_type\tscore\tdist_m\tms\n");
    for (i, answer, ms) in &results {
        let case = &cases[*i];
        let st = stats.entry(case.set.as_str()).or_default();
        st.n += 1;
        st.lat_ms.push(*ms);
        match answer {
            Err(e) => {
                st.errors += 1;
                lines.push_str(&format!("{}\t{}\t{}\tERREUR {e}\t\t\t\t{ms:.2}\n", case.set, case.path, case.exp_id));
            }
            Ok(None) => lines.push_str(&format!("{}\t{}\t{}\t\t\t\t\t{ms:.2}\n", case.set, case.path, case.exp_id)),
            Ok(Some(a)) => {
                st.found += 1;
                let dist = haversine_m(a.lon, a.lat, case.exp_lon, case.exp_lat);
                st.dist.push(dist);
                // Inverse : le point interrogé est décalé de l'adresse d'origine,
                // une autre adresse peut donc être plus proche. La réponse est
                // juste si elle est au moins aussi proche que l'adresse d'origine.
                // Sans identifiant attendu (corpus externe), seule la position
                // compte : à moins de MAX_ERROR_M du point de référence.
                let correct = match case.reverse_point {
                    Some((lon, lat)) => haversine_m(a.lon, a.lat, lon, lat) <= haversine_m(case.exp_lon, case.exp_lat, lon, lat) + 0.5,
                    None if case.exp_id.is_empty() => dist <= MAX_ERROR_M,
                    None => a.id == case.exp_id && a.kind == case.exp_type,
                };
                if correct {
                    st.correct += 1;
                }
                lines.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{:.3}\t{dist:.1}\t{ms:.2}\n", case.set, case.path, case.exp_id, a.id, a.kind, a.score));
            }
        }
    }
    if let Some(out) = out {
        std::fs::write(out, lines)?;
    }
    println!("| jeu | requêtes | bonne réponse | avec résultat | erreur < 100 m | erreur médiane (m) | erreurs HTTP |");
    println!("|---|---:|---:|---:|---:|---:|---:|");
    let mut total = SetStats::default();
    for (set, st) in &mut stats {
        st.dist.sort_by(f64::total_cmp);
        let near = st.dist.iter().filter(|&&d| d <= MAX_ERROR_M).count();
        println!(
            "| {set} | {} | {:.2} % | {:.2} % | {:.2} % | {:.1} | {} |",
            st.n,
            100.0 * st.correct as f64 / st.n as f64,
            100.0 * st.found as f64 / st.n as f64,
            100.0 * near as f64 / st.n as f64,
            percentile(&st.dist, 0.5),
            st.errors
        );
        total.n += st.n;
        total.correct += st.correct;
        total.found += st.found;
        total.errors += st.errors;
        total.lat_ms.extend(&st.lat_ms);
    }
    println!(
        "| **total** | {} | **{:.2} %** | {:.2} % | | | {} |",
        total.n,
        100.0 * total.correct as f64 / total.n as f64,
        100.0 * total.found as f64 / total.n as f64,
        total.errors
    );
    total.lat_ms.sort_by(f64::total_cmp);
    eprintln!("latence ({threads} connexions) : p50 {:.2} ms, p99 {:.2} ms", percentile(&total.lat_ms, 0.5), percentile(&total.lat_ms, 0.99));
    Ok(())
}

fn load(addr: &str, queries: &PathBuf, concurrency: usize, duration: u64, warmup: u64, sets: Option<&str>) -> Result<()> {
    let cases = load_cases(queries, sets)?;
    if cases.is_empty() {
        bail!("aucune requête");
    }
    let measuring = AtomicBool::new(false);
    let stop = AtomicBool::new(false);
    let errors = AtomicUsize::new(0);
    let (lat_ms, elapsed) = std::thread::scope(|s| {
        let handles: Vec<_> = (0..concurrency)
            .map(|t| {
                let (cases, measuring, stop, errors) = (&cases, &measuring, &stop, &errors);
                s.spawn(move || {
                    let mut client = Client::new(addr);
                    let mut lat = Vec::new();
                    // Chaque connexion parcourt les requêtes depuis un point différent.
                    let mut i = t * cases.len() / concurrency;
                    while !stop.load(Ordering::Relaxed) {
                        let t0 = Instant::now();
                        let ok = client.get(&cases[i % cases.len()].path).is_ok();
                        let ms = t0.elapsed().as_secs_f64() * 1e3;
                        if measuring.load(Ordering::Relaxed) {
                            if ok {
                                lat.push(ms);
                            } else {
                                errors.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        i += 1;
                    }
                    lat
                })
            })
            .collect();
        std::thread::sleep(Duration::from_secs(warmup));
        measuring.store(true, Ordering::Relaxed);
        let t = Instant::now();
        std::thread::sleep(Duration::from_secs(duration));
        measuring.store(false, Ordering::Relaxed);
        let elapsed = t.elapsed().as_secs_f64();
        stop.store(true, Ordering::Relaxed);
        let lat: Vec<f64> = handles.into_iter().flat_map(|h| h.join().expect("thread de charge")).collect();
        (lat, elapsed)
    });
    let mut lat_ms = lat_ms;
    lat_ms.sort_by(f64::total_cmp);
    println!(
        "concurrence {concurrency} : {:.0} req/s, latence p50 {:.2} ms, p90 {:.2} ms, p99 {:.2} ms, max {:.2} ms, {} erreurs ({} requêtes)",
        lat_ms.len() as f64 / elapsed,
        percentile(&lat_ms, 0.5),
        percentile(&lat_ms, 0.9),
        percentile(&lat_ms, 0.99),
        lat_ms.last().copied().unwrap_or(f64::NAN),
        errors.load(Ordering::Relaxed),
        lat_ms.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::from_arg_matches(&command().get_matches()).unwrap_or_else(|e| e.exit());
    match cli.cmd {
        Cmd::Quality { addr, queries, threads, sets, out } => quality(&addr, &queries, threads.get(), sets.as_deref(), out.as_ref()),
        Cmd::Load { addr, queries, concurrency, duration, warmup, sets } => load(&addr, &queries, concurrency.get(), duration.get(), warmup, sets.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_is_consistent() {
        let cmd = command();
        cmd.clone().debug_assert();
        for sub in cmd.get_subcommands() {
            assert!(sub.get_about().is_some() && sub.get_after_help().is_some(), "{}", sub.get_name());
            for arg in sub.get_arguments() {
                assert!(arg.get_help().is_some(), "{} {}", sub.get_name(), arg.get_id());
            }
        }
    }
}
