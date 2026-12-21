"""Exercise warm-cache, root, private, and unused declaration checks in isolation."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class AuditTest(unittest.TestCase):
    def test_lean_audit(self):
        source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            (work / "scripts").mkdir()
            for file in ["lakefile.toml", "lean-toolchain", "scripts/Audit.lean", "scripts/audit.py"]:
                shutil.copy(source / file, work / file)
            (work / "H07").mkdir()
            (work / "H07/Durable").mkdir()
            (work / "H07.lean").write_text("import H07.Model\n", encoding="utf-8")
            (work / "H07/Model.lean").write_text(
                "private theorem testH07 : 1 = 1 := rfl\n", encoding="utf-8",
            )

            def check(expected):
                result = subprocess.run(
                    [sys.executable, "scripts/audit.py"], cwd=work, encoding="utf-8",
                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                )
                self.assertEqual(result.returncode == 0, expected == "Audit passed", result.stdout)
                self.assertIn(expected, result.stdout)

            check("Audit passed")
            for filename, mutant, expected in [
                ("H07/Omitted.lean", "theorem orphan : True := trivial", "Missing import: H07.Omitted"),
                ("H07/Durable/Omitted.lean", "theorem nested : True := trivial",
                 "Missing import: H07.Durable.Omitted"),
                ("H07.lean", "axiom unused : False", "Unexpected axiom: unused"),
                ("H07/Model.lean", "unsafe axiom unchecked : False", "Unexpected axiom: unchecked"),
                ("H07.lean", "theorem incomplete : False := by sorry", "uses 'sorry'"),
                ("H07/Model.lean", "private theorem unchecked : 1 = 1 := by native_decide",
                 "Lean.ofReduceBool"),
            ]:
                with self.subTest(filename=filename):
                    file = work / filename
                    original = file.read_text(encoding="utf-8") if file.exists() else None
                    file.write_text((original or "") + mutant + "\n", encoding="utf-8")
                    try:
                        check(expected)
                    finally:
                        if original is None:
                            file.unlink()
                        else:
                            file.write_text(original, encoding="utf-8")
            check("Audit passed")


if __name__ == "__main__":
    unittest.main()
