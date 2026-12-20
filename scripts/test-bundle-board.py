import hashlib
import io
from pathlib import Path
import runpy
import tempfile
import unittest
import zipfile

module = runpy.run_path(str(Path(__file__).with_name("bundle-board.py")))
bundle = module["bundle"]


def fixture(exe="vb", bad_digest=False):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as z:
        for member in [exe, "NOTICE", "LICENSE", "THIRD-PARTY-NOTICES.txt", "../escape"]:
            z.writestr(member, b"binary")
    data = stream.getvalue()
    digest = "0"*64 if bad_digest else hashlib.sha256(data).hexdigest()
    sums = "".join(f"{digest}  rs-board-{name}.zip\n" for name in module["TARGETS"].values())
    return lambda name, limit: sums.encode() if name == "SHA256SUMS" else data


class BundleTests(unittest.TestCase):
    def test_platforms_and_layout(self):
        for platform in module["TARGETS"]:
            with tempfile.TemporaryDirectory() as root:
                exe = "vb.exe" if platform.startswith("windows-") else "vb"
                bundle(platform, Path(root), fixture(exe))
                self.assertEqual((Path(root)/"board"/exe).read_bytes(), b"binary")
                self.assertFalse((Path(root)/"escape").exists())

    def test_reject_swapped_and_corrupt(self):
        for download in [fixture("vb.exe"), fixture(bad_digest=True)]:
            with tempfile.TemporaryDirectory() as root, self.assertRaises(ValueError):
                bundle("linux-x86_64", Path(root), download)


if __name__ == "__main__":
    unittest.main()
