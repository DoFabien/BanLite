//! Géocodage direct.
//!
//! 1. La requête est normalisée ; le numéro (et son indice) est extrait.
//! 2. Chaque jeton devient un « créneau » : le terme exact, plus des variantes
//!    à distance de Levenshtein 1 ou 2 (automates parcourus sur le FST) et,
//!    pour le dernier jeton en autocomplétion, des complétions par préfixe.
//! 3. Les candidats sont générés par les créneaux les plus sélectifs (fusion
//!    de listes triées), puis complétés avec les autres créneaux en parcourant
//!    les termes de chaque candidat (index direct).
//! 4. Chaque candidat reçoit un score textuel (indice de Tversky pondéré par
//!    l'IDF, avec la localité traitée à part), combiné à son importance et,
//!    si un point est fourni, à sa proximité.
//! 5. Les meilleurs sont re-classés après résolution du numéro dans la voie.

use crate::geo::{LocalMetric, from_micro, haversine_m, is_valid_point, to_micro};
use crate::geocoder::{DF_BLOCK, Filter, Geocoder, History, Hit, Kind};
use crate::index::{FIELD_CITY, FIELD_FORMER, FIELD_NAME, FIELD_SEC, HIST_SHADOW, Index, KIND_LOCALITY, KIND_MUNICIPALITY, idf};
use crate::normalize::{canonical, expansion, raw_tokens};
use fst::{IntoStreamer, Streamer};
use levenshtein_automata::{DFA, Distance, SINK_STATE};
use std::borrow::Cow;
use std::ops::Range;

/// Taille cumulée des listes au-delà de laquelle on n'ajoute plus de
/// créneau générateur de candidats.
const GENERATION_BUDGET: usize = 5_000;
/// Taille maximale du deuxième créneau générateur, toujours pris en première
/// passe s'il est sous ce seuil : un seul jeton faux ne doit pas tout faire
/// rater. Si les deux totalisent plus que la coupure, on
/// prend leur intersection, moins coûteuse à scorer (la réunion si
/// l'intersection est trop petite, augmentée de celle-ci).
const SECOND_GENERATOR_MAX: usize = 30_000;
/// Au-delà de ce nombre de listes, un créneau générateur est trié plutôt que fusionné.
const MAX_MERGED_SEGMENTS: usize = 8;
/// Nombre maximal d'entrées lues par créneau pour générer des candidats.
const GENERATION_LIST_CAP: usize = 10_000;
/// Coupure quand le mot en cours de saisie ne génère pas : ses complétions ne
/// sont vérifiées que sur les candidats des autres mots, souvent fréquents
/// (« rue saint ma »), qu'il faut donc lire plus loin.
const TYPING_LIST_CAP: usize = 20_000;
/// Un mot présent dans plus d'entités n'est pas soupçonné d'être une faute de
/// frappe (« rue », « croix ») ; en deçà, « mairie hugo » peut viser « Marie ».
const SUSPECT_DF_MAX: usize = 20_000;
/// Si le créneau le plus sélectif dépasse la coupure (sans excéder
/// cette taille), on génère aussi par intersection avec le deuxième.
const CONJUNCTIVE_MAX: usize = 100_000;
/// Si la génération a été tronquée et qu'un point est fourni, on ajoute les
/// voies des points d'adresse les plus proches, pour ne pas perdre la voie
/// homonyme voisine au profit des plus importantes du pays.
const NEARBY_ADDRESSES: usize = 3_000;
/// Lieux-dits les plus proches du point ajoutés aux candidats, de même :
/// ils n'ont pas de points d'adresse (≈ 15 km autour du point en moyenne).
const NEARBY_LOCALITIES: usize = 300;
/// Taille maximale des listes du mot en cours de saisie pour que ses
/// entités deviennent candidates quand il ne génère pas ("rue de dallon").
const TYPED_EXACT_MAX: usize = 5_000;
/// Candidats re-classés avec résolution du numéro.
const RERANK: usize = 100;
/// Variantes retenues au plus par jeton (fautes, complétions).
const MAX_VARIANTS: usize = 30;
/// Distance (en candidats) de la prélecture des termes à compléter.
const PREFETCH_AHEAD: usize = 8;
/// Poids d'un jeton introuvable même avec fautes ("cedex", "bp"…).
const UNKNOWN_WEIGHT: f32 = 4.0;
/// Pénalités des jetons du candidat absents de la requête, relatives aux
/// jetons de la requête absents du candidat : on omet souvent une partie du
/// nom officiel ("de Hauteclocque") et plus encore de la commune ("4e Arrondissement").
const EXTRA_NAME_PENALTY: f32 = 0.25;
const EXTRA_CITY_PENALTY: f32 = 0.1;
/// Facteur appliqué quand la requête ne précise aucune localité : identique
/// pour tous les candidats, pour que la longueur du nom de leur commune ne
/// les départage pas.
const CITY_UNSPECIFIED: f32 = 0.95;
/// Crédit d'un terme trouvé via une variante.
const FUZZY_FACTOR: [f32; 3] = [1.0, 0.85, 0.7];
const PREFIX_FACTOR: f32 = 0.9;
/// Exposant du rapport des poids dans le crédit d'une complétion.
const COMPLETION_RARITY: f32 = 0.25;
/// Crédit de la forme développée d'une abréviation ("pres" → "president").
const ABBREVIATION_FACTOR: f32 = 0.95;
/// En dessous de ce score textuel, on relance avec les fautes de frappe
/// envisagées aussi sur les jetons qui existent tels quels.
const FUZZY_RETRY_BELOW: f32 = 0.8;
/// Poids de l'importance et de la proximité dans le score final.
const IMPORTANCE_WEIGHT: f32 = 0.05;
const GEO_WEIGHT: f32 = 0.2;
/// Distance (km) au-delà de laquelle la proximité vaut 0.
const GEO_HORIZON_KM: f64 = 1000.0;
/// Pénalités de résolution du numéro.
const NUMBER_INEXACT: f32 = 0.97;
const NUMBER_MISSING: f32 = 0.9;
const NUMBER_ON_MUNICIPALITY: f32 = 0.85;
/// Facteur du score textuel d'une adresse, d'une voie ou d'un lieu-dit de
/// l'historique (que la BAN ne publie plus), et d'une voie actuelle trouvée par un mot de
/// son ancien nom : à texte égal, un résultat sous son nom actuel passe
/// devant. Entre un numéro à l'indice inexact (0,97) et un numéro absent de
/// la voie (0,9) : l'adresse disparue l'emporte sur la voie actuelle qui n'a
/// plus ce numéro, pas sur celle qui l'a encore.
const HISTORICAL: f32 = 0.95;
/// Facteur de plus pour un lieu-dit de l'historique quand la requête porte
/// un numéro : il n'en a jamais eu, et ne doit pas devancer de peu l'adresse
/// actuelle qui a ce numéro (« Métro Rue de la Pompe », retiré en 2020,
/// passait devant le 183 rue de la Pompe, au code postal différent de celui
/// de la requête). Mesuré sur DVF de 1 à 0,8 : 0,95 divise les pertes par
/// deux sans toucher au gain ; en dessous, le gain baisse.
const NUMBER_ON_GONE_LOCALITY: f32 = 0.95;

/// Requête de géocodage direct ; [`Query::new`] donne les valeurs par défaut.
pub struct Query<'q> {
    /// Texte libre ("36 bis rue du Temple 75004 Paris") ; un numéro n'est
    /// reconnu qu'en tête.
    pub text: &'q str,
    /// Nombre maximal de résultats.
    pub limit: usize,
    /// Point de référence (lon, lat) en degrés : les résultats proches sont
    /// favorisés. Un point hors bornes est ignoré.
    pub point: Option<(f64, f64)>,
    /// Filtre sur le code postal ; une valeur non numérique ne laisse rien
    /// passer.
    pub postcode: Option<&'q str>,
    /// Filtre sur le code INSEE, sans égard à la casse : entités de la
    /// commune (pour Paris, Lyon et Marseille, aussi les voies et lieux-dits
    /// de leurs arrondissements) ou de l'ancienne commune de ce code.
    pub citycode: Option<&'q str>,
    /// Filtre sur le type de résultat. `Housenumber` ne garde que les numéros
    /// trouvés ; avec `Street`, le numéro de la requête n'est pas cherché.
    pub kind: Option<Kind>,
    /// Complète le dernier jeton comme un préfixe (saisie en cours).
    pub autocomplete: bool,
    /// Adresses que la BAN ne publie plus : avec les actuelles (par
    /// défaut), sans elles, ou elles seules. Sans effet sur un index
    /// construit sans historique, sinon que `Only` n'y trouve rien.
    pub history: History,
}

impl<'q> Query<'q> {
    /// Requête sur `text` : 5 résultats, sans filtre, point de référence ni
    /// autocomplétion, historique compris si l'index en a un.
    pub fn new(text: &'q str) -> Self {
        Self { text, limit: 5, point: None, postcode: None, citycode: None, kind: None, autocomplete: false, history: History::Include }
    }
}

/// Requête, avec ses filtres résolus une fois plutôt que pour chaque entrée
/// des listes : le code postal en entier, le code INSEE en numéro de commune.
struct Req<'a> {
    q: &'a Query<'a>,
    f: Filter,
}

impl<'a> std::ops::Deref for Req<'a> {
    type Target = Query<'a>;
    fn deref(&self) -> &Query<'a> {
        self.q
    }
}

struct Parsed {
    num: Option<u16>,
    rep: Option<String>,
    /// Jetons tels que saisis (normalisés, abréviations non développées),
    /// dans l'ordre de la requête, sans doublons de forme canonique sauf le
    /// dernier, qui peut répéter un mot précédent ("Rue de Dallon Dallon").
    tokens: Vec<String>,
}

/// Formes d'indice de répétition acceptées dans une requête. Le champ rep de
/// la BAN contient aussi "chemin", "route", "villa"… qu'il ne faut pas
/// confondre avec le début du nom de voie.
/// Une lettre seule qui abrège un mot ("r" : rue) n'en est pas un.
fn is_rep(s: &str) -> bool {
    let b = s.as_bytes();
    matches!(s, "bis" | "ter" | "quater" | "quinquies" | "sexies" | "septies" | "octies")
        || (b.len() <= 3 && b[0].is_ascii_lowercase() && b[1..].iter().all(u8::is_ascii_digit) && expansion(s).is_none())
}

/// Vrai si le mot qui suit le numéro de tête est un article élidé
/// ("5 l'étang", "12 d'Artagnan") : sa lettre n'est pas un indice de
/// répétition.
fn elided_after_number(q: &str) -> bool {
    let rest = q.trim_start().trim_start_matches(|c: char| c.is_ascii_digit()).trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    let mut chars = rest.chars();
    matches!((chars.next(), chars.next()), (Some(letter), Some('\'' | '’' | 'ʼ' | '`' | '´')) if letter.is_alphabetic())
}

/// Extrait le numéro (et son indice de répétition) en tête de requête, si
/// `number` : un lieu-dit ou une commune n'a pas de numéro ("4 chemins").
fn parse(q: &str, number: bool) -> Parsed {
    let mut toks = raw_tokens(q);
    let (mut num, mut rep) = (None, None);
    // Au plus 4 chiffres : 5 chiffres en tête, c'est un code postal.
    if number && toks.len() >= 2 && toks[0].len() <= 4 && toks[0].bytes().all(|b| b.is_ascii_digit()) {
        num = toks[0].parse().ok();
        toks.remove(0);
        // "P3" a été découpé en "p" "3" par la normalisation : on le recolle.
        let glued = (toks.len() >= 3).then(|| format!("{}{}", toks[0], toks[1])).filter(|g| is_rep(g));
        if let Some(g) = glued {
            toks.drain(..2);
            rep = Some(g);
        } else if toks.len() >= 2 && is_rep(&toks[0]) && !elided_after_number(q) {
            rep = Some(toks.remove(0));
        }
    }
    // Le dernier jeton est gardé même s'il répète un précédent : c'est souvent
    // la commune qui porte le nom de la voie ("Route de Camelin Camelin"), ou
    // le début d'un autre mot en cours de saisie ("rue de la la"). Son
    // créneau ne compte alors que pour une seconde occurrence (voir `Slot`).
    let last = toks.pop();
    let mut seen = std::collections::HashSet::new();
    toks.retain(|t| seen.insert(canonical(t).to_string()));
    toks.extend(last);
    Parsed { num, rep, tokens: toks }
}

/// Un terme de l'index pouvant satisfaire un jeton de la requête.
#[derive(Clone)]
struct Variant {
    term: u32,
    factor: f32,
}

/// Un jeton de la requête et ses variantes.
#[derive(Clone)]
struct Slot {
    /// Poids côté requête : celui de la lecture la plus fréquente parmi le
    /// terme exact, l'abréviation développée et les complétions ; à défaut,
    /// celui de la faute de frappe la plus fréquente.
    weight: f32,
    variants: Vec<Variant>,
    /// Taille cumulée des listes d'entités des variantes.
    size: usize,
    /// Autocomplétion : plage des numéros de termes commençant par le jeton
    /// (hors terme exact). Les numéros suivent l'ordre lexicographique du FST,
    /// une plage contiguë suffit donc.
    prefix: Option<Range<u32>>,
    /// Termes exacts des autres jetons : une complétion ne les reprend que
    /// si le candidat les contient dans deux catégories ("Route de
    /// Bicqueley, Bicqueley"), un terme ne satisfaisant qu'un jeton.
    taken: Vec<u32>,
    /// Terme exact déjà demandé par un jeton précédent : il ne compte pour
    /// celui-ci que si le candidat le contient dans une seconde catégorie
    /// (nom de voie et commune). Un tel créneau est facultatif : il ne génère
    /// pas de candidats, et un candidat qui ne le satisfait pas n'est pas
    /// pénalisé (chaque terme n'est stocké qu'une fois par catégorie : le
    /// second "de" de "rue de la croix de" ne peut pas se trouver dans le nom).
    repeat: Option<u32>,
}

/// Adaptateur pour parcourir le FST avec un automate de Levenshtein.
struct Lev<'a>(&'a DFA);

impl fst::Automaton for Lev<'_> {
    type State = u32;
    fn start(&self) -> u32 {
        self.0.initial_state()
    }
    fn is_match(&self, s: &u32) -> bool {
        matches!(self.0.distance(*s), Distance::Exact(_))
    }
    fn can_match(&self, s: &u32) -> bool {
        *s != SINK_STATE
    }
    fn accept(&self, s: &u32, b: u8) -> u32 {
        self.0.transition(*s, b)
    }
}

/// Recherche à distance 2 restreinte : le terme parcouru doit aussi avoir un
/// préfixe à une faute au plus d'une moitié du mot (`half`). Sans cette
/// restriction, deux fautes possibles dès les premières lettres ouvrent des
/// milliers de branches.
struct LevHalf<'a> {
    whole: &'a DFA,
    half: &'a DFA,
}

impl LevHalf<'_> {
    /// État de l'automate de la moitié ; `None` une fois la moitié trouvée.
    fn half_state(&self, h: u32) -> Option<u32> {
        (!matches!(self.half.distance(h), Distance::Exact(_))).then_some(h)
    }
}

impl fst::Automaton for LevHalf<'_> {
    type State = (u32, Option<u32>);
    fn start(&self) -> Self::State {
        (self.whole.initial_state(), self.half_state(self.half.initial_state()))
    }
    fn is_match(&self, s: &Self::State) -> bool {
        s.1.is_none() && matches!(self.whole.distance(s.0), Distance::Exact(_))
    }
    fn can_match(&self, s: &Self::State) -> bool {
        s.0 != SINK_STATE && s.1 != Some(SINK_STATE)
    }
    fn accept(&self, s: &Self::State, b: u8) -> Self::State {
        (self.whole.transition(s.0, b), s.1.and_then(|h| self.half_state(self.half.transition(h, b))))
    }
}

/// Correspondance d'un candidat avec la requête, par catégorie de terme.
#[derive(Clone, Copy, Default)]
struct Matched {
    name: f32,
    city: f32,
    sec: f32,
    /// Poids (côté candidat) des termes trouvés dans ses noms secondaires.
    sec_weight: f32,
    /// Poids des créneaux facultatifs satisfaits, ajouté au poids de la
    /// requête pour ce candidat.
    optional: f32,
}

impl Matched {
    fn add(&mut self, field: usize, credit: f32, term_weight: f32) {
        match field {
            FIELD_NAME => self.name += credit,
            FIELD_CITY => self.city += credit,
            _ => {
                self.sec += credit;
                self.sec_weight += term_weight;
            }
        }
    }
}

#[derive(Clone)]
struct SlotHit {
    ent: u32,
    credit: f32,
    field: usize,
    weight: f32,
}

impl SlotHit {
    /// `Less` si `self` est la meilleure correspondance : crédit le plus
    /// élevé, puis le nom avant la localité.
    fn better(&self, other: &Self) -> std::cmp::Ordering {
        other.credit.total_cmp(&self.credit).then(self.field.cmp(&other.field))
    }
}

#[derive(Clone)]
struct Cand {
    ent: u32,
    m: Matched,
}

/// Liste d'entités d'un créneau : (entités triées, crédit, catégorie, poids du terme).
type Segment<'s> = (Cow<'s, [u32]>, f32, usize, f32);

/// Fusion paresseuse de listes triées : chaque entité une fois, avec son
/// meilleur crédit (la première liste l'emporte à égalité, comme dans
/// `slot_hits`).
struct Merge<'s> {
    segments: Vec<Segment<'s>>,
    pos: Vec<usize>,
}

impl<'s> Merge<'s> {
    fn new(segments: Vec<Segment<'s>>) -> Self {
        let pos = vec![0; segments.len()];
        Self { segments, pos }
    }
}

impl Iterator for Merge<'_> {
    type Item = SlotHit;

    fn next(&mut self) -> Option<SlotHit> {
        let ent = self.segments.iter().zip(&self.pos).filter_map(|(s, &p)| s.0.get(p)).min().copied()?;
        let mut best: Option<SlotHit> = None;
        for ((list, credit, field, weight), p) in self.segments.iter().zip(&mut self.pos) {
            if list.get(*p) == Some(&ent) {
                *p += 1;
                let hit = SlotHit { ent, credit: *credit, field: *field, weight: *weight };
                if best.as_ref().is_none_or(|b| hit.better(b).is_lt()) {
                    best = Some(hit);
                }
            }
        }
        best
    }
}

/// Recherche, dans les listes complètes d'un créneau, des entités qui le
/// contiennent, par blocs successifs d'entités croissantes : la position
/// dans chaque liste est gardée d'un bloc à l'autre.
struct Probe<'a> {
    lists: Vec<(&'a [u32], f32, usize, f32)>,
    pos: Vec<usize>,
}

impl<'a> Probe<'a> {
    fn new(idx: &Index<'a>, slot: &Slot) -> Self {
        let lists: Vec<_> = slot
            .variants
            .iter()
            .flat_map(|v| {
                let (credit, weight) = (slot.weight * v.factor, idx.term_weight(v.term));
                [FIELD_NAME, FIELD_CITY, FIELD_SEC].map(|field| (idx.postings(field, v.term), credit, field, weight))
            })
            .filter(|l| !l.0.is_empty())
            .collect();
        let pos = vec![0; lists.len()];
        Self { lists, pos }
    }

    /// Meilleur crédit du créneau pour chacune des entités `ents` (triées,
    /// au-delà de celles des blocs précédents), par recherche exponentielle.
    fn best(&mut self, ents: &[u32]) -> Vec<Option<SlotHit>> {
        let mut best: Vec<Option<SlotHit>> = vec![None; ents.len()];
        for (&(list, credit, field, weight), pos) in self.lists.iter().zip(&mut self.pos) {
            for (b, &ent) in best.iter_mut().zip(ents) {
                *pos = gallop(list, *pos, ent);
                if *pos == list.len() {
                    break;
                }
                let hit = SlotHit { ent, credit, field, weight };
                if list[*pos] == ent && b.as_ref().is_none_or(|x| hit.better(x).is_lt()) {
                    *b = Some(hit);
                }
            }
        }
        best
    }
}

/// Le candidat, crédité en plus de la correspondance `h`.
fn with_hit(mut c: Cand, h: &SlotHit) -> Cand {
    c.m.add(h.field, h.credit, h.weight);
    c
}

/// Fusionne les candidats triés `cands` avec l'intersection triée `both`,
/// dont la correspondance l'emporte (elle a au moins autant de mots).
fn merge_both(cands: Vec<Cand>, both: Vec<Cand>) -> Vec<Cand> {
    let mut out = Vec::with_capacity(cands.len() + both.len());
    let (mut a, mut b) = (cands.into_iter().peekable(), both.into_iter().peekable());
    while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
        match x.ent.cmp(&y.ent) {
            std::cmp::Ordering::Less => out.push(a.next().expect("vu par peek")),
            std::cmp::Ordering::Greater => out.push(b.next().expect("vu par peek")),
            std::cmp::Ordering::Equal => {
                a.next();
                out.push(b.next().expect("vu par peek"));
            }
        }
    }
    out.extend(a);
    out.extend(b);
    out
}

/// Premier indice ≥ `from` de `s` (trié) dont la valeur est ≥ x, par
/// recherche exponentielle puis dichotomique.
fn gallop(s: &[u32], from: usize, x: u32) -> usize {
    let (mut lo, mut step) = (from, 1);
    let mut hi = from;
    while hi < s.len() && s[hi] < x {
        lo = hi + 1;
        hi = from + step;
        step *= 2;
    }
    let hi = hi.min(s.len());
    lo + s[lo..hi].partition_point(|&v| v < x)
}

/// Poids de la requête : celui des créneaux obligatoires (cf. `Slot::repeat`).
fn query_weight(slots: &[Slot]) -> f32 {
    slots.iter().filter(|s| s.repeat.is_none()).map(|s| s.weight).sum()
}

/// Proximité dans [0, 1], décroissant avec le logarithme de la distance :
/// 1 km → 0,90 ; 10 km → 0,65 ; 100 km → 0,33 ; 1000 km → 0.
fn proximity(dist_m: f64) -> f32 {
    let km = dist_m / 1000.0;
    (1.0 - (1.0 + km).ln() / (1.0 + GEO_HORIZON_KM).ln()).max(0.0) as f32
}

struct Ranked {
    score: f32,
    text: f32,
    ent: u32,
    addr: Option<usize>,
    dist: Option<f64>,
}

impl Geocoder<'_> {
    /// Géocode le texte de la requête : au plus `limit` résultats, par score
    /// décroissant, chaque commune une seule fois. Rien si la requête est
    /// vide, ou si un filtre ne peut rien accepter.
    pub fn search(&self, q: &Query) -> Vec<Hit> {
        let q = &Req { q, f: self.filter(q.kind, q.postcode, q.citycode, q.history) };
        let p = parse(q.text, !matches!(q.kind, Some(Kind::Locality | Kind::Municipality)));
        // Un numéro est demandé : sans numéro dans la requête, rien ne convient.
        let no_number = q.kind == Some(Kind::Housenumber) && p.num.is_none();
        if p.tokens.is_empty() || q.limit == 0 || no_number || q.f.rejects_all {
            return Vec::new();
        }
        let last = p.tokens.len() - 1;
        let typed = |i: usize| q.autocomplete && i == last;
        let exact: Vec<Option<u32>> = p.tokens.iter().enumerate().map(|(i, t)| self.exact_term(t, typed(i))).collect();
        let repeat = |i: usize| exact[i].filter(|t| exact[..i].contains(&Some(*t)));
        let mut taken: Vec<u32> = exact.iter().flatten().copied().collect();
        taken.sort_unstable();
        let slots: Vec<Slot> = p.tokens.iter().enumerate().map(|(i, t)| self.slot(t, false, typed(i), &taken, repeat(i))).collect();
        let mut ranked = self.run(q, &p, slots.clone(), false);
        if ranked.first().is_none_or(|r| r.text < FUZZY_RETRY_BELOW) {
            // Seuls les créneaux des mots soupçonnés changent à la relance ; les
            // autres, fautes de mots introuvables comprises, sont repris tels quels.
            // Sans mot soupçonné, la relance ne changerait rien.
            // Un jeton répété garde son créneau : ses fautes de frappe seraient
            // aussi celles du premier, et compteraient deux fois.
            let suspected: Vec<bool> = p.tokens.iter().enumerate().map(|(i, t)| repeat(i).is_none() && self.suspected(t, typed(i))).collect();
            if suspected.contains(&true) {
                let slots = slots
                    .into_iter()
                    .zip(&suspected)
                    .enumerate()
                    .map(|(i, (s, &sus))| if sus { self.slot(&p.tokens[i], true, typed(i), &taken, None) } else { s })
                    .collect();
                let retry = self.run(q, &p, slots, true);
                if retry.first().map(|r| r.score) > ranked.first().map(|r| r.score) {
                    ranked = retry;
                }
            }
        }
        ranked
            .into_iter()
            .map(|r| {
                let e = r.ent as usize;
                let mut hit = match r.addr {
                    Some(a) => self.address_hit(e, a, r.score),
                    None => self.entity_hit(e, r.score, &q.f),
                };
                hit.distance = r.dist;
                hit
            })
            .collect()
    }

    /// Terme de l'index correspondant exactement à un jeton : sa forme
    /// canonique, ou le jeton tel que saisi s'il est en cours de saisie.
    fn exact_term(&self, raw: &str, typed: bool) -> Option<u32> {
        self.idx.terms.get(if typed { raw } else { canonical(raw) }).map(|t| t as u32)
    }

    /// Un mot existant est soupçonné d'être une faute de frappe, à la relance,
    /// sauf s'il est très fréquent ("rue", "croix" : une faute qui forme un
    /// autre mot courant est rare) ou en cours de saisie avec des complétions.
    fn suspect(&self, exact: Option<u32>, prefix: &Option<Range<u32>>) -> bool {
        exact.is_none_or(|t| self.idx.df(t) <= SUSPECT_DF_MAX) && prefix.is_none()
    }

    /// Jeton existant soupçonné : son créneau gagne des fautes de frappe à la
    /// relance (même condition que dans `slot`).
    fn suspected(&self, raw: &str, typed: bool) -> bool {
        let exact = self.exact_term(raw, typed);
        let prefix = typed.then(|| self.prefix_range(raw, exact)).filter(|r| !r.is_empty());
        self.current(exact).is_some() && fuzzable(if typed { raw } else { canonical(raw) }) && self.suspect(exact, &prefix)
    }

    /// Le terme, s'il figure dans les adresses actuelles. Un mot que seul
    /// l'historique contient ("vetivers", d'une rue devenue "des Vetyvers")
    /// est essayé en faute de frappe d'emblée, comme un mot inconnu : la
    /// voie disparue qui le porte ne doit pas cacher la voie actuelle.
    fn current(&self, exact: Option<u32>) -> Option<u32> {
        exact.filter(|&t| self.idx.df(t) > 0)
    }

    /// Créneau d'un jeton tel que saisi. `typed` : en cours de saisie
    /// (autocomplétion). `taken` (trié) : termes exacts de tous les jetons.
    /// `repeat` : terme exact du jeton, déjà demandé par un jeton précédent.
    fn slot(&self, raw: &str, fuzzy: bool, typed: bool, taken: &[u32], repeat: Option<u32>) -> Slot {
        let idx = &self.idx;
        // Un mot en cours de saisie est un préfixe avant d'être une abréviation :
        // "mar" se complète en "marseille" aussi bien qu'en "marechal".
        let tok = if typed { raw } else { canonical(raw) };
        let exact = self.exact_term(raw, typed);
        let mut variants: Vec<Variant> = exact.map(|term| Variant { term, factor: 1.0 }).into_iter().collect();
        let prefix = typed.then(|| self.prefix_range(raw, exact)).filter(|r| !r.is_empty());
        if let Some(full) = expansion(raw).and_then(|f| idx.terms.get(f)).map(|t| t as u32)
            && Some(full) != exact
            && !prefix.as_ref().is_some_and(|r| r.contains(&full))
        {
            // Abréviation ambiguë ("pres"), ou en cours de saisie sans être un
            // préfixe de sa forme développée ("bd").
            variants.push(Variant { term: full, factor: ABBREVIATION_FACTOR });
        }
        // Un préfixe en cours de saisie n'est pas une faute de frappe.
        if repeat.is_none() && fuzzable(tok) && ((fuzzy && self.suspect(exact, &prefix)) || (self.current(exact).is_none() && prefix.is_none())) {
            let mut found = if tok.len() >= 8 { self.typos2(tok) } else { self.typos1(tok) };
            // Les plus proches d'abord, puis les plus fréquents.
            found.sort_unstable_by_key(|&(d, t)| (d, std::cmp::Reverse(idx.df(t))));
            variants.extend(found.into_iter().take(MAX_VARIANTS).map(|(d, term)| Variant { term, factor: FUZZY_FACTOR[d as usize] }));
        }
        // Un terme peut venir de plusieurs sources : on garde le meilleur crédit.
        variants.sort_unstable_by(|a, b| a.term.cmp(&b.term).then(b.factor.total_cmp(&a.factor)));
        variants.dedup_by_key(|v| v.term);
        // Le terme exact d'un autre jeton ne compte pas pour celui-ci.
        variants.retain(|v| Some(v.term) == exact || taken.binary_search(&v.term).is_err());
        let taken: Vec<u32> = if prefix.is_some() { taken.iter().copied().filter(|&t| Some(t) != exact).collect() } else { Vec::new() };
        // Poids de l'interprétation la plus fréquente : il ne dépend pas de la
        // complétion ou de la variante que contient chaque candidat.
        // Les fautes de frappe n'interviennent que faute d'autre interprétation.
        // Un terme répété n'est pas une lecture de ce jeton s'il en a d'autres
        // (complétions de "la" dans "rue de la la").
        // Ni un terme que seul l'historique contient (fréquence nulle) : il
        // pèserait autant qu'un mot inconnu.
        let readings = variants.iter().filter(|v| v.factor >= ABBREVIATION_FACTOR && Some(v.term) != repeat).map(|v| idx.df(v.term)).filter(|&df| df > 0);
        let max_df = readings.chain(prefix.clone().map(|r| self.max_df_except(r, &taken)).filter(|&df| df > 0)).max();
        let max_df = max_df.or_else(|| variants.iter().map(|v| idx.df(v.term)).filter(|&df| df > 0).max());
        let weight = max_df.map_or(UNKNOWN_WEIGHT, |df| idf(idx.n_current() as f32, df));
        let size = variants.iter().map(|v| idx.df(v.term)).sum();
        Slot { weight, variants, size, prefix, taken, repeat }
    }

    /// Plus grande fréquence des termes d'une plage : blocs entiers par leur
    /// maximum précalculé, termes un à un aux bords.
    fn max_df(&self, r: Range<u32>) -> usize {
        let (mut t, end) = (r.start as usize, r.end as usize);
        let mut best = 0;
        while t < end {
            if t.is_multiple_of(DF_BLOCK) && t + DF_BLOCK <= end {
                best = best.max(self.block_max_df[t / DF_BLOCK] as usize);
                t += DF_BLOCK;
            } else {
                best = best.max(self.idx.df(t as u32));
                t += 1;
            }
        }
        best
    }

    /// Comme `max_df`, hors les termes `except` (triés) : les termes exacts des
    /// autres jetons ne sont pas des lectures de celui-ci.
    fn max_df_except(&self, r: Range<u32>, except: &[u32]) -> usize {
        let mut start = r.start;
        let mut best = 0;
        for &t in except.iter().filter(|t| r.contains(t)) {
            best = best.max(self.max_df(start..t));
            start = t + 1;
        }
        best.max(self.max_df(start..r.end))
    }

    /// Plage des termes commençant par `tok`, hors `tok` lui-même (`exact`).
    fn prefix_range(&self, tok: &str, exact: Option<u32>) -> Range<u32> {
        let terms = &self.idx.terms;
        let first_ge = |key: &[u8]| terms.range().ge(key).into_stream().next().map_or(terms.len() as u32, |(_, t)| t as u32);
        // Les jetons sont en ASCII [a-z0-9] : incrémenter le dernier octet
        // donne la plus petite clé qui suit toutes celles du préfixe.
        let mut next = tok.as_bytes().to_vec();
        if let Some(b) = next.last_mut() {
            *b += 1;
        }
        let start = first_ge(tok.as_bytes()) + u32::from(exact.is_some());
        start..first_ge(&next)
    }

    /// Si seule l'autocomplétion peut générer des candidats, on la remplace
    /// par ses complétions les plus fréquentes.
    fn expand_prefix(&self, slot: &mut Slot) {
        let Some(range) = slot.prefix.take() else { return };
        let mut found: Vec<u32> = range.filter(|t| slot.taken.binary_search(t).is_err()).collect();
        found.sort_unstable_by_key(|&t| std::cmp::Reverse(self.idx.df(t)));
        found.truncate(MAX_VARIANTS);
        slot.variants.extend(found.iter().map(|&term| Variant { term, factor: self.completion_factor(slot.weight, term) }));
        slot.size = slot.variants.iter().map(|v| self.idx.df(v.term)).sum();
    }

    /// Crédit relatif d'une complétion : moindre pour les termes plus rares
    /// que la complétion la plus fréquente ("pari" : paris avant parisis),
    /// sans écraser celles d'un préfixe court, toutes plus rares que la
    /// première.
    fn completion_factor(&self, slot_weight: f32, term: u32) -> f32 {
        PREFIX_FACTOR * (slot_weight / self.idx.term_weight(term)).min(1.0).powf(COMPLETION_RARITY)
    }

    /// Termes à une faute de frappe d'un mot, par numéro : (distance, terme).
    fn typos1(&self, tok: &str) -> Vec<(u8, u32)> {
        let dfa = self.lev[0].build_dfa(tok);
        let mut found = Vec::new();
        let mut stream = self.idx.terms.search(Lev(&dfa)).into_stream();
        while let Some((key, t)) = stream.next() {
            if let Distance::Exact(d @ 1..) = dfa.eval(key) {
                found.push((d, t as u32));
            }
        }
        found
    }

    /// Termes à une ou deux fautes de frappe d'un mot, par numéro.
    ///
    /// Coupé en deux moitiés, le mot garde au plus une faute dans l'une
    /// d'elles (une inversion à cheval en compte une de chaque côté, mais
    /// laisse alors au plus une autre faute). On parcourt donc le
    /// dictionnaire à l'endroit, la première moitié à une faute au plus,
    /// puis le dictionnaire des termes à l'envers, la seconde moitié (à
    /// l'envers) à une faute au plus. La distance de Damerau restreinte est
    /// la même pour deux mots et pour leurs inverses.
    fn typos2(&self, tok: &str) -> Vec<(u8, u32)> {
        let (lev1, lev2) = (&self.lev[0], &self.lev[1]);
        let (first, second) = tok.split_at(tok.len() / 2);
        let reversed: String = tok.chars().rev().collect();
        let second_rev: String = second.chars().rev().collect();
        let whole = lev2.build_dfa(tok);
        let distance = |key: &[u8]| match whole.eval(key) {
            Distance::Exact(d @ 1..) => Some(d),
            _ => None,
        };
        let mut found: Vec<(u8, u32)> = Vec::new();
        let forward = LevHalf { whole: &whole, half: &lev1.build_dfa(first) };
        let mut stream = self.idx.terms.search(forward).into_stream();
        while let Some((key, t)) = stream.next() {
            found.extend(distance(key).map(|d| (d, t as u32)));
        }
        let whole_rev = lev2.build_dfa(&reversed);
        let backward = LevHalf { whole: &whole_rev, half: &lev1.build_dfa(&second_rev) };
        let mut stream = self.idx.terms_rev.search(backward).into_stream();
        let mut key = Vec::new();
        while let Some((rev, t)) = stream.next() {
            key.clear();
            key.extend(rev.iter().rev());
            found.extend(distance(&key).map(|d| (d, t as u32)));
        }
        // Dans l'ordre du dictionnaire, comme un parcours unique.
        found.sort_unstable_by_key(|&(_, t)| t);
        found.dedup_by_key(|&mut (_, t)| t);
        found
    }

    /// Une passe de recherche sur les créneaux des jetons. `fuzzy` : relance
    /// avec fautes de frappe.
    fn run(&self, q: &Req, p: &Parsed, mut slots: Vec<Slot>, fuzzy: bool) -> Vec<Ranked> {
        if slots.iter().all(|s| s.variants.is_empty()) {
            slots.iter_mut().for_each(|s| self.expand_prefix(s));
        }
        let mut order: Vec<usize> = (0..slots.len()).filter(|&i| !slots[i].variants.is_empty() && slots[i].repeat.is_none()).collect();
        if order.is_empty() {
            return Vec::new();
        }
        // Le jeton en cours de saisie ne génère des candidats qu'en dernier
        // recours : ses complétions ne sont vérifiées que hors génération.
        order.sort_by_key(|&i| (slots[i].prefix.is_some(), slots[i].size));
        // Seul le jeton en cours de saisie génère : ses complétions les plus
        // fréquentes deviennent des variantes ("bord" → "bordeaux").
        if slots[order[0]].prefix.is_some() {
            self.expand_prefix(&mut slots[order[0]]);
        }

        // Créneaux générateurs : les plus sélectifs.
        let mut n_gen = 1;
        let mut used = slots[order[0]].size;
        while n_gen < order.len() && slots[order[n_gen]].prefix.is_none() {
            let size = slots[order[n_gen]].size;
            // Filet de sécurité pour un mot rare faux, inutile à la relance : la
            // première passe l'a déjà tendu, et le meilleur des deux est gardé.
            let net = n_gen == 1 && size <= SECOND_GENERATOR_MAX && !fuzzy;
            if used + size > GENERATION_BUDGET && !net {
                break;
            }
            used += size;
            n_gen += 1;
        }
        let mut generators: Vec<usize> = order[..n_gen].to_vec();
        let cap = if slots.iter().any(|s| s.prefix.is_some()) { TYPING_LIST_CAP } else { GENERATION_LIST_CAP };
        // Intersection des deux mots les plus sélectifs quand le premier est
        // trop fréquent pour une liste non tronquée, ou que leur réunion (le
        // filet de sécurité) donnerait trop de candidats à scorer. Les tailles
        // ignorent les filtres : avec un code postal ou INSEE, la réunion
        // filtrée est petite. Un filtre de type garde l'essentiel des voies ;
        // pour les communes et lieux-dits, l'intersection filtrée est souvent
        // sous RERANK et on revient à la réunion.
        let local = q.postcode.is_some() || q.citycode.is_some();
        let wide_union = !local && n_gen == 2 && slots[order[0]].size + slots[order[1]].size > cap;
        let conjunctive = ((slots[order[0]].size > cap && slots[order[0]].size <= CONJUNCTIVE_MAX) || wide_union)
            .then(|| order.get(1).copied())
            .flatten()
            .filter(|&b| slots[b].prefix.is_none())
            .map(|b| (b, self.intersect(q, &slots[order[0]], &slots[b], cap)));
        let (cands, truncated) = match conjunctive {
            Some((b, both)) if both.len() >= RERANK => {
                generators = vec![order[0], b];
                let both = both.into_iter().take(cap).map(|(c, hb)| with_hit(c, &hb)).collect();
                // Les entités qui n'ont que l'un des deux mots sont écartées :
                // comme une troncature, ce qui autorise l'ajout des voisins.
                (both, true)
            }
            rejected => {
                if let Some((b, both)) = &rejected
                    && let Some(ranked) = self.intersection_suffices(q, p, &slots, &generators, *b, both)
                {
                    return ranked;
                }
                let (mut cands, truncated) = self.generate(q, &slots, &generators, cap);
                // Intersection trop petite, mais exacte : ses entités, que les
                // listes coupées ont pu manquer, restent candidates. Le crédit de
                // `b` n'est compté que s'il est générateur ; sinon la complétion
                // l'ajoute.
                if let Some((b, both)) = rejected {
                    let b_gen = generators.contains(&b);
                    let both = both.into_iter().map(|(c, hb)| if b_gen { with_hit(c, &hb) } else { c }).collect();
                    cands = merge_both(cands, both);
                }
                (cands, truncated)
            }
        };
        self.finish(q, p, &slots, &generators, cands, truncated)
    }

    /// Fin de la recherche : complétion des candidats par les créneaux non
    /// générateurs, score, voisins du point, re-classement avec le numéro.
    fn finish(&self, q: &Req, p: &Parsed, slots: &[Slot], generators: &[usize], cands: Vec<Cand>, truncated: bool) -> Vec<Ranked> {
        let idx = &self.idx;
        let q_weight = query_weight(slots);

        // Les autres créneaux complètent le score des candidats.
        let others: Vec<&Slot> = slots.iter().enumerate().filter(|(si, _)| !generators.contains(si)).map(|(_, s)| s).collect();
        let typed = self.typed_exact(q, slots, generators, &cands);
        let mut cands = cands;
        self.complete(&mut cands, &others);
        let cands = merge_both(cands, typed);

        // Pré-classement avec une distance approchée, sans trigonométrie.
        let point = q.point.filter(|&(lon, lat)| is_valid_point(lon, lat));
        let metric = point.map(|(lon, lat)| LocalMetric::new(to_micro(lon), to_micro(lat)));
        let score = |cands: &[Cand]| -> Vec<Ranked> {
            (0..cands.len())
                .map(|i| {
                    if let Some(next) = cands.get(i + PREFETCH_AHEAD) {
                        idx.prefetch_scoring(next.ent as usize, metric.is_some());
                    }
                    let c = &cands[i];
                    let e = c.ent as usize;
                    let text = self.text_score(e, &c.m, q_weight);
                    let dist = metric.map(|m| m.approx_m(idx.ent_lon[e], idx.ent_lat[e]));
                    Ranked { score: self.combine(e, text, dist), text, ent: c.ent, addr: None, dist }
                })
                .collect()
        };
        let mut ranked = score(&cands);
        if truncated && let Some((lon, lat)) = point {
            let all: Vec<&Slot> = slots.iter().collect();
            let seen: Vec<u32> = cands.iter().map(|c| c.ent).collect();
            ranked.extend(score(&self.nearby(q, &seen, lon, lat, &all)));
        }
        // Assez pour la limite demandée, si elle dépasse RERANK.
        let kept = RERANK.max(q.limit);
        if ranked.len() > kept {
            ranked.select_nth_unstable_by(kept, |a, b| b.score.total_cmp(&a.score).then(a.ent.cmp(&b.ent)));
            ranked.truncate(kept);
        }

        // Re-classement avec le numéro et la distance exacte.
        let rep = p.rep.as_deref();
        for r in &mut ranked {
            let e = r.ent as usize;
            if let Some((lon, lat)) = point {
                r.dist = Some(haversine_m(lon, lat, from_micro(idx.ent_lon[e]), from_micro(idx.ent_lat[e])));
            }
            if idx.historical(e).is_some() || self.by_former_name(e, slots) {
                r.text *= HISTORICAL;
            }
            let Some(num) = p.num else {
                r.score = self.combine(e, r.text, r.dist);
                continue;
            };
            if idx.ent_kind[e] == KIND_MUNICIPALITY {
                r.text *= NUMBER_ON_MUNICIPALITY;
            } else if q.kind != Some(Kind::Street) {
                match self.find_number(e, num, rep) {
                    Some((a, exact)) => {
                        r.addr = Some(a);
                        if !exact {
                            r.text *= NUMBER_INEXACT;
                        }
                        if let Some((lon, lat)) = point {
                            let b = idx.block(e);
                            let i = a - b.base;
                            r.dist = Some(haversine_m(lon, lat, from_micro(b.lon(i)), from_micro(b.lat(i))));
                        }
                    }
                    None => {
                        r.text *= NUMBER_MISSING;
                        if idx.historical(e).is_some() && idx.ent_kind[e] == KIND_LOCALITY {
                            r.text *= NUMBER_ON_GONE_LOCALITY;
                        }
                    }
                }
            }
            r.score = self.combine(e, r.text, r.dist);
        }
        if q.kind == Some(Kind::Housenumber) {
            ranked.retain(|r| r.addr.is_some());
        }
        // Voie de l'historique qui existe toujours, sous ce nom ou sous un
        // autre : seuls ses numéros disparus sont des résultats, pas la voie.
        ranked.retain(|r| r.addr.is_some() || idx.historical(r.ent as usize).is_none_or(|flags| flags & HIST_SHADOW == 0));
        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.dist.unwrap_or(0.0).total_cmp(&b.dist.unwrap_or(0.0)))
                .then(b.addr.is_some().cmp(&a.addr.is_some()))
                .then(a.ent.cmp(&b.ent))
        });
        // Une commune une seule fois, sous son code postal le mieux classé :
        // addok n'a qu'une entité par commune.
        let mut communes: Vec<u32> = Vec::new();
        ranked.retain(|r| {
            let e = r.ent as usize;
            idx.ent_kind[e] != KIND_MUNICIPALITY || {
                let c = idx.ent_commune[e];
                !communes.contains(&c) && {
                    communes.push(c);
                    true
                }
            }
        });
        ranked.truncate(q.limit);
        ranked
    }

    /// Élagage du repli sur la réunion quand l'intersection (exacte, mais sous
    /// RERANK entités) est rejetée. Une entité de la réunion absente de
    /// l'intersection n'a pas l'un des deux mots (pas forcément `b` : les
    /// voisins du point viennent de n'importe quel créneau) : son score
    /// textuel est au plus (poids total − poids du plus léger des deux) /
    /// poids total, et son score final au plus cette valeur avec importance
    /// et proximité maximales (1). Si les `limit` meilleurs résultats de
    /// l'intersection seule dépassent cette borne, la réunion n'y changerait
    /// rien.
    fn intersection_suffices(&self, q: &Req, p: &Parsed, slots: &[Slot], generators: &[usize], b: usize, both: &[(Cand, SlotHit)]) -> Option<Vec<Ranked>> {
        let b_gen = generators.contains(&b);
        let missing = slots[generators[0]].weight.min(slots[b].weight);
        // Avec les créneaux facultatifs (mot répété), qu'un candidat peut
        // avoir aussi : la borne n'en est que plus haute, donc plus sûre.
        let total: f32 = slots.iter().map(|s| s.weight).sum();
        let text = (total - missing) / total;
        let bound = if q.point.is_some() {
            text * (1.0 - IMPORTANCE_WEIGHT - GEO_WEIGHT) + IMPORTANCE_WEIGHT + GEO_WEIGHT
        } else {
            text * (1.0 - IMPORTANCE_WEIGHT) + IMPORTANCE_WEIGHT
        };
        let cands = both.iter().map(|(c, hb)| if b_gen { with_hit(c.clone(), hb) } else { c.clone() }).collect();
        // Sans voisins : ceux qui n'ont pas les deux mots restent sous la borne.
        let ranked = self.finish(q, p, slots, generators, cands, false);
        (ranked.len() >= q.limit && ranked[q.limit - 1].score > bound).then_some(ranked)
    }

    /// Candidats des créneaux générateurs, triés par entité, avec leur
    /// correspondance (meilleure variante par créneau).
    /// Indique aussi si une liste a été tronquée. Les filtres de la requête
    /// sont appliqués avant la troncature.
    fn generate(&self, q: &Req, slots: &[Slot], generators: &[usize], cap: usize) -> (Vec<Cand>, bool) {
        let mut cands: Vec<Cand> = Vec::new();
        let mut cuts: Vec<(usize, u32)> = Vec::new();
        for &si in generators {
            let (hits, cut) = self.slot_hits(q, &slots[si], cap);
            if let Some(cut) = cut {
                cuts.push((si, cut));
            }
            let mut merged = Vec::with_capacity(cands.len() + hits.len());
            let (mut a, mut b) = (cands.into_iter().peekable(), hits.into_iter().peekable());
            loop {
                let take_hit = match (a.peek(), b.peek()) {
                    (None, None) => break,
                    (Some(c), Some(h)) if c.ent == h.ent => {
                        let mut c = a.next().expect("vu par peek");
                        let h = b.next().expect("vu par peek");
                        c.m.add(h.field, h.credit, h.weight);
                        merged.push(c);
                        continue;
                    }
                    (Some(c), Some(h)) => h.ent < c.ent,
                    (None, Some(_)) => true,
                    (Some(_), None) => false,
                };
                if take_hit {
                    let h = b.next().expect("vu par peek");
                    let mut m = Matched::default();
                    m.add(h.field, h.credit, h.weight);
                    merged.push(Cand { ent: h.ent, m });
                } else {
                    merged.push(a.next().expect("vu par peek"));
                }
            }
            cands = merged;
        }
        // Les candidats venus d'un autre créneau et situés au-delà de la
        // coupure d'une liste peuvent aussi contenir son mot : sans ce crédit,
        // la bonne voie, trouvée par son mot rare, perdrait l'autre (« 12 Rue
        // Paul Gauguin » : « paul » coupé). Aucun ne le tient déjà de ce
        // créneau, dont les entrées lues sont toutes avant la coupure.
        for &(si, cut) in &cuts {
            let start = cands.partition_point(|c| c.ent < cut);
            let ents: Vec<u32> = cands[start..].iter().map(|c| c.ent).collect();
            for (c, h) in cands[start..].iter_mut().zip(Probe::new(&self.idx, &slots[si]).best(&ents)) {
                if let Some(h) = h {
                    c.m.add(h.field, h.credit, h.weight);
                }
            }
        }
        (cands, !cuts.is_empty())
    }

    /// Candidats ayant à la fois les créneaux `a` et `b` (tous deux fréquents) :
    /// les entités de `a` (liste non tronquée), dont on cherche chacune dans les
    /// listes de `b` par recherche exponentielle. Chacune avec le crédit de
    /// `a` seul, et celui de `b` à part. On s'arrête après environ `limit`
    /// entités communes : ce sont les plus importantes.
    fn intersect(&self, q: &Req, a: &Slot, b: &Slot, limit: usize) -> Vec<(Cand, SlotHit)> {
        const BLOCK: usize = 1024;
        // Les entités de `a` sont fusionnées au fil de l'eau, bloc par bloc,
        // pour ne pas fusionner la fin de ses listes quand on s'arrête avant.
        // Avec de nombreuses listes (fautes de frappe), la fusion complète
        // triée de `slot_hits` reste plus simple.
        let segments = self.segments(q, a);
        let mut source: Box<dyn Iterator<Item = SlotHit>> = if segments.len() > MAX_MERGED_SEGMENTS {
            Box::new(self.merge_segments(segments, usize::MAX).0.into_iter())
        } else {
            Box::new(Merge::new(segments))
        };
        let mut probe = Probe::new(&self.idx, b);
        let mut out = Vec::new();
        let mut block: Vec<SlotHit> = Vec::with_capacity(BLOCK);
        let mut ents: Vec<u32> = Vec::with_capacity(BLOCK);
        loop {
            block.clear();
            block.extend(source.by_ref().take(BLOCK));
            ents.clear();
            ents.extend(block.iter().map(|h| h.ent));
            for (h, hb) in block.iter().zip(probe.best(&ents)) {
                if let Some(hb) = hb {
                    let mut m = Matched::default();
                    m.add(h.field, h.credit, h.weight);
                    out.push((Cand { ent: h.ent, m }, hb));
                }
            }
            if block.len() < BLOCK || out.len() >= limit {
                return out;
            }
        }
    }

    /// Listes d'un créneau (variante × catégorie), non vides, restreintes aux
    /// entités acceptées par les filtres, avec le crédit de chacune.
    fn segments<'s>(&'s self, q: &Req, slot: &Slot) -> Vec<Segment<'s>> {
        let idx = &self.idx;
        let filtered = q.kind.is_some() || q.postcode.is_some() || q.citycode.is_some() || q.f.history.is_some();
        let mut segments: Vec<Segment<'s>> = Vec::new();
        for v in &slot.variants {
            let (credit, weight) = (slot.weight * v.factor, idx.term_weight(v.term));
            for field in [FIELD_NAME, FIELD_CITY, FIELD_SEC] {
                let list = idx.postings(field, v.term);
                let list: Cow<[u32]> =
                    if filtered { list.iter().copied().filter(|&e| self.accepts(&q.f, e as usize)).collect::<Vec<_>>().into() } else { list.into() };
                if !list.is_empty() {
                    segments.push((list, credit, field, weight));
                }
            }
        }
        segments
    }

    /// Entités d'un créneau acceptées par les filtres, triées, avec le
    /// meilleur crédit de chacune. Au-delà de `cap` entrées,
    /// seules les entités de plus petit numéro sont gardées : les entités étant
    /// numérotées par importance décroissante, ce sont les plus importantes ;
    /// la coupure (premier numéro écarté) est alors renvoyée.
    fn slot_hits(&self, q: &Req, slot: &Slot, cap: usize) -> (Vec<SlotHit>, Option<u32>) {
        self.merge_segments(self.segments(q, slot), cap)
    }

    /// Fusion de listes déjà construites par `segments`, coupée comme dans
    /// `slot_hits`.
    fn merge_segments(&self, mut segments: Vec<Segment<'_>>, cap: usize) -> (Vec<SlotHit>, Option<u32>) {
        let idx = &self.idx;
        // Coupure commune à toutes les listes : le plus grand numéro d'entité
        // tel qu'au plus `cap` entrées le précèdent.
        let count_below = |cut: u32| segments.iter().map(|s| s.0.partition_point(|&e| e < cut)).sum::<usize>();
        let total: usize = segments.iter().map(|s| s.0.len()).sum();
        let mut cut = None;
        if total > cap {
            let (mut lo, mut hi) = (0u32, idx.n_entities() as u32);
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                if count_below(mid) <= cap { lo = mid } else { hi = mid - 1 }
            }
            cut = Some(lo);
            for seg in &mut segments {
                let keep = seg.0.partition_point(|&e| e < lo);
                match &mut seg.0 {
                    Cow::Borrowed(list) => *list = &list[..keep],
                    Cow::Owned(list) => list.truncate(keep),
                }
            }
        }
        fn to_hits<'a>((list, credit, field, weight): &'a (Cow<'_, [u32]>, f32, usize, f32)) -> impl Iterator<Item = SlotHit> + 'a {
            let (credit, field, weight) = (*credit, *field, *weight);
            list.iter().map(move |&ent| SlotHit { ent, credit, field, weight })
        }
        if segments.len() > MAX_MERGED_SEGMENTS {
            // Nombreuses variantes (fautes de frappe) : un tri global est plus simple.
            let mut hits: Vec<SlotHit> = segments.iter().flat_map(to_hits).collect();
            hits.sort_unstable_by(|a, b| a.ent.cmp(&b.ent).then(a.better(b)));
            hits.dedup_by_key(|h| h.ent);
            return (hits, cut);
        }
        // Sinon, fusions successives de listes déjà triées.
        let hits = segments.iter().fold(Vec::<SlotHit>::new(), |acc, seg| {
            let mut out = Vec::with_capacity(acc.len() + seg.0.len());
            let (mut a, mut b) = (acc.into_iter().peekable(), to_hits(seg).peekable());
            while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
                match x.ent.cmp(&y.ent) {
                    std::cmp::Ordering::Less => out.push(a.next().expect("vu par peek")),
                    std::cmp::Ordering::Greater => out.push(b.next().expect("vu par peek")),
                    std::cmp::Ordering::Equal => {
                        let (x, y) = (a.next().expect("vu par peek"), b.next().expect("vu par peek"));
                        out.push(if y.better(&x).is_lt() { y } else { x });
                    }
                }
            }
            out.extend(a);
            out.extend(b);
            out
        });
        (hits, cut)
    }

    /// Voies (et leurs communes) des points d'adresse les plus proches du
    /// point de référence, et lieux-dits les plus proches, hors entités déjà
    /// vues (`seen`, trié), complétés avec tous les créneaux et retenus s'ils
    /// correspondent à la requête.
    fn nearby(&self, q: &Req, seen: &[u32], lon: f64, lat: f64, slots: &[&Slot]) -> Vec<Cand> {
        let idx = &self.idx;
        let metric = LocalMetric::new(to_micro(lon), to_micro(lat));
        let mut near: Vec<u32> = Vec::with_capacity(NEARBY_ADDRESSES);
        idx.nearest_addresses(&metric, |_, street, _, _| {
            near.push(street as u32);
            near.len() < NEARBY_ADDRESSES
        });
        near.sort_unstable();
        near.dedup();
        if q.kind.is_none_or(|k| k == Kind::Municipality) {
            let munis: Vec<u32> =
                near.iter().filter_map(|&s| idx.municipality(idx.ent_commune[s as usize], idx.ent_postcode[s as usize])).map(|m| m as u32).collect();
            near.extend(munis);
        }
        if q.kind.is_none_or(|k| k == Kind::Locality) {
            let mut n = 0;
            crate::kdtree::nearest(idx.loc_kd, idx.ent_lon, idx.ent_lat, &metric, |e, _| {
                near.push(e);
                n += 1;
                n < NEARBY_LOCALITIES
            });
        }
        near.sort_unstable();
        near.dedup();
        near.retain(|e| seen.binary_search(e).is_err() && self.accepts(&q.f, *e as usize));
        let mut extra: Vec<Cand> = near.into_iter().map(|ent| Cand { ent, m: Matched::default() }).collect();
        self.complete(&mut extra, slots);
        extra.retain(|c| c.m.name + c.m.city + c.m.sec > 0.0);
        extra
    }

    /// Entités du mot en cours de saisie, hors candidats (`cands`, triés),
    /// quand ce mot est déjà un terme complet et sélectif mais ne génère pas :
    /// sans elles, « rue de dallon » ne trouverait que les voies les plus
    /// importantes de « rue » et « de ». Complétées avec tous les créneaux,
    /// comme les voisins du point.
    fn typed_exact(&self, q: &Req, slots: &[Slot], generators: &[usize], cands: &[Cand]) -> Vec<Cand> {
        let typed = slots.iter().enumerate().find(|&(si, s)| s.prefix.is_some() && s.repeat.is_none() && !generators.contains(&si));
        let Some((_, slot)) = typed.filter(|(_, s)| !s.variants.is_empty() && s.size <= TYPED_EXACT_MAX) else {
            return Vec::new();
        };
        debug_assert!(cands.is_sorted_by_key(|c| c.ent));
        let (hits, _) = self.slot_hits(q, slot, usize::MAX);
        let mut extra: Vec<Cand> =
            hits.into_iter().filter(|h| cands.binary_search_by_key(&h.ent, |c| c.ent).is_err()).map(|h| Cand { ent: h.ent, m: Matched::default() }).collect();
        let all: Vec<&Slot> = slots.iter().collect();
        self.complete(&mut extra, &all);
        extra
    }

    /// Ajoute aux candidats leur correspondance avec les créneaux non
    /// générateurs. On parcourt les termes de chaque candidat (index direct,
    /// une dizaine de termes) plutôt que les listes d'entités des termes
    /// recherchés, immenses pour les mots courants ("rue", "de").
    fn complete(&self, cands: &mut [Cand], slots: &[&Slot]) {
        let idx = &self.idx;
        // (terme, créneau, crédit, poids du terme, seconde occurrence exigée),
        // triés par terme.
        let mut targets: Vec<(u32, usize, f32, f32, bool)> = slots
            .iter()
            .enumerate()
            .flat_map(|(si, s)| s.variants.iter().map(move |v| (v.term, si, s.weight * v.factor, idx.term_weight(v.term), s.repeat == Some(v.term))))
            .collect();
        targets.sort_unstable_by_key(|t| t.0);
        let prefixes: Vec<(usize, &Range<u32>)> = slots.iter().enumerate().filter_map(|(si, s)| s.prefix.as_ref().map(|r| (si, r))).collect();
        if targets.is_empty() && prefixes.is_empty() {
            return;
        }
        // Par créneau : (crédit, catégorie, poids du terme).
        let mut best = vec![(0.0f32, FIELD_NAME, 0.0f32); slots.len()];
        // Les termes d'une entité sont triés : au-delà de ce numéro, aucun ne
        // peut plus correspondre, la lecture s'arrête.
        let end = targets.last().map(|t| t.0 + 1).into_iter().chain(prefixes.iter().map(|(_, r)| r.end)).max().unwrap_or(0);
        for i in 0..cands.len() {
            // Les candidats sont épars dans l'index des termes : on annonce
            // ceux qui suivent pour que leur lecture recouvre le calcul.
            if let Some(next) = cands.get(i + PREFETCH_AHEAD) {
                let then = cands.get(i + 2 * PREFETCH_AHEAD).unwrap_or(next).ent as usize;
                idx.prefetch_terms(next.ent as usize, then);
            }
            let c = &mut cands[i];
            best.fill((0.0, FIELD_NAME, 0.0));
            let mut k = 0;
            let mut prev = None;
            for (t, field) in idx.entity_terms(c.ent as usize).take_while(|&(t, _)| t < end) {
                while k < targets.len() && targets[k].0 < t {
                    k += 1;
                }
                // Termes triés par (terme, catégorie) : le jeton qui a ce terme
                // exact prend sa première catégorie, la complétion ou le jeton
                // répété la seconde.
                let second = prev == Some(t);
                prev = Some(t);
                for &(_, si, credit, weight, needs_second) in targets[k..].iter().take_while(|x| x.0 == t) {
                    // À crédit égal, le nom avant la localité, comme `SlotHit::better`.
                    if (second || !needs_second) && (credit > best[si].0 || (credit == best[si].0 && field < best[si].1)) {
                        best[si] = (credit, field, weight);
                    }
                }
                for &(si, range) in &prefixes {
                    let s = slots[si];
                    if range.contains(&t) && s.weight * PREFIX_FACTOR > best[si].0 && (s.taken.binary_search(&t).is_err() || second) {
                        let credit = s.weight * self.completion_factor(s.weight, t);
                        // À crédit égal, le nom avant la localité, là aussi.
                        if credit > best[si].0 || (credit == best[si].0 && field < best[si].1) {
                            best[si] = (credit, field, idx.term_weight(t));
                        }
                    }
                }
            }
            for (si, &(credit, field, w)) in best.iter().enumerate() {
                if credit > 0.0 {
                    c.m.add(field, credit, w);
                    if slots[si].repeat.is_some() {
                        c.m.optional += slots[si].weight;
                    }
                }
            }
        }
    }

    /// Vrai si un mot de la requête ne se retrouve que dans un ancien nom de
    /// la voie `e` : elle est trouvée comme l'adresse d'autrefois.
    fn by_former_name(&self, e: usize, slots: &[Slot]) -> bool {
        let idx = &self.idx;
        if !idx.has_history() || idx.entity_terms(e).all(|(_, field)| field != FIELD_FORMER) {
            return false;
        }
        // Créneaux satisfaits par un ancien nom, et par le reste : un bit chacun.
        let (mut former, mut current) = (0u64, 0u64);
        for (t, field) in idx.entity_terms(e) {
            for (si, s) in slots.iter().enumerate().take(64) {
                if s.variants.iter().any(|v| v.term == t) || s.prefix.as_ref().is_some_and(|r| r.contains(&t)) {
                    *(if field == FIELD_FORMER { &mut former } else { &mut current }) |= 1 << si;
                }
            }
        }
        former & !current != 0
    }

    /// Score textuel dans [0, 1] : indice de Tversky pondéré par l'IDF.
    fn text_score(&self, e: usize, m: &Matched, q_weight: f32) -> f32 {
        let overlap = m.name + m.city + m.sec;
        if overlap <= 0.0 {
            return 0.0;
        }
        let missing = (q_weight + m.optional - overlap).max(0.0);
        let city_given = m.city + m.sec > 0.0;
        let mut extra = EXTRA_NAME_PENALTY * (self.idx.ent_name_w[e] - m.name).max(0.0);
        if city_given {
            let city_w = self.idx.ent_city_w[e] + m.sec_weight;
            extra += EXTRA_CITY_PENALTY * (city_w - m.city - m.sec).max(0.0);
        }
        let score = overlap / (overlap + missing + extra);
        if city_given { score } else { score * CITY_UNSPECIFIED }
    }

    /// Score final : texte, importance et proximité.
    fn combine(&self, e: usize, text: f32, dist: Option<f64>) -> f32 {
        let importance = self.idx.ent_importance[e];
        match dist {
            Some(d) => text * (1.0 - IMPORTANCE_WEIGHT - GEO_WEIGHT) + IMPORTANCE_WEIGHT * importance + GEO_WEIGHT * proximity(d),
            None => text * (1.0 - IMPORTANCE_WEIGHT) + IMPORTANCE_WEIGHT * importance,
        }
    }

    /// Cherche un numéro dans une voie. Renvoie (point d'adresse, exact).
    /// Sans correspondance exacte de l'indice, on se rabat sur le numéro seul.
    fn find_number(&self, e: usize, num: u16, rep: Option<&str>) -> Option<(usize, bool)> {
        let idx = &self.idx;
        if idx.addresses(e).is_empty() {
            return None;
        }
        let b = idx.block(e);
        let same = b.nums().enumerate().skip_while(|&(_, n)| n < num).take_while(|&(_, n)| n == num);
        let alias = rep.and_then(rep_alias);
        let (mut first, mut plain, mut aliased) = (None, None, None);
        for (i, _) in same {
            let a = b.base + i;
            let r = idx.rep(b.rep_rank(i));
            // Indice dans la casse de la BAN ("A"), celui de la requête en minuscules.
            if r.eq_ignore_ascii_case(rep.unwrap_or("")) {
                return Some((a, true));
            }
            first.get_or_insert(a);
            if r.is_empty() {
                plain.get_or_insert(a);
            }
            if alias.is_some_and(|al| al.eq_ignore_ascii_case(r)) {
                aliased.get_or_insert(a);
            }
        }
        // L'autre graphie d'un indice ("12 B" pour "12 bis") vaut une correspondance exacte.
        aliased.map(|a| (a, true)).or(plain.or(first).map(|a| (a, false)))
    }
}

/// Autre graphie d'un indice de répétition : la DGFiP abrège bis, ter,
/// quater et quinquies en B, T, Q et C, la BAN emploie l'une ou l'autre.
fn rep_alias(rep: &str) -> Option<&'static str> {
    const PAIRS: [(&str, &str); 4] = [("b", "bis"), ("t", "ter"), ("q", "quater"), ("c", "quinquies")];
    PAIRS.iter().find_map(|&(short, long)| match rep {
        r if r == short => Some(long),
        r if r == long => Some(short),
        _ => None,
    })
}

/// Jeton éligible aux fautes de frappe : alphabétique et assez long.
fn fuzzable(t: &str) -> bool {
    t.len() >= 4 && t.bytes().all(|b| b.is_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_number_and_rep() {
        let p = parse("36 bis rue du temple", true);
        assert_eq!((p.num, p.rep.as_deref()), (Some(36), Some("bis")));
        assert_eq!(p.tokens, ["rue", "du", "temple"]);
        let p = parse("14 P3 rue saint gilles", true);
        assert_eq!((p.num, p.rep.as_deref()), (Some(14), Some("p3")));
        // "chemin" n'est pas un indice, même si la BAN l'emploie comme tel.
        // Un article élidé n'est pas un indice ; une lettre seule, si.
        let p = parse("5 L'Étang", true);
        assert_eq!((p.num, p.rep.as_deref(), p.tokens.as_slice()), (Some(5), None, ["l".to_string(), "etang".to_string()].as_slice()));
        assert_eq!(parse("5 l’hôpital neuf", true).rep, None);
        assert_eq!(parse("5 L rue du temple", true).rep.as_deref(), Some("l"));
        let p = parse("5 chemin du bois", true);
        assert_eq!((p.num, p.rep.as_deref(), p.tokens[0].as_str()), (Some(5), None, "chemin"));
        // Une abréviation n'est pas un indice.
        let p = parse("36 r du temple", true);
        assert_eq!((p.num, p.rep.as_deref(), p.tokens[0].as_str()), (Some(36), None, "r"));
        // Doublons repérés sur la forme canonique, sauf le dernier jeton, gardé
        // même répété : son créneau le traite.
        assert_eq!(parse("chemin du ch", true).tokens, ["chemin", "du", "ch"]);
        assert_eq!(parse("rue de dallon dallon", true).tokens, ["rue", "de", "dallon", "dallon"]);
        assert_eq!(parse("rue de la croix de la", true).tokens, ["rue", "de", "la", "croix", "la"]);
        // Pas de numéro pour un lieu-dit ou une commune.
        let p = parse("4 chemins", false);
        assert_eq!((p.num, p.tokens), (None, vec!["4".to_string(), "chemins".to_string()]));
        assert_eq!(parse("bd boulevard du port", true).tokens, ["bd", "du", "port"]);
        // Un code postal en tête n'est pas un numéro.
        assert_eq!(parse("75004 paris", true).num, None);
    }

    #[test]
    fn gallop_finds_lower_bound() {
        let s = [1, 3, 5, 7, 9, 11, 13, 15, 17];
        for from in 0..s.len() {
            for x in 0..20 {
                assert_eq!(gallop(&s, from, x), from + s[from..].partition_point(|&v| v < x), "from {from}, x {x}");
            }
        }
        assert_eq!(gallop(&[], 0, 3), 0);
    }

    #[test]
    fn proximity_decreases() {
        assert_eq!(proximity(0.0), 1.0);
        assert!(proximity(1_000.0) > proximity(10_000.0));
        assert_eq!(proximity(5_000_000.0), 0.0);
    }
}
