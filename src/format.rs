//! Format de fichier de l'index : un en-tête suivi de sections nommées,
//! chacune alignée sur 8 octets. Chaque section est une colonne (tableau de
//! valeurs fixes), un pool de chaînes ou un blob (FST). Le fichier est lu par
//! mmap et les colonnes sont exposées sans copie.

use anyhow::{Context, Result, bail};
use bytemuck::Pod;
use memmap2::Mmap;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

// Les colonnes sont écrites et lues telles qu'en mémoire : un index n'est
// lisible que par une machine du même boutisme, et tous sont petit-boutistes.
#[cfg(not(target_endian = "little"))]
compile_error!("banlite ne lit ses index que sur une machine petit-boutiste");

/// Version du format : un index d'une autre version n'est pas lu.
pub const VERSION: u8 = 4;
const MAGIC: &[u8; 8] = &[b'B', b'A', b'N', b'G', b'E', b'O', 0, VERSION];
const NAME_LEN: usize = 32;
const ENTRY_LEN: usize = NAME_LEN + 16;

/// Accumule des chaînes dans un seul buffer, avec un tableau d'offsets.
pub struct PoolBuilder {
    offsets: Vec<u32>,
    bytes: Vec<u8>,
}

impl Default for PoolBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PoolBuilder {
    /// Pool vide.
    pub fn new() -> Self {
        Self { offsets: vec![0], bytes: Vec::new() }
    }

    /// Ajoute une chaîne et renvoie son numéro. Panique au-delà de 4 Go.
    pub fn push(&mut self, s: &str) -> u32 {
        self.bytes.extend_from_slice(s.as_bytes());
        self.offsets.push(u32::try_from(self.bytes.len()).expect("pool de chaînes de plus de 4 Go"));
        (self.offsets.len() - 2) as u32
    }
}

/// Fichier d'index en préparation : les sections, gardées en mémoire, sont
/// écrites dans l'ordre d'ajout par [`Writer::write`].
#[derive(Default)]
pub struct Writer {
    sections: Vec<(String, Vec<u8>)>,
}

impl Writer {
    /// Ajoute une section brute (blob). Panique si le nom dépasse 32 octets.
    pub fn add_bytes(&mut self, name: &str, data: Vec<u8>) {
        assert!(name.len() <= NAME_LEN, "nom de section trop long : {name}");
        self.sections.push((name.to_string(), data));
    }

    /// Ajoute une colonne : les valeurs copiées telles qu'en mémoire (ordre
    /// des octets de la machine).
    pub fn add<T: Pod>(&mut self, name: &str, data: &[T]) {
        self.add_bytes(name, bytemuck::cast_slice(data).to_vec());
    }

    /// Ajoute un pool de chaînes : sections `<name>.off` (n + 1 offsets u32)
    /// et `<name>.str` (octets UTF-8 mis bout à bout).
    pub fn add_pool(&mut self, name: &str, pool: PoolBuilder) {
        self.add(&format!("{name}.off"), &pool.offsets);
        self.add_bytes(&format!("{name}.str"), pool.bytes);
    }

    /// Écrit dans un fichier temporaire puis renomme : un serveur qui relit
    /// l'index ne voit jamais un fichier à moitié écrit. Renvoie la taille du
    /// fichier en octets.
    pub fn write(&self, path: &Path) -> Result<u64> {
        // Nom propre à ce processus, ajouté au nom complet : jamais le fichier
        // final lui-même, ni celui d'une autre construction en cours.
        let mut name = path.file_name().context("chemin d'index sans nom de fichier")?.to_os_string();
        name.push(format!(".{}.tmp", std::process::id()));
        let tmp = path.with_file_name(name);
        let result = self.write_to(&tmp).and_then(|n| Ok(std::fs::rename(&tmp, path).map(|_| n)?));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn write_to(&self, tmp: &Path) -> Result<u64> {
        let mut out = BufWriter::new(File::create(tmp).with_context(|| format!("création de {}", tmp.display()))?);
        let header_len = align8(8 + 8 + self.sections.len() * ENTRY_LEN);
        let mut offset = header_len;
        let mut header = Vec::with_capacity(header_len);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&(self.sections.len() as u64).to_le_bytes());
        for (name, data) in &self.sections {
            let mut n = [0u8; NAME_LEN];
            n[..name.len()].copy_from_slice(name.as_bytes());
            header.extend_from_slice(&n);
            header.extend_from_slice(&(offset as u64).to_le_bytes());
            header.extend_from_slice(&(data.len() as u64).to_le_bytes());
            offset = align8(offset + data.len());
        }
        header.resize(header_len, 0);
        out.write_all(&header)?;
        for (_, data) in &self.sections {
            out.write_all(data)?;
            out.write_all(&[0u8; 8][..align8(data.len()) - data.len()])?;
        }
        out.into_inner()?.sync_all()?;
        Ok(offset as u64)
    }
}

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// Fichier d'index ouvert par mmap, ses sections retrouvées par leur nom.
pub struct IndexFile {
    mmap: Mmap,
    sections: HashMap<String, (usize, usize)>,
}

impl IndexFile {
    /// Ouvre un index et lit son en-tête. Erreur si le fichier n'est pas un
    /// index de ce format (autre version comprise) ou si une section dépasse
    /// de la fin du fichier ; le contenu des sections n'est pas lu.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("ouverture de {}", path.display()))?;
        // SAFETY: l'index est immuable une fois écrit (remplacé par renommage).
        let mmap = unsafe { Mmap::map(&file)? };
        if mmap.len() < 16 || &mmap[..8] != MAGIC {
            bail!("{} n'est pas un index BAN (version attendue {VERSION})", path.display());
        }
        // Tailles et positions sur 64 bits dans le fichier : hors de portée
        // de cette machine, elles sont hors du fichier.
        let size = |bytes: &[u8]| -> Option<usize> { usize::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok() };
        let n = size(&mmap[8..16]).filter(|n| n.checked_mul(ENTRY_LEN).and_then(|len| len.checked_add(16)).is_some_and(|end| end <= mmap.len()));
        let Some(n) = n else { bail!("{} : en-tête tronqué", path.display()) };
        let mut sections = HashMap::with_capacity(n);
        for i in 0..n {
            let e = mmap.get(16 + i * ENTRY_LEN..16 + (i + 1) * ENTRY_LEN).context("en-tête tronqué")?;
            let name = std::str::from_utf8(&e[..NAME_LEN])?.trim_end_matches('\0').to_string();
            let (Some(off), Some(len)) = (size(&e[NAME_LEN..NAME_LEN + 8]), size(&e[NAME_LEN + 8..])) else { bail!("section {name} hors du fichier") };
            if off.checked_add(len).is_none_or(|end| end > mmap.len()) {
                bail!("section {name} hors du fichier");
            }
            sections.insert(name, (off, len));
        }
        // Les recherches lisent l'index à des endroits épars : sans lecture
        // anticipée, une page manquante ne fait pas entrer ses voisines, qui
        // chasseraient du cache des pages utiles quand la mémoire est comptée
        // (à 400 Mo, débit ×2,5). Seule la mise en route est un peu plus lente.
        // Simple indication : un refus n'empêche pas de servir.
        #[cfg(unix)]
        let _ = mmap.advise(memmap2::Advice::Random);
        Ok(Self { mmap, sections })
    }

    /// Contenu brut d'une section ; erreur si elle est absente.
    pub fn bytes(&self, name: &str) -> Result<&[u8]> {
        let &(off, len) = self.sections.get(name).with_context(|| format!("section {name} absente"))?;
        Ok(&self.mmap[off..off + len])
    }

    /// Section vue comme un tableau de `T`, sans copie ; erreur si sa taille
    /// ou son alignement ne conviennent pas à `T`.
    pub fn col<T: Pod>(&self, name: &str) -> Result<&[T]> {
        bytemuck::try_cast_slice(self.bytes(name)?).map_err(|e| anyhow::anyhow!("section {name} : {e:?}"))
    }

    /// Pool de chaînes écrit par [`Writer::add_pool`].
    pub fn pool(&self, name: &str) -> Result<StrPool<'_>> {
        let offsets = self.col::<u32>(&format!("{name}.off"))?;
        let bytes = self.bytes(&format!("{name}.str"))?;
        if offsets.last().is_some_and(|&end| end as usize > bytes.len()) {
            bail!("pool {name} incohérent");
        }
        Ok(StrPool { offsets, bytes })
    }
}

/// Pool de chaînes lu sans copie : la chaîne `i` occupe les octets
/// `offsets[i]..offsets[i + 1]`.
#[derive(Clone, Copy)]
pub struct StrPool<'a> {
    offsets: &'a [u32],
    bytes: &'a [u8],
}

impl<'a> StrPool<'a> {
    /// Nombre de chaînes.
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// Vrai si le pool ne contient aucune chaîne.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Chaîne numéro `i` ; "" si elle n'est pas en UTF-8 valide. Panique
    /// hors bornes.
    pub fn get(&self, i: usize) -> &'a str {
        let (a, b) = (self.offsets[i] as usize, self.offsets[i + 1] as usize);
        std::str::from_utf8(&self.bytes[a..b]).unwrap_or("")
    }
}
