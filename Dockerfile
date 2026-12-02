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
RUN useradd --system --uid 10001 modhost \
    && mkdir -p /packages /data /config \
    && chown modhost /packages /data
COPY --from=build /src/target/release/modhost /usr/local/bin/modhost
USER modhost
# modhost reads ./modhost.toml when it exists, so a config mounted at /config/modhost.toml is used.
WORKDIR /config
ENV MODHOST_BIND_ADDRESS=0.0.0.0 \
    MODHOST_PACKAGES_DIR=/packages \
    MODHOST_DATA_DIR=/data
VOLUME ["/packages", "/data"]
EXPOSE 8080
ENTRYPOINT ["modhost"]
