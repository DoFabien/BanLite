#!/usr/bin/env bash
# Débit et latences sous charge pour plusieurs niveaux de concurrence.
# Usage : bench/run_load.sh ADRESSE [CONCURRENCES…]
# Exemple : bench/run_load.sh 127.0.0.1:7979 1 8 32 64
set -euo pipefail
addr=${1:?adresse du serveur (hôte:port)}
shift
levels=("${@:-1 4 16 64}")
cd "$(dirname "$0")/.."
for c in ${levels[*]}; do
    target/release/banlite-bench load --addr "$addr" --queries bench/queries/france.tsv \
        --concurrency "$c" --duration "${DURATION:-20}" --warmup "${WARMUP:-3}"
done
