//! Points d'adresse compressés par voie, et index spatial des voies.
//!
//! Chaque voie a un bloc d'octets qui contient tous ses points d'adresse :
//! numéros, indices de répétition et coordonnées. Chercher un numéro dans une
//! voie ne lit donc qu'un endroit du fichier (souvent une seule page), au lieu
//! de quatre colonnes séparées. Le bloc commence par un en-tête octet, suivi
//! d'un flux de bits à largeur fixe par champ (*frame of reference* et
//! *bit-packing*) :
//!
//! - en-tête : 3 octets de largeurs (numéro 5 bits, indice 4, longitude 6,
//!   latitude 6), puis en varint le premier numéro et l'écart (zigzag) du
//!   coin bas-gauche des points à la position de la voie (`ent_lon`, `ent_lat`) ;
//! - flux de bits : les n − 1 écarts entre numéros consécutifs (triés),
//!   les n indices (rang par fréquence, 0 pour l'absence d'indice), puis les
//!   n longitudes et les n latitudes relatives au coin.
//!
//! Le nombre de points vient de `ent_addr`, qui garde la numérotation globale
//! des points d'adresse : les autres modules désignent toujours un point par
//! son numéro. Longitudes, latitudes et indices sont en accès direct ; les
//! numéros se lisent par sommes cumulées (au plus quelques centaines par voie).
//!
//! Les blocs sont rangés dans le fichier selon une courbe de Hilbert de la
//! position des voies : les voies proches sur le terrain le sont aussi dans
//! le fichier.
//!
//! L'index spatial (géocodage inverse, voisins d'un point) groupe les voies,
//! rangées selon une courbe de Hilbert de leur position, en feuilles d'au moins
//! [`LEAF_ADDRESSES`] points, puis les feuilles par 16 sur plusieurs niveaux
//! (R-tree compact, à la Flatbush). Il ne stocke que les boîtes englobantes
//! et la liste des voies, au lieu d'une permutation des 26 M points.

use crate::geo::LocalMetric;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Points d'adresse au moins par feuille de l'index spatial (une grande voie
/// forme seule sa feuille).
pub const LEAF_ADDRESSES: usize = 64;
/// Enfants par nœud de l'index spatial.
pub const FANOUT: usize = 16;
/// Octets lisibles au-delà du dernier bloc : la lecture d'un champ charge
/// 8 octets d'un coup.
pub const PADDING: usize = 8;

fn bits(v: u32) -> u32 {
    32 - v.leading_zeros()
}

fn zigzag(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

fn unzigzag(v: u32) -> i32 {
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

fn read_varint(data: &[u8], pos: &mut usize) -> u32 {
    let (mut v, mut shift) = (0u32, 0);
    loop {
        let b = data[*pos];
        *pos += 1;
        v |= u32::from(b & 0x7f) << shift;
        if b < 0x80 {
            return v;
        }
        shift += 7;
    }
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn put(&mut self, v: u32, w: u32) {
        if w == 0 {
            return;
        }
        debug_assert!(w == 32 || v >> w == 0);
        self.acc |= u64::from(v) << self.n;
        self.n += w;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// Un point d'adresse à écrire.
#[derive(Clone, Copy)]
pub struct Point {
    /// Numéro dans la voie.
    pub num: u16,
    /// Rang de l'indice de répétition (0 : pas d'indice).
    pub rep: u16,
    /// Longitude en micro-degrés.
    pub lon: i32,
    /// Latitude en micro-degrés.
    pub lat: i32,
}

/// Écrit le bloc d'une voie, points triés par numéro, à la suite de `out`.
pub fn encode_block(pts: &[Point], ref_lon: i32, ref_lat: i32, out: &mut Vec<u8>) {
    assert!(!pts.is_empty(), "une voie a au moins un point d'adresse");
    let lon0 = pts.iter().map(|p| p.lon).min().unwrap();
    let lat0 = pts.iter().map(|p| p.lat).min().unwrap();
    let wn = pts.windows(2).map(|w| bits(u32::from(w[1].num - w[0].num))).max().unwrap_or(0);
    let wr = pts.iter().map(|p| bits(u32::from(p.rep))).max().unwrap();
    let wlon = pts.iter().map(|p| bits(p.lon.abs_diff(lon0))).max().unwrap();
    let wlat = pts.iter().map(|p| bits(p.lat.abs_diff(lat0))).max().unwrap();
    assert!(wn <= 16 && wr <= 15 && wlon <= 32 && wlat <= 32);
    let widths = wn | wr << 5 | wlon << 9 | wlat << 15;
    out.extend_from_slice(&widths.to_le_bytes()[..3]);
    crate::varint::encode(u32::from(pts[0].num), out);
    crate::varint::encode(zigzag(lon0.wrapping_sub(ref_lon)), out);
    crate::varint::encode(zigzag(lat0.wrapping_sub(ref_lat)), out);
    let mut w = BitWriter { out: std::mem::take(out), acc: 0, n: 0 };
    for p in pts.windows(2) {
        w.put(u32::from(p[1].num - p[0].num), wn);
    }
    for p in pts {
        w.put(u32::from(p.rep), wr);
    }
    for p in pts {
        w.put(p.lon.abs_diff(lon0), wlon);
    }
    for p in pts {
        w.put(p.lat.abs_diff(lat0), wlat);
    }
    *out = w.finish();
}

/// Bloc décodé d'une voie : en-tête lu, champs en accès direct.
#[derive(Clone, Copy)]
pub struct Block<'a> {
    data: &'a [u8],
    /// Nombre de points.
    pub n: usize,
    /// Numéro global du premier point.
    pub base: usize,
    num0: u16,
    lon0: i32,
    lat0: i32,
    wn: u32,
    wr: u32,
    wlon: u32,
    wlat: u32,
    /// Position (en bits) de chaque champ dans `data`.
    at_num: usize,
    at_rep: usize,
    at_lon: usize,
    at_lat: usize,
}

impl<'a> Block<'a> {
    /// Lit l'en-tête du bloc qui commence à `data[0]`.
    pub fn new(data: &'a [u8], n: usize, base: usize, ref_lon: i32, ref_lat: i32) -> Self {
        let widths = u32::from_le_bytes([data[0], data[1], data[2], 0]);
        let (wn, wr, wlon, wlat) = (widths & 31, widths >> 5 & 15, widths >> 9 & 63, widths >> 15 & 63);
        let mut pos = 3;
        let num0 = read_varint(data, &mut pos) as u16;
        let lon0 = ref_lon.wrapping_add(unzigzag(read_varint(data, &mut pos)));
        let lat0 = ref_lat.wrapping_add(unzigzag(read_varint(data, &mut pos)));
        let at_num = pos * 8;
        let at_rep = at_num + n.saturating_sub(1) * wn as usize;
        let at_lon = at_rep + n * wr as usize;
        let at_lat = at_lon + n * wlon as usize;
        Self { data, n, base, num0, lon0, lat0, wn, wr, wlon, wlat, at_num, at_rep, at_lon, at_lat }
    }

    #[inline]
    fn get(&self, bit: usize, w: u32) -> u32 {
        if w == 0 {
            return 0;
        }
        let b = bit / 8;
        let word = u64::from_le_bytes(self.data[b..b + 8].try_into().expect("8 octets"));
        ((word >> (bit % 8)) & ((1u64 << w) - 1)) as u32
    }

    /// Longitude du point `i` (micro-degrés).
    pub fn lon(&self, i: usize) -> i32 {
        self.lon0.wrapping_add(self.get(self.at_lon + i * self.wlon as usize, self.wlon) as i32)
    }

    /// Latitude du point `i` (micro-degrés).
    pub fn lat(&self, i: usize) -> i32 {
        self.lat0.wrapping_add(self.get(self.at_lat + i * self.wlat as usize, self.wlat) as i32)
    }

    /// Rang de l'indice de répétition du point `i`.
    pub fn rep_rank(&self, i: usize) -> u16 {
        self.get(self.at_rep + i * self.wr as usize, self.wr) as u16
    }

    /// Numéros des points, dans l'ordre.
    pub fn nums(&self) -> impl Iterator<Item = u16> + '_ {
        let mut cur = self.num0;
        (0..self.n).map(move |i| {
            if i > 0 {
                cur += self.get(self.at_num + (i - 1) * self.wn as usize, self.wn) as u16;
            }
            cur
        })
    }

    /// Numéro du point `i`, par somme des écarts qui le précèdent.
    pub fn num(&self, i: usize) -> u16 {
        self.nums().nth(i).expect("point de la voie")
    }
}

/// Clé de Hilbert d'un point d'une grille 2^16 × 2^16.
pub fn hilbert(mut x: u32, mut y: u32) -> u64 {
    const N: u32 = 1 << 16;
    let mut d = 0u64;
    let mut s = N / 2;
    while s > 0 {
        let rx = u32::from(x & s > 0);
        let ry = u32::from(y & s > 0);
        d += u64::from(s) * u64::from(s) * u64::from((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = N - 1 - x;
                y = N - 1 - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        s /= 2;
    }
    d
}

/// Index spatial construit : voies par feuille, feuilles, boîtes des nœuds.
pub struct SpatialBuild {
    /// Voies rangées selon la courbe de Hilbert.
    pub streets: Vec<u32>,
    /// Début de chaque feuille dans `streets`, plus la fin.
    pub leaf_off: Vec<u32>,
    /// Boîtes (min_lon, min_lat, max_lon, max_lat) des feuilles, puis de
    /// chaque niveau de nœuds jusqu'à la racine.
    pub boxes: Vec<[i32; 4]>,
}

/// Construit l'index spatial. `street_box[e]` est la boîte des points de la voie
/// `e`, `pos[e]` sa position, `count[e]` son nombre de points ; seules les
/// voies avec des points (`count > 0`) sont indexées.
pub fn build_spatial(count: &[u32], pos: &[(i32, i32)], street_box: &[[i32; 4]]) -> SpatialBuild {
    let mut streets: Vec<u32> = (0..count.len() as u32).filter(|&e| count[e as usize] > 0).collect();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for &e in &streets {
        let (x, y) = pos[e as usize];
        (min_x, min_y, max_x, max_y) = (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y));
    }
    let scale = |v: i32, lo: i32, hi: i32| ((i64::from(v) - i64::from(lo)) * 65_535 / (i64::from(hi) - i64::from(lo)).max(1)) as u32;
    let key = |e: u32| {
        let (x, y) = pos[e as usize];
        hilbert(scale(x, min_x, max_x), scale(y, min_y, max_y))
    };
    streets.sort_by_key(|&e| (key(e), e));
    let union = |a: [i32; 4], b: [i32; 4]| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
    let empty = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    let (mut leaf_off, mut boxes) = (vec![0u32], Vec::new());
    let (mut acc, mut bbox) = (0, empty);
    for (i, &e) in streets.iter().enumerate() {
        acc += count[e as usize] as usize;
        bbox = union(bbox, street_box[e as usize]);
        if acc >= LEAF_ADDRESSES || i + 1 == streets.len() {
            leaf_off.push(i as u32 + 1);
            boxes.push(bbox);
            (acc, bbox) = (0, empty);
        }
    }
    let mut level = 0..boxes.len();
    while level.len() > 1 {
        let next_start = boxes.len();
        for chunk in level.clone().step_by(FANOUT) {
            let b = boxes[chunk..(chunk + FANOUT).min(level.end)].iter().copied().fold(empty, union);
            boxes.push(b);
        }
        level = next_start..boxes.len();
    }
    SpatialBuild { streets, leaf_off, boxes }
}

/// Plages des niveaux (feuilles d'abord) d'un arbre de `n_leaves` feuilles.
pub fn levels(n_leaves: usize) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut level = 0..n_leaves;
    loop {
        out.push(level.clone());
        if level.len() <= 1 {
            return out;
        }
        let n = level.len().div_ceil(FANOUT);
        level = level.end..level.end + n;
    }
}

#[derive(Clone, Copy)]
enum Item {
    /// Nœud : niveau et position dans `boxes` (pour une feuille, qui est au
    /// début de `boxes`, c'est aussi son numéro de feuille).
    Node { level: usize, node: usize },
    /// Point d'adresse : numéro global, voie, coordonnées.
    Point { addr: usize, street: u32, lon: i32, lat: i32 },
}

struct Entry {
    dist2: f64,
    /// Départage les égalités de distance de façon stable : numéro du point,
    /// les nœuds avant les points.
    tie: usize,
    item: Item,
}

impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    // Tas-min sur (distance, départage).
    fn cmp(&self, o: &Self) -> Ordering {
        o.dist2.total_cmp(&self.dist2).then(o.tie.cmp(&self.tie))
    }
}

/// Vue de l'index spatial dans le mmap.
pub struct Spatial<'a> {
    /// Voies rangées selon la courbe de Hilbert, feuille par feuille.
    pub streets: &'a [u32],
    /// Début de chaque feuille dans `streets`, plus la fin.
    pub leaf_off: &'a [u32],
    /// Boîtes (min_lon, min_lat, max_lon, max_lat) des feuilles, puis de
    /// chaque niveau de nœuds jusqu'à la racine.
    pub boxes: &'a [[i32; 4]],
    /// Plages des niveaux dans `boxes`, feuilles d'abord (cf. [`levels()`]).
    pub levels: Vec<std::ops::Range<usize>>,
}

impl Spatial<'_> {
    /// Parcourt les points d'adresse par distance croissante au point de
    /// référence, tant que `visit` renvoie true. `points(street, push)`
    /// énumère les points d'une voie : (numéro global, lon, lat).
    pub fn nearest(
        &self,
        metric: &LocalMetric,
        mut points: impl FnMut(u32, &mut dyn FnMut(usize, i32, i32)),
        mut visit: impl FnMut(usize, u32, i32, i32) -> bool,
    ) {
        let Some(root) = self.levels.last().filter(|l| !l.is_empty()) else {
            return;
        };
        let mut heap = BinaryHeap::with_capacity(256);
        let top = self.levels.len() - 1;
        heap.push(Entry { dist2: 0.0, tie: 0, item: Item::Node { level: top, node: root.start } });
        while let Some(Entry { item, .. }) = heap.pop() {
            match item {
                Item::Point { addr, street, lon, lat } => {
                    if !visit(addr, street, lon, lat) {
                        return;
                    }
                }
                Item::Node { level: 0, node } => {
                    let streets = &self.streets[self.leaf_off[node] as usize..self.leaf_off[node + 1] as usize];
                    for &street in streets {
                        points(street, &mut |addr, lon, lat| {
                            let item = Item::Point { addr, street, lon, lat };
                            heap.push(Entry { dist2: metric.dist2(lon, lat), tie: addr + 1, item });
                        });
                    }
                }
                Item::Node { level, node } => {
                    let below = &self.levels[level - 1];
                    let first = below.start + (node - self.levels[level].start) * FANOUT;
                    let last = (first + FANOUT).min(below.end);
                    for (i, &[a, b, c, d]) in self.boxes[first..last].iter().enumerate() {
                        let item = Item::Node { level: level - 1, node: first + i };
                        heap.push(Entry { dist2: metric.box_dist2(a, b, c, d), tie: 0, item });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_roundtrip() {
        let pts = [
            Point { num: 1, rep: 0, lon: 2_350_000, lat: 48_850_000 },
            Point { num: 1, rep: 3, lon: 2_350_010, lat: 48_850_400 },
            Point { num: 7, rep: 0, lon: 2_349_000, lat: 48_851_000 },
            Point { num: 300, rep: 1, lon: 2_360_000, lat: 48_849_000 },
        ];
        let mut out = vec![9u8; 5];
        encode_block(&pts, 2_350_100, 48_850_100, &mut out);
        out.extend_from_slice(&[0; PADDING]);
        let b = Block::new(&out[5..], pts.len(), 10, 2_350_100, 48_850_100);
        assert_eq!(b.nums().collect::<Vec<_>>(), [1, 1, 7, 300]);
        for (i, p) in pts.iter().enumerate() {
            assert_eq!((b.num(i), b.rep_rank(i), b.lon(i), b.lat(i)), (p.num, p.rep, p.lon, p.lat));
        }
        let one = [Point { num: 5, rep: 0, lon: -61_000_000, lat: 16_000_000 }];
        let mut out = Vec::new();
        encode_block(&one, -61_000_000, 16_000_000, &mut out);
        assert_eq!(out.len(), 6);
    }

    #[test]
    fn nearest_matches_brute_force() {
        let mut s = 12345u64;
        let mut rnd = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as i32
        };
        // 2 000 voies de 1 à 20 points regroupés autour d'un centre.
        let (mut pts, mut start) = (Vec::new(), vec![0usize]);
        let (mut count, mut pos, mut sbox) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..2_000 {
            let (cx, cy) = (rnd() % 2_000_000, 44_000_000 + rnd() % 2_000_000);
            let n = 1 + (rnd() % 20) as usize;
            let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            for _ in 0..n {
                let p = (cx + rnd() % 5_000, cy + rnd() % 5_000);
                b = [b[0].min(p.0), b[1].min(p.1), b[2].max(p.0), b[3].max(p.1)];
                pts.push(p);
            }
            start.push(pts.len());
            count.push(n as u32);
            pos.push((cx, cy));
            sbox.push(b);
        }
        let sb = build_spatial(&count, &pos, &sbox);
        let sp = Spatial { streets: &sb.streets, leaf_off: &sb.leaf_off, boxes: &sb.boxes, levels: levels(sb.leaf_off.len() - 1) };
        assert_eq!(sp.levels.last().unwrap().end, sb.boxes.len());
        for _ in 0..50 {
            let m = LocalMetric::new(rnd() % 2_000_000, 44_000_000 + rnd() % 2_000_000);
            let mut got = Vec::new();
            sp.nearest(
                &m,
                |e, push| (start[e as usize]..start[e as usize + 1]).for_each(|a| push(a, pts[a].0, pts[a].1)),
                |a, _, lon, lat| {
                    got.push((m.dist2(lon, lat), a));
                    got.len() < 30
                },
            );
            let mut all: Vec<(f64, usize)> = pts.iter().enumerate().map(|(a, p)| (m.dist2(p.0, p.1), a)).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            assert_eq!(got, all[..30]);
        }
    }
}
