# Build the patched peri-swarm gateway. The repository pins Rust 1.99.0 and
# requires scripts/cargo-rmcp-patched.sh for the rmcp/hyper-util patches.
FROM rust:1.99.0-bookworm AS rust-build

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

# The target cache mount is not part of the image; copy the binary to /out in
# the same layer.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm \
    && mkdir -p /out \
    && cp target/release/peri-swarm /out/

FROM debian:bookworm-slim AS peri-swarm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 peri \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-swarm \
        --create-home --shell /usr/sbin/nologin peri \
    && mkdir -p /var/lib/peri-swarm/.peri /var/lib/peri-swarm/workspace \
    && chown -R peri:peri /var/lib/peri-swarm \
    && chmod 700 /var/lib/peri-swarm/.peri

COPY --from=rust-build /out/peri-swarm /usr/local/bin/peri-swarm
COPY deploy/images/peri-swarm-entrypoint.sh /usr/local/bin/peri-swarm-entrypoint.sh

RUN chmod 0755 /usr/local/bin/peri-swarm /usr/local/bin/peri-swarm-entrypoint.sh

USER 10001:10001
ENV HOME=/var/lib/peri-swarm
EXPOSE 8080

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-entrypoint.sh"]

# 只有 Vaults overlay 使用此目标；普通镜像不准备私桥目录或读取 TLS 文件。
FROM peri-swarm AS peri-swarm-vaults

USER root
RUN apt-get update \
    && apt-get install -y --no-install-recommends openssl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0700 -o 10001 -g 10001 /run/peri-vault
COPY --chmod=0755 deploy/images/peri-swarm-vaults-entrypoint.sh /usr/local/bin/peri-swarm-vaults-entrypoint.sh

USER 10001:10001
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-vaults-entrypoint.sh"]

# ---------------------------------------------------------------------------
# peri-sandbox: the standalone sandbox executor (Bun swarm service + Peri).
#
# This stage keeps its own Rust build stage so `--target peri-swarm` never
# pays for a second binary and vice versa. Both stages share the BuildKit
# cargo/registry caches above, so a full build compiles the dependency graph
# once per artifact set instead of on every layer invalidation.
# ---------------------------------------------------------------------------
FROM rust:1.99.0-bookworm AS rust-build-peri

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        cmake \
        curl \
        patch \
        pkg-config \
        python3 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

# cargo-rmcp-patched.sh needs python3 (present in the rust image) and the
# vendor patch under patches/. The cache mount stays out of the image; the
# binary is copied to /out in the same layer.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-tui --bin peri \
    && mkdir -p /out \
    && cp target/release/peri /out/

# Debian-based Bun 1.4.5 (Debian trixie). The swarm entry is Bun.serve and
# runs TypeScript source directly, so Node cannot replace it. The Peri binary
# is linked against bookworm glibc and runs forward on trixie.
FROM oven/bun:1.4.5-debian AS peri-sandbox

# bwrap + socat + bash + rg are the Linux sandbox tools: SRT runs
# bwrap, relays the proxy over socat, executes its policy shell with bash and
# scans mandatory-deny paths with ripgrep. git is a workspace tool.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        bubblewrap \
        ca-certificates \
        curl \
        git \
        ripgrep \
        socat \
        tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 perisbx \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-sandbox \
        --create-home --shell /usr/sbin/nologin perisbx \
    && mkdir -p /var/lib/peri-sandbox/s \
    && chown -R 10001:10001 /var/lib/peri-sandbox \
    && chmod 700 /var/lib/peri-sandbox /var/lib/peri-sandbox/s

WORKDIR /app

# bun.lock pins @anthropic-ai/sandbox-runtime to 0.0.81; srtRuntime() rejects
# any other version, so the frozen install is a runtime requirement, not a
# style choice. Scripts are skipped (no install-time side effects) and the
# explicit patch-sdk.mjs run applies the MCP SDK 2.4.0 compatibility patch.
COPY npm-packages/peri-sandbox/package.json npm-packages/peri-sandbox/bun.lock ./
COPY npm-packages/peri-sandbox/scripts ./scripts
RUN bun install --frozen-lockfile --production --ignore-scripts \
    && bun scripts/patch-sdk.mjs

COPY npm-packages/peri-sandbox/src ./src
COPY npm-packages/peri-sandbox/tsconfig.json ./tsconfig.json
COPY --from=rust-build-peri /out/peri /usr/local/bin/peri

RUN chmod 0755 /usr/local/bin/peri

USER 10001:10001
# The sandboxes root is deliberately a single letter: SRT puts its proxy
# sockets in <home>/tmp and the AF_UNIX path limit is 108 bytes. A longer root
# such as /var/lib/peri-sandbox/sandboxes reaches 111 bytes for
# <root>/<sandboxId>/home/tmp/<name>.sock and start fails with
# "Failed to create bridge sockets".
ENV HOME=/var/lib/peri-sandbox \
    PERI_PATH=/usr/local/bin/peri \
    PERI_SANDBOX_PROVIDER=process-group \
    PERI_SWARM_SANDBOXES_ROOT=/var/lib/peri-sandbox/s
EXPOSE 8081

HEALTHCHECK --interval=10s --timeout=5s --start-period=15s --retries=12 \
    CMD curl -fsS http://127.0.0.1:8081/healthz || exit 1

# tini is PID 1 so the Bun service gets SIGTERM and can close every sandbox.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/bun", "run", "/app/src/swarm/main.ts"]

# ---------------------------------------------------------------------------
# peri-sandbox-native: the Rust executor (peri-sandbox-service).
#
# Kept in its own build stage and image target so the existing Bun `peri-sandbox`
# stage, its name and the `default` target stay untouched. The runtime reuses the
# Bun base only for the SRT CLI (`@anthropic-ai/sandbox-runtime` is JavaScript);
# the service and its workers are the single Rust binary.
#
# SRT policy generation is not implemented in the native service yet (task
# contract pending item), so the deployment must provide
# `<sandboxesRoot>/<sandboxId>/policy.json`. The image boots and serves
# /healthz; without a policy, sandbox starts fail with `start_failed`.
# ---------------------------------------------------------------------------
FROM rust:1.99.0-bookworm AS rust-build-peri-sandbox-native

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        cmake \
        curl \
        patch \
        pkg-config \
        python3 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

# Same patch cache, separate artifact: cargo-rmcp-patched.sh needs python3 and
# patches/; the target mount stays out of the image and only /out is copied.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox \
    && mkdir -p /out \
    && cp target/release/peri-sandbox /out/

FROM oven/bun:1.4.5-debian AS peri-sandbox-native

# process-group provider tools: SRT runs bwrap, relays its proxy over socat,
# executes its policy shell with bash and scans mandatory-deny paths with
# ripgrep. git is a workspace tool; tini reaps the service.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        bubblewrap \
        ca-certificates \
        curl \
        git \
        ripgrep \
        socat \
        tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 perisbx \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-sandbox \
        --create-home --shell /usr/sbin/nologin perisbx \
    && mkdir -p /var/lib/peri-sandbox/s \
    && chown -R 10001:10001 /var/lib/peri-sandbox \
    && chmod 700 /var/lib/peri-sandbox /var/lib/peri-sandbox/s

WORKDIR /app

# Only the SRT package tree is needed; the Bun swarm service is not run here.
# `--ignore-scripts` keeps installs free of postinstall side effects.
COPY npm-packages/peri-sandbox/package.json npm-packages/peri-sandbox/bun.lock ./
RUN bun install --frozen-lockfile --production --ignore-scripts

COPY --from=rust-build-peri-sandbox-native /out/peri-sandbox /usr/local/bin/peri-sandbox
COPY deploy/images/peri-sandbox-srt.sh /usr/local/bin/peri-sandbox-srt

RUN chmod 0755 /usr/local/bin/peri-sandbox /usr/local/bin/peri-sandbox-srt

USER 10001:10001
# Same single-letter root as the Bun image: SRT proxy sockets live under
# <home>/tmp and the AF_UNIX path limit is 108 bytes (see the peri-sandbox
# stage above).
ENV HOME=/var/lib/peri-sandbox \
    PERI_SANDBOX_PROVIDER=process-group \
    PERI_SANDBOX_SRT_CLI=/usr/local/bin/peri-sandbox-srt \
    PERI_SWARM_SANDBOXES_ROOT=/var/lib/peri-sandbox/s
EXPOSE 8081

HEALTHCHECK --interval=10s --timeout=5s --start-period=15s --retries=12 \
    CMD curl -fsS http://127.0.0.1:8081/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-sandbox", "serve"]

# 安装候选 Vault SRT patch；预置私桥与出站 CA 的独立挂载点。
FROM peri-sandbox AS peri-sandbox-vaults

USER root
RUN install -d -m 0700 -o 10001 -g 10001 /run/peri-vault /run/peri-vault-ca \
    && bun scripts/patch-srt-vault.mjs
USER 10001:10001

# 保持未传 --target 时的默认产物为普通 sandbox 镜像。
FROM peri-sandbox AS default
