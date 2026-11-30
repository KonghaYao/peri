# peri-swarm-mini: one container for a single-node gateway.
#
#   * peri-swarm gateway (spawns the Rivet engine, PostgreSQL stores)
#   * embedded PostgreSQL 17 through the bundled `pgx` binary
#
# Build from the repository root:
#   docker build -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:local .

ARG RUST_IMAGE=rust:1.99.0-bookworm
ARG RUNTIME_IMAGE=debian:trixie-slim
ARG RIVET_ENGINE_IMAGE=rivetdev/engine:latest

# The engine binary only; the mini container runs it as a child of peri-swarm
# (PERI_SWARM_RIVET_ENGINE_SPAWN=always) instead of a separate service.
FROM ${RIVET_ENGINE_IMAGE} AS rivet-engine

# ---------------------------------------------------------------------------
# Gateway binary. Same patched dependency set as deploy/images/Dockerfile.
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS build-peri-swarm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        cmake \
        curl \
        patch \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm \
    && mkdir -p /out \
    && cp target/release/peri-swarm /out/

# ---------------------------------------------------------------------------
# pgx: a single binary that embeds the PostgreSQL 17 installation archive.
#
# The pre-download is deliberate: the crate's build script resolves an exact
# version through the GitHub API only when the archive is not cached, and
# unauthenticated API calls are rate limited. A direct release URL is not.
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS build-pgx

ARG POSTGRESQL_VERSION=17.12.0
ARG TARGETARCH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
    && rm -rf /var/lib/apt/lists/*

RUN case "${TARGETARCH}" in \
        amd64) pg_target=x86_64-unknown-linux-gnu ;; \
        arm64) pg_target=aarch64-unknown-linux-gnu ;; \
        *) echo "unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac \
    && archive="postgresql-${POSTGRESQL_VERSION}-${pg_target}.tar.gz" \
    && base="https://github.com/theseus-rs/postgresql-binaries/releases/download/${POSTGRESQL_VERSION}" \
    && mkdir -p /root/.theseus/postgresql \
    && curl -fsSL --retry 3 -o "/root/.theseus/postgresql/${archive}" "${base}/${archive}" \
    && curl -fsSL --retry 3 -o /tmp/postgresql.sha256 "${base}/${archive}.sha256" \
    && expected=$(awk '{print $1}' /tmp/postgresql.sha256) \
    && actual=$(sha256sum "/root/.theseus/postgresql/${archive}" | awk '{print $1}') \
    && [ -n "$expected" ] && [ "$expected" = "$actual" ]

# The crate treats a bare "17.12.0" as a caret range and would resolve it via
# the GitHub API at build time. An exact "=17.12.0" requirement takes the
# cached-archive path above.
ENV POSTGRESQL_VERSION="=${POSTGRESQL_VERSION}"

WORKDIR /src
COPY deploy/peri-swarm-mini/pgx ./

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/deploy/peri-swarm-mini/pgx/target \
    cargo build --locked --release \
    && mkdir -p /out \
    && cp target/release/pgx /out/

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
COPY --from=rivet-engine /usr/bin/rivet-engine /usr/local/bin/rivet-engine
COPY deploy/peri-swarm-mini/entrypoint.sh /usr/local/bin/peri-swarm-mini-entrypoint.sh

RUN chmod 0755 \
        /usr/local/bin/peri-swarm \
        /usr/local/bin/pgx \
        /usr/local/bin/rivet-engine \
        /usr/local/bin/peri-swarm-mini-entrypoint.sh

USER 10001:10001
ENV HOME=/var/lib/peri-swarm-mini \
    RIVET_ENGINE_BINARY_PATH=/usr/local/bin/rivet-engine \
    RIVETKIT_ENGINE_AUTO_DOWNLOAD=0 \
    PERI_SWARM_RIVET_ENGINE_SPAWN=always \
    PERI_SWARM_WORKSPACE_ROOT=/var/lib/peri-swarm-mini/workspace \
    PERI_SWARM_BIND=0.0.0.0:8080 \
    PERI_SWARM_BIND_ALLOW_NON_LOOPBACK=1 \
    PERI_SWARM_STORE_ENGINE=postgres

EXPOSE 8080

HEALTHCHECK --interval=10s --timeout=5s --start-period=120s --retries=12 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-mini-entrypoint.sh"]
