#!/usr/bin/env bash
# The gateway and PGBoxDB share the Mini container. Either child exiting
# shuts down the stack. On SIGTERM drain the gateway before its stores.
set -Eeuo pipefail

HOME_DIR="${HOME:?HOME must be set}"
export PGBOXDB_HOME="$HOME_DIR/pgboxdb" PGBOXDB_LISTEN=127.0.0.1
export PGBOXDB_PORT=5432 PGBOXDB_DURABILITY=full
unset PGBOXDB_PASSWORD PGBOXDB_RUN_DIR
DB_LOG="$HOME_DIR/pgboxdb.log"
READY="$HOME_DIR/.gateway-ready"

SETTINGS_SECRET="${PERI_SWARM_SETTINGS_SECRET:-/run/secrets/swarm_settings}"
SETTINGS_PATH="$HOME_DIR/.peri/settings.json"

umask 077
rm -f "$READY"

check_token() {
    local LC_ALL=C name="$1" token="$2"
    if [[ ${#token} -lt 16 || $token == *[![:graph:]]* ||
          $token == change-me-* || $token == replace-with-* ]]; then
        echo "peri-swarm-mini: set $name to a unique random token (at least 16 visible ASCII bytes, no spaces)" >&2
        exit 1
    fi
}
check_token PERI_SWARM_API_KEY "${PERI_SWARM_API_KEY:-}"
if [[ -n ${PERI_SWARM_SANDBOX_BASE_URL:-} || -n ${PERI_SWARM_BUN_TOKEN:-} ]]; then
    check_token PERI_SANDBOX_TOKEN "${PERI_SWARM_BUN_TOKEN:-}"
    if [[ $PERI_SWARM_API_KEY == "$PERI_SWARM_BUN_TOKEN" ]]; then
        echo "peri-swarm-mini: gateway and sandbox tokens must differ" >&2
        exit 1
    fi
fi

if [[ -e "$HOME_DIR/pg" || -L "$HOME_DIR/pg" ]]; then
    echo "peri-swarm-mini: legacy database volume detected, restore a logical dump into a new volume" >&2
    exit 1
fi
mkdir -p "$HOME_DIR/.peri" "$HOME_DIR/workspace"

if [ ! -r "$SETTINGS_SECRET" ] || [ ! -s "$SETTINGS_SECRET" ] || [ ! -f "$SETTINGS_SECRET" ]; then
    echo "peri-swarm-mini: model settings not readable at $SETTINGS_SECRET" >&2
    echo "peri-swarm-mini: copy config/settings.example.json, fill it in, and mount it as the swarm_settings secret" >&2
    exit 1
fi
if grep -Eq 'REPLACE-WITH-(PROVIDER-KEY|MODEL-ID)' "$SETTINGS_SECRET"; then
    echo "peri-swarm-mini: replace example provider credentials and model IDs in the settings secret" >&2
    exit 1
fi
BUILD_TMP="$SETTINGS_PATH.tmp.$$"
cp "$SETTINGS_SECRET" "$BUILD_TMP"
chmod 600 "$BUILD_TMP"
mv "$BUILD_TMP" "$SETTINGS_PATH"
export PERI_SWARM_SETTINGS_PATH="$SETTINGS_PATH"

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
        if [ -f "$MACHINE_ID_FILE" ] && [ ! -s "$MACHINE_ID_FILE" ]; then
            rm -f "$MACHINE_ID_FILE"
        fi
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
DB_PID=""

stop_child() {
    local pid="$1" max_tries="$2"
    [ -n "$pid" ] || return 0
    if ! kill -TERM "$pid" 2>/dev/null; then
        wait "$pid" 2>/dev/null || true
        return 0
    fi
    # A child that has already exited stays visible as a zombie until it is
    # reaped, so `kill -0` alone would spin for the whole grace period. Stop
    # waiting as soon as /proc reports the zombie state, then reap it.
    local tries=0 stat=""
    while [ "$tries" -lt "$max_tries" ]; do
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
    rm -f "$READY"
    # Both processes handle SIGTERM. Keep PGBoxDB running for up to 60s
    # of gateway drain, then allow 30s for PGBoxDB to shut down.
    stop_child "$SWARM_PID" 300
    stop_child "$DB_PID" 150
}
trap cleanup EXIT
trap 'cleanup; exit 0' TERM INT

# serve reads environment settings only on the first boot. On a restart,
# validate the saved configuration before the engine can open a listener.
config="$PGBOXDB_HOME/config.json"
if [[ ! -e "$PGBOXDB_HOME" && ! -L "$PGBOXDB_HOME" ]]; then
    DB_PASSWORD="$(openssl rand -hex 32)"
elif [[ ! -L "$PGBOXDB_HOME" && ! -L "$PGBOXDB_HOME/data" && ! -L "$config" && -f "$config" &&
        -f "$PGBOXDB_HOME/data/PG_VERSION" ]]; then
    if ! DB_PASSWORD="$(node -e '
        const fs = require("node:fs")
        const path = process.argv[1]
        const c = JSON.parse(fs.readFileSync(path, "utf8"))
        const stat = fs.statSync(path)
        if ((stat.mode & 0o077) || stat.uid !== process.getuid() || stat.nlink !== 1 ||
            c.run_dir != null || c.port !== 5432 ||
            c.durability !== "full" || !Array.isArray(c.listen) ||
            c.listen.length !== 1 || c.listen[0] !== "127.0.0.1" ||
            !/^[a-f0-9]{64}$/.test(c.password)) process.exit(1)
        process.stdout.write(c.password)
    ' "$config" 2>/dev/null)"; then
        echo "peri-swarm-mini: invalid or unsafe saved PGBoxDB configuration" >&2
        exit 1
    fi
else
    echo "peri-swarm-mini: incomplete or unrecognized PGBoxDB home, refusing to initialize" >&2
    exit 1
fi

echo "peri-swarm-mini: starting PGBoxDB on $PGBOXDB_LISTEN:$PGBOXDB_PORT"
# The CLI can emit complete credentials on stdout. Keep stdout private and
# limit stderr to the diagnostic log on the persistent volume.
: > "$DB_LOG"
PGBOXDB_PASSWORD="$DB_PASSWORD" pgboxdb serve >/dev/null 2>>"$DB_LOG" &
DB_PID=$!
deadline=$((SECONDS + 90))
until status="$(timeout 5 pgboxdb --json status 2>/dev/null)"; do
    if ! kill -0 "$DB_PID" 2>/dev/null || (( SECONDS >= deadline )); then
        echo "peri-swarm-mini: PGBoxDB failed to become ready (see $DB_LOG)" >&2
        exit 1
    fi
    sleep 0.5
done

if ! node -e '
    const s = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
    if (!s.running || s.pid !== Number(process.argv[1]) || s.port !== 5432 ||
        s.home !== process.env.PGBOXDB_HOME || s.durability !== "full") process.exit(1)
' "$DB_PID" <<< "$status" 2>/dev/null; then
    echo "peri-swarm-mini: unexpected PGBoxDB runtime" >&2
    exit 1
fi

catalog="$(timeout 10 pgboxdb --json ls 2>>"$DB_LOG")"
for database in peri_session peri_swarm_state; do
    if ! state="$(node -e '
        const rows = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
        const db = rows.find(row => row.name === process.argv[1])
        if (!db) process.stdout.write("missing")
        else if (db.status !== "ready" || db.ttl !== "unlimited" ||
                 db.expires_at !== null) process.exit(1)
    ' "$database" <<< "$catalog" 2>/dev/null)"; then
        echo "peri-swarm-mini: expected a permanent and ready PGBoxDB database: $database" >&2
        exit 1
    fi
    if [[ $state == missing ]]; then
        # Omitting --ttl creates a permanent database.
        timeout 30 pgboxdb create "$database" >/dev/null 2>>"$DB_LOG"
    fi
    if ! url="$(timeout 5 pgboxdb url "$database" 2>>"$DB_LOG")" ||
       [[ $url != "postgres://postgres:$DB_PASSWORD@127.0.0.1:5432/$database" ]]; then
        echo "peri-swarm-mini: invalid local PGBoxDB URL for $database" >&2
        exit 1
    fi
    case "$database" in
        peri_session) export PERI_SWARM_SESSION_STORE="$url" ;;
        peri_swarm_state) export PERI_SWARM_STATE_STORE="$url" ;;
    esac
done
unset DB_PASSWORD url catalog

# The read-only state probe needs a migrated schema. Let the gateway do the
# first migration, then gate Docker readiness on all dependency checks.
peri-swarm check-config --mini
echo "peri-swarm-mini: starting peri-swarm --mini"
peri-swarm --mini &
SWARM_PID=$!
deadline=$((SECONDS + 90))
until curl --noproxy '*' -fs --max-time 2 http://127.0.0.1:8080/healthz >/dev/null; do
    if ! kill -0 "$SWARM_PID" 2>/dev/null || ! kill -0 "$DB_PID" 2>/dev/null ||
       (( SECONDS >= deadline )); then
        echo "peri-swarm-mini: gateway failed to become healthy after startup" >&2
        exit 1
    fi
    sleep 0.5
done
peri-swarm check-config --mini --probe
touch "$READY"
echo "peri-swarm-mini: dependency probes passed"

set +e
wait -n "$SWARM_PID" "$DB_PID"
status=$?
set -e
echo "peri-swarm-mini: a child process exited (status $status); stopping the stack" >&2
exit "$status"
