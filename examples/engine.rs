//! Temps du moteur seul, sans HTTP : rejoue un corpus de requêtes sur un
//! thread, plusieurs passes, et garde la meilleure passe de chaque jeu.
//! Affiche aussi une empreinte des réponses (identifiants et scores des
//! 10 premiers résultats) pour vérifier qu'une optimisation ne les change pas.
//!
//! cargo run --release --example engine -- data/france.bin bench/queries/france.tsv [passes]
use banlite::format::IndexFile;
use banlite::geocoder::{Geocoder, Kind};
use banlite::reverse::ReverseQuery;
use banlite::search::Query;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        anyhow::bail!("usage : engine INDEX REQUETES.tsv [passes]");
    }
    let file = IndexFile::open(args[1].as_ref())?;
    let geo = Geocoder::new(&file)?;
    let text = std::fs::read_to_string(&args[2])?;
    let passes: usize = args.get(3).map_or(Ok(5), |p| p.parse())?;
    let rows: Vec<Vec<&str>> = text.lines().skip(1).map(|l| l.split('\t').collect()).collect();

    let mut best: BTreeMap<&str, f64> = BTreeMap::new();
    let mut digest = 0;
    for pass in 0..passes {
        let mut times: BTreeMap<&str, f64> = BTreeMap::new();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for r in &rows {
            let point = (!r[3].is_empty()).then(|| (r[4].parse::<f64>().unwrap(), r[3].parse::<f64>().unwrap()));
            let t = Instant::now();
            let hits = if r[1] == "reverse" {
                let (lon, lat) = point.unwrap();
                geo.reverse(&ReverseQuery { lon, lat, limit: 10, kind: None, postcode: None, citycode: None })
            } else {
                let mut q = Query::new(r[2]);
                q.limit = 10;
                q.point = point;
                q.autocomplete = r[5] == "1";
                // Colonnes facultatives : code postal, code INSEE, type.
                let col = |i: usize| r.get(i).copied().filter(|v| !v.is_empty());
                q.postcode = col(10);
                q.citycode = col(11);
                q.kind = col(12).and_then(Kind::parse);
                geo.search(&q)
            };
            *times.entry(r[0]).or_default() += t.elapsed().as_secs_f64();
            for x in &hits {
                x.id.hash(&mut h);
                x.score.to_bits().hash(&mut h);
            }
        }
        // La première passe chauffe les caches : elle ne compte que seule.
        if pass > 0 || passes == 1 {
            for (s, t) in times {
                let b = best.entry(s).or_insert(f64::INFINITY);
                *b = b.min(t);
            }
        }
        digest = h.finish();
    }
    let mut total = 0.0;
    for (s, t) in &best {
        let n = rows.iter().filter(|r| r[0] == *s).count();
        println!("{s:14} {:8.1} µs/req", t / n as f64 * 1e6);
        total += t;
    }
    println!("{:14} {:8.1} µs/req   empreinte {digest:016x}", "TOTAL", total / rows.len() as f64 * 1e6);
    Ok(())
}
