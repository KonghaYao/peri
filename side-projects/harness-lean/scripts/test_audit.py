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
            (work / "H26").mkdir()
            (work / "H26.lean").write_text("import H26.Model\n", encoding="utf-8")
            (work / "H26/Model.lean").write_text("theorem testH26 : 3 = 3 := rfl\n", encoding="utf-8")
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
                ("H26/Omitted.lean", "theorem orphan26 : True := trivial", "Missing import: H26.Omitted"),
                ("H26.lean", "import H07.Model", "Cross-topic import: H26 imports H07.Model"),
                ("H07.lean", "import H26.Model", "Cross-topic import: H07 imports H26.Model"),
                ("H26/Model.lean", "axiom neverUsed : False", "Unexpected axiom: neverUsed"),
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
