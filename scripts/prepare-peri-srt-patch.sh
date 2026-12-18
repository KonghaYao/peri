#!/usr/bin/env bash
set -euo pipefail

# Git exports absolute GIT_DIR/GIT_WORK_TREE to hooks, and `git -C` does not
# override them. Drop them so the commands below inspect the cache repository
# instead of the Peri checkout that is running the hook.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY \
    GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_NAMESPACE GIT_PREFIX

repo_root="$1"
patch_id="$2"
python_bin="$3"
revision=036c6c61bcd3f12c792908c772258e7aa37dbba7
patch_file="$repo_root/patches/srt-0.0.83-vault-masked-headers.patch"
cache_dir="$repo_root/target/peri-srt-patches"
checkout="$cache_dir/$patch_id"

# Windows checkouts with core.autocrlf may hand us a CRLF patch while the
# fetched tree uses LF; normalize a copy so git apply matches on every platform.
normalized_patch="$(mktemp "${TMPDIR:-/tmp}/peri-srt-patch.XXXXXXXX")"
trap 'rm -f -- "$normalized_patch"' EXIT
tr -d '\r' < "$patch_file" > "$normalized_patch"
patch_file="$normalized_patch"

# Build and publish under an OS file lock; see prepare-patch-cache.py.
"$python_bin" "$repo_root/scripts/prepare-patch-cache.py" \
    --cache-dir "$cache_dir" \
    --patch-id "$patch_id" \
    --patch-file "$patch_file" \
    --repo-url https://github.com/KonghaYao/sandbox-runtime-rs.git \
    --revision "$revision" \
    --label SRT

test "$(cat "$checkout/.peri-patch-sha256")" = "$patch_id" || {
    echo "error: SRT patch cache stamp does not match $patch_id: $checkout" >&2
    exit 1
}
test "$(git -C "$checkout" rev-parse HEAD)" = "$revision" || {
    echo "error: SRT patch cache is not at revision $revision: $checkout" >&2
    exit 1
}
git -C "$checkout" apply --check --reverse "$patch_file" || {
    echo "error: SRT patch cache cannot reverse-apply $patch_file: $checkout" >&2
    exit 1
}
printf '%s\n' "$checkout"
