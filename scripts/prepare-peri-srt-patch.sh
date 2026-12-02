#!/usr/bin/env bash
set -euo pipefail

repo_root="$1"
patch_id="$2"
revision=036c6c61bcd3f12c792908c772258e7aa37dbba7
patch_file="$repo_root/patches/srt-0.0.83-vault-masked-headers.patch"
cache_dir="$repo_root/target/peri-srt-patches"
checkout="$cache_dir/$patch_id"
if [[ ! -f "$checkout/.peri-patch-sha256" ]]; then
    mkdir -p "$cache_dir"
    staging="$(mktemp -d "$cache_dir/staging.XXXXXXXX")"
    trap 'rm -rf "$staging"' EXIT
    git -C "$staging" init -q
    git -C "$staging" fetch -q --depth 1 https://github.com/KonghaYao/sandbox-runtime-rs.git "$revision"
    git -C "$staging" checkout -q --detach FETCH_HEAD
    test "$(git -C "$staging" rev-parse HEAD)" = "$revision"
    git -C "$staging" apply --check "$patch_file"
    git -C "$staging" apply --whitespace=error "$patch_file"
    printf '%s\n' "$patch_id" > "$staging/.peri-patch-sha256"
    # Publish the complete preparation in one rename. An equivalent parallel
    # builder can win the rename, in which case we verify its result below.
    "$3" - "$staging" "$checkout" <<'PY'
import errno
import os
import sys

try:
    os.rename(sys.argv[1], sys.argv[2])
except OSError as error:
    if error.errno not in (errno.EEXIST, errno.ENOTEMPTY):
        raise
PY
fi
test "$(cat "$checkout/.peri-patch-sha256")" = "$patch_id"
test "$(git -C "$checkout" rev-parse HEAD)" = "$revision"
git -C "$checkout" apply --check --reverse "$patch_file"
printf '%s\n' "$checkout"
