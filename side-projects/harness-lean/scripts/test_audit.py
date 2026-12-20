"""Exercise the Lean audit on a private copy, including a warm Lake cache."""

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


class AuditTest(unittest.TestCase):
    def test_rejects_unchecked_proofs(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(__file__).resolve().parents[1]
            work = shutil.copytree(
                source, Path(tmp) / source.name, ignore=shutil.ignore_patterns(".lake")
            )

            def check(expected=None):
                result = subprocess.run(
                    ["lake", "build"], cwd=work, text=True,
                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                )
                if result.returncode == 0:
                    result = subprocess.run(
                        ["lake", "env", "lean", "--stdin"], cwd=work, text=True,
                        input="import Peri\n#audit_peri\n",
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                    )
                if expected is None:
                    self.assertEqual(result.returncode, 0, result.stdout)
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(expected, result.stdout)

            check()
            unseen = work / "Peri/Unseen.lean"
            unseen.write_text("theorem unseen : True := by trivial\n", encoding="utf-8")
            check("Missing import in Peri.lean: Peri.Unseen")
            unseen.unlink()
            model = work / "Peri/Turn.lean"
            original = model.read_text(encoding="utf-8")
            for mutant, expected in [
                ("axiom unverified : False", "Unexpected axiom: unverified"),
                ("theorem incomplete : False := by sorry", "uses 'sorry'"),
                ("private theorem unchecked : 1 = 1 := by native_decide", "Lean.ofReduceBool"),
            ]:
                with self.subTest(mutant=mutant):
                    model.write_text(original + "\n" + mutant + "\n", encoding="utf-8")
                    check(expected)


if __name__ == "__main__":
    unittest.main()
