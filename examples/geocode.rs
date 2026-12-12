//! Géocodage depuis un programme Rust, sans serveur HTTP.
//!
//! ```text
//! cargo run --release --example geocode -- data/france.bin "8 bd du port amiens"
//! cargo run --release --example geocode -- data/france.bin 49.8974 2.2901
//! ```
//!
//! Avec un texte, géocodage direct (trois meilleurs résultats) ; avec une
//! latitude et une longitude, géocodage inverse (adresse la plus proche).

use banlite::engine::Engine;
use banlite::reverse::ReverseQuery;
use banlite::search::Query;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (index, rest) = args.split_first().ok_or_else(|| anyhow::anyhow!("usage : geocode INDEX ADRESSE | INDEX LAT LON"))?;

    // Ouverture de l'index : quelques millisecondes, le fichier est projeté
    // en mémoire. Un `Engine` se partage entre threads dans un `Arc`.
    let engine = Engine::open(index)?;

    let hits = match rest {
        [lat, lon] if lat.parse::<f64>().is_ok() && lon.parse::<f64>().is_ok() => {
            let (lat, lon) = (lat.parse()?, lon.parse()?);
            engine.reverse(&ReverseQuery { lon, lat, limit: 1, kind: None, postcode: None, citycode: None })
        }
        [] => anyhow::bail!("adresse ou point manquant"),
        words => {
            let text = words.join(" ");
            // Query::new : 5 résultats, sans filtre, point ni autocomplétion.
            engine.search(&Query { limit: 3, ..Query::new(&text) })
        }
    };

    for hit in hits {
        let distance = hit.distance.map(|d| format!(", à {d:.0} m")).unwrap_or_default();
        println!("{:<50} score {:.2}  {:.6} {:.6}  [{} {}]{distance}", hit.label, hit.score, hit.lat, hit.lon, hit.kind.as_str(), hit.id);
    }
    Ok(())
}
