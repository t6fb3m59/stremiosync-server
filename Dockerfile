# syntax=docker/dockerfile:1
# StremioSync server image: static Rust (musl) binary on Alpine, non-root, with a built-in healthcheck.
# Serves plain HTTP + WebSocket on port 47801 only. TLS and everything else in front of it
# is up to you (Stremio itself only connects to wss:// with a trusted certificate).

FROM --platform=$BUILDPLATFORM tonistiigi/xx:1.10.0 AS xx

# Cross-compiles natively for each target platform with xx (no emulation needed).
FROM --platform=$BUILDPLATFORM rust:1.100-alpine3.24 AS build
COPY --from=xx / /
RUN apk add --no-cache clang lld
ARG TARGETPLATFORM
RUN xx-apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY src/ src/
# empty = the version in Cargo.toml; release builds pass the git tag (a leading "v" is dropped)
ARG VERSION=
# per-platform caches: the platforms build in parallel and would otherwise unpack the same crates at once
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=stremiosync-registry-$TARGETPLATFORM \
    --mount=type=cache,target=/src/target,id=stremiosync-target-$TARGETPLATFORM \
    STREMIOSYNC_VERSION="${VERSION#v}" xx-cargo build --release --locked && \
    bin="target/$(xx-cargo --print-target-triple)/release/stremiosync-server" && \
    xx-verify --static "$bin" && \
    cp "$bin" /stremiosync-server && \
    mkdir /data

FROM alpine:3.25
ARG VERSION=
LABEL org.opencontainers.image.title="StremioSync server" \
      org.opencontainers.image.description="Watch-together rooms for the StremioSync Stremio Enhanced plugin" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later" \
      org.opencontainers.image.authors="LogicalKarma" \
      org.opencontainers.image.version="${VERSION}"
COPY --from=build /stremiosync-server /usr/local/bin/stremiosync-server
# for STREMIOSYNC_STATE_FILE: mount a volume here
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
ENV STREMIOSYNC_LISTEN=:47801
EXPOSE 47801/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["stremiosync-server", "healthcheck"]
ENTRYPOINT ["stremiosync-server"]
