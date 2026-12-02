import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import param_coverage as pc  # noqa: E402

GENERATED = """\
pub struct BulletTestSt {
    pub pad_x: f32,
    pub reserved_y: u8,
    pub constant_z: u32,
    pub used_w: f32,
    pub ignored_q: u16,
    pub dead_v: i32,
}
pub static PARAM_BULLETTEST_BIN: &[Row<BulletTestSt>] = &[
    Row { id: 0, name: "a", data: BulletTestSt { pad_x: 0.0, reserved_y: 0, constant_z: 7, used_w: 1.0, ignored_q: 2, dead_v: -3 } },
    Row { id: 1, name: "b", data: BulletTestSt { pad_x: 0.0, reserved_y: 0, constant_z: 7, used_w: 5.5, ignored_q: 4, dead_v: 9 } },
];
"""

PRODUCTION = """\
pub fn f(x: &BulletTestSt) {
    let _ = x.used_w; // placeholder value
}


// HACK 0x82123456 traced
pub fn g() {}
let mut _e = Entity::PLACEHOLDER;
#[cfg(test)]
mod tests {
    fn t(x: &BulletTestSt) { let _ = x.dead_v; }
}
"""


class ParamCoverageTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "crates/acvd-data/src/generated").mkdir(parents=True)
        (self.root / "crates/acvd-sim/src").mkdir(parents=True)
        (self.root / "sheets").mkdir()
        (self.root / "crates/acvd-data/src/generated/test.rs").write_text(
            GENERATED, encoding="utf-8")
        (self.root / "crates/acvd-sim/src/lib.rs").write_text(
            PRODUCTION, encoding="utf-8")
        (self.root / "sheets/param_ignore.csv").write_text(
            "struct,field,reason,evidence\nBulletTestSt,ignored_q,debug only,0x82123456\n",
            encoding="utf-8")
        self.audit = pc.build_audit(self.root)

    def tearDown(self):
        self.tmp.cleanup()

    def status(self, field):
        return next(f["status"] for f in self.audit["fields"] if f["field"] == field)

    def test_classification(self):
        self.assertEqual(self.status("pad_x"), "PADDING")
        self.assertEqual(self.status("reserved_y"), "PADDING")
        self.assertEqual(self.status("constant_z"), "PADDING")
        self.assertEqual(self.status("used_w"), "WIRED")
        self.assertEqual(self.status("ignored_q"), "IGNORED")
        self.assertEqual(self.status("dead_v"), "UNWIRED")

    def test_cfg_test_code_is_stripped(self):
        self.assertEqual(self.status("dead_v"), "UNWIRED")
        self.assertEqual(self.status("used_w"), "WIRED")

    def test_unwired_range_and_next_limit(self):
        dead = next(f for f in self.audit["fields"] if f["field"] == "dead_v")
        self.assertEqual(dead["range"], "-3..9")
        text = pc.format_next(self.audit, "weapons/bullets", 1)
        self.assertIn("BulletTestSt.dead_v", text)
        self.assertIn("-3..9", text)
        self.assertNotIn("used_w", text)
        self.assertLessEqual(len(text.splitlines()), 35)

    def test_summary_is_compact(self):
        text = pc.format_summary(self.audit)
        self.assertLessEqual(len(text.splitlines()), 40)
        self.assertIn("TOTAL", text)

    def test_placeholder_scan(self):
        hits = self.audit["placeholders"]
        self.assertTrue(any(h["line"] == 2 for h in hits))
        self.assertFalse(any(h["line"] == 5 for h in hits))
        self.assertFalse(any("Entity::PLACEHOLDER" in h["text"] for h in hits))

    def test_creates_ignore_header(self):
        with tempfile.TemporaryDirectory() as other:
            root = Path(other)
            pc.build_audit(root)
            self.assertEqual((root / "sheets/param_ignore.csv").read_text().strip(),
                             "struct,field,reason,evidence")


class SyncSymbolsTest(unittest.TestCase):
    def test_dry_run_validates_addresses(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sheets").mkdir()
            (root / "sheets/symbols.csv").write_text(
                "addr,name,summary,evidence\n"
                "0x8237ba68,GoodName,sum,ev\n"
                "0x836cad88,HighTextName,sum,ev\n"
                "0x8237ba6,Short,sum,ev\n"
                "0x9237ba68,WrongBase,sum,ev\n", encoding="utf-8")
            run = subprocess.run(
                [sys.executable, str(TOOLS / "sync_symbols.py"), "--dry-run",
                 "--root", str(root)],
                capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn("valid symbols: 2", run.stdout)
            self.assertIn("invalid rows: 2", run.stdout)
            self.assertIn("rename 0x8237ba68 GoodName", run.stdout)
            self.assertIn("rename 0x836cad88 HighTextName", run.stdout)

    def test_apply_fails_fast_without_bridge(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sheets").mkdir()
            (root / "sheets/symbols.csv").write_text(
                "addr,name,summary,evidence\n0x8237ba68,GoodName,sum,ev\n",
                encoding="utf-8")
            run = subprocess.run(
                [sys.executable, str(TOOLS / "sync_symbols.py"), "--apply",
                 "--root", str(root)],
                capture_output=True, text=True, timeout=5)
            self.assertEqual(run.returncode, 2)
            self.assertIn("not reachable", run.stderr)


if __name__ == "__main__":
    unittest.main()
