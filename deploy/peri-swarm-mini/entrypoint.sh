#!/usr/bin/env bash
# peri-swarm-mini entrypoint.
#
# One container hosts the single-node stack:
#   * an embedded PostgreSQL 17 (the pgx binary carries the installation
#     archive; the data directory and password file live on the volume),
#   * the peri-swarm gateway, which spawns its own Rivet engine binary.
#
# PostgreSQL starts first so the gateway can open both stores immediately.
# If either child exits the container stops; SIGTERM drains the gateway before
# PostgreSQL is stopped.
set -Eeuo pipefail

HOME_DIR="${HOME:?HOME must be set}"
PG_DATA_DIR="$HOME_DIR/pg"
PG_INSTALL_DIR="$HOME_DIR/.theseus/postgresql"
PG_PASSWORD_FILE="$HOME_DIR/pg.password"
PG_READY_FILE="$HOME_DIR/pg.ready"
PG_PORT="${PERI_SWARM_MINI_PG_PORT:-5432}"
PG_HOST=127.0.0.1

SETTINGS_SECRET="${PERI_SWARM_SETTINGS_SECRET:-/run/secrets/swarm_settings}"
SETTINGS_PATH="$HOME_DIR/.peri/settings.json"

umask 077
mkdir -p "$HOME_DIR/.peri" "$PG_DATA_DIR" "$PG_INSTALL_DIR" "$HOME_DIR/workspace"

# postgresql_embedded treats an existing installation directory as complete.
# A volume that was interrupted mid-extraction would otherwise fail forever;
# drop a cache that has no runnable postgres binary and extract it again.
shopt -s nullglob
postgres_bins=("$PG_INSTALL_DIR"/*/bin/postgres)
shopt -u nullglob
if [ "${#postgres_bins[@]}" -eq 0 ] || [ ! -x "${postgres_bins[0]}" ]; then
    rm -rf "$PG_INSTALL_DIR"
    mkdir -p "$PG_INSTALL_DIR"
fi

if [ ! -r "$SETTINGS_SECRET" ]; then
    echo "peri-swarm-mini: model settings not readable at $SETTINGS_SECRET" >&2
    echo "peri-swarm-mini: copy config/settings.example.json, fill it in, and mount it as the swarm_settings secret" >&2
    exit 1
fi
BUILD_TMP="$SETTINGS_PATH.tmp.$$"
cp "$SETTINGS_SECRET" "$BUILD_TMP"
chmod 600 "$BUILD_TMP"
mv "$BUILD_TMP" "$SETTINGS_PATH"

# The gateway requires a stable machine id; mini runs exactly one replica, but
# the id still has to survive restarts. Publish a complete file: an interrupted
# first start must not leave an empty machine-id that every later start rejects.
MACHINE_ID_FILE="$HOME_DIR/machine-id"
if [ ! -s "$MACHINE_ID_FILE" ]; then
    tmp="$MACHINE_ID_FILE.tmp.$$"
    if cat /proc/sys/kernel/random/uuid > "$tmp"; then
        chmod 600 "$tmp"
        # Flush the complete file before it becomes visible under its final
        # name, so a power loss cannot publish a half-written id. Durability is
        # best effort: a filesystem without directory fsync must not block
        # startup, and the id is regenerable.
        sync "$tmp" 2>/dev/null || true
        # Hard-link instead of rename: it creates the target only when it is
        # still missing, so a valid id is never replaced. A zero-length file
        # left by a power loss is not valid; drop it so linking can proceed.
        rm -f "$MACHINE_ID_FILE"
        ln "$tmp" "$MACHINE_ID_FILE" 2>/dev/null || true
    fi
    rm -f "$tmp"
    sync "$HOME_DIR" 2>/dev/null || true
fi
MACHINE_ID=$(tr -d '[:space:]' < "$MACHINE_ID_FILE")
case "$MACHINE_ID" in
    ????????-????-????-????-????????????) ;;
    *)
        echo "peri-swarm-mini: invalid machine id in $MACHINE_ID_FILE" >&2
        exit 1
        ;;
esac
export PERI_SWARM_MACHINE_ID="$MACHINE_ID"

SWARM_PID=""
PGX_PID=""

stop_child() {
    local pid="$1" signal="${2:-TERM}"
    [ -n "$pid" ] || return 0
    if ! kill -"$signal" "$pid" 2>/dev/null; then
        wait "$pid" 2>/dev/null || true
        return 0
    fi
    # A child that has already exited stays visible as a zombie until it is
    # reaped, so `kill -0` alone would spin for the whole grace period. Stop
    # waiting as soon as /proc reports the zombie state, then reap it.
    local tries=0 stat=""
    while [ "$tries" -lt 150 ]; do
        kill -0 "$pid" 2>/dev/null || break
        if [ -r "/proc/$pid/stat" ]; then
            read -r stat < "/proc/$pid/stat" || true
            # Strip "pid (comm)" and the following state delimiter; the field
            # after that is the process state.
            stat="${stat##*) }"
            if [ "${stat%% *}" = "Z" ]; then
                break
            fi
        fi
        tries=$((tries + 1))
        sleep 0.2
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid" 2>/dev/null || true
    fi
    wait "$pid" 2>/dev/null || true
}

cleanup() {
    trap - TERM INT EXIT
    # The gateway only runs its drain-and-close path for SIGINT
    # (tokio::signal::ctrl_c); SIGTERM would kill it without closing the stores.
    stop_child "$SWARM_PID" INT
    stop_child "$PGX_PID" TERM
}
trap cleanup EXIT
trap 'cleanup; exit 0' TERM INT

echo "peri-swarm-mini: starting embedded PostgreSQL on $PG_HOST:$PG_PORT"
rm -f "$PG_READY_FILE"
/usr/local/bin/pgx start \
    --data-dir "$PG_DATA_DIR" \
    --installation-dir "$PG_INSTALL_DIR" \
    --password-file "$PG_PASSWORD_FILE" \
    --host "$PG_HOST" \
    --port "$PG_PORT" \
    --database peri_session \
    --database peri_swarm_state \
    --ready-file "$PG_READY_FILE" &
PGX_PID=$!

tries=0
while [ ! -e "$PG_READY_FILE" ]; do
    if ! kill -0 "$PGX_PID" 2>/dev/null; then
        echo "peri-swarm-mini: embedded PostgreSQL exited before becoming ready" >&2
        exit 1
    fi
    tries=$((tries + 1))
    if [ "$tries" -gt 1200 ]; then
        echo "peri-swarm-mini: embedded PostgreSQL was not ready after 600s" >&2
        exit 1
    fi
    sleep 0.5
done
rm -f "$PG_READY_FILE"

PG_PASSWORD=$(tr -d '\r\n' < "$PG_PASSWORD_FILE")
if [ -z "$PG_PASSWORD" ]; then
    echo "peri-swarm-mini: password file $PG_PASSWORD_FILE is empty" >&2
    exit 1
fi
export PERI_SWARM_SESSION_STORE="postgresql://postgres:${PG_PASSWORD}@${PG_HOST}:${PG_PORT}/peri_session"
export PERI_SWARM_STATE_STORE="postgresql://postgres:${PG_PASSWORD}@${PG_HOST}:${PG_PORT}/peri_swarm_state"

echo "peri-swarm-mini: starting peri-swarm"
/usr/local/bin/peri-swarm &
SWARM_PID=$!

set +e
wait -n "$SWARM_PID" "$PGX_PID"
status=$?
set -e
echo "peri-swarm-mini: a child process exited (status $status); stopping the stack" >&2
exit "$status"
