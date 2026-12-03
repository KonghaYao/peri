# syntax=docker/dockerfile:1
FROM ghcr.io/jdx/mise:2026.12.1@sha256:df1e7a7765524120a3a86ae2902181f2fa0eccdc302622c83676714ab4ce2c1c AS mise

FROM debian:bookworm AS rust-build-env
COPY --from=mise /usr/local/bin/mise /usr/local/bin/mise
ENV CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup \
    MISE_ENABLE_TOOLS=rust,python,cmake MISE_TRUSTED_CONFIG_PATHS=/src
WORKDIR /src
COPY mise.toml mise.lock rust-toolchain.toml ./
RUN --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y bootstrap packages apply --manager apt \
    && rm -rf /var/lib/apt/lists/* \
    && mise install --locked
COPY . .

FROM rust-build-env AS rust-build

# The target cache mount is not part of the image; copy the binary to /out in
# the same layer.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    mise exec -- ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-swarm \
    && mkdir -p /out \
    && cp target/release/peri-swarm /out/

FROM debian:bookworm-slim AS peri-swarm

RUN --mount=from=mise,source=/usr/local/bin/mise,target=/usr/local/bin/mise \
    --mount=type=bind,source=deploy/images/mise.toml,target=/etc/mise/config.toml \
    --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y -E gateway bootstrap packages apply --manager apt \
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
RUN --mount=from=mise,source=/usr/local/bin/mise,target=/usr/local/bin/mise \
    --mount=type=bind,source=deploy/images/mise.toml,target=/etc/mise/config.toml \
    --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y -E vault bootstrap packages apply --manager apt \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0700 -o 10001 -g 10001 /run/peri-vault
COPY --chmod=0755 deploy/images/peri-swarm-vaults-entrypoint.sh /usr/local/bin/peri-swarm-vaults-entrypoint.sh

USER 10001:10001
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-swarm-vaults-entrypoint.sh"]

# ---------------------------------------------------------------------------
# peri-sandbox: the Rust service embeds SRT and serves its private Vault socket.
# ---------------------------------------------------------------------------
FROM rust-build-env AS rust-build-peri-sandbox-native

# Same patch cache, separate artifact: cargo-rmcp-patched.sh needs python3 and
# patches/; the target mount stays out of the image and only /out is copied.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    mise exec -- ./scripts/cargo-rmcp-patched.sh build --locked --release -p peri-sandbox \
    && mkdir -p /out \
    && cp target/release/peri-sandbox /out/

FROM debian:trixie-slim AS peri-sandbox

# process-group provider tools: SRT runs bwrap, relays its proxy over socat,
# executes its policy shell with bash and scans mandatory-deny paths with
# ripgrep. git is a workspace tool; tini reaps the service.
RUN --mount=from=mise,source=/usr/local/bin/mise,target=/usr/local/bin/mise \
    --mount=type=bind,source=deploy/images/mise.toml,target=/etc/mise/config.toml \
    --mount=type=bind,source=deploy/images/apt.conf,target=/etc/apt/apt.conf.d/99peri \
    mise -y -E sandbox bootstrap packages apply --manager apt \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 perisbx \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/peri-sandbox \
        --create-home --shell /usr/sbin/nologin perisbx \
    && mkdir -p /var/lib/peri-sandbox/s \
    && chown -R 10001:10001 /var/lib/peri-sandbox \
    && chmod 700 /var/lib/peri-sandbox /var/lib/peri-sandbox/s

COPY --from=rust-build-peri-sandbox-native --chmod=0755 /out/peri-sandbox /usr/local/bin/peri-sandbox

USER 10001:10001
# Keep the state root short to meet the AF_UNIX path limit.
ENV HOME=/var/lib/peri-sandbox \
    PERI_SANDBOX_PROVIDER=process-group \
    PERI_SWARM_SANDBOXES_ROOT=/var/lib/peri-sandbox/s
EXPOSE 8081

HEALTHCHECK --interval=10s --timeout=5s --start-period=15s --retries=12 \
    CMD curl -fsS http://127.0.0.1:8081/healthz || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/peri-sandbox", "serve"]

FROM peri-sandbox AS peri-sandbox-native

FROM peri-sandbox AS peri-sandbox-vaults
USER root
RUN install -d -m 0700 -o 10001 -g 10001 /run/peri-vault /var/lib/peri-sandbox/v
USER 10001:10001
ENV PERI_SANDBOX_VAULT_ROOT=/var/lib/peri-sandbox/v

FROM peri-sandbox AS default
