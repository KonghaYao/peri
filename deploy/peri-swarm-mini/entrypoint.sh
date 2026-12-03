#!/usr/bin/env bash
# peri-swarm-mini entrypoint.
#
# One container hosts the single-node stack:
#   * PostgreSQL through the external `pgx` CLI. pgx carries no embedded
#     archive: the first start downloads PostgreSQL 18 and the pg_search
#     extension into $HOME/.theseus on the data volume. pgx keeps its
#     password and state sidecars next to the data directory as
#     <data-dir>.pgx-password and <data-dir>.pgx-state.json (mode 0600),
#   * the peri-swarm Mini gateway with its local scheduler.
#
# PostgreSQL starts first so the gateway can open both stores immediately.
# If either child exits the container stops; SIGTERM drains the gateway before
# pgx stops PostgreSQL.
set -Eeuo pipefail

HOME_DIR="${HOME:?HOME must be set}"
PG_DATA_DIR="$HOME_DIR/pg"
PGX_LOG="$HOME_DIR/pgx.log"
PG_PORT="${PERI_SWARM_MINI_PG_PORT:-5432}"
PG_HOST=127.0.0.1

SETTINGS_SECRET="${PERI_SWARM_SETTINGS_SECRET:-/run/secrets/swarm_settings}"
SETTINGS_PATH="$HOME_DIR/.peri/settings.json"

umask 077
mkdir -p "$HOME_DIR/.peri" "$PG_DATA_DIR" "$HOME_DIR/workspace"

if [ ! -r "$SETTINGS_SECRET" ]; then
    echo "peri-swarm-mini: model settings not readable at $SETTINGS_SECRET" >&2
    echo "peri-swarm-mini: copy config/settings.example.json, fill it in, and mount it as the swarm_settings secret" >&2
    exit 1
fi
BUILD_TMP="$SETTINGS_PATH.tmp.$$"
cp "$SETTINGS_SECRET" "$BUILD_TMP"
chmod 600 "$BUILD_TMP"
mv "$BUILD_TMP" "$SETTINGS_PATH"

# The gateway requires a stable machine id. Mini runs exactly one process, but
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
    # pgx stops PostgreSQL gracefully on SIGTERM; stop_child keeps the SIGKILL
    # fallback for a child that does not exit.
    stop_child "$PGX_PID" TERM
}
trap cleanup EXIT
trap 'cleanup; exit 0' TERM INT

echo "peri-swarm-mini: starting PostgreSQL 18 through pgx on $PG_HOST:$PG_PORT"
# pgx prints the password-bearing connection URL on stdout, and `status` and
# `url` repeat it. Drop stdout, keep stderr (download and init progress) in the
# log, and never echo either command's output.
: > "$PGX_LOG"
/usr/local/bin/pgx start \
    --data-dir "$PG_DATA_DIR" \
    --host "$PG_HOST" \
    --port "$PG_PORT" \
    >/dev/null 2>>"$PGX_LOG" &
PGX_PID=$!

tries=0
while ! /usr/local/bin/pgx status --data-dir "$PG_DATA_DIR" 2>/dev/null | grep -qx running; do
    if ! kill -0 "$PGX_PID" 2>/dev/null; then
        echo "peri-swarm-mini: pgx exited before PostgreSQL became ready (see $PGX_LOG)" >&2
        exit 1
    fi
    tries=$((tries + 1))
    if [ "$tries" -gt 1200 ]; then
        echo "peri-swarm-mini: PostgreSQL was not ready after 600s" >&2
        exit 1
    fi
    sleep 0.5
done

# The URL contains the generated superuser password. Keep it in a variable,
# derive both store URLs from it, and never print it.
if ! PGX_URL="$(/usr/local/bin/pgx url --data-dir "$PG_DATA_DIR")"; then
    echo "peri-swarm-mini: pgx url failed" >&2
    exit 1
fi
PGX_URL="${PGX_URL%/}"
case "$PGX_URL" in
    postgresql://*/postgres)
        PGX_BASE="${PGX_URL%/postgres}"
        ;;
    *)
        echo "peri-swarm-mini: pgx url did not return a postgresql://.../postgres URL" >&2
        exit 1
        ;;
esac

# pgx only creates the default `postgres` database. Create both stores before
# the gateway starts; psql comes from the installation pgx downloaded.
shopt -s nullglob
psql_bins=("$HOME_DIR"/.theseus/postgresql/*/bin/psql)
shopt -u nullglob
if [ "${#psql_bins[@]}" -eq 0 ]; then
    echo "peri-swarm-mini: psql not found under $HOME_DIR/.theseus/postgresql" >&2
    exit 1
fi
PSQL="$(printf '%s\n' "${psql_bins[@]}" | sort -V | tail -n 1)"
if [ ! -x "$PSQL" ]; then
    echo "peri-swarm-mini: selected psql is not executable" >&2
    exit 1
fi

# psql receives the URL as an argument, so the password is visible in this
# container's process list while the command runs. It is never written to a
# file or the log; the container runs a single user.
for database in peri_session peri_swarm_state; do
    exists="$("$PSQL" "$PGX_URL" -v ON_ERROR_STOP=1 -tAc \
        "SELECT 1 FROM pg_database WHERE datname = '$database'")"
    if [ "$exists" != "1" ]; then
        "$PSQL" "$PGX_URL" -v ON_ERROR_STOP=1 \
            -c "CREATE DATABASE \"$database\"" >/dev/null
    fi
done

export PERI_SWARM_SESSION_STORE="$PGX_BASE/peri_session"
export PERI_SWARM_STATE_STORE="$PGX_BASE/peri_swarm_state"

echo "peri-swarm-mini: starting peri-swarm"
/usr/local/bin/peri-swarm &
SWARM_PID=$!

set +e
wait -n "$SWARM_PID" "$PGX_PID"
status=$?
set -e
echo "peri-swarm-mini: a child process exited (status $status); stopping the stack" >&2
exit "$status"
