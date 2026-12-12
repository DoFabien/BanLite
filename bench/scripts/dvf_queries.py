#!/usr/bin/env python3
"""Corpus externe : adresses des mutations foncières (DVF géolocalisées).

Les adresses DVF sont saisies par la DGFiP (majuscules, abréviations de type
de voie : RTE, CHE, AV…), indépendamment de la BAN. La position de référence
est le centroïde de la parcelle cadastrale, qui peut être à plusieurs dizaines
de mètres du point d'adresse : on mesure la part de réponses à moins de 100 m.

Usage : dvf_queries.py SORTIE.tsv FICHIERS_DVF.csv.gz…  (≤ 3000 adresses par fichier)
"""
import csv, gzip, random, sys

PER_FILE = 3000
out = open(sys.argv[1], "w", newline="")
w = csv.writer(out, delimiter="\t", lineterminator="\n")
w.writerow(["set", "endpoint", "q", "lat", "lon", "autocomplete", "exp_type", "exp_id", "exp_lon", "exp_lat"])
rng = random.Random(42)
for path in sys.argv[2:]:
    seen, rows = set(), []
    with gzip.open(path, "rt", encoding="utf-8") as f:
        for r in csv.DictReader(f):
            if not (r["adresse_numero"] and r["adresse_nom_voie"] and r["longitude"] and r["latitude"]):
                continue
            q = f'{r["adresse_numero"]}{r["adresse_suffixe"]} {r["adresse_nom_voie"]} {r["code_postal"]} {r["nom_commune"]}'
            if q not in seen:
                seen.add(q)
                rows.append((q, r["longitude"], r["latitude"]))
    rng.shuffle(rows)
    for q, lon, lat in rows[:PER_FILE]:
        w.writerow(["dvf", "search", q, "", "", "0", "housenumber", "", lon, lat])
