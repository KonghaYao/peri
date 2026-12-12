#!/bin/bash
# Complete the ad-hoc signing step of NSH 0.9.0 on the target machine.
set -euo pipefail
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
  echo '仅支持 Apple Silicon Mac。' >&2
  exit 1
fi
cd "$(dirname "$0")/.."
app='desktop/macos-arm64/Peri.app'
version=$(/usr/bin/sw_vers -productVersion)
if (( ${version%%.*} < 14 )); then
  echo '需要 macOS 14 或更高版本。' >&2
  exit 1
fi
if [[ ! -f MACOS-SHA256SUMS || ! -x "$app/Contents/MacOS/Peri" ]]; then
  echo '请先解压完整桌面包。' >&2
  exit 1
fi
if /usr/bin/codesign --verify --strict --deep "$app" 2>/dev/null; then
  echo '当前应用已通过签名验证。'
  exit 0
fi
/usr/bin/shasum -a 256 -c MACOS-SHA256SUMS
/usr/bin/plutil -lint "$app/Contents/Info.plist"
/usr/bin/file -b "$app/Contents/MacOS/Peri" | /usr/bin/grep -w arm64
/usr/bin/codesign --force --sign - --timestamp=none "$app"
/usr/bin/codesign --verify --deep --strict --verbose=2 "$app"
echo '本地临时签名已通过验证。可运行 node scripts/desktop.mjs 启动。'
