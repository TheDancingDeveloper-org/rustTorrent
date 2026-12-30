# syntax=docker/dockerfile:1
# Multi-stage build: compile rtbit with webui from source, output minimal scratch image.

FROM rust:1.101.0-alpine AS builder

RUN apk update && apk add clang lld npm pkgconf musl-dev openssl-dev openssl-libs-static curl git

# cargo-auditable embeds the dependency tree in the binary (.dep-v0 section) so
# Trivy and secscan can report Rust crate CVEs for /bin/rtbit (WI-5589).
# Install before COPY . /src/ so source edits don't invalidate this layer.
ARG CARGO_AUDITABLE_VERSION=0.7.8
RUN --mount=type=cache,target=/usr/local/cargo/registry/cache \
    --mount=type=cache,target=/usr/local/cargo/registry/index \
    cargo install cargo-auditable --version "${CARGO_AUDITABLE_VERSION}" --locked

COPY . /src/
WORKDIR /src/

ENV OPENSSL_STATIC=1

ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/git/db \
    --mount=type=cache,target=/usr/local/cargo/registry/cache \
    --mount=type=cache,target=/usr/local/cargo/registry/index \
    --mount=type=cache,id=rtbit-target-${TARGETARCH},target=/src/target,sharing=locked \
    cargo auditable build --profile release-github && \
    cp target/release-github/rtbit /bin/rtbit

# ---

# Alpine 3.24, pinned by multi-arch index digest (linuxserver build dc54c405-ls22,
# 2026-12-13). 3.21 is end of life (WI-5589). Bump the tag and digest together.
FROM lscr.io/linuxserver/baseimage-alpine:3.25@sha256:3f24289803ab07ed1a6326031e1580dd8ee3770b0f4731d3b75e3549805202fa

# Pick up security fixes published after the base image was built.
RUN apk upgrade --no-cache

LABEL org.opencontainers.image.source="https://github.com/TheDancingDeveloper-org/rustTorrent"
LABEL org.opencontainers.image.url="https://github.com/TheDancingDeveloper-org/rustTorrent"
LABEL org.opencontainers.image.title="rustTorrent"
LABEL org.opencontainers.image.description="A modern BitTorrent client written in Rust"

COPY --from=builder /bin/rtbit /bin/rtbit
COPY root/ /

RUN mkdir -p /home/rtbit/db /home/rtbit/cache /home/rtbit/downloads /home/rtbit/completed

WORKDIR /home/rtbit

ENV HOME=/home/rtbit
ENV XDG_DATA_HOME=/home/rtbit/db
ENV XDG_CACHE_HOME=/home/rtbit/cache
ENV RTBIT_HTTP_API_LISTEN_ADDR=0.0.0.0:3030
ENV RTBIT_LISTEN_PORT=4240
ENV RTBIT_DOWNLOAD_FOLDER=/home/rtbit/downloads

VOLUME /home/rtbit/db
VOLUME /home/rtbit/cache
VOLUME /home/rtbit/downloads
VOLUME /home/rtbit/completed

EXPOSE 3030
EXPOSE 4240

# Liveness probe against the unauthenticated /healthz route. The port is taken
# from RTBIT_HTTP_API_LISTEN_ADDR so an overridden listen address still probes
# the right socket. Needs the /healthz route registered in the HTTP API router.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD wget -q -O /dev/null "http://127.0.0.1:${RTBIT_HTTP_API_LISTEN_ADDR##*:}/healthz"
