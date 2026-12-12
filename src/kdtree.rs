//! Arbre k-d statique implicite (à la KDBush) : une simple permutation des
//! points, triée récursivement autour des médianes en alternant les axes.
//! Aucune structure de nœuds n'est stockée, ce qui le rend compact et
//! directement utilisable depuis un mmap. La recherche des k plus proches
//! voisins parcourt nœuds et points dans une même file de priorité (comme
//! geokdbush) : les points sortent de la file dans l'ordre exact des distances.

use crate::geo::LocalMetric;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Taille des feuilles : en dessous, les points sont examinés directement.
pub const NODE_SIZE: usize = 64;

/// Construit la permutation des points.
pub fn build(lon: &[i32], lat: &[i32]) -> Vec<u32> {
    build_subset((0..lon.len() as u32).collect(), lon, lat)
}

/// Construit l'arbre sur une partie des points seulement (`ids` indexe `lon` et `lat`).
pub fn build_subset(mut ids: Vec<u32>, lon: &[i32], lat: &[i32]) -> Vec<u32> {
    sort(&mut ids, lon, lat, 0);
    ids
}

fn sort(ids: &mut [u32], lon: &[i32], lat: &[i32], axis: usize) {
    if ids.len() <= NODE_SIZE {
        return;
    }
    let m = (ids.len() - 1) / 2;
    let coord = if axis == 0 { lon } else { lat };
    ids.select_nth_unstable_by_key(m, |&i| coord[i as usize]);
    let (left, right) = ids.split_at_mut(m);
    sort(left, lon, lat, 1 - axis);
    sort(&mut right[1..], lon, lat, 1 - axis);
}

#[derive(Clone, Copy)]
enum Item {
    Node { left: usize, right: usize, axis: usize, bbox: [i32; 4] },
    Point(u32),
}

struct Entry {
    dist2: f64,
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
    // Tas-min sur la distance.
    fn cmp(&self, o: &Self) -> Ordering {
        o.dist2.total_cmp(&self.dist2)
    }
}

/// Parcourt les points par distance croissante au point de référence, tant
/// que `visit` renvoie true. Renvoie (point, distance² de la métrique locale).
pub fn nearest(ids: &[u32], lon: &[i32], lat: &[i32], metric: &LocalMetric, mut visit: impl FnMut(u32, f64) -> bool) {
    if ids.is_empty() {
        return;
    }
    let mut heap = BinaryHeap::with_capacity(256);
    let root = Item::Node { left: 0, right: ids.len() - 1, axis: 0, bbox: [i32::MIN, i32::MIN, i32::MAX, i32::MAX] };
    heap.push(Entry { dist2: 0.0, item: root });
    while let Some(Entry { dist2, item }) = heap.pop() {
        match item {
            Item::Point(id) => {
                if !visit(id, dist2) {
                    return;
                }
            }
            Item::Node { left, right, axis, bbox } => {
                if right - left < NODE_SIZE {
                    for &id in &ids[left..=right] {
                        let d = metric.dist2(lon[id as usize], lat[id as usize]);
                        heap.push(Entry { dist2: d, item: Item::Point(id) });
                    }
                    continue;
                }
                let m = left + (right - left) / 2;
                let id = ids[m];
                let (x, y) = (lon[id as usize], lat[id as usize]);
                heap.push(Entry { dist2: metric.dist2(x, y), item: Item::Point(id) });
                let mid = if axis == 0 { x } else { y };
                let (mut lo, mut hi) = (bbox, bbox);
                lo[2 + axis] = mid; // moitié basse : max_axe = médiane
                hi[axis] = mid; // moitié haute : min_axe = médiane
                // Le nœud a plus de NODE_SIZE points : ses deux moitiés sont non vides.
                for (l, r, b) in [(left, m - 1, lo), (m + 1, right, hi)] {
                    let d = metric.box_dist2(b[0], b[1], b[2], b[3]);
                    heap.push(Entry { dist2: d, item: Item::Node { left: l, right: r, axis: 1 - axis, bbox: b } });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_brute_force() {
        // Grille pseudo-aléatoire déterministe.
        let mut s = 12345u64;
        let mut rnd = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as i32
        };
        let n = 5_000;
        let lon: Vec<i32> = (0..n).map(|_| rnd() % 2_000_000).collect();
        let lat: Vec<i32> = (0..n).map(|_| 44_000_000 + rnd() % 2_000_000).collect();
        let ids = build(&lon, &lat);
        for _ in 0..50 {
            let m = LocalMetric::new(rnd() % 2_000_000, 44_000_000 + rnd() % 2_000_000);
            let mut got = Vec::new();
            nearest(&ids, &lon, &lat, &m, |id, d| {
                got.push((d, id));
                got.len() < 10
            });
            let mut all: Vec<(f64, u32)> = (0..n).map(|i| (m.dist2(lon[i], lat[i]), i as u32)).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            let want: Vec<f64> = all[..10].iter().map(|x| x.0).collect();
            let got_d: Vec<f64> = got.iter().map(|x| x.0).collect();
            assert_eq!(got_d, want);
        }
    }
}
