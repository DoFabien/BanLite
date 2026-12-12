#!/bin/sh
# Démarrage du conteneur : télécharge la BAN et construit l'index s'il n'est
# pas encore dans le volume (ou à chaque démarrage avec BAN_UPDATE_ON_START=1),
# puis sert l'API. Le téléchargement se règle avec les variables de `update`
# (BAN_AREAS, BAN_WITH_IDS, BAN_HISTORY, BAN_BASE_URL, BAN_COMMUNES_URL…) ;
# avec BAN_PREBUILT=1, c'est l'index déjà construit qui est téléchargé.
#
# Avec des arguments, lance plutôt cette commande de banlite :
#   docker run … banlite search /data/index.bin "8 bd du port amiens"
set -eu

if [ "$#" -gt 0 ]; then
    exec banlite "$@"
fi

# Un booléen comme ceux de banlite, majuscules comprises ; une autre valeur
# est refusée plutôt que prise pour « non ».
case "$(printf %s "${BAN_UPDATE_ON_START:-0}" | tr '[:upper:]' '[:lower:]')" in
    1 | true | yes | on | oui) update_on_start=1 ;;
    0 | false | no | off | non | "") update_on_start=0 ;;
    *)
        echo "BAN_UPDATE_ON_START : booléen attendu (1, true, yes ou on ; 0, false, no ou off)." >&2
        exit 1
        ;;
esac

if [ ! -f "$BAN_INDEX" ] || [ "$update_on_start" = 1 ]; then
    if ! banlite update -o "$BAN_INDEX"; then
        if [ ! -f "$BAN_INDEX" ]; then
            echo "Pas d'index, et téléchargement ou construction impossible." >&2
            exit 1
        fi
        echo "Mise à jour impossible : l'index existant est servi." >&2
    fi
fi

# serve lit BAN_INDEX, BAN_ADDR, BAN_THREADS, BAN_SLEEP_AFTER_HOURS,
# BAN_UPDATE_EVERY_DAYS et, pour ses mises à jour, les mêmes variables que
# update.
exec banlite serve
