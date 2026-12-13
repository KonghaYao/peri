#!/usr/bin/env bash
# Install the complete native PGBoxDB release, including its base cluster,
# engine, share files and notices. stdout contains only the CLI path.
set -euo pipefail
umask 077
version=0.2.0
manifest="$(cd "$(dirname "$0")" && pwd)/pgboxdb.sha256"

fail() {
    echo "PGBoxDB: $*" >&2
    exit 1
}

case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) platform=linux-amd64 ;;
    Linux/aarch64|Linux/arm64) platform=linux-arm64 ;;
    Darwin/arm64) platform=darwin-arm64 ;;
    *) fail 'version 0.2.0 supports Linux amd64/arm64 and Apple Silicon' ;;
esac
name="pgboxdb-$version-$platform"
archive="$name.tar.gz"
expected="$(awk -v file="$archive" '$2 == file { print $1 }' "$manifest")"
[[ "$expected" =~ ^[a-f0-9]{64}$ ]] || fail "missing SHA-256 pin for $archive"

[[ $# -le 1 ]] || fail "usage: $0 [absolute-install-directory]"
dest="${1:-$HOME/.local/share/peri-mini/pgboxdb/$version}"
[[ $dest == /* && $dest != / ]] || fail 'use an absolute installation directory'
parent="$(dirname "$dest")"
mkdir -p "$parent"

verify_install() {
    local path="$1" info
    [[ -x "$path/bin/pgboxdb" && -x "$path/bin/postgres" &&
       -f "$path/share/pgboxdb/base-cluster/PG_VERSION" &&
       -f "$path/share/pgboxdb/base-cluster/global/pg_control" &&
       -f "$path/share/pgboxdb/dist.json" &&
       -f "$path/.archive-sha256" && $(<"$path/.archive-sha256") == "$expected" ]] ||
        fail "incomplete or unrecognized installation in $path"
    info="$("$path/bin/pgboxdb" version)" || fail 'check architecture and runtime libraries'
    [[ $info == "pgboxdb $version "* ]] || fail "expected pgboxdb $version"
    "$path/bin/postgres" --version >/dev/null || fail 'cannot run the bundled engine'
}

if [[ ! -e $dest && ! -L $dest ]]; then
    lock="$dest.installing"
    mkdir "$lock" || fail "installation in progress or stale lock at $lock"
    trap 'rm -rf -- "$lock"' EXIT
    [[ ! -e $dest && ! -L $dest ]] || fail "installation directory appeared during setup"
    curl -fsSL --proto '=https' --retry 2 --max-time 180 \
        "https://github.com/pgrundev/pgboxdb/releases/download/v$version/$archive" \
        -o "$lock/$archive"
    if command -v sha256sum >/dev/null; then
        actual="$(sha256sum < "$lock/$archive")"
    else
        actual="$(shasum -a 256 < "$lock/$archive")"
    fi
    [[ ${actual%% *} == "$expected" ]] || fail "SHA-256 mismatch for $archive"
    tar -xzf "$lock/$archive" -C "$lock"
    printf '%s\n' "$expected" > "$lock/$name/.archive-sha256"
    verify_install "$lock/$name"
    mv "$lock/$name" "$dest"
else
    verify_install "$dest"
fi
printf '%s\n' "$dest/bin/pgboxdb"
