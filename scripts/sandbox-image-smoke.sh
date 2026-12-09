#!/usr/bin/env bash
# Smoke test a sandbox image: reserve a sandbox, start a real worker, and
# require the worker to become ready. Runs only on a native host architecture
# because bwrap cannot complete its mount syscalls under emulation.
#
# Usage: scripts/sandbox-image-smoke.sh <image-ref> [expected-arch: amd64|arm64]
set -euo pipefail

usage() {
    echo "usage: $0 <image-ref> [expected-arch: amd64|arm64]" >&2
    exit 2
}

image="${1:-}"
expected_arch="${2:-}"
if [ -z "$image" ]; then
    usage
fi

host_arch="$(uname -m)"
case "$host_arch" in
    aarch64 | arm64) host_arch=arm64 ;;
    x86_64 | amd64) host_arch=amd64 ;;
    *)
        echo "unsupported host architecture: $host_arch" >&2
        exit 1
        ;;
esac

if [ -n "$expected_arch" ]; then
    case "$expected_arch" in
        amd64 | arm64) ;;
        *)
            echo "expected-arch must be amd64 or arm64, got: $expected_arch" >&2
            exit 2
            ;;
    esac
    if [ "$expected_arch" != "$host_arch" ]; then
        echo "expected $expected_arch but host is $host_arch; run the smoke on a native runner" >&2
        exit 1
    fi
fi

if ! image_arch="$(docker image inspect --format '{{.Architecture}}' "$image" 2>/dev/null)"; then
    echo "image is not available locally: $image (pull it first)" >&2
    exit 1
fi
case "$image_arch" in
    aarch64 | arm64) image_arch=arm64 ;;
    x86_64 | amd64) image_arch=amd64 ;;
    *)
        echo "unsupported image architecture: $image_arch" >&2
        exit 1
        ;;
esac
if [ "$image_arch" != "$host_arch" ]; then
    echo "image architecture $image_arch does not match host $host_arch; refusing to smoke through emulation" >&2
    exit 1
fi

token="$(openssl rand -hex 32)"
sandbox_id="sbx_$(openssl rand -hex 16)"
container="peri-sandbox-smoke-$$-${RANDOM}"
tmpdir="$(mktemp -d)"
response_file="$tmpdir/response.json"
container_started=false

cleanup() {
    status=$?
    if [ "$status" -ne 0 ] && [ "$container_started" = true ]; then
        echo "--- docker logs $container ---" >&2
        docker logs "$container" >&2 || true
    fi
    if [ "$container_started" = true ]; then
        docker rm -f "$container" >/dev/null 2>&1 || true
    fi
    rm -rf "$tmpdir"
    exit "$status"
}
trap cleanup EXIT

echo "starting $image ($image_arch) as $container"
docker run -d --name "$container" \
    --security-opt seccomp=unconfined \
    --security-opt apparmor=unconfined \
    --security-opt systempaths=unconfined \
    --security-opt no-new-privileges \
    -p 127.0.0.1::8081 \
    -e PERI_SWARM_BUN_BIND=0.0.0.0:8081 \
    -e PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1 \
    -e "PERI_SWARM_BUN_TOKEN=$token" \
    "$image" >/dev/null
container_started=true

port="$(docker port "$container" 8081/tcp | head -n 1 | sed 's/.*://')"
if [ -z "$port" ]; then
    echo "could not resolve the host port for 8081/tcp" >&2
    exit 1
fi
base_url="http://127.0.0.1:${port}"

deadline=$((SECONDS + 60))
ready=false
while [ "$SECONDS" -lt "$deadline" ]; do
    if [ "$(docker inspect --format '{{.State.Running}}' "$container" 2>/dev/null)" != "true" ]; then
        echo "container exited before /healthz became ready" >&2
        exit 1
    fi
    if curl -fsS --connect-timeout 5 --max-time 10 "${base_url}/healthz" >/dev/null 2>&1; then
        ready=true
        break
    fi
    sleep 1
done
if [ "$ready" != true ]; then
    echo "timed out waiting for ${base_url}/healthz" >&2
    exit 1
fi

fail_response() {
    echo "$1 returned HTTP $2 (expected $3)" >&2
    if [ -s "$response_file" ]; then
        echo "response body:" >&2
        cat "$response_file" >&2
        echo >&2
    fi
    exit 1
}

curl_auth() {
    method="$1"
    path="$2"
    body="${3:-}"
    if [ -n "$body" ]; then
        curl -sS --connect-timeout 5 --max-time 120 -o "$response_file" -w '%{http_code}' \
            -X "$method" \
            -H "Authorization: Bearer $token" \
            -H 'Content-Type: application/json' \
            --data "$body" \
            "${base_url}${path}"
    else
        curl -sS --connect-timeout 5 --max-time 120 -o "$response_file" -w '%{http_code}' \
            -X "$method" \
            -H "Authorization: Bearer $token" \
            "${base_url}${path}"
    fi
}

status="$(curl_auth PUT "/v1/sandboxes/${sandbox_id}" '{"profile":"default"}')"
if [ "$status" != "201" ]; then
    fail_response "PUT /v1/sandboxes/${sandbox_id}" "$status" "201"
fi

status="$(curl_auth POST "/v1/sandboxes/${sandbox_id}/start")"
if [ "$status" != "200" ]; then
    fail_response "POST /v1/sandboxes/${sandbox_id}/start" "$status" "200"
fi
if ! grep -Eq '"state"[[:space:]]*:[[:space:]]*"ready"' "$response_file"; then
    echo "start response is not ready:" >&2
    cat "$response_file" >&2
    echo >&2
    exit 1
fi

logged=false
for _ in $(seq 1 15); do
    if docker logs "$container" 2>&1 | grep -Fq 'sandbox worker is ready'; then
        logged=true
        break
    fi
    sleep 1
done
if [ "$logged" != true ]; then
    echo "container logs do not contain 'sandbox worker is ready'" >&2
    exit 1
fi

echo "sandbox image smoke passed: $image ($image_arch)"
