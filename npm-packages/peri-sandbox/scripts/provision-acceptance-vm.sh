#!/usr/bin/env bash
set -euo pipefail

if [[ $(uname -s) != Linux || $(uname -m) != aarch64 || $(id -u) == 0 ]]; then
  echo 'Requires an unprivileged ARM64 Ubuntu Linux VM' >&2
  exit 1
fi
umask 077
source_dir="$HOME/peri-sandbox-source"
runtime=/opt/peri-runtime
peri_hash=323a8e491a26e71be93a4e129ef60b18c7a53098b7bf252a5f309affe3af36c1
cd "$source_dir"
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT

# A fresh OrbStack guest needs mise itself before it can read the fixture.
export PATH="$HOME/.local/bin:$PATH"
if ! command -v mise >/dev/null; then
  curl -fsSL --retry 3 https://mise.run -o "$staging/install-mise.sh"
  MISE_VERSION=2026.12.1 MISE_INSTALL_PATH="$HOME/.local/bin/mise" sh "$staging/install-mise.sh"
fi
for path in "$runtime" /srv/peri /srv/peri/sandboxes; do
  if [[ -L "$path" ]]; then echo "Refusing symlinked acceptance path: $path" >&2; exit 1; fi
done
sudo -n install -d -m 0755 -o "$(id -u)" -g "$(id -g)" "$runtime" "$runtime/bin"
export MISE_ENV=acceptance MISE_DATA_DIR="$runtime/mise"
mise trust "$source_dir/mise.acceptance.toml"
mise -y bootstrap packages apply --manager apt
mise install --locked

# The resource tests and sandbox policy use these fixed paths. Keep the
# managed installs inside the same allowed runtime tree.
mkdir -p "$runtime/node/bin"
ln -sfn "$(mise which node)" "$runtime/node/bin/node"
for command in node npm bun peri; do
  ln -sfn "$(mise which "$command")" "$runtime/bin/$command"
done
export PATH="$runtime/bin:$runtime/node/bin:/usr/bin:/bin"
printf '%s  %s\n' "$peri_hash" "$runtime/bin/peri" | sha256sum -c -
bun install --frozen-lockfile
bun run postinstall
bun run build
bun run test
sudo -n install -d -m 0700 -o "$(id -u)" -g "$(id -g)" /srv/peri /srv/peri/sandboxes
if [[ -L /srv/peri/settings.json ]]; then
  echo 'Refusing symlinked acceptance settings' >&2
  exit 1
fi
if [[ ! -f /srv/peri/settings.json ]]; then
  install -m 0600 examples/settings.acceptance.json /srv/peri/settings.json
fi
node -e '
const fs = require("node:fs");
const crypto = require("node:crypto");
const file = "/srv/peri/settings.json";
const settings = JSON.parse(fs.readFileSync(file, "utf8"));
settings.periPath = "/opt/peri-runtime/bin/peri";
settings.periSha256 = crypto.createHash("sha256").update(fs.readFileSync(settings.periPath)).digest("hex");
fs.writeFileSync(file, JSON.stringify(settings, null, 2) + "\n", { mode: 0o600 });
'
chmod 0600 /srv/peri/settings.json
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
node dist/src/cli.js doctor --settings /srv/peri/settings.json
node dist/tests/integration/linux.js /srv/peri/settings.json
node dist/tests/integration/resources.js /srv/peri/settings.json
