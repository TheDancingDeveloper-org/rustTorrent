# syntax=docker/dockerfile:1
# Multi-stage build: compile rtbit with webui from source, output minimal scratch image.

FROM --platform=$BUILDPLATFORM node:24-alpine AS webui-builder

WORKDIR /webui
COPY crates/librtbit/webui/package.json crates/librtbit/webui/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm \
    npm ci --no-audit --no-fund
COPY crates/librtbit/webui/ ./
RUN npm run build

# ---

FROM rust:1.101.0-alpine AS builder

RUN apk update && apk add clang lld pkgconf musl-dev openssl-dev openssl-libs-static curl git xz

# cargo-auditable embeds the dependency tree in the binary (.dep-v0 section) so
# Trivy and secscan can report Rust crate CVEs for /bin/rtbit (WI-5589).
# Install the pinned, checksum-verified prebuilt musl binary before COPY . /src/
# so source edits don't invalidate this layer and cold builds skip compiling it.
ARG CARGO_AUDITABLE_VERSION=0.7.8
ARG TARGETARCH
RUN set -eux; \
    case "${TARGETARCH}" in \
        amd64) target="x86_64-unknown-linux-musl"; sha256="6de0005fc0d414551da45d679bca258565d521ff8ee51c9da10ceed6b957a033" ;; \
        arm64) target="aarch64-unknown-linux-musl"; sha256="3a84e9242f1309e519e7eeb941e08c7857ca62ce663913c222a73481120461a5" ;; \
        *) echo "Unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    url="https://github.com/rust-secure-code/cargo-auditable/releases/download/v${CARGO_AUDITABLE_VERSION}/cargo-auditable-${target}.tar.xz"; \
    tmp="$(mktemp -d)"; \
    curl -fsSL "$url" -o "$tmp/cargo-auditable.tar.xz"; \
    echo "${sha256}  $tmp/cargo-auditable.tar.xz" | sha256sum -c -; \
    tar -xJf "$tmp/cargo-auditable.tar.xz" -C "$tmp"; \
    install -m 0755 "$(find "$tmp" -type f -name cargo-auditable | head -n 1)" /usr/local/cargo/bin/cargo-auditable; \
    rm -rf "$tmp"; \
    cargo auditable --version

COPY . /src/
COPY --from=webui-builder /webui/dist /src/crates/librtbit/webui/dist
WORKDIR /src/

ENV OPENSSL_STATIC=1
ENV RUSTFLAGS="-C linker=clang -C link-arg=-fuse-ld=lld"
ENV RTBIT_SKIP_WEBUI_BUILD=1

RUN --mount=type=cache,target=/usr/local/cargo/git/db \
    --mount=type=cache,target=/usr/local/cargo/registry/cache \
    --mount=type=cache,target=/usr/local/cargo/registry/index \
    cargo auditable build --profile release-github && \
    cp target/release-github/rtbit /bin/rtbit

# ---

# Alpine 3.24, pinned by multi-arch index digest (linuxserver build dc54c405-ls22,
# 2026-12-13). 3.21 is end of life (WI-5589). Bump the tag and digest together.
FROM lscr.io/linuxserver/baseimage-alpine:3.25@sha256:183f330711b9265b94394562317df6b0cf33a676277fce85c5e1b4d7d2a7c4ab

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
