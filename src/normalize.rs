//! Normalisation du texte français, appliquée à l'identique à l'indexation et
//! à la requête : minuscules, suppression des accents, ponctuation → espace,
//! séparation chiffres/lettres ("36bis" → "36 bis") et abréviations usuelles
//! sans ambiguïté.

/// Découpe et normalise un texte en jetons.
pub fn tokens(text: &str) -> Vec<String> {
    raw_tokens(text).into_iter().map(|t| canonical(&t).to_string()).collect()
}

/// Indice de répétition sous sa forme de comparaison : en minuscules, et
/// dans sa graphie courte. La DGFiP abrège bis, ter, quater et quinquies en
/// B, T, Q et C ; la BAN emploie l'une ou l'autre selon la commune et
/// l'époque ("12 bis" à Paris en 2019, "12 b" aujourd'hui).
pub fn canonical_rep(rep: &str) -> String {
    let rep = rep.trim().to_lowercase();
    match rep.as_str() {
        "bis" => "b".to_string(),
        "ter" => "t".to_string(),
        "quater" => "q".to_string(),
        "quinquies" => "c".to_string(),
        _ => rep,
    }
}

/// Jetons normalisés, abréviations non développées : un mot en cours de
/// saisie ("car") est un préfixe ("carcassonne") autant qu'une abréviation,
/// et une abréviation ambiguë se lit de deux façons.
pub fn raw_tokens(text: &str) -> Vec<String> {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        push_folded(c, &mut folded);
    }
    let mut out = Vec::new();
    for word in folded.split_ascii_whitespace() {
        split_digits(word, &mut out);
    }
    out
}

fn push_folded(c: char, out: &mut String) {
    for lc in c.to_lowercase() {
        match lc {
            'a'..='z' | '0'..='9' => out.push(lc),
            'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => out.push('a'),
            'ç' => out.push('c'),
            'é' | 'è' | 'ê' | 'ë' => out.push('e'),
            'î' | 'ï' | 'ì' | 'í' => out.push('i'),
            'ô' | 'ö' | 'ò' | 'ó' | 'õ' | 'ø' => out.push('o'),
            'ù' | 'û' | 'ü' | 'ú' => out.push('u'),
            'ÿ' | 'ý' => out.push('y'),
            'ñ' => out.push('n'),
            'œ' => out.push_str("oe"),
            'æ' => out.push_str("ae"),
            'ß' => out.push_str("ss"),
            // Diacritiques combinants : texte décomposé (NFD, fréquent sous
            // macOS), ou minuscule de 'İ' ("i" suivi d'un point combinant).
            '\u{0300}'..='\u{036F}' => {}
            _ => out.push(' '),
        }
    }
}

/// Coupe un mot aux frontières chiffre/lettre.
fn split_digits(word: &str, out: &mut Vec<String>) {
    let bytes = word.as_bytes();
    let mut start = 0;
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_digit() != bytes[i - 1].is_ascii_digit() {
            out.push(word[start..i].to_string());
            start = i;
        }
    }
    out.push(word[start..].to_string());
}

/// Forme développée d'une abréviation sans ambiguïté : elle n'est jamais un
/// mot à part entière, et la remplace à l'indexation comme à la requête.
pub fn canonical(t: &str) -> &str {
    match abbreviation(t) {
        Some((full, false)) => full,
        _ => t,
    }
}

/// Forme développée de toute abréviation, ambiguë ou non. Une abréviation
/// ambiguë ("pres" : prés ou président) n'est développée qu'à la requête, en
/// variante du mot lui-même.
pub fn expansion(t: &str) -> Option<&'static str> {
    abbreviation(t).map(|(full, _)| full)
}

/// Abréviations des adresses (types de voie DGFiP, titres) : forme développée
/// et ambiguïté, c'est-à-dire si l'abréviation est aussi un mot ou un nom
/// courant dans les adresses.
fn abbreviation(t: &str) -> Option<(&'static str, bool)> {
    let full = match t {
        "av" | "aven" | "ave" => "avenue",
        "bd" | "bld" | "blvd" | "boul" => "boulevard",
        "st" => "saint",
        "ste" => "sainte",
        "ch" | "che" | "chem" => "chemin",
        "imp" => "impasse",
        "pl" => "place",
        "r" => "rue",
        "rte" => "route",
        "all" => "allee",
        "sq" => "square",
        "fg" | "fbg" => "faubourg",
        "crs" => "cours",
        "qu" | "qua" => "quai",
        "pas" | "pass" => "passage",
        "vla" => "villa",
        "tra" => "traverse",
        "rpe" => "rampe",
        "rle" => "ruelle",
        "sen" => "sentier",
        "enc" => "enclos",
        "esp" => "esplanade",
        "prom" => "promenade",
        "mte" => "montee",
        "car" => "carrefour",
        "dom" => "domaine",
        "gr" => "grande",
        "lot" => "lotissement",
        "res" | "resid" => "residence",
        "ham" => "hameau",
        "gal" | "gen" => "general",
        "mal" | "mar" => "marechal",
        "pdt" | "pres" => "president",
        "dr" => "docteur",
        "prof" => "professeur",
        _ => return None,
    };
    // Mots ou noms courants : l'Aven, Ave Maria, Che Guevara, le Pas, les
    // Prés, le Lot, Ham (Somme), Dom Pérignon, le Mal, la Mar, "r" (initiale)…
    let ambiguous = matches!(t, "aven" | "ave" | "boul" | "che" | "r" | "all" | "pas" | "sen" | "car" | "dom" | "lot" | "ham" | "gal" | "mal" | "mar" | "pres");
    Some((full, ambiguous))
}

#[cfg(test)]
mod tests {
    use super::{canonical_rep, expansion, tokens};

    #[test]
    fn repetition_index() {
        assert_eq!(["BIS", " ter ", "Quater", "quinquies", "b", "A", ""].map(canonical_rep), ["b", "t", "q", "c", "b", "a", ""]);
    }

    #[test]
    fn decomposed_accents() {
        assert_eq!(tokens("Saint-Ce\u{301}re\u{301}"), tokens("Saint-Céré"));
        assert_eq!(tokens("İstres"), ["istres"]);
    }

    #[test]
    fn folds_accents_and_punctuation() {
        assert_eq!(tokens("Chemin d’Arcoutel, Saint-Céré"), ["chemin", "d", "arcoutel", "saint", "cere"]);
        assert_eq!(tokens("Œuvre ÉLYSÉE"), ["oeuvre", "elysee"]);
    }

    #[test]
    fn splits_digits_and_expands_abbreviations() {
        assert_eq!(tokens("36bis av. du Gén Leclerc"), ["36", "bis", "avenue", "du", "general", "leclerc"]);
        assert_eq!(tokens("4e Arrondissement"), ["4", "e", "arrondissement"]);
        assert_eq!(tokens("ST CERE"), ["saint", "cere"]);
    }

    #[test]
    fn keeps_ambiguous_abbreviations() {
        assert_eq!(tokens("Rue des Prés, Ham"), ["rue", "des", "pres", "ham"]);
        assert_eq!((expansion("pres"), expansion("bd"), expansion("rue")), (Some("president"), Some("boulevard"), None));
    }
}
