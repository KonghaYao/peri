# peri-swarm-mini: one container for a single-node gateway.
#
#   * peri-swarm gateway (local Mini scheduler and PostgreSQL stores)
#   * PostgreSQL 18 through the external `pgx` CLI (installed from npm via
#     mise at build time; PostgreSQL and pg_search are downloaded on first
#     start into the data volume)
#
# Build from the repository root:
#   docker build -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:local .

ARG RUST_IMAGE=rust:1.99.0-bookworm
ARG RUNTIME_IMAGE=debian:trixie-slim
# ---------------------------------------------------------------------------
# Gateway binary. Same patched dependency set as deploy/images/Dockerfile.
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS build-peri-swarm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        cmake \
        curl \
        git \
        python3 \
        patch \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm --no-default-features \
    && mkdir -p /out \
    && cp target/release/peri-swarm /out/

# ---------------------------------------------------------------------------
# pgx: the upstream PostgreSQL runner.
#
# pgx is an external tool, not part of the gateway, and its binary carries no
# PostgreSQL archive. On first start it downloads PostgreSQL 18 and the
# pg_search extension and caches them under $HOME/.theseus, which lives on the
# data volume. Only the native pgx binary is copied into the runtime image;
# node and mise stay in this stage.
#
# The installer is downloaded to a file and then executed, so a truncated or
# replaced download is not piped straight into a shell.
# ---------------------------------------------------------------------------
FROM debian:trixie-slim AS build-pgx

ARG MISE_VERSION=2026.10.2

ENV MISE_VERSION="${MISE_VERSION}" \
    MISE_DATA_DIR=/opt/mise/data \
    MISE_CONFIG_DIR=/opt/mise/config \
    MISE_CACHE_DIR=/opt/mise/cache \
    MISE_INSTALL_PATH=/opt/mise/bin/mise \
    MISE_YES=1

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && curl -fsSL --retry 3 -o /tmp/mise-install.sh https://mise.run \
    && sh /tmp/mise-install.sh \
    && rm -f /tmp/mise-install.sh \
    && "${MISE_INSTALL_PATH}" --version

# Pin the tool set here instead of copying mise.toml: the stage only needs the
# npm backend and its node runtime, not the bare-metal tool set.
RUN "${MISE_INSTALL_PATH}" use -g node@22 \
    && "${MISE_INSTALL_PATH}" use -g "npm:@usecontextlayer/pgx@0.3.0"

# mise's npm backend installs with lifecycle scripts disabled, so the package
# postinstall has not fetched the platform binary yet. Running the shim once
# performs that lazy install into <package>/node_modules/.bin_real.
RUN "${MISE_INSTALL_PATH}" exec -- pgx --help >/dev/null

# The npm backend exposes .bin/pgx as a node shim and keeps the executable
# itself under .bin_real/. Copy that file, so the runtime image needs neither
# node nor mise.
RUN set -eu; \
    binary="$(find "${MISE_DATA_DIR}" -path '*/.bin_real/pgx' | head -n 1)"; \
    if [ ! -f "$binary" ]; then \
        echo "pgx native binary not found under ${MISE_DATA_DIR}" >&2; \
        exit 1; \
    fi; \
    mkdir -p /out; \
    install -m 0755 "$binary" /out/pgx; \
    /out/pgx --help >/dev/null

# ---------------------------------------------------------------------------
# Runtime: one container, one user.
# ---------------------------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS peri-swarm-mini

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        ca-certificates \
        curl \
        tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 peri \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-swarm-mini \
        --create-home --shell /usr/sbin/nologin peri \
    && mkdir -p /var/lib/peri-swarm-mini/.peri /var/lib/peri-swarm-mini/workspace \
    && chown -R peri:peri /var/lib/peri-swarm-mini \
    && chmod 700 /var/lib/peri-swarm-mini /var/lib/peri-swarm-mini/.peri

COPY --from=build-peri-swarm /out/peri-swarm /usr/local/bin/peri-swarm
COPY --from=build-pgx /out/pgx /usr/local/bin/pgx
COPY deploy/peri-swarm-mini/entrypoint.sh /usr/local/bin/peri-swarm-mini-entrypoint.sh

RUN chmod 0755 \
        /usr/local/bin/peri-swarm \
        /usr/local/bin/pgx \
        /usr/local/bin/peri-swarm-mini-entrypoint.sh

USER 10001:10001
ENV HOME=/var/lib/peri-swarm-mini \
    PERI_SWARM_WORKSPACE_ROOT=/var/lib/peri-swarm-mini/workspace \
    PERI_SWARM_BIND=0.0.0.0:8080 \
    PERI_SWARM_BIND_ALLOW_NON_LOOPBACK=1 \
    PERI_SWARM_STORE_ENGINE=postgres

EXPOSE 8080

HEALTHCHECK --interval=10s --timeout=5s --start-period=120s --retries=12 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-mini-entrypoint.sh"]
