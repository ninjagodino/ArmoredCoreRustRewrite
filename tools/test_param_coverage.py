import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import param_coverage as pc  # noqa: E402

GENERATED = """\
/// `BULLET_TEST_PARAM_ST` from `param/def/bullettest.def` (PARAMDEF format 101).
pub struct BulletTestSt {
    pub pad_x: f32,
    pub reserved_y: u8,
    pub constant_z: u32,
    pub used_w: f32,
    pub ignored_q: u16,
    pub dead_v: i32,
    pub deferred_v: f32,
}
pub struct BulletBatchSt {
    pub batch_a: f32,
    pub batch_b: f32,
    pub batch_c: f32,
}
pub static PARAM_BULLETTEST_BIN: &[Row<BulletTestSt>] = &[
    Row { id: 0, name: "a", data: BulletTestSt { pad_x: 0.0, reserved_y: 0, constant_z: 7, used_w: 1.0, ignored_q: 2, dead_v: -3, deferred_v: 1.0 } },
    Row { id: 1, name: "b", data: BulletTestSt { pad_x: 0.0, reserved_y: 0, constant_z: 7, used_w: 5.5, ignored_q: 4, dead_v: 9, deferred_v: 2.0 } },
];
pub static PARAM_BULLETBATCH_BIN: &[Row<BulletBatchSt>] = &[
    Row { id: 0, name: "c", data: BulletBatchSt { batch_a: 1.0, batch_b: 2.0, batch_c: 3.0 } },
    Row { id: 1, name: "d", data: BulletBatchSt { batch_a: 4.0, batch_b: 5.0, batch_c: 6.0 } },
];
pub static BULLETTEST_ST_FILES: &[(&str, &[Row<BulletTestSt>])] = &[
    ("param/bullettest.bin", PARAM_BULLETTEST_BIN),
];
pub static BULLETBATCH_ST_FILES: &[(&str, &[Row<BulletBatchSt>])] = &[
    ("param/bulletbatch.bin", PARAM_BULLETBATCH_BIN),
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
            "struct,field,kind,reason,evidence\n"
            "BulletTestSt,ignored_q,dead,debug only,0x82123456\n"
            "BulletTestSt,deferred_v,deferred,status system unbuilt,0x82123457\n",
            encoding="utf-8")
        (self.root / "private/dump").mkdir(parents=True)
        (self.root / "private/dump/system_paramlist.xml").write_bytes(
            b"\xff\xfe" + (
                '<?xml version="1.0"?><ResourceList><Resource>'
                '<Bin>$(Data)\\Param\\BulletTest.bin</Bin>'
                '</Resource></ResourceList>'
            ).encode("utf-16-le"))
        (self.root / "private/x360/vd").mkdir(parents=True)
        (self.root / "private/x360/vd/ACV2.pe").write_bytes(b"MZ" + b"\0" * 64)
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
        self.assertEqual(self.status("ignored_q"), "DEAD")
        self.assertEqual(self.status("deferred_v"), "DEFERRED")
        self.assertEqual(self.status("dead_v"), "UNWIRED")

    def test_ignore_kind_is_strict(self):
        bad = self.root / "sheets/param_ignore.csv"
        bad.write_text("struct,field,kind,reason,evidence\n"
                       "BulletTestSt,ignored_q,ignored,old schema,0x82123456\n",
                       encoding="utf-8")
        with self.assertRaises(ValueError):
            pc.load_ignore(bad)

    def test_cfg_test_code_is_stripped(self):
        self.assertEqual(self.status("dead_v"), "UNWIRED")
        self.assertEqual(self.status("used_w"), "WIRED")

    def test_cfg_test_use_does_not_hide_production(self):
        with tempfile.TemporaryDirectory() as other:
            root = Path(other)
            (root / "crates/acvd-data/src/generated").mkdir(parents=True)
            (root / "crates/acvd-sim/src").mkdir(parents=True)
            (root / "sheets").mkdir()
            (root / "crates/acvd-data/src/generated/test.rs").write_text(
                GENERATED, encoding="utf-8")
            (root / "crates/acvd-sim/src/lib.rs").write_text(
                "#[cfg(test)]\nuse crate::Thing;\n"
                "pub fn live(x: &BulletTestSt) { let _ = x.used_w; }\n"
                "#[cfg(test)]\nmod tests {\n"
                "    fn t(x: &BulletTestSt) { let _ = x.dead_v; }\n}\n",
                encoding="utf-8")
            audit = pc.build_audit(root)
            status = {f["field"]: f["status"] for f in audit["fields"]}
            self.assertEqual(status["used_w"], "WIRED")
            self.assertEqual(status["dead_v"], "UNWIRED")

    def test_part_and_ctrl_structs_bucket_to_arms(self):
        for name in ("AcCtrlParam", "AcPartStatSt", "PartsParamSt",
                     "GrowPartsPatternParamSt", "GrowPartsBulletParamSt"):
            self.assertEqual(pc.bucket_for(name), "arms/legs/core", name)
        self.assertEqual(pc.bucket_for("ArmweaponAiminfo"), "weapons/bullets")

    def test_unwired_range_and_next_limit(self):
        dead = next(f for f in self.audit["fields"] if f["field"] == "dead_v")
        self.assertEqual(dead["range"], "-3..9")
        text = pc.format_next(self.audit, "weapons/bullets", 2)
        self.assertIn("struct BulletBatchSt", text)
        self.assertIn("BulletBatchSt.batch_a", text)
        self.assertIn("1..4", text)
        self.assertNotIn("BulletTestSt.dead_v", text)
        self.assertNotIn("batch_c", text)
        self.assertNotIn("used_w", text)
        self.assertLessEqual(len(text.splitlines()), 35)

    def test_next_returns_one_whole_struct(self):
        text = pc.format_next(self.audit, "weapons/bullets", 20)
        self.assertIn("BulletBatchSt.batch_a", text)
        self.assertIn("BulletBatchSt.batch_b", text)
        self.assertIn("BulletBatchSt.batch_c", text)
        self.assertNotIn("BulletTestSt.dead_v", text)

    def test_orphan_sweep_marks_only_unlisted_tables(self):
        result = pc.orphan_report(self.audit, self.root)
        orphans = {row["struct"]: row for row in result["orphans"]}
        self.assertIn("BulletBatchSt", orphans)
        self.assertNotIn("BulletTestSt", orphans)
        self.assertEqual(orphans["BulletBatchSt"]["unwired"], 3)

    def test_orphan_apply_is_idempotent(self):
        result = pc.orphan_report(self.audit, self.root)
        ignore = self.root / "sheets/param_ignore.csv"
        self.assertEqual(pc.apply_orphans(self.audit, result, ignore, self.root), 3)
        self.assertEqual(pc.apply_orphans(self.audit, result, ignore, self.root), 0)
        text = ignore.read_text(encoding="utf-8")
        self.assertIn("BulletBatchSt,batch_a,dead", text)
        self.assertIn("table-level orphan", text)
        self.assertNotIn("BulletBatchSt,pad", text)
        self.assertNotIn("BulletTestSt,dead_v", text)

    def test_summary_is_compact(self):
        text = pc.format_summary(self.audit)
        self.assertLessEqual(len(text.splitlines()), 40)
        self.assertIn("TOTAL", text)
        self.assertIn("dead", text)
        self.assertIn("deferred", text)
        self.assertNotIn("ignore", text)
        self.assertEqual(self.audit["summary"]["DEAD"], 1)
        self.assertEqual(self.audit["summary"]["DEFERRED"], 1)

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
                             "struct,field,kind,reason,evidence")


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


    def test_multiline_generated_rows_are_parsed(self):
        text = '''\
pub struct MultiRowSt {
    pub a: f32,
    pub b: u8,
}
pub static PARAM_MULTI_BIN: &[Row<MultiRowSt>] = &[
    Row {
        id: 1,
        name: "x",
        data: MultiRowSt {
            a: 1.5,
            b: 2,
        },
    },
];
pub static MULTI_ST_FILES: &[(&str, &[Row<MultiRowSt>])] = &[
    ("param/multi.bin", PARAM_MULTI_BIN),
];
'''
        with tempfile.TemporaryDirectory() as tmp:
            generated = Path(tmp) / "generated"
            generated.mkdir()
            (generated / "multi.rs").write_text(text, encoding="utf-8")
            _, rows, tables, _ = pc.parse_generated(generated)
        self.assertEqual(len(rows["MultiRowSt"]), 1)
        self.assertEqual(rows["MultiRowSt"][0]["a"], "1.5")
        self.assertIn("param/multi.bin", tables["MultiRowSt"])


if __name__ == "__main__":
    unittest.main()
