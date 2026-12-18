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
revision=bb96867a93293715fd99584f6795bc88e12a8367
patch_file="$repo_root/patches/rs-board-v0.91.0-free-length-results.patch"
cache_dir="$repo_root/target/peri-rs-board-patches"
checkout="$cache_dir/$patch_id"

# Windows checkouts with core.autocrlf may leave the patch file CRLF while the
# fetched repository checks out LF (rs-board pins eol=lf). Normalize a copy so
# git apply matches on every platform.
normalized_patch="$(mktemp "${TMPDIR:-/tmp}/peri-rs-board-patch.XXXXXXXX")"
staging=""
lock_dir=""
cleanup() {
    if [[ -n "$staging" ]]; then
        rm -rf -- "$staging"
    fi
    if [[ -n "$lock_dir" ]]; then
        rmdir -- "$lock_dir" 2>/dev/null || true
    fi
    rm -f -- "$normalized_patch"
}
trap cleanup EXIT
tr -d '\r' < "$patch_file" > "$normalized_patch"
patch_file="$normalized_patch"

# rust-cache restores the whole target/ directory and can leave $checkout behind
# without a stamp (or with the stamp of an older patch). Only a stamp matching
# the current patch id makes the directory trustworthy.
have_current_stamp() {
    [[ -f "$checkout/.peri-patch-sha256" ]] &&
        [[ "$(cat "$checkout/.peri-patch-sha256")" == "$patch_id" ]]
}

checkout_usable() {
    have_current_stamp &&
        git -C "$checkout" apply --check --reverse "$patch_file" >/dev/null 2>&1
}

# Concurrent builds share one cache path. Serialize replacement with an atomic
# directory lock, and rebuild only when no valid checkout was published while
# waiting for the lock.
acquire_lock() {
    local lock="$cache_dir/prepare.lock"
    local attempt=0
    while ! mkdir -- "$lock" 2>/dev/null; do
        if [[ ! -d "$cache_dir" || ! -w "$cache_dir" ]]; then
            echo "error: rs-board patch cache directory is not writable: $cache_dir" >&2
            return 1
        fi
        attempt=$((attempt + 1))
        if (( attempt >= 300 )); then
            echo "error: timed out waiting for the rs-board patch cache lock: $lock" >&2
            return 1
        fi
        sleep 1
    done
    lock_dir="$lock"
    return 0
}

release_lock() {
    if [[ -n "$lock_dir" ]]; then
        rmdir -- "$lock_dir" 2>/dev/null || true
        lock_dir=""
    fi
}

# Called in an `if`, so `set -e` does not abort this function: every step must
# check its own status, and no Git command may run with an empty staging path.
build_and_publish() {
    mkdir -p "$cache_dir" || return 1
    local dir
    dir="$(mktemp -d "$cache_dir/staging.XXXXXXXX")" || return 1
    [[ -n "$dir" ]] || return 1
    staging="$dir"
    git -C "$staging" init -q || return 1
    git -C "$staging" fetch -q --depth 1 https://github.com/KonghaYao/rs-board "$revision" || return 1
    git -C "$staging" checkout -q --detach FETCH_HEAD || return 1
    [[ "$(git -C "$staging" rev-parse HEAD)" == "$revision" ]] || return 1
    git -C "$staging" apply --check "$patch_file" || return 1
    git -C "$staging" apply --whitespace=error "$patch_file" || return 1
    printf '%s\n' "$patch_id" > "$staging/.peri-patch-sha256" || return 1
    # The caller holds the cache lock, so an invalid directory at this path
    # cannot be a valid checkout another builder just published and is using.
    rm -rf -- "$checkout" || return 1
    "$python_bin" - "$staging" "$checkout" <<'PY' || return 1
import os
import sys

os.rename(sys.argv[1], sys.argv[2])
PY
    staging=""
    return 0
}

mkdir -p "$cache_dir" || {
    echo "error: cannot create the rs-board patch cache directory: $cache_dir" >&2
    exit 1
}

if ! checkout_usable; then
    acquire_lock || exit 1
    # Another builder may have published a valid checkout while we waited.
    if ! checkout_usable; then
        for attempt in 1 2; do
            if build_and_publish && checkout_usable; then
                break
            fi
            rm -rf -- "${staging:-}" 2>/dev/null || true
            staging=""
            if [[ "$attempt" == 2 ]]; then
                echo "error: unable to prepare the rs-board patch cache: $checkout" >&2
                exit 1
            fi
            echo "error: rs-board patch cache is invalid after attempt $attempt: $checkout" >&2
            rm -rf -- "$checkout"
        done
    fi
    release_lock
fi

test "$(cat "$checkout/.peri-patch-sha256")" = "$patch_id" || {
    echo "error: rs-board patch cache stamp does not match $patch_id: $checkout" >&2
    exit 1
}
test "$(git -C "$checkout" rev-parse HEAD)" = "$revision" || {
    echo "error: rs-board patch cache is not at revision $revision: $checkout" >&2
    exit 1
}
git -C "$checkout" apply --check --reverse "$patch_file" || {
    echo "error: rs-board patch cache cannot reverse-apply $patch_file: $checkout" >&2
    exit 1
}
printf '%s\n' "$checkout"
