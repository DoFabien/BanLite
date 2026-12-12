# syntax=docker/dockerfile:1
#
# Géocodeur BAN. Au premier démarrage, le conteneur télécharge la BAN et
# communes.json, construit l'index dans le volume /data (ou y met l'index
# déjà construit, avec BAN_PREBUILT), puis sert l'API (port 7979). En
# option, il cherche les mises à jour de la BAN tous les N jours
# (BAN_UPDATE_EVERY_DAYS), libère sa mémoire après N heures sans requête
# (BAN_SLEEP_AFTER_HOURS) et tient l'historique des adresses disparues
# (BAN_HISTORY). Voir docs/DOCKER.md.

FROM rust:1.100-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin banlite \
    && cp target/release/banlite /usr/local/bin/

FROM debian:trixie-slim
LABEL org.opencontainers.image.title="banlite" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.description="Géocodeur et géocodeur inverse pour la Base Adresse Nationale (BAN), compatible avec l'API d'addok"
# tini relaie les signaux pendant le téléchargement et la construction.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tini \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /data ban \
    && mkdir /data \
    && chown ban:ban /data
COPY --from=build /usr/local/bin/banlite /usr/local/bin/
COPY docker/entrypoint.sh /usr/local/bin/docker-entrypoint
USER ban
WORKDIR /data
ENV BAN_DATA_DIR=/data/ban \
    BAN_HISTORY_DIR=/data/historique \
    BAN_INDEX=/data/index.bin \
    BAN_ADDR=0.0.0.0:7979 \
    BAN_UPDATE_EVERY_DAYS=0 \
    BAN_SLEEP_AFTER_HOURS=0
VOLUME /data
EXPOSE 7979
# Sonde de vie (/health, qui ne réveille pas un index en veille). Le premier
# démarrage télécharge la BAN et construit l'index avant de servir : la
# sonde ne compte pas ses échecs pendant ce temps.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30m --retries=3 \
    CMD ["banlite", "health"]
ENTRYPOINT ["tini", "--", "docker-entrypoint"]
