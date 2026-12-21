"""Check pure shift and targeting helpers from a pinned external oh-my-pi checkout."""

import argparse
from hashlib import sha256
from pathlib import Path
import subprocess
import tempfile


REVISION = "b74e6928ac1e9d84cf65eaa8d5e53c2eb8bd7906"
DIFF = "crates/diff/src/lib.rs"
PATCHER = "crates/edit/src/modes/hashline/patcher.rs"
EXPECTED = {
    DIFF: "106f46ea2bc73835e82ae65c879abcd4db859c6cec67f79180a4ee92c3a6432f",
    PATCHER: "3679d445310c851ef6630efaef4f62eb4c8429724a28b57554f309908109b7d4",
}


def checked_lines(root, path):
    data = (root / path).read_bytes()
    if sha256(data).hexdigest() != EXPECTED[path]:
        raise SystemExit(f"Unexpected bytes for {path}. Expected LF checkout at {REVISION}")
    return data.decode("utf-8").splitlines(keepends=True)


DRIVER = r"""
fn main() {
    let origin = "source_a()\nsource_b()\nsource_c()";
    let after = "source_a()\ninsert_x()\nsource_b()\nsource_c()";
    let lines: Vec<_> = after.split('\n').collect();
    let snapshot = VersionMap {
        seen: Arc::new(BTreeSet::from([2])),
        same_text: false,
        image: shifted_images(origin, after),
    };
    assert_eq!(snapshot.image, [Some(1), None, Some(2), Some(3)]);
    let maps = [snapshot];
    assert!(!images_seen(&maps, 2));
    assert!(images_seen(&maps, 3));
    assert!(!images_seen(&maps, 4));
    println!("1 insert: old 2 now seen at 3, inserted 2 unseen, old 3 unread");

    let changed = "source_a()\nmodify_b()\nsource_c()";
    assert_eq!(shifted_images(origin, changed), [Some(1), None, Some(3)]);
    println!("2 replacement: same number, no old image for the changed line");

    let next = vec!["source_b() // edited".into()];
    assert!(body_targets(&next, &lines, 3, 3, 3));
    assert!(!body_targets(&next, &lines, 2, 2, 2));
    println!("3 targeting: shifted anchor carries evidence, stale coordinate does not");

    let repeated = ["source_b()", "insert_x()", "source_b()", "source_c()"];
    assert!(!body_targets(&next, &repeated, 3, 3, 3));
    println!("4 targeting: duplicate evidence rejected");

    let mut range = vec!["insert_x()".into(), "source_b() // edited".into()];
    assert!(body_targets(&range, &lines, 2, 3, 3));
    range.push("source_c()".into());
    assert!(!body_targets(&range, &lines, 2, 3, 3));
    println!("5 targeting: both ends in order pass, echoing next line fails");
}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, help=f"oh-my-pi source root at {REVISION}")
    root = parser.parse_args().checkout
    diff = checked_lines(root, DIFF)
    patch = checked_lines(root, PATCHER)
    source = "".join([
        "#![forbid(unsafe_code)]\nuse std::{collections::BTreeSet, sync::Arc};\n",
        "mod omp_diff {\n", *diff[7:282], "}\n",
        patch[240], *patch[281:317], *patch[341:438], DRIVER,
    ])
    with tempfile.TemporaryDirectory() as tmp:
        binary = Path(tmp) / "evidence"
        subprocess.run(
            ["rustc", "--edition=2024", "-Dwarnings", "-Adead_code",
             "-C", "strip=symbols", "-o", binary, "-"],
            input=source, text=True, check=True, timeout=120, cwd=tmp,
        )
        subprocess.run([binary], check=True, timeout=10, cwd=tmp)


if __name__ == "__main__":
    main()
