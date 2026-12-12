#!/usr/bin/env python3
"""Autocomplétion sur préfixe très court, comparée entre deux serveurs.

On reprend les requêtes du jeu « proximite » (numéro et voie, sans commune),
dont on tronque le dernier mot à N lettres, et on compte les réponses dont
l'identifiant est celui attendu, avec et sans le point de référence.

Usage : short_prefix.py REQUÊTES.tsv N SERVEUR [SERVEUR…]
  (ex. short_prefix.py bench/queries/france.tsv 2 127.0.0.1:7979)
Variable PAS : une requête sur PAS (défaut 5). Les erreurs HTTP comptent
comme des échecs et sont affichées.
"""
import csv, json, os, sys, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor

queries, n, servers = sys.argv[1], int(sys.argv[2]), sys.argv[3:]
step = int(os.environ.get("PAS", "5"))

rows = []
with open(queries, newline="") as f:
    for r in csv.reader(f, delimiter="\t", quoting=csv.QUOTE_NONE):
        if r[0] != "proximite":
            continue
        words = r[2].split()
        if len(words[-1]) <= n:
            continue
        words[-1] = words[-1][:n]
        rows.append((" ".join(words), r[3], r[4], r[7]))
rows = rows[::step]


ERROR = object()


def top_id(server, q, lat, lon, point):
    params = {"q": q, "limit": 1, "autocomplete": 1}
    if point:
        params.update(lat=lat, lon=lon)
    url = f"http://{server}/search?" + urllib.parse.urlencode(params)
    try:
        with urllib.request.urlopen(url, timeout=30) as resp:
            features = json.load(resp)["features"]
    except (OSError, ValueError, KeyError):
        return ERROR
    return features[0]["properties"]["id"] if features else None


def check(row):
    q, lat, lon, expected = row
    return [top_id(s, q, lat, lon, p) for s in servers for p in (False, True)], expected


with ThreadPoolExecutor(12) as pool:
    results = list(pool.map(check, rows))
print(f"{n} lettres, {len(rows)} requêtes")
for i, s in enumerate(servers):
    stats = []
    for k in (0, 1):
        got = [(ids[2 * i + k], exp) for ids, exp in results]
        ok = sum(g == exp for g, exp in got)
        errors = sum(g is ERROR for g, _ in got)
        stats.append(f"{100 * ok / len(rows):.1f} %" + (f" ({errors} erreurs)" if errors else ""))
    print(f"  {s} : sans point {stats[0]}, avec point {stats[1]}")
