#!/bin/sh
# Entrypoint for the peri-swarm container.
#
# Compose hands the model settings over as a secret, but the gateway reads the
# same document from $HOME/.peri/settings.json. Copy it there (never echo it),
# restore the stable machine id, then exec the gateway so tini keeps PID 1 and
# signals reach the process directly.
#
# Replicas of one group share this HOME (the same named volume), and the design
# requires them to share PERI_SWARM_MACHINE_ID. Both files below are therefore
# published atomically so a concurrent first start cannot observe a partial
# document or two different machine ids.
set -eu

SETTINGS_SECRET="${PERI_SWARM_SETTINGS_SECRET:-/run/secrets/swarm_settings}"
SETTINGS_PATH="${HOME:?HOME must be set}/.peri/settings.json"

if [ ! -r "$SETTINGS_SECRET" ]; then
    echo "peri-swarm-entrypoint: settings secret not readable at $SETTINGS_SECRET" >&2
    exit 1
fi

mkdir -p "$(dirname "$SETTINGS_PATH")"
umask 077
(
    # Replicas can have the same PID in different containers.
    settings_tmp=$(mktemp "$SETTINGS_PATH.tmp.XXXXXXXX")
    trap 'rm -f "$settings_tmp"' EXIT
    cp "$SETTINGS_SECRET" "$settings_tmp"
    mv "$settings_tmp" "$SETTINGS_PATH"
)

# OpenAI 兼容透传读取同一份文档；这里只导出路径，密钥不进入环境变量。
export PERI_SWARM_SETTINGS_PATH="$SETTINGS_PATH"

# Keep the identity inode stable once published, even across rolling restarts.
MACHINE_ID_FILE="$HOME/machine-id"
(
    flock -x 9
    [ ! -s "$MACHINE_ID_FILE" ] || exit 0
    # Legacy writers did not take this lock; stop them before repairing an empty volume.
    if [ -f "$MACHINE_ID_FILE" ] && [ ! -s "$MACHINE_ID_FILE" ]; then
        rm "$MACHINE_ID_FILE"
    fi
    id_tmp=$(mktemp "$MACHINE_ID_FILE.tmp.XXXXXXXX")
    trap 'rm -f "$id_tmp"' EXIT
    cat /proc/sys/kernel/random/uuid > "$id_tmp"
    [ -s "$id_tmp" ]
    sync "$id_tmp"
    # Hard-link publication cannot overwrite a competing winner.
    ln -T "$id_tmp" "$MACHINE_ID_FILE" || [ -s "$MACHINE_ID_FILE" ]
    sync "$HOME"
) 9>>"$MACHINE_ID_FILE.lock"
MACHINE_ID=$(tr -d '[:space:]' < "$MACHINE_ID_FILE")
case "$MACHINE_ID" in
    ????????-????-????-????-????????????) ;;
    *)
        echo "peri-swarm-entrypoint: invalid machine id in $MACHINE_ID_FILE" >&2
        exit 1
        ;;
esac
export PERI_SWARM_MACHINE_ID="$MACHINE_ID"

mkdir -p "${PERI_SWARM_WORKSPACE_ROOT:?PERI_SWARM_WORKSPACE_ROOT must be set}"

exec /usr/local/bin/peri-swarm
