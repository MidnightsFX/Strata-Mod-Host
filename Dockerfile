FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY static static
RUN cargo build --release --locked

FROM debian:bookworm-slim
# Sign-in calls to Steam, Discord and GitHub check their certificates against the system's roots.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 strata-mod-host \
    && mkdir -p /packages /data /config \
    && chown strata-mod-host /packages /data
COPY --from=build /src/target/release/strata-mod-host /usr/local/bin/strata-mod-host
USER strata-mod-host
# Strata Mod Host reads ./strata-mod-host.yaml when it exists, so a config mounted at
# /config/strata-mod-host.yaml is used.
WORKDIR /config
ENV STRATA_MOD_HOST_BIND_ADDRESS=0.0.0.0 \
    STRATA_MOD_HOST_PACKAGES_DIR=/packages \
    STRATA_MOD_HOST_DATA_DIR=/data
VOLUME ["/packages", "/data"]
EXPOSE 8080
ENTRYPOINT ["strata-mod-host"]
