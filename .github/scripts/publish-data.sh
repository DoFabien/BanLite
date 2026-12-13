#!/usr/bin/env bash
# Publie les données prêtes à l'emploi dans la release « data » du dépôt :
#
#   france-vN.bin.gz, france-history-vN.bin.gz
#       index de la France entière, sans et avec les adresses disparues,
#       compressés (N : version du format d'index), que prend
#       `banlite update --prebuilt` ;
#   historique-france.tar
#       le dossier de l'historique des adresses disparues, pour le
#       poursuivre ailleurs sans reparcourir six ans de publications ;
#   SHA256SUMS
#       les empreintes des fichiers publiés.
#
# L'historique publié la fois précédente est repris, puis prolongé des
# nouvelles publications de la BAN. Un fichier dont le contenu n'a pas
# changé n'est pas renvoyé : son ETag reste le même, et personne ne le
# retélécharge.
#
# Lancé chaque semaine par .github/workflows/publish-data.yml. À la main :
#
#   cargo build --release && WORK=/un/dossier .github/scripts/publish-data.sh
#
# Variables :
#   BANLITE    programme (target/release/banlite)
#   WORK       dossier de travail (publish-data) : ≈ 6 Go ; gardé, il évite
#              de retélécharger la BAN et l'historique la fois suivante
#   VARIANTS   index à publier ("france france-history") ; france-with-ids,
#              avec les identifiants BAN, n'en est pas : 710 Mo une fois
#              compressé, pour peu d'usages
#   TAG        tag de la release (data) ; le dépôt est celui de gh (GH_REPO)
#   DRY_RUN=1  prépare les fichiers dans WORK/assets sans rien publier
set -euo pipefail

BANLITE=${BANLITE:-target/release/banlite}
WORK=${WORK:-publish-data}
VARIANTS=${VARIANTS:-france france-history}
TAG=${TAG:-data}
DRY_RUN=${DRY_RUN:-0}
STATE=historique-france.tar

# Les réglages de banlite viennent d'ici, pas de l'environnement.
for v in "${!BAN_@}"; do unset "$v"; done

log() { echo "== $*" >&2; }

assets=$WORK/assets
rm -rf "$assets"
mkdir -p "$assets"

published=$(gh release view "$TAG" --json assets --jq '.assets[].name' 2>/dev/null || true)
is_published() { grep -qxF -- "$1" <<<"$published"; }

for name in $VARIANTS; do
    # Options de `update` pour cet index.
    case $name in
        france) opts=() ;;
        france-history) opts=(--history --history-dir "$WORK/historique") ;;
        france-with-ids) opts=(--with-ids) ;;
        *) echo "index inconnu : $name" >&2 && exit 1 ;;
    esac
    if [ "$name" = france-history ] && [ ! -f "$WORK/historique/historique.json" ]; then
        if ! is_published "$STATE"; then
            # Le premier parcours (≈ 138 Go, 6 heures) ne tient pas dans une
            # tâche d'intégration : il se fait ailleurs, une fois.
            echo "::warning::pas d'historique dans $WORK ni dans la release $TAG : $name n'est pas publié"
            continue
        fi
        log "reprise de l'historique publié"
        gh release download "$TAG" -p "$STATE" -O - | tar -x -C "$WORK"
    fi
    log "$name"
    index=$WORK/$name.bin
    "$BANLITE" update -o "$index" --dir "$WORK/ban" "${opts[@]}"
    # Le huitième octet de l'index est la version de son format.
    version=$(od -An -tu1 -j7 -N1 "$index" | tr -d ' ')
    gzip -9 -n -c "$index" >"$assets/$name-v$version.bin.gz"
    rm -f "$index" "$index.source.json"
    if [ "$name" = france-history ]; then
        # Même contenu, même archive : ni dates, ni propriétaire, ni droits
        # qui dépendraient de la machine.
        tar -C "$WORK" --sort=name --mtime='2020-01-01 00:00Z' --owner=0 --group=0 --numeric-owner --mode='u=rwX,go=rX' \
            --exclude='*.part' --exclude='*.part.json' --exclude='*.tmp' -cf "$assets/$STATE" historique
    fi
done

if [ -z "$(ls -A "$assets")" ]; then
    echo "aucun fichier à publier" >&2
    exit 1
fi
(cd "$assets" && sha256sum -- * >SHA256SUMS)
log "fichiers prêts dans $assets"
(cd "$assets" && du -h -- *) >&2

if [ "$DRY_RUN" = 1 ]; then
    exit 0
fi

ban=$(jq -r '.files["adresses-france.csv.gz"].last_modified // "date inconnue"' "$WORK/ban/manifest.json" 2>/dev/null || echo "date inconnue")
notes=$WORK/notes.md
cat >"$notes" <<EOF
Données prêtes à l'emploi, régénérées chaque semaine. Dernière publication : $(date -u +%F), avec la BAN du $ban.

- \`france-vN.bin.gz\` et \`france-history-vN.bin.gz\` : index de la France entière, sans et avec les adresses disparues (\`N\` : version du format d'index), que télécharge \`banlite update --prebuilt\`, avec \`--history\` pour le second.
- \`$STATE\` : le dossier de l'historique des adresses disparues, à extraire pour le poursuivre sans reparcourir les publications archivées (voir docs/HISTORIQUE.md).
- \`SHA256SUMS\` : empreintes des fichiers de la dernière publication.

Sources : [Base Adresse Nationale](https://adresse.data.gouv.fr) (Licence Ouverte 2.0) et découpage administratif d'Etalab.
EOF

if ! gh release view "$TAG" >/dev/null 2>&1; then
    log "création de la release $TAG"
    gh release create "$TAG" --title "Index et historique prêts à l'emploi" --notes-file "$notes" --latest=false
fi

# Empreinte d'un fichier, par son nom exact, dans une liste d'empreintes.
sum_of() { awk -v name="$1" '$2 == name { print $1 }' "$2"; }

old=$WORK/SHA256SUMS.old
rm -f "$old"
if is_published SHA256SUMS; then
    gh release download "$TAG" -p SHA256SUMS -O "$old"
fi
for file in "$assets"/*; do
    name=$(basename "$file")
    [ "$name" = SHA256SUMS ] && continue
    if is_published "$name" && [ -f "$old" ] && [ "$(sum_of "$name" "$old")" = "$(sum_of "$name" "$assets/SHA256SUMS")" ]; then
        log "$name : inchangé"
        continue
    fi
    log "$name : envoi"
    gh release upload "$TAG" "$file" --clobber
done
# Un fichier publié que cette fois n'a pas refait garde son empreinte.
if [ -f "$old" ]; then
    while read -r sum name; do
        if [ ! -e "$assets/$name" ] && is_published "$name"; then
            echo "$sum  $name"
        fi
    done <"$old" >>"$assets/SHA256SUMS"
    sort -k2 -o "$assets/SHA256SUMS" "$assets/SHA256SUMS"
fi
gh release upload "$TAG" "$assets/SHA256SUMS" --clobber
gh release edit "$TAG" --notes-file "$notes" >/dev/null
log "publié dans la release $TAG"
