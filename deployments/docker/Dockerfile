# Multi-stage build: dashboard (Node) -> server (Rust) -> minimal runtime.
#
# Build from the repository root:
#   docker build -f deployments/docker/Dockerfile -t puzzle-gateway .

FROM oven/bun:1 AS web
WORKDIR /web
# The repository locks with Bun; --frozen-lockfile makes the image reproducible.
COPY frontend/package.json frontend/bun.lock ./
RUN bun install --frozen-lockfile
COPY frontend/ ./
RUN bun run build

FROM rust:1-slim-bookworm AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# sqlite is vendored and compiled by libsqlite3-sys; a C compiler is already in
# the rust image through build-essential.
RUN cargo build --release --locked -p puzzle-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home puzzle \
    && mkdir -p /data /app/web \
    && chown -R puzzle:puzzle /data /app

COPY --from=build /src/target/release/puzzle-server /usr/local/bin/puzzle-server
COPY --from=web /web/dist /app/web

WORKDIR /app
ENV PUZZLE_DATA_DIR=/data \
    PUZZLE_WEB_DIR=/app/web \
    PUZZLE_BIND=0.0.0.0:9494

USER puzzle
VOLUME ["/data"]
EXPOSE 9494

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS http://127.0.0.1:9494/healthz > /dev/null

ENTRYPOINT ["puzzle-server"]
