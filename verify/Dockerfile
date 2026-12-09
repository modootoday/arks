# arks clean-room toolchain image (G65 pin advance: Debian trixie).
# Base: official Rust on Debian trixie + stock apt git (2.47+) and OpenSSH (10.0+, PQ mlkem768x25519-sha256); no host git, no gix.
# Pin must match verify/images.lock.json (toolchain-base digest).
FROM rust:1.99.1-trixie@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07

# openssh-client/server: M16 Sy-4 client SSH loopback fixture (G21) & G65 PQ SSH interop.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        git \
        ca-certificates \
        openssh-client \
        openssh-server \
    && rm -rf /var/lib/apt/lists/* \
    && git --version | tee /etc/arks-stock-git-version.txt \
    && rustc --version | tee /etc/arks-rustc-version.txt \
    && ssh -V 2>&1 | tee /etc/arks-openssh-version.txt \
    && mkdir -p /var/run/sshd

ENV CARGO_BUILD_JOBS=2
WORKDIR /workspace
