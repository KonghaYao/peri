"""Stage the tested, pinned rs-board release beside Peri's other resources."""
import hashlib
import io
from pathlib import Path
import re
import sys
import urllib.request
import zipfile

TAG = "v0.92.0"
BASE = f"https://github.com/KonghaYao/rs-board/releases/download/{TAG}"
TARGETS = {
    "linux-x86_64": "linux-amd64",
    "linux-aarch64": "linux-arm64",
    "macos-aarch64": "macos-arm64",
    "windows-x86_64": "windows-amd64",
}


def fetch(name, limit):
    with urllib.request.urlopen(f"{BASE}/{name}", timeout=90) as response:
        data = response.read(limit + 1)
        if len(data) > limit:
            raise ValueError(f"oversized {name}")
        return data


def bundle(platform, resources, download=fetch):
    if platform in {"macos-x86_64", "linux-riscv64"}:
        print(f"No native rs-board archive for {platform}. Set PERI_BOARD_BIN to use Board.")
        return
    name = f"rs-board-{TARGETS[platform]}.zip"
    exe = "vb.exe" if platform.startswith("windows-") else "vb"
    checksums = download("SHA256SUMS", 16384).decode("ascii").splitlines()
    matches = [line.split()[0] for line in checksums
               if re.fullmatch(r"[a-f0-9]{64}  " + re.escape(name), line)]
    if len(matches) != 1:
        raise ValueError(f"expected exactly one digest for {name}")
    data = download(name, 128 << 20)
    if hashlib.sha256(data).hexdigest() != matches[0]:
        raise ValueError(f"checksum mismatch for {name}")
    output = resources / "board"
    output.mkdir(parents=True, exist_ok=False)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for member in (exe, "NOTICE", "LICENSE", "THIRD-PARTY-NOTICES.txt"):
            if archive.namelist().count(member) != 1 or not 0 < archive.getinfo(member).file_size <= 256 << 20:
                raise ValueError(f"invalid release member {member}")
            (output / member).write_bytes(archive.read(member))
    (output / exe).chmod(0o755)
    (output / "SOURCE").write_text(f"{BASE}/{name}\n{matches[0]}\n", encoding="ascii")


if __name__ == "__main__":
    bundle(sys.argv[1], Path(sys.argv[2]))
