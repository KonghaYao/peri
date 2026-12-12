#!/bin/bash
set -euo pipefail
export LC_ALL=C

# Peri Install Script
# Usage: curl -fsSL https://raw.githubusercontent.com/konghayao/peri/main/scripts/install.sh | bash
#
# Options:
#   PERI_INSTALL_VERSION   Specific version tag (e.g. agent-v1.17), empty = latest stable.
#                          Pinned installs skip the GitHub API entirely.
#   PERI_INSTALL_DIR       Install directory (default: $HOME/.peri)
#   GITHUB_PROXY           GitHub download proxy prefix (replaces https://github.com in download URL)
#   GITHUB_API_PROXY       GitHub API proxy prefix (replaces https://api.github.com in API URL)
#   GITHUB_TOKEN           GitHub personal access token (bypasses API rate limiting)
#   PERI_NO_PATH_HINT      Set to 1 to skip PATH hint
#   PERI_INSTALL_PLATFORM  Override platform detection (e.g. linux-x86_64, macos-aarch64)
#
# Example:
#   PERI_INSTALL_VERSION=agent-v1.17 bash install.sh
#   GITHUB_PROXY=https://ghproxy.com/https://github.com curl ... | bash
#   GITHUB_API_PROXY=https://gh-proxy.com/https://api.github.com curl ... | bash
#   GITHUB_TOKEN=ghp_xxx curl ... | bash

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
NC='\033[0m'

# releases 列表分页：GitHub 按页返回，默认只查第一页会漏掉更老的稳定版本。
# 正常历史由短页/空页结束；100 页只是异常分页的保护上限。
MAX_RELEASE_PAGES=100
RELEASE_PAGE_SIZE=30

info()    { echo -e "${GREEN}[INFO]${NC}  $*"; }
warn()    { echo -e "${YELLOW}[WARN]${NC}  $*"; }
error()   { echo -e "${RED}[ERROR]${NC} $*" >&2; }
step()    { echo -e "${CYAN}[STEP]${NC}  $*"; }

# --- Platform Detection ---
detect_platform() {
    local os arch platform

    # Allow manual override
    if [[ -n "${PERI_INSTALL_PLATFORM:-}" ]]; then
        # Validate format: os-arch
        if [[ ! "${PERI_INSTALL_PLATFORM}" =~ ^(macos|linux|windows)-(x86_64|aarch64|riscv64)$ ]]; then
            error "Invalid PERI_INSTALL_PLATFORM: ${PERI_INSTALL_PLATFORM}"
            echo "  Expected: macos-x86_64 | macos-aarch64 | linux-x86_64 | linux-aarch64 | linux-riscv64 | windows-x86_64"
            exit 1
        fi
        info "Platform (manual): ${PERI_INSTALL_PLATFORM}" >&2
        echo "${PERI_INSTALL_PLATFORM}"
        return
    fi

    case "$(uname -s)" in
        Darwin)  os="macos" ;;
        Linux)   os="linux" ;;
        *)       error "Unsupported OS: $(uname -s)"; exit 1 ;;
    esac

    case "$(uname -m)" in
        x86_64|amd64)  arch="x86_64" ;;
        aarch64|arm64) arch="aarch64" ;;
        riscv64)       arch="riscv64" ;;
        *)             error "Unsupported arch: $(uname -m)"; exit 1 ;;
    esac

    platform="${os}-${arch}"
    info "Detected platform: ${platform}" >&2
    echo "${platform}"
}

# --- Download with optional proxy ---
# 下载（github.com/releases/download/*）与查询（api.github.com）是两个域名，镜像对二者的
# 支持并不一致（多数只代理下载路径），因此代理变量分开配置。
get_download_url() {
    local url="$1"
    local proxy="${GITHUB_PROXY:-}"
    if [[ -n "${proxy}" ]]; then
        echo "${url/https:\/\/github.com/${proxy}}"
    else
        echo "${url}"
    fi
}

get_api_url() {
    local url="$1"
    local proxy="${GITHUB_API_PROXY:-}"
    if [[ -n "${proxy}" ]]; then
        echo "${url/https:\/\/api.github.com/${proxy}}"
    else
        echo "${url}"
    fi
}

# --- GitHub API request (with optional token) ---
github_api() {
    local url
    url=$(get_api_url "$1")
    local auth_header=""
    if [[ -n "${GITHUB_TOKEN:-}" ]]; then
        auth_header="-H Authorization: Bearer ${GITHUB_TOKEN}"
    fi
    curl -fsSL ${auth_header:-} "${url}" 2>/dev/null
}

# 从 releases 列表 JSON 中挑出最高的 stable agent 版本。
# GitHub 的列表按 created_at 倒序返回，且同时包含 prerelease 与 draft；直接取第一个
# agent-* tag 会把更新的 rc 当成 latest。这里只保留 draft=false 且 prerelease=false
# 的 agent-v<MAJOR>.<MINOR>.<PATCH>（严格三段数值；两段、四段或任何 -rc/-beta/-langfuse
# 等后缀都不自动选中，只能通过 PERI_INSTALL_VERSION 固定），按数值（而非字符串）比较
# 选最高版本。
# 解析与 JSON 键顺序无关：用括号栈同时跟踪 {} 与 []（忽略字符串内的括号）确定每个
# release 对象的边界，在对象结束时统一结算 tag_name/draft/prerelease，因此代理重新
# 序列化键顺序不会把 prerelease 当成 stable。只接受“顶层是 releases 数组、元素是对象”
# 的 pretty-printed 形态，并且：
#   - 合法 JSON 字符串不能跨行，每行结束时字符串必须闭合；
#   - 字段值必须完整出现在与键同一行；
#   - 对象只能出现在数组内，数组不能直接嵌套数组；
#   - EOF 时括号栈必须归零，顶层数组之后不允许再有内容。
# 任何无法可靠解析的形态（压缩单行、对象同行开合、对象与字段跨行错位、缺失或重复字段、
# 布尔值非法、括号越界/不匹配、顶层非数组）一律 fail-closed：退出码 2，调用方报错退出，
# 绝不回退到第一个 release。退出码 1 仅表示结构合法但没有合格的 stable release。
select_latest_stable_tag() {
    LC_ALL=C awk '
        # 比较十进制分量时保留原始精度；前缀强制 awk 按字符串比较等长数字。
        function decimal_cmp(a, b) {
            sub(/^0+/, "", a)
            sub(/^0+/, "", b)
            if (length(a) != length(b)) return length(a) - length(b)
            if ("x" a == "x" b) return 0
            return ("x" a > "x" b) ? 1 : -1
        }
        function newer(candidate, current,    a, b, i, cmp) {
            split(substr(candidate, 8), a, ".")
            split(substr(current, 8), b, ".")
            for (i = 1; i <= 3; i++) {
                cmp = decimal_cmp(a[i], b[i])
                if (cmp != 0) return cmp > 0
            }
            return 0
        }
        function bool_value(line,   value) {
            value = line
            sub(/^[^:]*:[[:space:]]*/, "", value)
            sub(/[[:space:]]*,?[[:space:]]*$/, "", value)
            if (value == "true" || value == "false") return value
            return ""
        }
        # 同一行内的字符串值；跨行值（合法 JSON 不允许）或带多余内容时返回空串。
        function string_value(line,   value) {
            value = line
            sub(/^[^:]*:[[:space:]]*/, "", value)
            sub(/[[:space:]]*,?[[:space:]]*$/, "", value)
            if (value !~ /^"[^"\\]*"$/) return ""
            return substr(value, 2, length(value) - 2)
        }
        BEGIN {
            sp = 0          # 括号栈深度：1 = 顶层数组，2 = 顶层数组中的 release 对象
            in_string = 0
            escaped = 0
            broken = 0
            found = 0
            started = 0     # 已读到顶层 [
            closed = 0      # 顶层数组已闭合
        }
        {
            line = $0
            # 合法 JSON 字符串不能跨行：上一行结束时仍在字符串内即为畸形输入
            if (in_string) broken = 1
            if (broken) next

            release_level = (sp == 2 && stack[1] == "[" && stack[2] == "{")
            for (i = 1; i <= length(line); i++) {
                char = substr(line, i, 1)
                # 顶层只接受对象列表；错误页、标量或多余逗号不能冒充正常的短页。
                if (sp == 1 && char !~ /[[:space:]]/) {
                    if (char == ",") {
                        if (!after_object) { broken = 1; break }
                        after_object = 0
                        continue
                    }
                    if (char == "{") {
                        if (after_object) { broken = 1; break }
                        have_object = 1
                    } else if (char != "]" || (have_object && !after_object)) {
                        broken = 1; break
                    }
                }
                if (in_string) {
                    if (escaped) escaped = 0
                    else if (char == "\\") escaped = 1
                    else if (char == "\"") in_string = 0
                } else if (char == "\"") {
                    if (sp == 0) { broken = 1; break }
                    in_string = 1
                } else if (char == " " || char == "\t" || char == "\r") {
                    continue
                } else if (char == "{") {
                    # 顶层必须是数组：对象只能出现在数组内
                    if (sp == 0) { broken = 1; break }
                    sp++
                    stack[sp] = "{"
                    if (sp == 2) {
                        tag = ""; draft = ""; prerelease = ""
                        seen_tag = 0; seen_draft = 0; seen_prerelease = 0
                        opened_on = NR
                    }
                } else if (char == "[") {
                    if (sp == 0) {
                        if (started) { broken = 1; break }
                        started = 1
                    } else if (stack[sp] == "[") {
                        # 顶层数组内直接再嵌套数组（[[{...}]]）不是 releases 列表
                        broken = 1; break
                    }
                    sp++
                    stack[sp] = "["
                } else if (char == "}" || char == "]") {
                    want = (char == "}") ? "{" : "["
                    if (sp == 0 || stack[sp] != want) { broken = 1; break }
                    if (char == "}" && sp == 2) {
                        # 对象在同一行内开合（如压缩 JSON）无法按行可靠解析
                        after_object = 1
                        if (opened_on == NR) broken = 1
                        if (!seen_tag || !seen_draft || !seen_prerelease) {
                            broken = 1
                        } else if (draft == "false" && prerelease == "false" &&
                                   tag ~ /^agent-v[0-9]+\.[0-9]+\.[0-9]+$/) {
                            if (!found || newer(tag, best)) {
                                found = 1
                                best = tag
                            }
                        }
                    }
                    sp--
                    if (sp == 0) closed = 1
                } else if (sp == 0) {
                    # 顶层数组之前/之后只允许空白
                    broken = 1; break
                }
            }
            if (broken) next
            # 只解析 release 对象自身层级、且行首不在字符串内的字段行
            if (release_level) {
                if (line ~ /^[[:space:]]*"tag_name"[[:space:]]*:/) {
                    if (seen_tag) broken = 1
                    seen_tag = 1
                    tag = string_value(line)
                    if (tag ~ /^[[:space:]]*$/) broken = 1
                } else if (line ~ /^[[:space:]]*"draft"[[:space:]]*:/) {
                    if (seen_draft) broken = 1
                    seen_draft = 1
                    draft = bool_value(line)
                    if (draft == "") broken = 1
                } else if (line ~ /^[[:space:]]*"prerelease"[[:space:]]*:/) {
                    if (seen_prerelease) broken = 1
                    seen_prerelease = 1
                    prerelease = bool_value(line)
                    if (prerelease == "") broken = 1
                }
            }
        }
        END {
            if (in_string || sp != 0 || !started || !closed) broken = 1
            if (broken) exit 2
            if (!found) exit 1
            print best
        }
    '
}

# candidate 严格新于 current 时返回 0（两者都是已校验的 agent-vX.Y.Z）。
# 版本分量按十进制字符串比较（长度 → 字典序），避免 `10#` 把超大分量解析成负数。
normalize_decimal() {
    local value="$1"
    value="${value#"${value%%[!0]*}"}"
    printf '%s' "${value:-0}"
}

decimal_component_greater() {
    local left right
    left="$(normalize_decimal "$1")"
    right="$(normalize_decimal "$2")"
    if (( ${#left} > ${#right} )); then
        return 0
    fi
    if (( ${#left} < ${#right} )); then
        return 1
    fi
    [[ "${left}" > "${right}" ]]
}

tag_version_greater() {
    local candidate="${1#agent-v}" current="${2#agent-v}"
    local c_major c_minor c_patch o_major o_minor o_patch
    IFS=. read -r c_major c_minor c_patch <<< "${candidate}"
    IFS=. read -r o_major o_minor o_patch <<< "${current}"
    if decimal_component_greater "${c_major}" "${o_major}"; then return 0; fi
    if decimal_component_greater "${o_major}" "${c_major}"; then return 1; fi
    if decimal_component_greater "${c_minor}" "${o_minor}"; then return 0; fi
    if decimal_component_greater "${o_minor}" "${c_minor}"; then return 1; fi
    decimal_component_greater "${c_patch}" "${o_patch}"
}

# API 不可达时给出可行出路：代理需单独配置，或改用固定版本安装（该路径不查询 API）。
api_unreachable_hint() {
    warn "GitHub API (api.github.com) is unreachable."
    echo "    - Set GITHUB_API_PROXY if your network needs an API mirror"
    echo "    - Or pin PERI_INSTALL_VERSION=<tag> to install without the API"
}

# 下载失败时尽力区分“tag 不存在”与“该平台无制品”：固定版本路径没有预取资产清单，
# API 可达时补一次。查不到就只留通用提示，不掩盖原始失败。
report_release_assets() {
    local releases_json assets
    releases_json=$(github_api "${GITHUB_API}/releases/tags/$1") || return 0
    assets=$(echo "${releases_json}" | tr ',' '\n' | grep -F '"browser_download_url"' | cut -d'"' -f4 || true)
    [[ -z "${assets}" ]] && return 0
    echo ""
    warn "Assets published in $1:"
    echo "${assets}" | sed 's/^/  - /'
}

# --- SHA-256 verification (sha256sum or shasum) ---
# 校验和文件为 "<64-hex>  <文件名>" 行；逐资产 <asset>.sha256 与旧版 checksums.txt 清单通用。
verify_checksum() {
    local archive="$1"
    local checksum_file="$2"
    local expected_name="$3"
    local checksum_tool expected_digest actual_digest hash name extra

    if command -v sha256sum >/dev/null 2>&1; then
        checksum_tool=sha256sum
    elif command -v shasum >/dev/null 2>&1; then
        checksum_tool=shasum
    else
        error "Install sha256sum or shasum to verify downloads."
        return 1
    fi

    expected_digest=""
    while read -r hash name extra; do
        if [[ "${name}" == "${expected_name}" ]]; then
            expected_digest="${hash}"
            break
        fi
    done < <(tr -d '\r' < "${checksum_file}")

    if [[ ! "${expected_digest}" =~ ^[[:xdigit:]]{64}$ ]]; then
        error "No valid checksum entry for ${expected_name} in $(basename "${checksum_file}")."
        return 1
    fi

    if [[ "${checksum_tool}" == sha256sum ]]; then
        actual_digest=$(sha256sum "${archive}" | cut -d' ' -f1)
    else
        actual_digest=$(shasum -a 256 "${archive}" | cut -d' ' -f1)
    fi

    if [[ "${actual_digest}" != "${expected_digest}" ]]; then
        error "Checksum mismatch for ${expected_name}."
        error "  expected: ${expected_digest}"
        error "  actual:   ${actual_digest}"
        return 1
    fi
    info "Checksum verified: ${expected_name}"
}

# --- Cleanup Old Versions ---
cleanup_old_versions() {
    local install_dir="$1"
    local current_version="$2"

    # Collect agent-v* directories, excluding current version
    local old_dirs=()
    for d in "${install_dir}"/agent-v*; do
        [[ -d "$d" ]] || continue
        local base
        base=$(basename "$d")
        [[ "$base" == "$current_version" ]] && continue
        old_dirs+=("$d")
    done

    if [[ ${#old_dirs[@]} -eq 0 ]]; then
        info "No old versions to clean up."
        return
    fi

    echo ""
    warn "Found ${#old_dirs[@]} old version(s):"
    for d in "${old_dirs[@]}"; do
        local size
        size=$(du -sh "$d" 2>/dev/null | cut -f1)
        echo "  $(basename "$d")  (${size})"
    done
    local total_human
    total_human=$(du -sh "${old_dirs[@]}" 2>/dev/null | tail -1 | cut -f1)
    echo "  Total: ${total_human}"
    echo ""

    # Read from /dev/tty to work with curl | bash pipe
    if ! [[ -t 0 ]] && [[ -e /dev/tty ]]; then
        exec 3< /dev/tty
    else
        exec 3<&0
    fi

    echo -e "${YELLOW}[WARN]${NC}  Delete old versions? [y/N] " >/dev/tty
    local answer
    read -r answer <&3
    exec 3<&-

    case "${answer}" in
        [yY]|[yY][eE][sS])
            for d in "${old_dirs[@]}"; do
                rm -rf "$d"
                info "Removed: $(basename "$d")"
            done
            info "Cleaned up ${#old_dirs[@]} old version(s)."
            ;;
        *)
            info "Skipped cleanup."
            ;;
    esac
}

# --- Main ---
main() {
    INSTALL_DIR="${PERI_INSTALL_DIR:-${HOME}/.peri}"
    GITHUB_API="https://api.github.com/repos/konghayao/peri"
    RELEASES_DOWNLOAD_BASE="https://github.com/konghayao/peri/releases/download"

    echo ""
    info "Peri Agent Installer"
    info "-------------------------------"

    PLATFORM=$(detect_platform)
    ASSET_NAME="peri-${PLATFORM}.tar.gz"

    # 解析版本与资产 URL。固定版本时不查询 API：下载地址由 tag 与发布命名契约
    # （<asset>、checksums.txt）唯一确定，受限网络中 api.github.com 不必可达。
    RELEASE_JSON=""
    CHECKSUMS_URL=""
    if [[ -n "${PERI_INSTALL_VERSION:-}" ]]; then
        VERSION_TAG="${PERI_INSTALL_VERSION}"
        ASSET_DOWNLOAD_URL="${RELEASES_DOWNLOAD_BASE}/${VERSION_TAG}/${ASSET_NAME}"
        CHECKSUMS_URL="${RELEASES_DOWNLOAD_BASE}/${VERSION_TAG}/checksums.txt"
        info "Found release: ${VERSION_TAG} (pinned; GitHub API not queried)"
    else
        step "Fetching latest stable agent release..."
        # GitHub 列表按页返回（默认每页 30 条）：只看第一页会把更早发布、但仍更高的
        # 稳定版排除在 latest 之外。逐页扫描到短页/空页或上限，跨页比较版本。
        VERSION_TAG=""
        SELECT_RC=1
        page=1
        while (( page <= MAX_RELEASE_PAGES )); do
            if (( page == 1 )); then
                releases_url="${GITHUB_API}/releases?per_page=${RELEASE_PAGE_SIZE}"
            else
                releases_url="${GITHUB_API}/releases?per_page=${RELEASE_PAGE_SIZE}&page=${page}"
            fi
            RELEASES_JSON=$(github_api "${releases_url}") || {
                error "Failed to fetch releases from GitHub."
                api_unreachable_hint
                exit 1
            }

            PAGE_TAG=""
            PAGE_RC=0
            PAGE_TAG=$(printf '%s\n' "${RELEASES_JSON}" | select_latest_stable_tag) || PAGE_RC=$?
            if [[ "${PAGE_RC}" -eq 2 ]]; then
                SELECT_RC=2
                break
            fi
            if [[ "${PAGE_RC}" -eq 0 ]]; then
                if [[ -z "${VERSION_TAG}" ]] || tag_version_greater "${PAGE_TAG}" "${VERSION_TAG}"; then
                    VERSION_TAG="${PAGE_TAG}"
                fi
                SELECT_RC=0
            fi

            page_release_count=$(printf '%s\n' "${RELEASES_JSON}" | grep -c '"tag_name"[[:space:]]*:' || true)
            if (( page_release_count < RELEASE_PAGE_SIZE )); then
                break
            fi
            page=$((page + 1))
        done

        if [[ "${SELECT_RC}" -ne 0 ]]; then
            if [[ "${SELECT_RC}" -eq 1 ]]; then
                error "No stable agent release found (need agent-v<MAJOR>.<MINOR>.<PATCH>; prerelease/draft and non-semver tags are ignored)."
            else
                error "Could not parse GitHub releases response (expected pretty-printed JSON)."
            fi
            echo "    - Pin PERI_INSTALL_VERSION=<tag> to install a specific prerelease"
            exit 1
        fi

        # Fetch the specific release for asset list
        RELEASE_JSON=$(github_api "${GITHUB_API}/releases/tags/${VERSION_TAG}") || {
            error "Failed to fetch release '${VERSION_TAG}'."
            api_unreachable_hint
            exit 1
        }
        info "Found release: ${VERSION_TAG}"

        # Find matching asset（按精确文件名匹配，避免命中同前缀的 <asset>.sha256 校验和文件）
        ASSET_DOWNLOAD_URL=$(echo "${RELEASE_JSON}" | tr ',' '\n' | grep -F '"browser_download_url"' | grep -F "/${ASSET_NAME}\"" | head -1 | cut -d'"' -f4 || true)

        if [[ -z "${ASSET_DOWNLOAD_URL}" ]]; then
            error "No binary found for platform '${PLATFORM}'."
            echo ""
            echo "Available assets:"
            echo "${RELEASE_JSON}" | tr ',' '\n' | grep -F '"browser_download_url"' | cut -d'"' -f4 | sed 's/^/  - /'
            exit 1
        fi

        CHECKSUMS_URL=$(echo "${RELEASE_JSON}" | tr ',' '\n' | grep -F '"browser_download_url"' | grep -F '/checksums.txt"' | head -1 | cut -d'"' -f4 || true)
    fi

    info "Binary: ${ASSET_NAME}"

    # Create install directory
    VERSION_DIR="${INSTALL_DIR}/${VERSION_TAG}"
    mkdir -p "${VERSION_DIR}"

    TARGET="${VERSION_DIR}/peri"
    TARBALL="${VERSION_DIR}/${ASSET_NAME}"
    CHECKSUM_FILE="${VERSION_DIR}/${ASSET_NAME}.sha256"

    # Download tarball
    FINAL_URL=$(get_download_url "${ASSET_DOWNLOAD_URL}")
    if [[ "${FINAL_URL}" != "${ASSET_DOWNLOAD_URL}" ]]; then
        info "Using proxy: ${FINAL_URL}"
    fi

    step "Downloading..."
    if ! curl -fSL --progress-bar "${FINAL_URL}" -o "${TARBALL}"; then
        error "Download failed: ${FINAL_URL}"
        if [[ -z "${RELEASE_JSON}" ]]; then
            report_release_assets "${VERSION_TAG}"
            warn "Check that '${VERSION_TAG}' exists and publishes ${ASSET_NAME}."
        fi
        exit 1
    fi

    # 校验 SHA-256：逐资产 <asset>.sha256 自本版本起发布；旧 Release 只有 checksums.txt
    # 清单（待旧版本退场后可删除回退分支）。
    step "Verifying checksum..."
    if ! curl -fSL "$(get_download_url "${ASSET_DOWNLOAD_URL}.sha256")" -o "${CHECKSUM_FILE}" 2>/dev/null; then
        if [[ -z "${CHECKSUMS_URL}" ]]; then
            error "No checksum published for ${ASSET_NAME}."
            rm -f "${TARBALL}"
            exit 1
        fi
        warn "Per-asset checksum missing; falling back to checksums.txt"
        curl -fSL "$(get_download_url "${CHECKSUMS_URL}")" -o "${CHECKSUM_FILE}" || {
            error "Checksum download failed."
            rm -f "${TARBALL}"
            exit 1
        }
    fi

    if ! verify_checksum "${TARBALL}" "${CHECKSUM_FILE}" "${ASSET_NAME}"; then
        rm -f "${TARBALL}" "${CHECKSUM_FILE}"
        exit 1
    fi
    rm -f "${CHECKSUM_FILE}"

    # Extract tarball
    step "Extracting..."
    tar -xzf "${TARBALL}" -C "${VERSION_DIR}" || {
        error "Extraction failed."
        exit 1
    }
    rm -f "${TARBALL}"

    # 正式归档在根目录直接放 peri（mise 标准：安装器按归档内文件名暴露命令名，不剥离
    # 平台后缀）；兼容 ≤ agent-v3.19.x 的旧布局 peri-<platform>，待旧版本退场后可删除。
    if [[ ! -f "${TARGET}" ]]; then
        EXTRACTED=$(ls "${VERSION_DIR}"/peri-* 2>/dev/null | head -1 || true)
        if [[ -n "${EXTRACTED}" && -f "${EXTRACTED}" ]]; then
            mv "${EXTRACTED}" "${TARGET}"
        else
            error "No binary found in extracted tarball."
            ls -la "${VERSION_DIR}" || true
            exit 1
        fi
    fi

    # Make executable
    chmod +x "${TARGET}"
    info "Installed to: ${TARGET}"

    # Create symlink for convenience
    LINK="${INSTALL_DIR}/peri"
    BIN_LINK="${LINK}"
    rm -f "${LINK}"
    ln -sf "${TARGET}" "${LINK}"

    # Write current version
    echo "${VERSION_TAG}" > "${INSTALL_DIR}/current-version.txt"

    # --- PATH Setup ---
    if [[ "${PERI_NO_PATH_HINT:-}" != "1" ]]; then
        SHELL_PROFILE=""
        case "${SHELL:-}" in
            */zsh)  SHELL_PROFILE="${HOME}/.zshrc" ;;
            */bash) SHELL_PROFILE="${HOME}/.bashrc" ;;
            */fish) SHELL_PROFILE="${HOME}/.config/fish/config.fish" ;;
        esac

        if [[ -n "${SHELL_PROFILE}" ]]; then
            # Check for exact PATH entry (not substring: avoid .peri matching .perihelion)
            INSTALL_DIR_ESC="${INSTALL_DIR//\./\\.}"
            if ! grep -qE "(^|[:\" ])${INSTALL_DIR_ESC}([:\"\$ ]|$)" "${SHELL_PROFILE}" 2>/dev/null; then
                if [[ "${SHELL}" == */fish ]]; then
                    echo "set -gx PATH ${INSTALL_DIR} \$PATH" >> "${SHELL_PROFILE}"
                else
                    echo "export PATH=\"${INSTALL_DIR}:\$PATH\"" >> "${SHELL_PROFILE}"
                fi
                info "Added ${INSTALL_DIR} to PATH in ${SHELL_PROFILE}"
            fi
            # 立即生效：export 到当前进程。以 `source` 方式执行脚本时直接作用于
            # 当前窗口；管道/子进程执行时至少保证脚本内后续步骤与自检可用。
            export PATH="${INSTALL_DIR}:${PATH}"
            SHELL_PROFILE_SET=1
        else
            echo ""
            warn "Unknown shell. Add this directory to your PATH manually:"
            echo "    export PATH=\"${INSTALL_DIR}:\$PATH\""
            echo ""
        fi
    fi

    # Offer to clean up old versions
    cleanup_old_versions "${INSTALL_DIR}" "${VERSION_TAG}"

    # --- Workflow dependency check ---
    echo ""
    step "Checking workflow runner..."
    if command -v node &>/dev/null; then
        info "node found — bundled workflow runner is ready"
    else
        warn "node not found. Install Node.js for workflow support:"
        echo "    https://nodejs.org/"
        echo ""
    fi

    echo ""
    info "Installation complete! Version: ${VERSION_TAG}"
    echo ""

    if command -v "${BIN_LINK}" &>/dev/null || [[ -x "${BIN_LINK}" ]]; then
        info "Run 'peri' to start."
    else
        info "Run: ${BIN_LINK}"
    fi
    # 管道（curl | bash）或子进程（bash install.sh）执行时，脚本内 export
    # 无法穿透到父 shell——给出当前窗口立即生效的一行命令（source 方式执行
    # 则已生效，无需提示）。
    # 注意：curl | bash（stdin）执行时 BASH_SOURCE 未定义，set -u 下必须给默认值
    if [[ "${BASH_SOURCE[0]:-}" != "$0" && "${SHELL_PROFILE_SET:-}" == "1" ]]; then
        echo ""
        info "To use 'peri' in the current window immediately, run:"
        if [[ "${SHELL}" == */fish ]]; then
            echo "    set -gx PATH \"${INSTALL_DIR}\" \$PATH"
        else
            echo "    export PATH=\"${INSTALL_DIR}:\$PATH\""
        fi
        echo "    (or: source ${SHELL_PROFILE}; new terminal windows pick it up automatically)"
    fi
    echo ""
}

main
