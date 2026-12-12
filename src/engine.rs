//! Index prêt à servir, sans durée de vie à porter.
//!
//! - [`Engine`] possède le fichier d'index ouvert et le moteur qui
//!   l'emprunte : c'est le point d'entrée le plus simple pour géocoder depuis
//!   un programme Rust.
//! - [`LiveIndex`] partage un `Engine` entre threads, le libère après une
//!   période sans requête (mise en veille) et le recharge à la demande, ou
//!   quand une mise à jour a remplacé le fichier, sans interrompre les
//!   requêtes en cours.

use crate::format::IndexFile;
use crate::geocoder::{Geocoder, Hit};
use crate::reverse::ReverseQuery;
use crate::search::Query;
use anyhow::Result;
use arc_swap::ArcSwapOption;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

self_cell::self_cell!(
    struct Cell {
        owner: IndexFile,
        #[covariant]
        dependent: Geocoder,
    }
);

/// Index ouvert et moteur prêt, possédés ensemble.
///
/// L'ouverture projette le fichier en mémoire (mmap) et prépare quelques
/// tables à partir du dictionnaire des termes : quelques millisecondes pour
/// la France entière. `Engine` est `Send` et `Sync` : il se partage entre
/// threads dans un `Arc`.
///
/// ```no_run
/// use banlite::engine::Engine;
/// use banlite::reverse::ReverseQuery;
/// use banlite::search::Query;
///
/// let engine = Engine::open("data/france.bin")?;
/// for hit in engine.search(&Query::new("8 bd du port amiens")) {
///     println!("{} ({:.2}) {} {}", hit.label, hit.score, hit.lon, hit.lat);
/// }
/// let near = engine.reverse(&ReverseQuery { lon: 2.2901, lat: 49.8974, limit: 1, kind: None, postcode: None, citycode: None });
/// # anyhow::Ok(())
/// ```
pub struct Engine(Cell);

impl Engine {
    /// Ouvre un index construit par [`build`](crate::build::build) (ou par
    /// `banlite build` / `update`) et prépare le moteur.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = IndexFile::open(path.as_ref())?;
        Ok(Self(Cell::try_new(file, |f| Geocoder::new(f))?))
    }

    /// Le moteur, pour ce qu'`Engine` n'expose pas directement (l'index
    /// lui-même, par exemple).
    pub fn geocoder(&self) -> &Geocoder<'_> {
        self.0.borrow_dependent()
    }

    /// Géocodage direct : voir [`Geocoder::search`].
    pub fn search(&self, q: &Query) -> Vec<Hit> {
        self.geocoder().search(q)
    }

    /// Géocodage inverse : voir [`Geocoder::reverse`].
    pub fn reverse(&self, q: &ReverseQuery) -> Vec<Hit> {
        self.geocoder().reverse(q)
    }
}

/// Index partagé entre threads, qui peut se mettre en veille et se
/// recharger.
///
/// - [`with`](Self::with) et [`get`](Self::get) donnent le moteur, en
///   rouvrant l'index s'il est en veille (quelques millisecondes).
/// - [`sleep`](Self::sleep) libère l'index, si aucune requête ne s'en sert :
///   la projection est défaite, ses pages sont retirées du cache disque du
///   système et la mémoire libre du processus lui est rendue.
///   [`spawn_sleeper`](Self::spawn_sleeper) le fait après une durée sans
///   requête.
/// - [`reload`](Self::reload) bascule sur le fichier qui a remplacé l'index
///   (mise à jour) ; `spawn_updater` (fonctionnalité `download`) met à jour
///   les données et l'index périodiquement, puis bascule.
///
/// Une requête en cours garde le moteur qu'elle a obtenu jusqu'à sa fin :
/// un rechargement ne l'interrompt pas, et la mise en veille attend qu'il
/// n'y en ait plus.
pub struct LiveIndex {
    path: PathBuf,
    engine: ArcSwapOption<Engine>,
    /// Sérialise ouvertures, mises en veille et rechargements.
    lock: Mutex<()>,
    start: Instant,
    /// Dernière utilisation, en secondes depuis `start`.
    last_use: AtomicU64,
    /// Reçoit les messages de veille et de réveil ([`Self::with_log`]).
    log: Box<dyn Fn(&str) + Send + Sync>,
}

impl LiveIndex {
    /// Ouvre l'index tout de suite, pour qu'une erreur se voie au démarrage.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let engine = Engine::open(&path)?;
        Ok(Self {
            path,
            engine: ArcSwapOption::from_pointee(engine),
            lock: Mutex::new(()),
            start: Instant::now(),
            last_use: AtomicU64::new(0),
            log: Box::new(|_| {}),
        })
    }

    /// Donne à `log` les messages de veille et de réveil (« index libéré »,
    /// « index rouvert en 5 ms ») ; sans cela, ils sont perdus.
    pub fn with_log(mut self, log: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.log = Box::new(log);
        self
    }

    /// Fichier d'index.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appelle `f` avec le moteur, rouvert si l'index est en veille. Pour un
    /// travail court : une requête. Erreur si l'index ne peut être rouvert.
    pub fn with<R>(&self, f: impl FnOnce(&Engine) -> R) -> Result<R> {
        self.touch();
        if let Some(engine) = self.engine.load().as_deref() {
            return Ok(f(engine));
        }
        Ok(f(&*self.wake()?))
    }

    /// Le moteur, rouvert si l'index est en veille, pour un travail long ou
    /// sur un autre thread (un fichier CSV).
    pub fn get(&self) -> Result<Arc<Engine>> {
        self.touch();
        match self.engine.load_full() {
            Some(engine) => Ok(engine),
            None => self.wake(),
        }
    }

    /// Vrai si l'index est chargé (pas en veille).
    pub fn is_awake(&self) -> bool {
        self.engine.load().is_some()
    }

    /// Durée depuis la dernière utilisation (à la seconde près).
    pub fn idle_for(&self) -> Duration {
        Duration::from_secs(self.start.elapsed().as_secs().saturating_sub(self.last_use.load(Ordering::Relaxed)))
    }

    /// Met l'index en veille : la projection est défaite, les pages du
    /// fichier sont retirées du cache disque, et la mémoire libre est rendue
    /// au système. Faux, sans rien faire, s'il l'était déjà ou si une
    /// requête s'en sert encore (un moteur obtenu par [`get`](Self::get),
    /// un fichier CSV en cours) : un index qui sert n'est pas inactif.
    /// N'attend pas.
    pub fn sleep(&self) -> bool {
        let _guard = self.locked();
        self.sleep_locked()
    }

    fn sleep_locked(&self) -> bool {
        let Some(old) = self.engine.swap(None) else { return false };
        match Arc::try_unwrap(old) {
            Ok(engine) => drop(engine),
            // Encore utilisé : il reprend sa place. Une requête arrivée
            // entre-temps attend le verrou, puis le retrouve sans rouvrir
            // le fichier.
            Err(still_used) => {
                self.engine.store(Some(still_used));
                return false;
            }
        }
        release_memory(&self.path);
        true
    }

    /// Rouvre le fichier d'index s'il est chargé : après une mise à jour qui
    /// l'a remplacé, les requêtes suivantes utilisent le nouveau, celles en
    /// cours finissent sur l'ancien. En veille, il n'y a rien à faire : le
    /// réveil lira le nouveau fichier. En cas d'erreur, l'ancien reste servi.
    pub fn reload(&self) -> Result<()> {
        let _guard = self.locked();
        if self.engine.load().is_some() {
            let engine = Engine::open(&self.path)?;
            self.engine.store(Some(Arc::new(engine)));
            release_memory_of_process();
        }
        Ok(())
    }

    /// Lance un thread qui met l'index en veille quand il n'a pas servi
    /// depuis `idle`, dès qu'aucune requête ne s'en sert plus. Le thread vit
    /// tant que le `LiveIndex`.
    pub fn spawn_sleeper(self: &Arc<Self>, idle: Duration) -> std::thread::JoinHandle<()> {
        let live = Arc::downgrade(self);
        // Vérifie quatre fois par durée de veille, au plus toutes les minutes.
        let every = (idle / 4).clamp(Duration::from_secs(1), Duration::from_secs(60));
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(every);
                let Some(live) = live.upgrade() else { return };
                if live.is_awake() && live.idle_for() >= idle {
                    let _guard = live.locked();
                    // Une requête a pu arriver entre-temps.
                    if live.idle_for() >= idle && live.sleep_locked() {
                        (live.log)(&format!("veille : index libéré après {} sans requête", human(idle)));
                    }
                }
            }
        })
    }

    /// Rouvre l'index en veille ; un seul thread l'ouvre, les autres
    /// attendent et prennent le même.
    fn wake(&self) -> Result<Arc<Engine>> {
        let _guard = self.locked();
        if let Some(engine) = self.engine.load_full() {
            return Ok(engine);
        }
        let t = Instant::now();
        let engine = Arc::new(Engine::open(&self.path)?);
        self.engine.store(Some(engine.clone()));
        (self.log)(&format!("réveil : index rouvert en {:.1?}", t.elapsed()));
        // Le fichier a quitté le cache disque : il est relu d'un trait, en
        // parallèle des premières requêtes, plutôt que page par page
        // (MADV_WILLNEED ne lit que quelques centaines de Ko). Seulement
        // une fois l'index ouvert : un fichier illisible n'est pas relu à
        // chaque requête.
        let path = self.path.clone();
        std::thread::spawn(move || {
            let _ = prefetch(&path);
        });
        Ok(engine)
    }

    fn touch(&self) {
        let now = self.start.elapsed().as_secs();
        // N'écrit qu'une fois par seconde : la ligne de cache reste partagée.
        if self.last_use.load(Ordering::Relaxed) != now {
            self.last_use.store(now, Ordering::Relaxed);
        }
    }

    fn locked(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(feature = "download")]
impl LiveIndex {
    /// Lance un thread qui, toutes les `every`, met à jour les données et
    /// l'index ([`update`](crate::source::update)) puis, si l'index a été
    /// remplacé, bascule dessus ([`reload`](Self::reload)). Après un
    /// échec, il réessaie au bout d'une heure (ou de `every` si c'est moins).
    /// `log` reçoit les messages à afficher. La construction de l'index se
    /// fait dans ce processus, en parallèle du service : pour la France
    /// entière, 40 s et 3,6 Go de mémoire en pointe (≈ 1 min et 4,5 Go avec
    /// les identifiants BAN), rendus ensuite. Un index déjà construit
    /// ([`Source::prebuilt`](crate::source::Source::prebuilt)) est seulement
    /// téléchargé et décompressé.
    pub fn spawn_updater(
        self: &Arc<Self>,
        client: crate::source::Client,
        source: crate::source::Source,
        dir: PathBuf,
        every: Duration,
        mut log: impl FnMut(&str) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let live = Arc::downgrade(self);
        std::thread::spawn(move || {
            let mut wait = every;
            loop {
                // Par tranches : le thread s'arrête dans la minute qui suit
                // la fin du `LiveIndex`, sans attendre des jours.
                let mut left = wait;
                while !left.is_zero() {
                    let nap = left.min(Duration::from_secs(60));
                    std::thread::sleep(nap);
                    left -= nap;
                    if live.strong_count() == 0 {
                        return;
                    }
                }
                let Some(live) = live.upgrade() else { return };
                let t = Instant::now();
                let up = crate::source::update(&client, &source, &dir, live.path(), false, &mut |_| {});
                release_memory_of_process();
                wait = every;
                match up {
                    Ok(up) if !up.changed() => log("mise à jour : index déjà issu de la dernière version des données"),
                    Ok(up) => match (live.reload(), if up.built.is_some() { "construit" } else { "téléchargé" }) {
                        (Ok(()), how) if live.is_awake() => log(&format!("mise à jour : nouvel index {how} en {:.0?} et servi", t.elapsed())),
                        (Ok(()), how) => log(&format!("mise à jour : nouvel index {how} en {:.0?}, servi au réveil", t.elapsed())),
                        (Err(e), _) => log(&format!("mise à jour : nouvel index illisible, l'ancien reste servi : {e:#}")),
                    },
                    Err(e) => {
                        wait = every.min(Duration::from_secs(3600));
                        log(&format!("mise à jour impossible, nouvel essai dans {} : {e:#}", human(wait)));
                    }
                }
            }
        })
    }
}

/// Durée lisible : « 3 h », « 2 j », « 45 s ».
fn human(d: Duration) -> String {
    let s = d.as_secs_f64();
    match s {
        s if s >= 86_400.0 => format!("{} j", trim(s / 86_400.0)),
        s if s >= 3_600.0 => format!("{} h", trim(s / 3_600.0)),
        s if s >= 60.0 => format!("{} min", trim(s / 60.0)),
        s => format!("{} s", trim(s)),
    }
}

fn trim(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// Lit le fichier d'un bout à l'autre, pour le remettre dans le cache disque.
fn prefetch(path: &Path) -> std::io::Result<()> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    while file.read(&mut buf)? > 0 {}
    Ok(())
}

/// Retire les pages de l'index du cache disque (celles qu'aucun processus ne
/// projette plus), puis rend au système la mémoire libre du processus.
fn release_memory(path: &Path) {
    #[cfg(target_os = "linux")]
    if let Ok(file) = std::fs::File::open(path) {
        use std::os::fd::AsRawFd;
        // SAFETY: simple conseil au noyau sur un descripteur valide.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
    release_memory_of_process();
}

/// Rend au système la mémoire libérée mais gardée par l'allocateur (glibc).
fn release_memory_of_process() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim n'a pas de précondition.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::human;
    use std::time::Duration;

    #[test]
    fn human_durations() {
        assert_eq!(human(Duration::from_secs(3 * 3600)), "3 h");
        assert_eq!(human(Duration::from_secs(7 * 86_400)), "7 j");
        assert_eq!(human(Duration::from_secs(90)), "1.5 min");
        assert_eq!(human(Duration::from_secs(5)), "5 s");
    }
}
