# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM ghcr.io/jdx/mise:2026.12.1@sha256:df1e7a7765524120a3a86ae2902181f2fa0eccdc302622c83676714ab4ce2c1c AS mise
FROM --platform=$BUILDPLATFORM alpine:3.22 AS packages
# mise runs on the builder. Alpine's world file contains package names and
# constraints, so apk can resolve the same selection on the 32-bit target.
RUN --mount=from=mise,source=/usr/local/bin/mise,target=/usr/local/bin/mise \
    --mount=type=bind,source=mise.i386-smoke.toml,target=/etc/mise/config.toml \
    mise -y bootstrap packages apply --manager apk

FROM alpine:3.22
RUN --mount=from=packages,source=/etc/apk/world,target=/tmp/fixture-world \
    xargs apk add --no-cache < /tmp/fixture-world
