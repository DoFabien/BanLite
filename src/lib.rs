//! Géocodeur pour la Base Adresse Nationale (BAN), compatible avec l'API
//! d'addok (API Adresse), utilisable comme bibliothèque : ce que font les
//! commandes `banlite`, un programme Rust peut le faire directement,
//! sans passer par HTTP.
//!
//! - [`build::build`] construit l'index à partir des CSV de la BAN (adresses,
//!   lieux-dits, variantes avec identifiants BAN) et, facultativement, du
//!   `communes.json` d'Etalab : un seul fichier, lu ensuite par mmap.
//! - [`engine::Engine::open`] ouvre un index ; [`Engine::search`](engine::Engine::search)
//!   géocode un texte ([`search::Query`] : abréviations, fautes de frappe,
//!   autocomplétion, filtres, point de référence) et
//!   [`Engine::reverse`](engine::Engine::reverse) donne les numéros, voies,
//!   lieux-dits ou communes les plus proches d'un point
//!   ([`reverse::ReverseQuery`]). Les résultats ([`geocoder::Hit`]) ont les
//!   propriétés de l'API d'addok.
//! - [`engine::LiveIndex`] partage l'index entre threads, le met en veille
//!   après une période sans requête et bascule sur un index mis à jour sans
//!   interrompre le service.
//! - [`source::update`] télécharge les données depuis leur source et
//!   reconstruit l'index quand elles changent (fonctionnalité `download`) ;
//!   avec [`source::Source::prebuilt`], il prend à la place un index déjà
//!   construit, publié compressé.
//! - [`history::update`] parcourt les publications archivées de la BAN et
//!   tient à jour le fichier des adresses disparues, et celui des lieux-dits
//!   disparus (fonctionnalité `download`). Donnés à [`build::build`], ou
//!   suivis par [`source::update`] ([`source::Source::with_history`]), ils
//!   font trouver au géocodage direct les adresses et les lieux-dits que la
//!   BAN ne publie plus : [`search::Query::history`]
//!   choisit entre adresses actuelles, disparues ou les deux, et
//!   [`geocoder::Hit::last_published`] les distingue.
//! - [`server::router`] et [`server::serve`] exposent l'API HTTP d'addok
//!   (`/search`, `/reverse`, `/search/csv`, `/reverse/csv`) ;
//!   [`csv_api::geocode`] géocode un fichier CSV comme addok-csv
//!   (fonctionnalité `server`).
//!
//! Fonctionnalités, toutes actives par défaut : `download` (téléchargement,
//! ureq), `server` (API HTTP, axum et tokio), `cli` (programmes
//! `banlite` et `banlite-bench`, clap). Sans elles
//! (`default-features = false`), il reste la construction de l'index et le
//! géocodage, avec peu de dépendances.
//!
//! Les coordonnées sont en degrés WGS84 (longitude, latitude) dans l'API, en
//! micro-degrés (`i32`) dans l'index.
//!
//! ```no_run
//! use banlite::engine::Engine;
//! use banlite::reverse::ReverseQuery;
//! use banlite::search::Query;
//! use std::path::{Path, PathBuf};
//!
//! # fn main() -> anyhow::Result<()> {
//! // Construction, une fois pour toutes (moins d'une minute pour la France).
//! let inputs = [PathBuf::from("adresses-46.csv.gz"), PathBuf::from("communes.json")];
//! let stats = banlite::build::build(&inputs, Path::new("46.bin"))?;
//! println!("{} adresses, {} voies", stats.addresses, stats.streets);
//!
//! let engine = Engine::open("46.bin")?;
//!
//! for hit in engine.search(&Query { limit: 3, ..Query::new("5 rue du temple cahors") }) {
//!     println!("{} ({}, {}) : {:.2}", hit.label, hit.lon, hit.lat, hit.score);
//! }
//!
//! let reverse = ReverseQuery { lon: 1.443, lat: 44.444, limit: 1, kind: None, postcode: None, citycode: None };
//! if let Some(hit) = engine.reverse(&reverse).first() {
//!     println!("{} à {:.0} m", hit.label, hit.distance.unwrap_or_default());
//! }
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]
// Sans les fonctionnalités `download` ou `server`, des liens de cette page
// mènent à des modules absents.
#![cfg_attr(not(all(feature = "download", feature = "server")), allow(rustdoc::broken_intra_doc_links))]

pub mod addr;
pub mod build;
#[cfg(feature = "server")]
pub mod csv_api;
pub mod engine;
pub mod format;
pub mod geo;
pub mod geocoder;
#[cfg(feature = "download")]
pub mod history;
pub mod index;
pub mod kdtree;
pub mod normalize;
pub mod reverse;
pub mod search;
#[cfg(feature = "server")]
pub mod server;
#[cfg(feature = "download")]
pub mod source;
pub mod territory;
pub mod varint;
