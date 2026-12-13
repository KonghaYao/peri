#!/bin/bash
# Keep this file in scripts/ in the Peri client source tree.
set -euo pipefail

if [[ $# -gt 1 || ${1:-} == --help ]]; then
  printf '%s\n' '用法  bash scripts/package-macos.sh [签名身份]' \
    '面向 Apple Silicon 和 macOS 14 及以上。默认使用 NSH 本地临时签名。' \
    '优先使用已安装的 nsh 0.9.0，否则临时下载并校验官方 ARM64 工具链。'
  exit 0
fi
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
  echo '请在 Apple Silicon Mac 的原生终端运行。' >&2
  exit 1
fi
version=$(/usr/bin/sw_vers -productVersion)
if (( ${version%%.*} < 14 )); then
  echo 'Peri 需要 macOS 14 或更高版本。' >&2
  exit 1
fi
cd "$(dirname "$0")/.."
test -f nsh.json && test -f App.tsx || { echo '找不到 Peri 源码。' >&2; exit 1; }

stable='^nsh 0\.9\.0([[:space:]]|$)'
if command -v nsh >/dev/null 2>&1 && installed=$(nsh --version) && [[ $installed =~ $stable ]]; then
  cli=$(command -v nsh)
else
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/peri-nsh.XXXXXXXX")
  trap 'rm -rf -- "$tmp"' EXIT
  (
    cd "$tmp"
    /usr/bin/curl --proto '=https' --proto-redir '=https' -fsSL --retry 2 \
      'https://github.com/longbridge/nsh/releases/download/v0.9.0/nsh-macos-arm64.tar.gz' -o nsh.tgz
    printf '%s  nsh.tgz\n' eed54ce5bdcafee33fcc99d63203b5bfcae478cb805c72df35c8b65aa27a9913 | /usr/bin/shasum -a 256 -c -
    /usr/bin/tar -xzf nsh.tgz
  )
  cli="$tmp/nsh/bin/nsh"
fi

# Isolate each build so an interrupted retry never removes the last good app.
mkdir -p .nsh
out=$(mktemp -d "$PWD/.nsh/macos.XXXXXXXX")
if [[ $# == 1 ]]; then set -- --sign "$1"; fi
"$cli" package --target macos --arch arm64 -o "$out" "$@"
app="$out/Peri.app"
/usr/bin/plutil -lint "$app/Contents/Info.plist"
/usr/bin/file -b "$app/Contents/MacOS/Peri" | grep -w arm64
test -s "$app/Contents/Resources/nsh/bundle.nshc"
/usr/bin/codesign --verify --deep --strict --verbose=2 "$app"
# Keep the terminal visible for this launch's pairing code. The signed app
# stays untouched and closing the app also closes the owned Mini supervisor.
launcher="$out/Peri.command"
cat > "$launcher" <<'LAUNCH'
#!/bin/bash
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
app="$here/Peri.app"
/usr/bin/codesign --verify --deep --strict "$app"
cd "$here/../.."
exec node bridge/server.mjs --desktop "$app/Contents/MacOS/Peri" --launch "$@"
LAUNCH
chmod 700 "$launcher"
printf '验签通过。双击或执行以下启动器，同时启动本机服务和桌面应用\n  %q\n' "$launcher"
