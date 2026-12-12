//! Vue typée sur un index ouvert : toutes les colonnes empruntent le mmap.

use crate::addr::{self, Block, Spatial};
use crate::format::{IndexFile, StrPool};
use crate::geo::LocalMetric;
use anyhow::{Result, bail};

/// Voie : au moins un point d'adresse (valeur de `ent_kind`).
pub const KIND_STREET: u8 = 0;
/// Commune, une entité par code postal : pas de points d'adresse propres.
pub const KIND_MUNICIPALITY: u8 = 1;
/// Lieu-dit : un nom de lieu sans points d'adresse.
pub const KIND_LOCALITY: u8 = 2;

/// Drapeau d'une voie de l'historique : la voie existe toujours, sous ce nom
/// ou sous un autre qui l'a remplacé. Seuls ses numéros, qui ont disparu,
/// sont des résultats.
pub const HIST_SHADOW: u8 = 1;

/// Catégories des listes d'entités par terme.
pub const FIELDS: [&str; 3] = ["name", "city", "sec"];
/// Nom : de la voie, du lieu-dit, ou de la commune pour une entité commune.
pub const FIELD_NAME: usize = 0;
/// Localité : nom de la commune (sauf pour une entité commune) et code
/// postal sur 5 chiffres. Dans un arrondissement de Paris, Lyon ou Marseille,
/// la commune est la ville entière.
pub const FIELD_CITY: usize = 1;
/// Noms secondaires : anciennes communes, libellés d'acheminement, lieux-dits
/// des adresses d'une voie, nom de l'arrondissement municipal (« Paris 4e
/// Arrondissement »), sans les jetons déjà dans le nom ou la localité.
pub const FIELD_SEC: usize = 2;
/// Catégorie d'un terme, dans les termes d'une entité seulement
/// ([`Index::entity_terms`]) : mot d'un ancien nom de la voie, que
/// l'historique lui a donné. Ses listes sont celles de [`FIELD_SEC`].
pub const FIELD_FORMER: usize = 3;

/// Poids IDF d'un terme présent dans `df` entités sur `n`.
pub fn idf(n: f32, df: usize) -> f32 {
    (1.0 + n / df.max(1) as f32).ln()
}

/// Index ouvert, en lecture seule. Les entités (communes par code postal,
/// voies, lieux-dits) ont un numéro qui indexe toutes les colonnes `ent_*` ;
/// les points d'adresse ont un numéro global, voie par voie. Coordonnées en
/// micro-degrés.
pub struct Index<'a> {
    // Communes et arrondissements municipaux, dans l'ordre de lecture des CSV
    // (Paris, Lyon et Marseille entières à la fin).
    /// Code INSEE de chaque commune.
    pub com_insee: StrPool<'a>,
    /// Nom de chaque commune.
    pub com_name: StrPool<'a>,
    /// Commune entière d'un arrondissement municipal (Paris, Lyon,
    /// Marseille), la commune elle-même sinon.
    pub com_parent: &'a [u32],
    /// Population (0 : inconnue).
    pub com_pop: &'a [u32],
    /// Premier code postal officiel (0 : inconnu), si le découpage administratif était fourni.
    pub com_postcode: Option<&'a [u32]>,
    // Anciennes communes (déléguées ou associées) : code INSEE et nom.
    /// Code INSEE de chaque ancienne commune.
    pub old_insee: StrPool<'a>,
    /// Nom de chaque ancienne commune.
    pub old_name: StrPool<'a>,
    /// Identifiant BAN (UUID, 16 octets dans l'ordre de sa forme textuelle)
    /// de chaque entité, si l'index a été construit avec ; que des zéros :
    /// inconnu. Une entité commune a celui de sa commune.
    pub ent_ban: Option<&'a [[u8; 16]]>,
    /// Identifiant BAN de chaque point d'adresse, de même.
    pub adr_ban: Option<&'a [[u8; 16]]>,
    // Entités cherchables : les communes triées par (commune, code postal),
    // puis les voies et lieux-dits par importance décroissante. ent_addr a
    // n+1 entrées.
    /// Type : [`KIND_STREET`], [`KIND_MUNICIPALITY`] ou [`KIND_LOCALITY`].
    pub ent_kind: &'a [u8],
    /// Nom affiché, suivi de « (ancienne commune) » pour un lieu-dit d'une
    /// ancienne commune, ou pour distinguer des voies homonymes d'une même
    /// commune, comme dans l'export addok de la BAN.
    pub ent_name: StrPool<'a>,
    /// Identifiant addok : clé de la voie ("75104_9191"), identifiant du
    /// lieu-dit, ou code INSEE de la commune.
    pub ent_key: StrPool<'a>,
    /// Commune (numéro dans `com_*`) : l'arrondissement pour une voie de
    /// Paris, Lyon ou Marseille.
    pub ent_commune: &'a [u32],
    /// Code postal en entier ("01000" : 1000).
    pub ent_postcode: &'a [u32],
    /// Ancienne commune de l'entité (numéro dans `old_*`), ou
    /// [`NO_OLD`](crate::build::NO_OLD). Pour une voie, la première lue.
    pub ent_old: &'a [u32],
    /// Somme des IDF des jetons distincts du nom (sans le suffixe
    /// d'ancienne commune).
    pub ent_name_w: &'a [f32],
    /// Somme des IDF des jetons distincts de la localité (commune, code postal).
    pub ent_city_w: &'a [f32],
    /// Importance relative dans [0, 1], d'après le nombre d'adresses de la
    /// commune et de la voie : une voie est moins importante que sa commune,
    /// un lieu-dit que les voies de sa commune.
    pub ent_importance: &'a [f32],
    /// Longitude : barycentre des adresses pour une voie ou une commune (par
    /// code postal), position propre pour un lieu-dit, celle de l'export addok
    /// pour Paris, Lyon et Marseille entières.
    pub ent_lon: &'a [i32],
    /// Latitude, de même.
    pub ent_lat: &'a [i32],
    /// Points d'adresse de chaque entité : `ent_addr[e]..ent_addr[e + 1]`,
    /// plage vide sauf pour une voie. Les points sont numérotés par (voie,
    /// numéro, indice de répétition).
    pub ent_addr: &'a [u32],
    // Points d'adresse, numérotés par (voie, numéro, indice) et compressés
    // en un bloc par voie (cf. addr) : début du bloc de chaque entité.
    adr_off: &'a [u32],
    adr_blk: &'a [u8],
    /// Indice de répétition (dans `reps`) de chaque rang utilisé dans les blocs.
    rep_rank: &'a [u16],
    /// Index spatial des voies, pour les points d'adresse les plus proches.
    spatial: Spatial<'a>,
    /// Arbre k-d des lieux-dits : permutation de leurs numéros d'entité.
    pub loc_kd: &'a [u32],
    /// Indices de répétition distincts, tels qu'écrits dans la BAN ("bis",
    /// "A"), par ordre alphabétique : "" (pas d'indice) en premier. Un bloc
    /// les désigne par rang (cf. [`Index::rep`]).
    pub reps: StrPool<'a>,
    // Recherche : jeton → numéro de terme → listes d'entités triées, une par catégorie
    /// Dictionnaire des termes : jeton normalisé → numéro de terme, dans
    /// l'ordre lexicographique.
    pub terms: fst::Map<&'a [u8]>,
    /// Les mêmes termes écrits à l'envers, avec leur numéro.
    pub terms_rev: fst::Map<&'a [u8]>,
    post_off: [&'a [u32]; 3],
    post_ids: [&'a [u32]; 3],
    /// Index direct : termes de chaque entité, codés en varint (cf. build).
    fwd_off: &'a [u32],
    fwd: &'a [u8],
    /// Historique (adresses que la BAN ne publie plus), si l'index a été
    /// construit avec : drapeaux des voies de l'historique, qui sont les
    /// dernières entités ([`HIST_SHADOW`]).
    hist_flags: Option<&'a [u8]>,
    /// Date (AAAAMMJJ) de la dernière publication de chacun de leurs points
    /// d'adresse, qui sont les derniers.
    hist_last: Option<&'a [u32]>,
    /// Par entité de l'historique, la date de dernière publication d'un
    /// lieu-dit disparu (0 pour une voie, qui tient la sienne de ses
    /// adresses). Absente des index d'avant l'historique des lieux-dits.
    hist_ent_last: Option<&'a [u32]>,
    /// Par terme, nombre de ses entités qui ne l'ont que par l'historique :
    /// voies disparues, anciens noms de voies actuelles.
    hist_df: Option<&'a [u32]>,
    /// Nombre d'entités communes (elles précèdent les voies).
    pub n_municipalities: usize,
}

impl<'a> Index<'a> {
    /// Lit les sections de l'index et vérifie la cohérence de leurs tailles.
    /// `com_postcode`, `ent_ban`, `adr_ban` et l'historique (`hist_flags`,
    /// `hist_last`, `hist_df`, `hist_ent_last`) sont facultatifs.
    pub fn new(f: &'a IndexFile) -> Result<Self> {
        let mut idx = Self {
            com_insee: f.pool("com_insee")?,
            com_name: f.pool("com_name")?,
            com_parent: f.col("com_parent")?,
            com_pop: f.col("com_pop")?,
            com_postcode: f.col("com_postcode").ok(),
            old_insee: f.pool("old_insee")?,
            old_name: f.pool("old_name")?,
            ent_ban: f.col("ent_ban").ok(),
            adr_ban: f.col("adr_ban").ok(),
            ent_kind: f.col("ent_kind")?,
            ent_name: f.pool("ent_name")?,
            ent_key: f.pool("ent_key")?,
            ent_commune: f.col("ent_commune")?,
            ent_postcode: f.col("ent_postcode")?,
            ent_old: f.col("ent_old")?,
            ent_name_w: f.col("ent_name_w")?,
            ent_city_w: f.col("ent_city_w")?,
            ent_importance: f.col("ent_importance")?,
            ent_lon: f.col("ent_lon")?,
            ent_lat: f.col("ent_lat")?,
            ent_addr: f.col("ent_addr")?,
            adr_off: f.col("adr_off")?,
            adr_blk: f.bytes("adr_blk")?,
            rep_rank: f.col("rep_rank")?,
            spatial: {
                let leaf_off: &[u32] = f.col("rev_leaf")?;
                Spatial { streets: f.col("rev_streets")?, leaf_off, boxes: f.col("rev_box")?, levels: addr::levels(leaf_off.len().saturating_sub(1)) }
            },
            loc_kd: f.col("loc_kd")?,
            reps: f.pool("reps")?,
            terms: fst::Map::new(f.bytes("terms.fst")?)?,
            terms_rev: fst::Map::new(f.bytes("terms_rev.fst")?)?,
            post_off: [f.col("name.off")?, f.col("city.off")?, f.col("sec.off")?],
            post_ids: [f.col("name.ids")?, f.col("city.ids")?, f.col("sec.ids")?],
            fwd_off: f.col("fwd.off")?,
            fwd: f.bytes("fwd.bytes")?,
            hist_flags: f.col("hist_flags").ok(),
            hist_last: f.col("hist_last").ok(),
            hist_ent_last: f.col("hist_ent_last").ok(),
            hist_df: f.col("hist_df").ok(),
            n_municipalities: 0,
        };
        idx.check()?;
        idx.n_municipalities = idx.ent_kind.partition_point(|&k| k == KIND_MUNICIPALITY);
        Ok(idx)
    }

    /// Vérifie la cohérence des tailles. Le contenu n'est pas parcouru : cela
    /// chargerait tout le fichier en mémoire, et tout accès hors bornes
    /// provoquerait de toute façon une panique, jamais un comportement indéfini.
    fn check(&self) -> Result<()> {
        let n = self.ent_kind.len();
        let a = self.ent_addr.last().copied().unwrap_or(0) as usize;
        let t = self.terms.len();
        let ent_cols = [
            self.ent_name.len(),
            self.ent_key.len(),
            self.ent_commune.len(),
            self.ent_postcode.len(),
            self.ent_old.len(),
            self.ent_name_w.len(),
            self.ent_city_w.len(),
            self.ent_importance.len(),
            self.ent_lon.len(),
            self.ent_lat.len(),
        ];
        let sp = &self.spatial;
        let offsets_ok = |off: &[u32], ids: &[u32]| off.len() == t + 1 && off.last().is_some_and(|&e| e as usize == ids.len());
        let ok = ent_cols.iter().all(|&l| l == n)
            && self.adr_off.len() == n
            && self.adr_blk.len() >= addr::PADDING
            && !self.rep_rank.is_empty()
            && self.rep_rank.iter().all(|&r| (r as usize) < self.reps.len())
            && !sp.leaf_off.is_empty()
            && sp.leaf_off.last().is_some_and(|&e| e as usize == sp.streets.len())
            && sp.levels.last().is_some_and(|l| l.end == sp.boxes.len())
            && a > 0
            && self.loc_kd.len() <= n
            && self.ent_addr.len() == n + 1
            && self.ent_addr.last().is_some_and(|&e| e as usize == a)
            && self.com_insee.len() == self.com_name.len()
            && self.com_parent.len() == self.com_insee.len()
            && self.com_parent.iter().all(|&c| (c as usize) < self.com_insee.len())
            && self.com_pop.len() == self.com_insee.len()
            && self.com_postcode.is_none_or(|p| p.len() == self.com_insee.len())
            && self.old_insee.len() == self.old_name.len()
            && self.ent_ban.is_none_or(|b| b.len() == n)
            && self.adr_ban.is_none_or(|b| b.len() == a)
            && self.hist_flags.is_some() == self.hist_last.is_some()
            && self.hist_flags.is_some() == self.hist_df.is_some()
            && self.hist_df.is_none_or(|h| h.len() == t)
            && self.hist_flags.is_none_or(|h| h.len() <= n)
            && self.hist_ent_last.is_none_or(|l| self.hist_flags.is_some_and(|f| f.len() == l.len()))
            && self.hist_last.is_none_or(|h| h.len() <= a)
            // Les adresses de l'historique sont celles de ses voies.
            && self.hist_flags.zip(self.hist_last).is_none_or(|(f, l)| self.ent_addr[n - f.len()] as usize == a - l.len())
            && self.terms_rev.len() == t
            && self.fwd_off.len() == n + 1
            && self.fwd_off.last().is_some_and(|&e| e as usize == self.fwd.len())
            && (0..3).all(|f| offsets_ok(self.post_off[f], self.post_ids[f]));
        if !ok {
            bail!("index incohérent : tailles de colonnes ou références invalides");
        }
        Ok(())
    }

    /// Nombre d'entités (communes, voies, lieux-dits).
    pub fn n_entities(&self) -> usize {
        self.ent_kind.len()
    }

    /// Vrai si l'index a été construit avec l'historique des adresses.
    pub fn has_history(&self) -> bool {
        self.hist_flags.is_some()
    }

    /// Drapeaux d'une voie ou d'un lieu-dit de l'historique
    /// ([`HIST_SHADOW`]) ; None pour une entité actuelle.
    pub fn historical(&self, e: usize) -> Option<u8> {
        let flags = self.hist_flags?;
        e.checked_sub(self.n_entities() - flags.len()).map(|i| flags[i])
    }

    /// Date (AAAAMMJJ) de la dernière publication d'un lieu-dit de
    /// l'historique ; None pour toute autre entité.
    pub fn locality_last_published(&self, e: usize) -> Option<u32> {
        let last = self.hist_ent_last?;
        e.checked_sub(self.n_entities() - last.len()).map(|i| last[i]).filter(|&d| d != 0)
    }

    /// Date (AAAAMMJJ) de la dernière publication d'un point d'adresse de
    /// l'historique ; None pour une adresse actuelle.
    pub fn last_published(&self, a: usize) -> Option<u32> {
        let last = self.hist_last?;
        let first = self.ent_addr.last().copied().unwrap_or(0) as usize - last.len();
        a.checked_sub(first).map(|i| last[i])
    }

    /// Entités dont la catégorie `field` contient le terme.
    pub fn postings(&self, field: usize, term: u32) -> &'a [u32] {
        let (off, t) = (self.post_off[field], term as usize);
        &self.post_ids[field][off[t] as usize..off[t + 1] as usize]
    }

    /// Nombre d'entités actuelles contenant le terme, toutes catégories
    /// confondues. Les voies de l'historique et les anciens noms ne comptent
    /// pas : les poids des termes, donc les scores des adresses actuelles,
    /// sont les mêmes avec ou sans historique.
    pub fn df(&self, term: u32) -> usize {
        let t = term as usize;
        let all: usize = self.post_off.iter().map(|off| (off[t + 1] - off[t]) as usize).sum();
        all.saturating_sub(self.hist_df.map_or(0, |h| h[t] as usize))
    }

    /// Nombre d'entités actuelles (hors historique).
    pub fn n_current(&self) -> usize {
        self.n_entities() - self.hist_flags.map_or(0, <[u8]>::len)
    }

    /// Poids IDF d'un terme.
    pub fn term_weight(&self, term: u32) -> f32 {
        idf(self.n_current() as f32, self.df(term))
    }

    /// Termes d'une entité, par numéro croissant, avec leur catégorie.
    pub fn entity_terms(&self, e: usize) -> impl Iterator<Item = (u32, usize)> + 'a {
        let bytes = &self.fwd[self.fwd_off[e] as usize..self.fwd_off[e + 1] as usize];
        crate::varint::deltas(bytes).map(|c| (c >> 2, (c & 3) as usize))
    }

    /// Annonce au processeur la lecture prochaine des termes d'une entité :
    /// le début de leurs octets, et l'adresse de ceux de l'entité `then`.
    pub fn prefetch_terms(&self, e: usize, then: usize) {
        prefetch(&self.fwd[self.fwd_off[e] as usize..]);
        prefetch(&self.fwd_off[then..]);
    }

    /// Annonce la lecture prochaine des colonnes du score d'une entité.
    pub fn prefetch_scoring(&self, e: usize, position: bool) {
        prefetch(&self.ent_name_w[e..]);
        prefetch(&self.ent_city_w[e..]);
        prefetch(&self.ent_importance[e..]);
        if position {
            prefetch(&self.ent_lon[e..]);
            prefetch(&self.ent_lat[e..]);
        }
    }

    /// Plage des points d'adresse d'une voie.
    pub fn addresses(&self, ent: usize) -> std::ops::Range<usize> {
        self.ent_addr[ent] as usize..self.ent_addr[ent + 1] as usize
    }

    /// Bloc des points d'adresse d'une voie (qui en a au moins un).
    pub fn block(&self, ent: usize) -> Block<'a> {
        let range = self.addresses(ent);
        Block::new(&self.adr_blk[self.adr_off[ent] as usize..], range.len(), range.start, self.ent_lon[ent], self.ent_lat[ent])
    }

    /// Indice de répétition d'un rang lu dans un bloc ("" : pas d'indice).
    pub fn rep(&self, rank: u16) -> &'a str {
        self.reps.get(self.rep_rank[rank as usize] as usize)
    }

    /// Parcourt les points d'adresse par distance croissante au point de
    /// référence, tant que `visit(point, voie, lon, lat)` renvoie true.
    pub fn nearest_addresses(&self, metric: &LocalMetric, visit: impl FnMut(usize, usize, i32, i32) -> bool) {
        let mut visit = visit;
        self.spatial.nearest(
            metric,
            |street, push| {
                let b = self.block(street as usize);
                for i in 0..b.n {
                    push(b.base + i, b.lon(i), b.lat(i));
                }
            },
            |a, street, lon, lat| visit(a, street as usize, lon, lat),
        );
    }

    /// Entité commune d'un couple (commune, code postal).
    pub fn municipality(&self, commune: u32, postcode: u32) -> Option<usize> {
        let e = self.municipality_from(commune, postcode);
        (e < self.n_municipalities && (self.ent_commune[e], self.ent_postcode[e]) == (commune, postcode)).then_some(e)
    }

    /// Première entité d'une commune (à son plus petit code postal).
    pub fn first_municipality(&self, commune: u32) -> Option<usize> {
        let e = self.municipality_from(commune, 0);
        (e < self.n_municipalities && self.ent_commune[e] == commune).then_some(e)
    }

    /// Première entité commune qui n'est pas avant (commune, code postal).
    fn municipality_from(&self, commune: u32, postcode: u32) -> usize {
        // Deux colonnes triées ensemble : pas de tranche pour partition_point.
        let key = |e: usize| (self.ent_commune[e], self.ent_postcode[e]);
        let (mut lo, mut hi) = (0, self.n_municipalities);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if key(mid) < (commune, postcode) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// Indication de prélecture du début d'une tranche, sans effet hors x86-64.
#[inline(always)]
fn prefetch<T>(s: &[T]) {
    #[cfg(target_arch = "x86_64")]
    if !s.is_empty() {
        // SAFETY: SSE est toujours présent sur x86-64, le pointeur désigne un
        // élément de la tranche, et une prélecture n'a aucun effet observable.
        unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(s.as_ptr().cast()) };
    }
}
