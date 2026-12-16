# syntax=docker/dockerfile:1
# peri-swarm-mini: one container for a single-node gateway.
#
#   * peri-swarm gateway (local Mini scheduler and PGBoxDB stores)
#   * verified workflow sidecar and its Node runtime
#   * PGBoxDB CLI, engine and base cluster, installed at build time
#
# Build from the repository root:
#   docker build -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:local .
# The default image is Mini without OTLP. To compile OTLP into the same Mini
# binary (still no Rivet, so Mini stays the default mode):
#   docker build --build-arg \
#     PERI_SWARM_BUILD_FEATURES="--no-default-features --features telemetry" \
#     -f deploy/peri-swarm-mini/Dockerfile -t peri-swarm-mini:telemetry .

ARG RUST_IMAGE=debian:bookworm
ARG RUNTIME_IMAGE=debian:trixie-slim
# ---------------------------------------------------------------------------
# Gateway binary. Same patched dependency set as deploy/images/Dockerfile.
# ---------------------------------------------------------------------------
FROM ghcr.io/jdx/mise:2026.12.1@sha256:df1e7a7765524120a3a86ae2902181f2fa0eccdc302622c83676714ab4ce2c1c AS mise

FROM ${RUST_IMAGE} AS build-peri-swarm
COPY --from=mise /usr/local/bin/mise /usr/local/bin/mise
ENV CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup \
    MISE_ENABLE_TOOLS=rust,python,cmake,bun,node MISE_TRUSTED_CONFIG_PATHS=/src
WORKDIR /src
COPY mise.toml mise.lock rust-toolchain.toml ./
RUN --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y bootstrap packages apply --manager apt \
    && rm -rf /var/lib/apt/lists/* \
    && mise install --locked
COPY mise.mini.toml mise.mini.lock ./
RUN export MISE_ENABLE_TOOLS="$MISE_ENABLE_TOOLS,http:pgboxdb" \
    && mise -E mini install --locked http:pgboxdb \
    && cp -a "$(mise -E mini where http:pgboxdb)" /opt/pgboxdb
COPY . .

# Reuse the release's frozen Bun build and Rust-side digest check. Runtime
# resolution looks next to the executable, including on a completely new HOME.
RUN mise exec -- ./scripts/build-workflow-sidecar.sh --out-dir /out \
    && install -m0755 "$(mise which node)" /out/node

# Mini compiles without Rivet and (by default) without OTLP; override with
# `--build-arg PERI_SWARM_BUILD_FEATURES="--no-default-features --features telemetry"`.
ARG PERI_SWARM_BUILD_FEATURES="--no-default-features"

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    mise exec -- ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm $PERI_SWARM_BUILD_FEATURES \
    && mkdir -p /out \
    && cp target/release/peri-swarm /out/

# ---------------------------------------------------------------------------
# Runtime: one container, one user.
# ---------------------------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS peri-swarm-mini

RUN --mount=from=mise,source=/usr/local/bin/mise,target=/usr/local/bin/mise \
    --mount=type=bind,source=deploy/images/mise.toml,target=/etc/mise/config.toml \
    --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y -E mini bootstrap packages apply --manager apt \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 peri \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-swarm-mini \
        --create-home --shell /usr/sbin/nologin peri \
    && mkdir -p /var/lib/peri-swarm-mini/.peri /var/lib/peri-swarm-mini/workspace \
    && chown -R peri:peri /var/lib/peri-swarm-mini \
    && chmod 700 /var/lib/peri-swarm-mini /var/lib/peri-swarm-mini/.peri

# Install the same pinned, native distribution used on bare metal. Keep
# the engine, share files, license and notices alongside the CLI.
COPY --from=build-peri-swarm /opt/pgboxdb /opt/pgboxdb
RUN chmod -R a+rX /opt/pgboxdb \
    && ln -s /opt/pgboxdb/bin/pgboxdb /usr/local/bin/pgboxdb

COPY --from=build-peri-swarm /out/peri-swarm /usr/local/bin/peri-swarm
COPY --from=build-peri-swarm /out/node /usr/local/bin/node
COPY --from=build-peri-swarm /out/peri-resources/ /usr/local/bin/peri-resources/
COPY deploy/peri-swarm-mini/entrypoint.sh /usr/local/bin/peri-swarm-mini-entrypoint.sh

RUN chmod 0755 \
        /usr/local/bin/peri-swarm \
        /usr/local/bin/peri-swarm-mini-entrypoint.sh

USER 10001:10001
ENV HOME=/var/lib/peri-swarm-mini \
    PGBOXDB_HOME=/var/lib/peri-swarm-mini/pgboxdb \
    PERI_SWARM_WORKSPACE_ROOT=/var/lib/peri-swarm-mini/workspace \
    PERI_SWARM_BIND=0.0.0.0:8080 \
    PERI_SWARM_BIND_ALLOW_NON_LOOPBACK=1 \
    PERI_SWARM_STORE_ENGINE=postgres

# Check the actual runtime libraries with the same UID as the service.
RUN pgboxdb version >/dev/null \
    && /opt/pgboxdb/bin/postgres --version >/dev/null \
    && test -s /opt/pgboxdb/share/pgboxdb/base-cluster/global/pg_control \
    && node /usr/local/bin/peri-resources/workflow/*/dist/peri-workflow.js --help >/dev/null

EXPOSE 8080

HEALTHCHECK --interval=10s --timeout=5s --start-period=300s --retries=3 \
    CMD test -f "$HOME/.gateway-ready" && curl --noproxy '*' -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-mini-entrypoint.sh"]
