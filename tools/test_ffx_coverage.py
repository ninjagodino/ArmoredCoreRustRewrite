"""Unit tests for tools/ffx_coverage.py (stdlib only)."""

import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ffx_coverage as fc  # noqa: E402


def obj(cls, body, names):
    return struct.pack("<hII", names.index(cls) + 1, 5, 10 + len(body)) + body


def dlvector(values=()):
    return struct.pack("<hI", 2, len(values)) + b"".join(struct.pack("<i", v) for v in values)


def param_list(params=()):
    return obj("FXSerializableParamList", struct.pack("<Ii", len(params), 0)
               + b"".join(params), NAMES)


def param_int(value):
    body = struct.pack("<i", value)
    prim = obj("FXSerializablePrimitive<dl_int32>", body, NAMES)
    return obj("FXSerializableParam", struct.pack("<i", 1) + prim, NAMES)


def param_action(aid, pl):
    return obj("FXSerializableParam", struct.pack("<i", 38) + struct.pack("<i", aid) + pl, NAMES)


def param_node(nid, pl):
    return obj("FXSerializableParam", struct.pack("<i", 37) + struct.pack("<i", nid) + pl, NAMES)


def action(aid, pl):
    return obj("FXSerializableAction", struct.pack("<i", aid) + pl, NAMES)


NAMES = [
    "FXSerializableEffect", "DLVector", "FXSerializableParamList", "FXSerializableParam",
    "FXSerializableStateMap", "FXSerializableState", "FXSerializableAction",
    "FXSerializableTrigger", "FXSerializableEvaluatable<dl_int32>", "FXResourceSet",
    "FXSerializablePrimitive<dl_int32>", "FXSerializablePrimitive<dl_float32>",
]


def ffx(eid=42, state_map=b""):
    body = struct.pack("<IiIIIhhI", 0, eid, 0, 0, 0, 0, 0, 0)
    body += param_list()
    body += param_list()
    body += obj("FXSerializableStateMap", struct.pack("<I", 1 if state_map else 0) + state_map, NAMES)
    body += obj("FXResourceSet", b"".join(dlvector() for _ in range(5)), NAMES)
    body += b"\0"
    names = b"".join(struct.pack("<I", len(n)) + n.encode("latin-1") for n in NAMES)
    header = (b"DLsE" + b"\x01\x03\x00\x00" + struct.pack("<II", 0, 0) + b"\0"
              + struct.pack("<I", 1) + struct.pack("<h", len(NAMES)) + names)
    return header + obj("FXSerializableEffect", body, NAMES)


def node_effect(eid=42):
    sub = param_list([param_int(0)] * 4 + [param_action(59, param_list())])
    top = param_list([param_node(2101, sub)])
    state = obj("FXSerializableState", struct.pack("<II", 1, 0) + action(14, top), NAMES)
    return ffx(eid, state)


def bnd3(name, payload):
    fmt = 0x06  # ids + names, uncompressed
    header = bytearray(0x20)
    header[0:4] = b"BND3"
    header[4:12] = b"07D7R6\0\0"
    header[0x0C] = fmt
    header[0x0D] = 1
    header[0x0E] = 1
    struct.pack_into(">I", header, 0x10, 1)
    entry_at = 0x20
    stride = 0x14
    encoded = name.encode("shift_jis") + b"\0"
    name_at = entry_at + stride
    data_at = name_at + len(encoded)
    entry = struct.pack(">B3xII", 0, len(payload), data_at)
    entry += struct.pack(">I", 1) + struct.pack(">I", name_at)
    return bytes(header) + entry + encoded + payload


class FfxCoverageTests(unittest.TestCase):
    def test_read_ffx_minimal(self):
        effect = fc.read_ffx(ffx(42))
        self.assertEqual(effect.id, 42)
        self.assertEqual(effect.states, [])
        self.assertEqual(effect.params1.params, [])

    def test_read_ffx_node_tree(self):
        effect = fc.read_ffx(node_effect(42))
        self.assertEqual(len(effect.states), 1)
        self.assertEqual(effect.states[0].actions[0].id, 14)
        node = effect.states[0].actions[0].params.params[0]
        self.assertEqual(node.value[0], 2101)
        action59 = node.value[1].params[4]
        self.assertEqual(action59.value[0], 59)
        cov = fc.Coverage(fc.HandlerSurface(look={59: {0}}, node_templates={2101}), {})
        fc.Walker(cov).run([effect])
        self.assertEqual(cov.status(59), "WIRED")
        self.assertFalse(cov.effect_has_gap(42))

    def test_read_ffx_rejects_magic(self):
        with self.assertRaises(fc.FfxError):
            fc.read_ffx(b"NOPE" + b"\0" * 64)

    def test_parse_bnd3(self):
        payload = ffx(7)
        entries = fc.parse_bnd3(bnd3("f0000007.ffx", payload))
        self.assertEqual(entries[0][0], "f0000007.ffx")
        self.assertEqual(entries[0][1], payload)

    def test_bucket_assignment(self):
        melee = {4104, 4211}
        self.assertEqual(fc.assign_bucket(299, melee), "ac_boost")
        self.assertEqual(fc.assign_bucket(4104, melee), "ac_weapons_melee")
        self.assertEqual(fc.assign_bucket(999, melee), "map_enemy_other")

    def test_extract_addresses(self):
        self.assertEqual(fc.extract_addresses("ctx 0x8314fdc0 and 0x82c711e0"),
                         ["0x82c711e0", "0x8314fdc0"])

    def test_parse_sfx_surface(self):
        text = r'''
fn look(id: i32, l: &ParamList) -> Option<Look> {
    let p = |i| param(l, i);
    Some(match id {
        59 => Look::Billboard { texture: int(l, 0), width: float_curve(p(1)),
                                spin: float_curve(p(22)) },
        _ => return None,
    })
}
fn particle_look(id: i32, l: &ParamList) -> Option<ParticleLook> {
    Some(match id {
        71 => ParticleLook { spawner: arg(l, 0), texture: int(l, 1) },
        _ => return None,
    })
}
impl Xf {
    fn read(a: Option<(i32, &ParamList)>) -> Self {
        match a {
            Some((36, l)) => Self { x: pair(l, 3) },
            _ => Self::default(),
        }
    }
}
impl Motion {
    fn read(a: Option<(i32, &ParamList)>) -> Self {
        match a {
            Some((34, l)) => Self { spin: [0, 2, 4].map(|i|
                (float_curve(param(l, i)), pair(l, i + 1))) },
            _ => Self::default(),
        }
    }
}
fn node(id: i32, l: &ParamList) -> Option<NodeDef> {
    match id {
        2101 | 2102 => None,
        _ => None,
    }
}
'''
        surf = fc.parse_sfx_surface(text)
        self.assertIn(59, surf.look)
        self.assertTrue({0, 1, 22}.issubset(surf.look[59]))
        self.assertEqual(surf.xf[36], {3})
        self.assertEqual(surf.motion[34], {0, 1, 2, 3, 4, 5})
        self.assertTrue({2101, 2102}.issubset(surf.node_templates))
        self.assertEqual(surf.arg_reads[71], {0})
        self.assertTrue({0, 1}.issubset(surf.particle_look[71]))

    def test_status_and_next(self):
        effects = [fc.Effect(119, fc.ParamList(), fc.ParamList(), [], []),
                   fc.Effect(120, fc.ParamList(), fc.ParamList(), [], []),
                   fc.Effect(999, fc.ParamList(), fc.ParamList(), [], [])]
        surface = fc.HandlerSurface(look={59: {0}}, emitter={28: {1}})
        cov = fc.Coverage(surface, {})
        action10 = fc.Action(10, fc.ParamList(0, [fc.Param(11, [(0.0, 1.0)])]))
        action71 = fc.Action(71, fc.ParamList(0, [fc.Param(1, 44, ("Arg", 5, 0))]))
        cov.add(effects[0], action10, "UNWIRED", ["no emitter handler"], "state0/a10", "emitter")
        cov.add(effects[1], action10, "UNWIRED", ["no emitter handler"], "state0/a10", "emitter")
        cov.add(effects[0], action71, "PARTIAL", ["ignores slot 0"], "state0/a71", "particle_look")
        self.assertEqual(cov.status(10), "UNWIRED")
        self.assertEqual(cov.status(71), "PARTIAL")
        self.assertTrue(cov.effect_has_gap(119))
        self.assertFalse(cov.effect_has_gap(999))
        rows = fc.bucket_summary(effects, cov, set())
        self.assertEqual(rows["ac_boost"]["unwired_actions"], 1)
        self.assertEqual(rows["ac_boost"]["partial_actions"], 1)
        ticket = fc.next_ticket("ac_boost", effects, cov, {}, {}, set())
        joined = "\n".join(ticket)
        self.assertIn("action=10", joined)
        self.assertIn("status=UNWIRED", joined)
        self.assertIn("f0000119", joined)
        self.assertIn("slot[0] kind 11", joined)
        self.assertLessEqual(len(fc.summary_table(rows)), 8)

    def test_empty_action_is_wired(self):
        action = fc.Action(0, fc.ParamList())
        self.assertTrue(fc.is_empty_action(action))
        effect = fc.Effect(1, fc.ParamList(), fc.ParamList(), [], [])
        cov = fc.Coverage(fc.HandlerSurface(), {})
        cov.add(effect, action, "WIRED", ["empty action (no params)"], "state0/a0")
        self.assertEqual(cov.status(0), "WIRED")


if __name__ == "__main__":
    unittest.main()
