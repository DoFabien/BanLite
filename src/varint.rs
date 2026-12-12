//! Entiers à longueur variable (LEB128 non signé).

/// Ajoute `v` à `out` : 7 bits par octet, poids faibles d'abord, bit de
/// poids fort à 1 sauf sur le dernier octet.
pub fn encode(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Décode une suite de différences en valeurs croissantes. Une suite
/// tronquée ou abîmée s'arrête, ou donne des valeurs fausses, sans paniquer.
pub fn deltas(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut pos = 0;
    let mut acc = 0u32;
    std::iter::from_fn(move || {
        if pos >= bytes.len() {
            return None;
        }
        let (mut v, mut shift) = (0u32, 0);
        loop {
            let &b = bytes.get(pos)?;
            pos += 1;
            v |= u32::from(b & 0x7f).wrapping_shl(shift);
            if b < 0x80 {
                break;
            }
            shift += 7;
        }
        acc = acc.wrapping_add(v);
        Some(acc)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn roundtrip() {
        let values = [0u32, 1, 127, 128, 300, 16_384, 1 << 30];
        let mut buf = Vec::new();
        let mut prev = 0;
        for &v in &values {
            super::encode(v - prev, &mut buf);
            prev = v;
        }
        assert_eq!(super::deltas(&buf).collect::<Vec<_>>(), values);
        // Suite tronquée au milieu d'une valeur, ou trop longue : pas de panique.
        assert_eq!(super::deltas(&[5, 0x80]).collect::<Vec<_>>(), [5]);
        assert_eq!(super::deltas(&[0xff; 7]).count(), 0);
        assert_eq!(super::deltas(&[0xff, 0xff, 0xff, 0xff, 0xff, 0x01, 1]).count(), 2);
    }
}
