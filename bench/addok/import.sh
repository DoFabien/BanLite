#!/usr/bin/env bash
# Installation addok de bout en bout, depuis l'export officiel de la BAN, avec
# les images officielles : Redis vide, `addok batch` puis `addok ngrams`, comme
# le fait la chaîne de production de la BAN pour construire son bundle.
# Mesure la durée de chaque étape et la mémoire maximale de Redis.
#
# Usage : bench/addok/import.sh [FICHIER.ndjson.gz]
# Par défaut : data/addok-import/adresses-addok-france.ndjson.gz, téléchargé
# depuis https://adresse.data.gouv.fr/data/ban/adresses/latest/addok/
# Résultat dans data/addok-import/out (ou ADDOK_IMPORT_OUT) : addok.db, dump.rdb, servis par
# docker-compose.yml avec ADDOK_DATA=../../data/addok-import/out.
set -euo pipefail
root=$(realpath "$(dirname "$0")/../..")
input=$(realpath "${1:-$root/data/addok-import/adresses-addok-france.ndjson.gz}")
out=$(realpath -m "${ADDOK_IMPORT_OUT:-$root/data/addok-import/out}")
cd "$root"
net=banaddokimport
redis=banaddokimport-redis

# Le conteneur n'a pas pipefail : un fichier tronqué passerait pour vide.
gzip -t "$input"
mkdir -p "$out"
# Le conteneur Redis s'approprie le dossier : nettoyage par Docker.
docker run --rm -v "$out:/data" --entrypoint rm etalab/addok-redis -f /data/addok.db /data/dump.rdb

docker rm -f "$redis" >/dev/null 2>&1 || true
docker network create "$net" >/dev/null 2>&1 || true
trap 'docker rm -f "$redis" >/dev/null 2>&1; docker network rm "$net" >/dev/null 2>&1 || true' EXIT
docker run -d --name "$redis" --network "$net" -v "$out:/data" etalab/addok-redis >/dev/null

addok() {
    # Configuration du bundle, base SQLite dans le dossier de sortie. Le
    # fichier d'entrée est monté sous un nom fixe.
    docker run --rm --network "$net" -e REDIS_HOST="$redis" \
        -v "$PWD/bench/addok/addok.conf:/etc/addok/addok.conf:ro" \
        -v "$out:/data" -v "$input:/in/input.ndjson.gz:ro" \
        --entrypoint sh etalab/addok -c \
        "cp /etc/addok/addok.conf /etc/addok/addok.patched.conf && echo \"SQLITE_DB_PATH = '/data/addok.db'\" >> /etc/addok/addok.patched.conf && $1"
}

t0=$(date +%s)
addok "zcat /in/input.ndjson.gz | addok batch"
t1=$(date +%s)
addok "addok ngrams"
t2=$(date +%s)
docker exec "$redis" redis-cli save >/dev/null
t3=$(date +%s)

peak=$(docker exec "$redis" redis-cli info memory | tr -d '\r' | grep '^used_memory_peak:' | cut -d: -f2)
echo "addok batch : $((t1 - t0)) s, addok ngrams : $((t2 - t1)) s, sauvegarde Redis : $((t3 - t2)) s, total $((t3 - t0)) s"
echo "mémoire Redis maximale : $((peak / 1024 / 1024)) Mio"
ls -la "$out"
