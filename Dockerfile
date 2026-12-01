# Multi-stage source build for the self-hosted arks server (`arks serve`).
# End users running the CLI locally should install the native binary instead.
# For prebuilt multi-arch release containers, see deploy/Dockerfile.release.
FROM rust:1.85-slim-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --locked --release -p arks \
    && strip /src/target/release/arks

FROM debian:bookworm-slim AS runtime

LABEL org.opencontainers.image.title="arks" \
      org.opencontainers.image.description="Single-binary Git-compatible CLI and self-hosted Git/Forge server" \
      org.opencontainers.image.url="https://modootoday.github.io/arks/" \
      org.opencontainers.image.source="https://github.com/modootoday/arks" \
      org.opencontainers.image.licenses="Apache-2.0 OR MIT"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 arks \
    && useradd --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin arks \
    && mkdir -p /data/repos \
    && chown -R arks:arks /data

COPY --from=builder /src/target/release/arks /usr/local/bin/arks

USER arks
WORKDIR /data
VOLUME ["/data/repos"]
EXPOSE 8080 2222

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/livez || exit 1

ENTRYPOINT ["/usr/local/bin/arks"]
CMD ["serve", "--root", "/data/repos", "--listen", "0.0.0.0:8080", "--ssh-listen", "0.0.0.0:2222"]
