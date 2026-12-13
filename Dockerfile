# SPDX-License-Identifier: AGPL-3.0-only
# Multi-stage build: cargo-chef caches dependencies, the final image is distroless and non-root.
# Multi-arch: docker buildx build --platform linux/amd64,linux/arm64 -t rankd .

FROM rust:1-bookworm AS chef
RUN cargo install cargo-chef --locked && apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
# Compile-time checked queries use the committed .sqlx metadata (no database needed).
ENV SQLX_OFFLINE=true
RUN cargo build --release --locked --bin rankd \
    && mkdir -p /out/data && cp target/release/rankd /out/rankd

FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.title="Rankd" \
      org.opencontainers.image.description="Self-hosted movie and TV diary" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
COPY --from=builder /out/rankd /usr/local/bin/rankd
COPY --from=builder --chown=65532:65532 /out/data /data
ENV BIND_ADDR=0.0.0.0:8091 \
    DATABASE_URL=sqlite:///data/rankd.db \
    DATA_DIR=/data \
    RUST_LOG=info
VOLUME ["/data"]
# The base image's home directory is private to UID 65532: start from a neutral directory
# so `.env` lookup works whatever `user:` compose runs the container as.
WORKDIR /
EXPOSE 8091
USER 65532:65532
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 CMD ["/usr/local/bin/rankd", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/rankd"]
