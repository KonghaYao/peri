"""Exercise library boundaries, proof reuse and axiom checks with warm caches."""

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
            # An external intermediary exercises transitive dependency checks.
            with (work / "lakefile.toml").open("a", encoding="utf-8") as config:
                config.write('\n[[lean_lib]]\nname = "Shim"\n')
            files = {
                "AgentKernel.lean": "import AgentKernel.Model\n",
                "AgentKernel/Model.lean": (
                    "def kernelIdentity (n : Nat) := n\n"
                    "theorem fromKernel : 1 = 1 := kernelIdentity.eq_1 1\n"
                ),
                "H07.lean": "import H07.Model\n",
                "H07/Model.lean": "import AgentKernel.Model\ntheorem testH07 : 1 = 1 := fromKernel\n",
                "H26.lean": "import H26.Model\n",
                "H26/Model.lean": "import AgentKernel.Model\ntheorem testH26 : 1 = 1 := fromKernel\n",
                "H33.lean": "import H33.Model\n",
                "H33/Model.lean": "import H07.Model\nprivate theorem testH33 : 1 = 1 := testH07\n",
                "Shim.lean": "import H07.Model\n",
            }
            for topic in ("H27", "H30", "H31", "H32"):
                files[f"{topic}.lean"] = f"import {topic}.Model\n"
                files[f"{topic}/Model.lean"] = (
                    f"import AgentKernel.Model\ntheorem test{topic} : 1 = 1 := fromKernel\n"
                )
            for filename, content in files.items():
                file = work / filename
                file.parent.mkdir(exist_ok=True)
                file.write_text(content, encoding="utf-8")
            (work / "H07/Durable").mkdir()

            def check(expected):
                result = subprocess.run(
                    [sys.executable, "scripts/audit.py"], cwd=work, encoding="utf-8",
                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                )
                self.assertEqual(result.returncode == 0, expected == "Audit passed", result.stdout)
                self.assertIn(expected, result.stdout)

            check("Audit passed")
            for filename, mutant, expected in [
                ("H33/Omitted.lean", "theorem orphan33 : True := trivial", "Missing import: H33.Omitted"),
                ("H33.lean", files["H33.lean"] + "import H26.Model", "Cross-topic import: H33 imports H26.Model"),
                ("H26.lean", files["H26.lean"] + "import H33.Model", "Cross-topic import: H26 imports H33.Model"),
                ("H33/Model.lean", "import H07.Model\ntheorem testH33 : 1 = 1 := fromKernel",
                 "No proof in H33 uses an H07 theorem"),
                ("AgentKernel/Omitted.lean", "theorem orphanK : True := trivial",
                 "Missing import: AgentKernel.Omitted"),
                ("H27/Omitted.lean", "theorem orphan27 : True := trivial", "Missing import: H27.Omitted"),
                ("H30.lean", files["H30.lean"] + "import H31.Model",
                 "Cross-topic import: H30 imports H31.Model"),
                ("H31/Model.lean", "import AgentKernel.Model\ntheorem testH31 : 1 = 1 := rfl",
                 "No proof in H31 uses an AgentKernel theorem"),
                ("AgentKernel.lean", files["AgentKernel.lean"] + "import H27.Model",
                 "Cross-topic import: AgentKernel imports H27.Model"),
                ("H32/Omitted.lean", "theorem orphan32 : True := trivial", "Missing import: H32.Omitted"),
                ("H32.lean", files["H32.lean"] + "import H27.Model",
                 "Cross-topic import: H32 imports H27.Model"),
                ("H32/Model.lean", "import AgentKernel.Model\ntheorem testH32 : 1 = 1 := rfl",
                 "No proof in H32 uses an AgentKernel theorem"),
                ("H32.lean", files["H32.lean"] + "import H33.Model",
                 "Cross-topic import: H32 imports H33.Model"),
                ("H33.lean", files["H33.lean"] + "import H32.Model",
                 "Cross-topic import: H33 imports H32.Model"),
                # All topics import Model. The kernel root must also reach it.
                ("AgentKernel.lean", "import Init", "Missing import: AgentKernel.Model"),
                ("AgentKernel.lean", "import AgentKernel.Model\nimport H07.Model",
                 "Cross-topic import: AgentKernel imports H07.Model"),
                ("AgentKernel.lean", "import AgentKernel.Model\nimport H26.Model",
                 "Cross-topic import: AgentKernel imports H26.Model"),
                ("AgentKernel/Model.lean", files["AgentKernel/Model.lean"] + "axiom rogue : False",
                 "Unexpected axiom: rogue"),
                ("H26/Omitted.lean", "theorem orphan26 : True := trivial", "Missing import: H26.Omitted"),
                ("H26.lean", "import H26.Model\nimport H07.Model", "Cross-topic import: H26 imports H07.Model"),
                ("H07.lean", "import H07.Model\nimport H26.Model", "Cross-topic import: H07 imports H26.Model"),
                ("H26.lean", "import H26.Model\nimport Shim", "Cross-topic import: H26 imports H07.Model"),
                ("H26/Model.lean", files["H26/Model.lean"] + "axiom neverUsed : False",
                 "Unexpected axiom: neverUsed"),
                ("H07/Model.lean", "import AgentKernel.Model\ntheorem testH07 : 1 = 1 := rfl",
                 "No proof in H07 uses an AgentKernel theorem"),
                ("H07/Model.lean", "import AgentKernel.Model\n"
                 "theorem testH07 : kernelIdentity 1 = 1 := kernelIdentity.eq_1 1",
                 "No proof in H07 uses an AgentKernel theorem"),
                ("H26/Model.lean", "import AgentKernel.Model\ntheorem AgentKernel.fake : True := trivial\n"
                 "theorem testH26 : True := AgentKernel.fake",
                 "No proof in H26 uses an AgentKernel theorem"),
                ("H07/Omitted.lean", "theorem orphan : True := trivial", "Missing import: H07.Omitted"),
                ("H07/Durable/Omitted.lean", "theorem nested : True := trivial",
                 "Missing import: H07.Durable.Omitted"),
                ("H07.lean", files["H07.lean"] + "axiom unused : False", "Unexpected axiom: unused"),
                ("H07/Model.lean", files["H07/Model.lean"] + "unsafe axiom unchecked : False",
                 "Unexpected axiom: unchecked"),
                ("H07.lean", files["H07.lean"] + "theorem incomplete : False := by sorry", "uses 'sorry'"),
                ("H07/Model.lean", files["H07/Model.lean"] + "private theorem unchecked : 1 = 1 := by native_decide",
                 "Lean.ofReduceBool"),
            ]:
                with self.subTest(filename=filename, expected=expected):
                    file = work / filename
                    file.write_text(mutant + "\n", encoding="utf-8")
                    try:
                        check(expected)
                    finally:
                        if filename in files:
                            file.write_text(files[filename], encoding="utf-8")
                        else:
                            file.unlink()
            check("Audit passed")


if __name__ == "__main__":
    unittest.main()
