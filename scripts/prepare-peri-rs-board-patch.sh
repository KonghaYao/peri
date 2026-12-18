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
cleanup() {
    if [[ -n "$staging" ]]; then
        rm -rf -- "$staging"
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

build_and_publish() {
    mkdir -p "$cache_dir"
    staging="$(mktemp -d "$cache_dir/staging.XXXXXXXX")"
    git -C "$staging" init -q
    git -C "$staging" fetch -q --depth 1 https://github.com/KonghaYao/rs-board "$revision"
    git -C "$staging" checkout -q --detach FETCH_HEAD
    test "$(git -C "$staging" rev-parse HEAD)" = "$revision"
    git -C "$staging" apply --check "$patch_file"
    git -C "$staging" apply --whitespace=error "$patch_file"
    printf '%s\n' "$patch_id" > "$staging/.peri-patch-sha256"
    # Drop the invalid directory at our own cache path (a stale or half-published
    # leftover), then publish the complete preparation in one rename.
    rm -rf -- "$checkout"
    "$python_bin" - "$staging" "$checkout" <<'PY'
import os
import sys

os.rename(sys.argv[1], sys.argv[2])
PY
}

if ! have_current_stamp; then
    for attempt in 1 2; do
        if build_and_publish && checkout_usable; then
            break
        fi
        # A parallel builder may have won the rename. Reuse its directory only
        # when it is actually valid; otherwise drop it and rebuild once.
        rm -rf -- "${staging:-}" 2>/dev/null || true
        staging=""
        if checkout_usable; then
            break
        fi
        echo "error: rs-board patch cache is invalid after attempt $attempt: $checkout" >&2
        rm -rf -- "$checkout"
        if [[ "$attempt" == 2 ]]; then
            echo "error: unable to prepare the rs-board patch cache: $checkout" >&2
            exit 1
        fi
    done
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
