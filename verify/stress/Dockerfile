# Docker image for cgroup-isolated arks overload, saturation, and chaos stress tests.
#
# Pulls the exact released `arks` binary from ARKS_IMAGE (default:
# ghcr.io/modootoday/arks:1.2.0) and pairs it with stock `git` (for controlled
# comparison + post-storm `git fsck --full --strict` integrity verification),
# Python 3, OpenSSH client, curl, and procps.
#
# To benchmark a locally built binary instead, bind-mount it at runtime:
#   -v /path/to/target/release/arks:/usr/local/bin/arks:ro
#
# Cite: .spec/sot/stress-overload-verification.sot.md

ARG ARKS_IMAGE=ghcr.io/modootoday/arks:1.2.0
FROM ${ARKS_IMAGE} AS arks_release

FROM ubuntu:24.04

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        git \
        openssh-client \
        procps \
        python3 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=arks_release /usr/local/bin/arks /usr/local/bin/arks
RUN chmod 0755 /usr/local/bin/arks

WORKDIR /stress
COPY stress_runner.py /stress/stress_runner.py
RUN chmod 0755 /stress/stress_runner.py

ENTRYPOINT ["python3", "/stress/stress_runner.py"]
