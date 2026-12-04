"""Audit FFX action coverage against `crates/acvd-game/src/sfx.rs` (Python stdlib only).

The tool reads the 360 disc, parses every `DLsE` effect in `sfx/*.ffxbnd` (and loose
`sfx/*.ffx`), walks each effect tree the way `sfx.rs` does, and classifies every action id as
WIRED, PARTIAL or UNWIRED. Full details go to `private/audit/ffx_gaps.md` / `.json`.

    py tools\\ffx_coverage.py                 # summary table + private/audit/ffx_gaps.*
    py tools\\ffx_coverage.py --next ac_boost # one actionable FFX action ticket
    py tools\\ffx_coverage.py --disc <iso>     # alternative image
"""

import argparse
import csv
import json
import re
import struct
import sys
import zlib
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
X360_ISO = ROOT / "armoredcoredumps/Armored Core - Verdict Day (USA)/Armored Core - Verdict Day (USA).iso"
NAMES_CSV = ROOT / "private/x360/dvdbnd_names.csv"
SHEET_ACTIONS = ROOT / "sheets/ffx_actions.csv"
SYMBOLS_CSV = ROOT / "sheets/symbols.csv"
CONSTS_CSV = ROOT / "private/index/consts.csv"
MELEE_SHEET = ROOT / "sheets/melee_ffx.csv"
WEAPON_ARM_SHEET = ROOT / "sheets/weapon_arm_sfx.csv"
AC_WEAPON_FX_SHEET = ROOT / "private/sheets/csv/sfx/param__acweaponsfxparam.csv"
HIT_FX_SHEET = ROOT / "private/sheets/csv/bullet/param__bullethitsfxparam.csv"
OUT_MD = ROOT / "private/audit/ffx_gaps.md"
OUT_JSON = ROOT / "private/audit/ffx_gaps.json"
SFX_RS = ROOT / "crates/acvd-game/src/sfx.rs"

SPARKS_SLOTS = {0, 1, 2, 3, 4, 5, 6, 7, 9, 12, 14, 16}  # sfx.rs fn sparks()

BUCKETS = ("ac_boost", "ac_weapons_melee", "map_enemy_other")
STATUSES = ("WIRED", "PARTIAL", "UNWIRED")
SEVERITY = {"WIRED": 0, "PARTIAL": 1, "UNWIRED": 2}

BOOST_IDS = {119, 120, 121, 131, 134, 137, 766, 1188, 1406} | set(range(299, 306))
EXPLICIT_MELEE_IDS = {4104, 4211, 4216, 4109, 98, 722, 1269}

SHEET_CAVEAT_RE = re.compile(
    r"TODO|FIXME|deferred|stub|placeholder|unimplemented|not wired|no-op", re.I
)
HEX_RE = re.compile(r"0x[0-9a-fA-F]{6,8}")
INT_RE = re.compile(r"-?\d+")
ARM_RE = re.compile(r"^[ \t]*(\d+(?:[ \t]*\|[ \t]*\d+)*)[ \t]*=>[ \t]*", re.M)
SOME_ARM_RE = re.compile(r"^[ \t]*Some\(\((\d+),[ \t]*l\)\)[ \t]*=>[ \t]*", re.M)
SLOT_PATTERNS = (
    re.compile(r"\b(?:param|int|tick|pair|tint|float_curve|color_curve|arg)\(\s*(?:l|m)\s*,\s*(\d+)"),
    re.compile(r"\bp\(\s*(?:l\s*,\s*)?(\d+)\s*\)"),
)

MAGIC_XDVDFS = b"MICROSOFT*XBOX*MEDIA"
SECTOR = 0x800
PARTITIONS = (0, 0x2080000, 0xFD90000, 0x18300000)
BHD5_MAGIC = b"BHD5"
LAYERS = (("bind/dvdbnd5_layer0.bhd", "bind/dvdbnd_layer0.bdt"),
          ("bind/dvdbnd5_layer1.bhd", "bind/dvdbnd_layer1.bdt"))

NODE_LAYOUTS = {
    # sfx.rs `node()`: action slots, child-node slots, and direct node slots.
    "2101": {"actions": {4: "look_or_sparks", 5: "xf", 6: "motion"}, "children": {8}, "nodes": set()},
    "2102": {"actions": {4: "look_or_sparks", 5: "xf", 6: "motion"}, "children": {8}, "nodes": set()},
    "2117": {"actions": {}, "children": set(), "nodes": set(range(5))},
    "2118": {"actions": {}, "children": set(), "nodes": set(range(5))},
    "2020": {"actions": {9: "emitter", 10: "xf|motion", 11: "xf|motion"}, "children": {8}, "nodes": set()},
    "2024": {"actions": {9: "emitter", 10: "xf|motion", 11: "xf|motion"}, "children": {8}, "nodes": set()},
    "2031": {"actions": {1: "emitter", 2: "xf|motion", 3: "xf|motion"}, "children": {0}, "nodes": set()},
    "2035": {"actions": {1: "emitter", 2: "xf|motion", 3: "xf|motion"}, "children": {0}, "nodes": set()},
    "2121": {"actions": {8: "motion", 9: "xf"}, "children": set(range(8)), "nodes": set()},
    "3000": {"actions": {5: "xf", 6: "motion"}, "children": {8}, "nodes": set()},
    "2023": {"actions": {11: "particle_look", 12: "emitter", 13: "gravity", 14: "xf",
                         15: "motion"}, "children": {17}, "nodes": set()},
    "2032": {"actions": {0: "particle_look", 1: "emitter", 2: "gravity", 3: "xf",
                         4: "motion"}, "children": {17}, "nodes": set()},
    "2034": {"actions": {0: "particle_look", 1: "emitter", 2: "gravity", 3: "xf",
                         4: "motion"}, "children": {17}, "nodes": set()},
}

# Exact dispatch anchors: 0x83188118 is the FXSerializableAction string xref in
# private/index/consts.csv; 0x83190798 is the node factory cited by sheets/ffx_actions.csv row 2101.
DISPATCH_ADDRESSES = [
    ("FXSerializableAction", "0x83188118"),
    ("FXSerializableParam", "0x83181010"),
    ("FFX node factory", "0x83190798"),
]


class FfxError(ValueError):
    pass


@dataclass
class Param:
    kind: int
    value: object
    extra: bytes = b""


@dataclass
class ParamList:
    unk: int = 0
    params: list = field(default_factory=list)


@dataclass
class Action:
    id: int
    params: ParamList


@dataclass
class State:
    actions: list
    triggers: list


@dataclass
class Effect:
    id: int
    params1: ParamList
    params2: ParamList
    states: list
    resources: list
    source: str = ""
    key: str = ""


@dataclass
class HandlerSurface:
    look: dict = field(default_factory=dict)
    particle_look: dict = field(default_factory=dict)
    xf: dict = field(default_factory=dict)
    motion: dict = field(default_factory=dict)
    emitter: dict = field(default_factory=dict)
    gravity: dict = field(default_factory=dict)
    sparks: set = field(default_factory=set)
    node_templates: set = field(default_factory=set)
    caveats: dict = field(default_factory=dict)
    # Action id -> slots read through `sfx.rs::arg` (an FFX argument reference resolver).
    arg_reads: dict = field(default_factory=dict)

    def handler(self, kind, aid):
        if kind == "look":
            return self.look.get(aid)
        if kind == "look_or_sparks":
            return self.look.get(aid) if aid in self.look else (set() if aid in self.sparks else None)
        if kind == "particle_look":
            return self.particle_look.get(aid)
        if kind == "xf":
            return self.xf.get(aid)
        if kind == "motion":
            return self.motion.get(aid)
        if kind == "emitter":
            return self.emitter.get(aid)
        if kind == "gravity":
            return self.gravity.get(aid)
        return None


# ---------------------------------------------------------------------------------------------
# Disc access: XDVDFS + BHD5 + DCX + BND3.

class DiscImage:
    def __init__(self, path):
        self.path = Path(path)
        self.file = self.path.open("rb")
        self.base = None
        root = root_size = None
        for base in PARTITIONS:
            self.file.seek(base + 32 * SECTOR)
            head = self.file.read(28)
            if head[:20] == MAGIC_XDVDFS:
                self.base = base
                root, root_size = struct.unpack_from("<II", head, 20)
                break
        if self.base is None:
            self.file.close()
            raise FfxError(f"{self.path}: no XDVDFS volume")
        self.files = {}
        self._walk(root, root_size, "")

    def _walk(self, sector, size, prefix):
        stack = [(sector, size, prefix)]
        while stack:
            sec, ln, pre = stack.pop()
            self.file.seek(self.base + sec * SECTOR)
            table = self.file.read(ln)
            if len(table) != ln:
                continue
            nodes = [0]
            seen = set()
            while nodes:
                off = nodes.pop()
                if off in seen or off + 14 > len(table) or table[off:off + 4] == b"\xff" * 4:
                    continue
                seen.add(off)
                left, right, start, length, attr, nlen = struct.unpack_from("<HHIIBB", table, off)
                name = table[off + 14:off + 14 + nlen].decode("latin-1", "replace")
                path = pre + name.lower()
                if attr & 0x10:
                    if length:
                        stack.append((start, length, path + "/"))
                else:
                    self.files[path] = (start, length)
                if left:
                    nodes.append(left * 4)
                if right:
                    nodes.append(right * 4)

    def extent(self, path):
        return self.files.get(path.replace("\\", "/").strip("/").lower())

    def read_file(self, path):
        ext = self.extent(path)
        if not ext:
            raise FfxError(f"{path}: not on the disc")
        self.file.seek(self.base + ext[0] * SECTOR)
        return self.file.read(ext[1])

    def close(self):
        self.file.close()


def path_hash(path):
    p = path.replace("\\", "/").lower()
    if not p.startswith("/"):
        p = "/" + p
    h = 0
    for ch in p.encode("utf-8"):
        h = (h * 37 + ch) & 0xFFFFFFFF
    return h


def read_bhd5(data):
    if not data.startswith(BHD5_MAGIC):
        raise FfxError("not a BHD5")
    buckets, at = struct.unpack_from(">II", data, 0x10)
    out = {}
    for b in range(buckets):
        count, entries = struct.unpack_from(">II", data, at + 8 * b)
        for i in range(count):
            h, size, off = struct.unpack_from(">IIQ", data, entries + 16 * i)
            out[h] = (size, off)
    return out


def unwrap_dcx(data):
    if not data.startswith(b"DCX\0") or data[0x28:0x2C] != b"DFLT":
        return data
    size = struct.unpack_from(">I", data, 0x20)[0]
    return zlib.decompress(data[0x4C:0x4C + size])


def parse_bnd3(data):
    if not data.startswith(b"BND3"):
        raise FfxError("not a BND3")
    raw_format = data[0x0C]
    bit_big_endian = data[0x0E]
    if bit_big_endian or (raw_format & 1 and not raw_format & 0x80):
        fmt = raw_format
    else:
        fmt = int(f"{raw_format:08b}"[::-1], 2)
    count = struct.unpack_from(">I", data, 0x10)[0]
    stride = 0x0C + 4 * sum(1 for bit in (0x02, 0x0C, 0x20) if fmt & bit)
    entries = []
    for i in range(count):
        at = 0x20 + i * stride
        flags = data[at]
        stored, off = struct.unpack_from(">II", data, at + 4)
        p = at + 12
        if fmt & 0x02:
            p += 4
        name = None
        if fmt & 0x0C:
            no = struct.unpack_from(">I", data, p)[0]
            p += 4
            end = data.find(b"\0", no)
            if end < 0:
                raise FfxError(f"BND3 entry {i}: unterminated name")
            name = data[no:end].decode("shift_jis", "replace")
        size = struct.unpack_from(">I", data, p)[0] if fmt & 0x20 else stored
        raw = data[off:off + stored]
        if flags & 0x01:
            try:
                raw = zlib.decompress(raw)
            except zlib.error as exc:
                raise FfxError(f"BND3 entry {name or i}: zlib: {exc}") from exc
        raw = unwrap_dcx(raw)
        # `size` is the advertised uncompressed length; some binders over-report it, so the
        # parser trusts the actual decompressed payload (as acvd-formats does).
        entries.append((name or f"#{i}", raw))
    return entries


def list_disc_ffx_paths():
    paths = []
    if NAMES_CSV.exists():
        with NAMES_CSV.open(newline="", encoding="utf-8") as f:
            for row in csv.DictReader(f):
                p = (row.get("path") or "").strip()
                low = p.lower()
                if not p or not low.startswith("/"):
                    continue
                if low.endswith(".ffxbnd") or low.endswith(".ffx"):
                    paths.append(p)
    for p in ("/sfx/acv_commoneffects.ffxbnd", "/menusfx/acv_commoneffects.ffxbnd",
              "/sfx/f0004092.ffx", "/sfx/f0004226.ffx"):
        if p not in paths:
            paths.append(p)
    return sorted(set(paths))


def load_effects(disc_path):
    image = DiscImage(disc_path)
    try:
        layers = []
        for bhd_name, bdt_name in LAYERS:
            bhd = image.read_file(bhd_name)
            entries = read_bhd5(bhd)
            bdt = image.extent(bdt_name)
            if not bdt:
                continue
            layers.append((entries, bdt[0] * SECTOR + image.base))
        effects = []
        seen = {}
        for path in list_disc_ffx_paths():
            h = path_hash(path)
            blob = None
            for entries, bdt_abs in layers:
                if h in entries:
                    size, off = entries[h]
                    image.file.seek(bdt_abs + off)
                    blob = image.file.read(size)
                    break
            if blob is None:
                continue
            blob = unwrap_dcx(blob)
            if blob.startswith(b"BND3"):
                for name, raw in parse_bnd3(blob):
                    if raw.startswith(b"DLsE"):
                        eff = read_ffx(raw)
                        eff.source = path
                        eff.key = f"{path}|{name}"
                        if eff.id in seen:
                            seen[eff.id].source += f",{path}"
                        else:
                            seen[eff.id] = eff
                            effects.append(eff)
            elif blob.startswith(b"DLsE"):
                eff = read_ffx(blob)
                eff.source = path
                eff.key = path
                if eff.id in seen:
                    seen[eff.id].source += f",{path}"
                else:
                    seen[eff.id] = eff
                    effects.append(eff)
        return image, effects
    finally:
        image.close()


# ---------------------------------------------------------------------------------------------
# FFX (DLsE) reader, ported from acvd-formats::ffx.

class _Le:
    def __init__(self, data):
        self.d = data
        self.at = 4
        self.names = []

    def bytes(self, n):
        end = self.at + n
        if end > len(self.d):
            raise FfxError(f"read of {n} bytes at {self.at:#x} runs past end")
        b = self.d[self.at:end]
        self.at = end
        return b

    def i16(self):
        return struct.unpack("<h", self.bytes(2))[0]

    def u32(self):
        return struct.unpack("<I", self.bytes(4))[0]

    def i32(self):
        return struct.unpack("<i", self.bytes(4))[0]

    def f32(self):
        return struct.unpack("<f", self.bytes(4))[0]

    def class_name(self):
        i = self.i16()
        if i < 1 or i > len(self.names):
            raise FfxError(f"class index {i} at {self.at - 2:#x}")
        return self.names[i - 1]

    def open(self, want):
        start = self.at
        got = self.class_name()
        if got != want:
            raise FfxError(f"expected {want} at {start:#x}, found {got}")
        self.u32()
        return start + self.u32()

    def close(self, end, what):
        if self.at != end:
            raise FfxError(f"{what} ends at {end:#x}, read to {self.at:#x}")

    def prim(self):
        start = self.at
        cls = self.class_name()
        prefix = "FXSerializablePrimitive<"
        if not cls.startswith(prefix) or not cls.endswith(">"):
            raise FfxError(f"expected primitive at {start:#x}, found {cls}")
        kind = cls[len(prefix):-1]
        self.u32()
        end = start + self.u32()
        if kind == "dl_int32":
            value = self.i32()
        else:
            value = []
            while self.at < end:
                value.append(self.f32())
            value = tuple(value)
        self.close(end, cls)
        return kind, value

    def int(self):
        kind, value = self.prim()
        if kind != "dl_int32":
            raise FfxError(f"expected dl_int32, found {kind}")
        return value

    def float(self):
        kind, value = self.prim()
        if not isinstance(value, tuple) or len(value) != 1:
            raise FfxError(f"expected one float in {kind}")
        return value[0]

    def color(self):
        kind, value = self.prim()
        if not isinstance(value, tuple) or len(value) != 4:
            raise FfxError(f"expected four floats in {kind}")
        return value

    def keys(self, fn):
        n = self.u32()
        return [(self.float(), fn()) for _ in range(n)]

    def list(self):
        end = self.open("FXSerializableParamList")
        n = self.u32()
        unk = self.i32()
        params = [self.param() for _ in range(n)]
        self.close(end, "param list")
        return ParamList(unk, params)

    def param(self):
        end = self.open("FXSerializableParam")
        kind = self.i32()
        if kind == 1:
            value = self.int()
        elif kind == 2:
            value = [self.int() for _ in range(self.u32())]
        elif kind in (3, 5, 6, 89):
            value = self.keys(self.int)
        elif kind == 7:
            value = self.float()
        elif kind in (9, 10, 11, 12):
            value = self.keys(self.float)
        elif kind in (13, 14):
            value = self.keys(lambda: [self.float(), self.float(), self.float()])
        elif kind == 15:
            value = self.color()
        elif kind in (17, 18, 19, 20):
            value = self.keys(self.color)
        elif kind in (21, 22):
            value = self.keys(lambda: [self.color(), self.color(), self.color()])
        elif kind in (37, 38):
            value = (self.i32(), self.list())
        elif kind in (40, 41, 68, 69):
            value = self.i32()
        elif kind in (44, 45, 46, 47, 59, 60, 66, 71, 87):
            value = ("Arg", self.i32(), self.i32())
        elif kind == 70:
            value = self.float()
        elif kind == 79:
            value = ("pair", self.int(), self.int())
        elif kind == 81:
            value = ("fpair", self.float(), self.float())
        elif kind == 82:
            value = ("scaled", self.param(), self.float())
        elif kind == 83:
            value = ("cpair", self.color(), self.color())
        elif kind == 84:
            value = ("scaledc", self.param(), self.color())
        elif kind == 85:
            value = ("tpair", self.float(), self.float())
        else:
            value = ("raw", self.bytes(max(0, end - self.at)))
        if self.at < end:
            self.bytes(end - self.at)
        self.close(end, "param")
        return Param(kind, value)

    def eval(self):
        end = self.open("FXSerializableEvaluatable<dl_int32>")
        op = self.i32()
        self.i32()
        if op == 1:
            value = ("const", self.i32())
        elif op in (2, 3):
            value = (op, self.i32(), self.i32())
        elif op in (4, 5, 21, 22, 23, 24):
            value = (op,)
        elif 8 <= op <= 15:
            right = self.eval()
            value = (op, self.eval(), right)
        elif op == 20:
            value = (op, self.eval())
        else:
            raise FfxError(f"evaluatable opcode {op}")
        self.close(end, "evaluatable")
        return value

    def effect(self):
        self.open("FXSerializableEffect")
        if self.u32() != 0:
            raise FfxError("effect word 0")
        eid = self.i32()
        self.u32()
        self.u32()
        self.u32()
        self.i16()
        self.i16()
        self.u32()
        params1 = self.list()
        params2 = self.list()
        map_end = self.open("FXSerializableStateMap")
        states = []
        for _ in range(self.u32()):
            state_end = self.open("FXSerializableState")
            na = self.u32()
            nt = self.u32()
            actions = []
            for _ in range(na):
                action_end = self.open("FXSerializableAction")
                actions.append(Action(self.i32(), self.list()))
                self.close(action_end, "action")
            triggers = []
            for _ in range(nt):
                trig_end = self.open("FXSerializableTrigger")
                triggers.append((self.i32(), self.eval()))
                self.close(trig_end, "trigger")
            self.close(state_end, "state")
            states.append(State(actions, triggers))
        self.close(map_end, "state map")
        res_end = self.open("FXResourceSet")
        resources = []
        for _ in range(5):
            if self.class_name() != "DLVector":
                raise FfxError("expected DLVector")
            resources.append([self.i32() for _ in range(self.u32())])
        self.close(res_end, "resource set")
        if self.u8() != 0:
            raise FfxError(f"effect {eid} tail")
        return Effect(eid, params1, params2, states, resources)

    def u8(self):
        return self.bytes(1)[0]


def read_ffx(data):
    if not data.startswith(b"DLsE"):
        raise FfxError("not a DLsE effect")
    r = _Le(data)
    if r.bytes(4) != b"\x01\x03\x00\x00":
        raise FfxError("DLsE version bytes")
    if r.u32() != 0 or r.u32() != 0 or r.u8() != 0 or r.u32() != 1:
        raise FfxError("DLsE header")
    count = r.i16()
    for _ in range(count):
        ln = r.u32()
        r.names.append(r.bytes(ln).decode("latin-1", "replace"))
    return r.effect()


# ---------------------------------------------------------------------------------------------
# sfx.rs surface parser.

def _brace_block(text, open_at):
    depth = 0
    i = open_at
    while i < len(text):
        c = text[i]
        if c == "/" and i + 1 < len(text) and text[i + 1] == "/":
            j = text.find("\n", i)
            if j < 0:
                break
            i = j + 1
            continue
        if c == '"':
            i += 1
            while i < len(text):
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return len(text)


def _find_block(text, pattern):
    m = re.search(pattern, text)
    if not m:
        return ""
    open_at = text.find("{", m.end())
    if open_at < 0:
        return ""
    return text[open_at:_brace_block(text, open_at)]


def _parse_numeric_arms(body, arm_re=ARM_RE):
    matches = list(arm_re.finditer(body))
    for i, m in enumerate(matches):
        ids = {int(x) for x in re.findall(r"\d+", m.group(1))}
        chunk = body[m.end():matches[i + 1].start() if i + 1 < len(matches) else len(body)]
        yield ids, chunk


ARG_RE = re.compile(r"\barg\(\s*(?:l|m)\s*,\s*(\d+)")


def _arm_args(chunk):
    return {int(x) for x in ARG_RE.findall(chunk)}


def _merge_arg_reads(surf, ids, chunk):
    slots = _arm_args(chunk)
    if slots:
        for aid in ids:
            surf.arg_reads[aid] = surf.arg_reads.get(aid, set()) | slots


def _arm_slots(chunk):
    slots = set()
    for pat in SLOT_PATTERNS:
        slots.update(int(x) for x in pat.findall(chunk))
    # `[0, 2, 4].map(|i| (..., pair(l, i + 1)))` in Motion::read action 34.
    for m in re.finditer(r"\[([0-9,\s]+)\]\.map\(\|i\|", chunk):
        bases = [int(x) for x in re.findall(r"\d+", m.group(1))]
        slots.update(bases)
        if re.search(r"i\s*\+\s*1", chunk):
            slots.update(b + 1 for b in bases)
    return slots


def _caveat(chunk):
    return bool(SHEET_CAVEAT_RE.search(chunk))


def default_surface():
    return HandlerSurface(
        look={59: {0, 1, 2, 7, 8, 9, 10, 11, 21, 22},
              107: {2, 3, 4, 5, 6},
              61: {0, 1, 2, 3, 7, 8, 9, 15, 16, 17},
              24: {0, 2},
              43: {3, 4, 6, 7, 9, 10, 13, 14, 16},
              40: {0, 6, 7, 9, 10, 12, 15, 16}},
        particle_look={71: set(range(44)),
                       108: {1, 2, 3, 4, 5, 6, 7, 12, 13, 16, 17, 18, 19, 20, 21},
                       82: {1, 2, 3, 4, 9}},
        xf={35: {0, 1, 2, 3, 4, 5}, 36: set(range(12))},
        motion={1: {0, 1, 2, 3, 4, 5, 6, 7}, 34: {0, 1, 2, 3, 4, 5},
                113: {0, 6, 7, 8, 9, 10, 11}},
        emitter={28: {1, 3, 4, 5, 8, 9}, 30: {1, 2, 4, 5, 6, 10, 12},
                 31: {1, 2, 4, 5, 6, 9, 11}, 117: {4, 6, 7, 8, 11, 14},
                 4: {1}},
        gravity={55: {0, 1, 2}},
        sparks={10003},
        node_templates={2101, 2102, 2117, 2118, 2020, 2024, 2031, 2035, 2023, 2032, 2034},
        arg_reads={71: {0}},
    )


def parse_sfx_surface(text):
    surf = default_surface()
    # Prefer values parsed from the live source; fall back to the table above if a pattern moves.
    look = {}
    body = _find_block(text, r"fn look\(id: i32, l: &ParamList\)")
    if body:
        for ids, chunk in _parse_numeric_arms(body):
            for aid in ids:
                look[aid] = _arm_slots(chunk)
                _merge_arg_reads(surf, ids, chunk)
                if _caveat(chunk):
                    surf.caveats.setdefault(aid, []).append("sfx.rs look caveat")
    if look:
        surf.look = look

    plook = {}
    body = _find_block(text, r"fn particle_look\(id: i32, l: &ParamList\)")
    if body:
        for ids, chunk in _parse_numeric_arms(body):
            for aid in ids:
                plook[aid] = _arm_slots(chunk)
                _merge_arg_reads(surf, ids, chunk)
                if _caveat(chunk):
                    surf.caveats.setdefault(aid, []).append("sfx.rs particle_look caveat")
    if plook:
        surf.particle_look = plook

    for typ, attr in (("Xf", "xf"), ("Motion", "motion"), ("Emitter", "emitter")):
        block = _find_block(text, re.escape(f"impl {typ}"))
        read = _find_block(block, r"fn read\(") if block else ""
        parsed = {}
        if read:
            for ids, chunk in _parse_numeric_arms(read, SOME_ARM_RE):
                for aid in ids:
                    parsed[aid] = _arm_slots(chunk)
                    _merge_arg_reads(surf, ids, chunk)
                    if _caveat(chunk):
                        surf.caveats.setdefault(aid, []).append(f"sfx.rs {typ} caveat")
        if parsed:
            setattr(surf, attr, parsed)

    body = _find_block(text, r"fn gravity\(")
    if body:
        parsed = {}
        for ids, chunk in _parse_numeric_arms(body, SOME_ARM_RE):
            for aid in ids:
                parsed[aid] = _arm_slots(chunk)
                _merge_arg_reads(surf, ids, chunk)
                if _caveat(chunk):
                    surf.caveats.setdefault(aid, []).append("sfx.rs gravity caveat")
        if parsed:
            surf.gravity = parsed

    node_body = _find_block(text, r"fn node\(id: i32, l: &ParamList\)")
    if node_body:
        templates = set()
        for ids, _ in _parse_numeric_arms(node_body):
            templates.update(ids)
        if templates:
            surf.node_templates = templates
    return surf


# ---------------------------------------------------------------------------------------------
# Sheet / reference loading.

def load_action_sheet(path):
    rows = {}
    if not path.exists():
        return rows
    with path.open(newline="", encoding="utf-8-sig") as f:
        for row in csv.DictReader(f):
            try:
                aid = int((row.get("action") or "").strip())
            except ValueError:
                continue
            rows[aid] = row
    return rows


def load_melee_ids():
    ids = set(EXPLICIT_MELEE_IDS)
    if MELEE_SHEET.exists():
        with MELEE_SHEET.open(newline="", encoding="utf-8-sig") as f:
            for row in csv.DictReader(f):
                if (row.get("unit") or "").strip().lower() != "ffx id":
                    continue
                for x in INT_RE.findall(row.get("value") or ""):
                    v = int(x)
                    if v:
                        ids.add(v)
    if WEAPON_ARM_SHEET.exists():
        with WEAPON_ARM_SHEET.open(newline="", encoding="utf-8-sig") as f:
            for row in csv.DictReader(f):
                for key, value in row.items():
                    k = (key or "").strip().lower()
                    if not k.endswith("_sfx") or k in ("hit_id",):
                        continue
                    for x in INT_RE.findall(value or ""):
                        v = int(x)
                        if v:
                            ids.add(v)
    if AC_WEAPON_FX_SHEET.exists():
        with AC_WEAPON_FX_SHEET.open(newline="", encoding="utf-8-sig") as f:
            for row in csv.DictReader(f):
                for key, value in row.items():
                    if not (key or "").lower().endswith("sfxid"):
                        continue
                    for x in INT_RE.findall(value or ""):
                        v = int(x)
                        if v:
                            ids.add(v)
    if HIT_FX_SHEET.exists():
        with HIT_FX_SHEET.open(newline="", encoding="utf-8-sig") as f:
            for row in csv.DictReader(f):
                for key, value in row.items():
                    k = (key or "").strip().lower()
                    if k in ("id", "name"):
                        continue
                    for x in INT_RE.findall(value or ""):
                        v = int(x)
                        if v:
                            ids.add(v)
    return ids


def assign_bucket(eid, melee_ids):
    if eid in BOOST_IDS:
        return "ac_boost"
    if eid in melee_ids:
        return "ac_weapons_melee"
    return "map_enemy_other"


def extract_addresses(text):
    return sorted(set(HEX_RE.findall(text or "")), key=lambda x: int(x, 16))


def load_reference_addresses():
    sheet = load_action_sheet(SHEET_ACTIONS)
    by_action = defaultdict(set)
    for aid, row in sheet.items():
        text = " ".join(str(v or "") for v in row.values())
        for addr in extract_addresses(text):
            by_action[aid].add(addr)
    # Symbols can name an action or the effect id in its summary/evidence.
    if SYMBOLS_CSV.exists():
        with SYMBOLS_CSV.open(newline="", encoding="utf-8-sig") as f:
            for row in csv.DictReader(f):
                text = " ".join(str(v or "") for v in row.values())
                addrs = extract_addresses(text)
                if not addrs:
                    continue
                for aid in sheet:
                    if (re.search(rf"\baction[ _-]?{aid}\b", text, re.I)
                            or re.search(rf"\bid[ =]{aid}\b", text, re.I)
                            or f"f{aid:07d}" in text):
                        by_action[aid].update(addrs)
                # A few symbols are direct FFX handlers; keep them out of the generic map.
    # Classes registered in the binary, keyed by their C++ source stem.
    classes = {}
    if CONSTS_CSV.exists():
        with CONSTS_CSV.open(newline="", encoding="utf-8") as f:
            for row in csv.DictReader(f):
                value = row.get("value") or ""
                if "Source\\Particle\\Impl\\" in value:
                    stem = value.split("Source\\Particle\\Impl\\", 1)[1].split(".cpp", 1)[0]
                elif "Source\\Sfx\\Model\\" in value:
                    stem = value.split("Source\\Sfx\\Model\\", 1)[1].split(".cpp", 1)[0]
                else:
                    continue
                try:
                    addr = int(row["func"], 16)
                except (KeyError, ValueError):
                    continue
                classes.setdefault(stem, set()).add(addr)
    return by_action, classes


def candidate_classes(kind, classes):
    if kind in ("look", "look_or_sparks", "particle_look", "sparks"):
        prefixes = ("FXParticleAppearance_", "FXClusterAppearance_", "AppFxClusterAppearance_",
                    "AppFxParticleAppearance_")
    elif kind == "emitter":
        prefixes = ("FXClusterEmitter_",)
    elif kind in ("motion", "gravity"):
        prefixes = ("FXClusterMovement_",)
    elif kind == "xf":
        prefixes = ("FXSerializable",)
    elif kind is None:
        return []
    else:
        prefixes = ("FXSerializable", "FX")
    out = []
    for stem, addrs in sorted(classes.items()):
        if not stem.startswith(prefixes):
            continue
        out.append((stem, [f"0x{a:08x}" for a in sorted(addrs)]))
    return out[:24]


# ---------------------------------------------------------------------------------------------
# Coverage traversal.

def is_node(param):
    return param.kind in (37, 38) and isinstance(param.value, tuple) and len(param.value) == 2 \
        and isinstance(param.value[1], ParamList)


def node_id(param):
    if is_node(param):
        return param.value[0]
    return 0


def is_empty_action(action):
    return not action.params.params or all(not param_active(p) for p in action.params.params)


def param_active(p):
    v = p.value
    if is_node(p):
        return v[0] != 0
    if isinstance(v, tuple):
        tag = v[0]
        if tag == "Arg":
            return True
        if tag in ("pair", "fpair", "tpair"):
            return any(_nonzero(x) for x in v[1:])
        if tag == "cpair":
            return any(_nonzero(x) for color in v[1:] for x in color)
        if tag == "scaled":
            return _nonzero(v[2]) or param_active(v[1])
        if tag == "scaledc":
            return any(_nonzero(x) for x in v[2]) or param_active(v[1])
        if tag == "raw":
            return bool(v[1])
    if isinstance(v, bool):
        return v
    if isinstance(v, (int, float)):
        return _nonzero(v)
    if isinstance(v, (list, tuple)):
        if not v:
            return False
        for item in v:
            if isinstance(item, tuple) and len(item) == 2:
                if _nonzero(item[1]):
                    return True
            elif _nonzero(item):
                return True
        return False
    return v is not None


def _nonzero(x):
    if isinstance(x, (int, float)):
        return abs(float(x)) > 1e-9
    if isinstance(x, (list, tuple)):
        return any(_nonzero(y) for y in x)
    return bool(x)


def brief_value(p):
    v = p.value
    if is_node(p):
        nid, pl = v
        tag = "node" if p.kind == 37 else "action"
        return f"kind {p.kind} {tag} {nid} ({len(pl.params)} params)"
    if isinstance(v, tuple):
        if v[0] == "Arg":
            return f"kind {p.kind} Arg({v[1]},{v[2]})"
        if v[0] == "raw":
            return f"kind {p.kind} raw({len(v[1])} bytes)"
        if v[0] in ("pair", "fpair", "tpair"):
            return f"kind {p.kind} {v[0]}{v[1:]}"
        if v[0] in ("scaled", "scaledc"):
            return f"kind {p.kind} {v[0]}({brief_value(v[1])}, {v[2]})"
    if isinstance(v, list):
        if len(v) <= 4:
            return f"kind {p.kind} {v}"
        return f"kind {p.kind} list[{len(v)}]"
    if isinstance(v, float):
        return f"kind {p.kind} {v:.6g}"
    return f"kind {p.kind} {v}"


def action_layout(action):
    return [(i, brief_value(p)) for i, p in enumerate(action.params.params)]


class Coverage:
    def __init__(self, surface, sheet):
        self.surface = surface
        self.sheet = sheet
        self.occurrences = defaultdict(list)
        self.effect_status = defaultdict(dict)
        self.action_effects = defaultdict(set)
        self.action_blocked = defaultdict(set)
        self.samples = {}
        self.effect_samples = {}

    def add(self, effect, action, status, reasons, context, handler_kind=None):
        eid = effect.id
        prev = self.effect_status[eid].setdefault(action.id, "WIRED")
        if SEVERITY[status] > SEVERITY[prev]:
            self.effect_status[eid][action.id] = status
        self.action_effects[action.id].add(eid)
        if status != "WIRED":
            self.action_blocked[action.id].add(eid)
        self.occurrences[action.id].append({
            "effect": eid,
            "status": status,
            "context": context,
            "reasons": reasons,
            "handler": handler_kind,
        })
        if status != "WIRED" and action.params.params:
            sample = {
                "effect": eid,
                "context": context,
                "status": status,
                "layout": action_layout(action),
            }
            self.effect_samples.setdefault((eid, action.id), sample)
            if action.id not in self.samples:
                self.samples[action.id] = sample

    def effect_has_gap(self, eid):
        return any(s != "WIRED" for s in self.effect_status.get(eid, {}).values())

    def status(self, aid):
        occ = self.occurrences.get(aid, [])
        if not occ:
            return "WIRED"
        handled = [o for o in occ if o["status"] != "UNWIRED"]
        if handled and all(o["status"] == "WIRED" for o in occ):
            return "WIRED"
        if handled:
            return "PARTIAL"
        return "UNWIRED"

    def run(self, effects):
        for effect in effects:
            self.effect(effect)


def _active_slots(action, read):
    ignored = []
    for i, p in enumerate(action.params.params):
        if i not in read and param_active(p):
            ignored.append(i)
    return ignored


class Walker:
    def __init__(self, coverage):
        self.c = coverage
        self.surface = coverage.surface

    def run(self, effects):
        for effect in effects:
            self.effect(effect)

    def mark_dropped(self, effect, action, context, reason, slot_kind=None):
        if is_empty_action(action):
            self.c.add(effect, action, "WIRED", ["empty action (no params)"], context, slot_kind)
            return
        self.c.add(effect, action, "UNWIRED", [reason], context, slot_kind)
        self._descend_dropped(effect, action, context)

    def _descend_dropped(self, effect, action, context):
        # Record child actions too, so their ids are not invisible just because the parent was dropped.
        for i, p in enumerate(action.params.params):
            if is_node(p):
                nid, pl = p.value
                if p.kind == 37:
                    if nid:
                        for j, q in enumerate(pl.params):
                            if is_node(q):
                                child = Action(q.value[0], q.value[1])
                                child_ctx = context + f"/n{nid}[{i}]"
                                if q.kind == 37:
                                    if child.id:
                                        self.visit_node(effect, child.id, child.params,
                                                        child_ctx, f"parent action {action.id} dropped")
                                else:
                                    self.mark_dropped(effect, child, child_ctx + f"/a{child.id}[{j}]",
                                                      f"parent action {action.id} dropped")
                elif p.kind == 38:
                    child = Action(nid, pl)
                    self.mark_dropped(effect, child, context + f"/a{nid}[{i}]",
                                      f"parent action {action.id} dropped")

    def visit_action(self, effect, action, context, forced_reason=None):
        if forced_reason:
            self.mark_dropped(effect, action, context, forced_reason)
        elif is_empty_action(action):
            self.c.add(effect, action, "WIRED", ["empty action (no params)"], context)
        else:
            self.mark_dropped(effect, action, context,
                              "state action has no param-37 nodes (sfx.rs only scans node params)")

    def visit_params(self, effect, pl, context, forced_reason=None):
        for i, p in enumerate(pl.params):
            if is_node(p):
                nid, sub = p.value
                if p.kind == 37:
                    if nid:
                        self.visit_node(effect, nid, sub, context + f"/n{nid}[{i}]", forced_reason)
                else:
                    act = Action(nid, sub)
                    self.visit_action(effect, act, context + f"/a{nid}[{i}]", forced_reason)

    def visit_child_action(self, effect, action, context):
        # 87 (16 slots) and 92 (32 slots) are the `0x8311d4e8` node-list containers; 58 is the
        # node list with an all-ones 32-int table seen in 2031/2035 children slots.
        if action.id in (14, 58, 79, 87, 92):
            self.c.add(effect, action, "WIRED", ["container action"], context, "container")
            ignored = _active_slots(action, {i for i, p in enumerate(action.params.params)
                                             if is_node(p) and p.kind == 37})
            if ignored:
                self.c.add(effect, action, "PARTIAL",
                           [f"container ignores non-zero slot(s) {ignored}"], context, "container")
            self.visit_params(effect, action.params, context)
        else:
            self.mark_dropped(effect, action, context,
                              f"child slot drops action {action.id} (only node/14/58/79/87/92 accepted)")

    def visit_node(self, effect, nid, pl, context, forced_reason=None):
        layout = NODE_LAYOUTS.get(str(nid))
        if forced_reason or not layout or nid not in self.surface.node_templates:
            reason = forced_reason or f"node template {nid} not handled by sfx.rs node()"
            for i, p in enumerate(pl.params):
                if is_node(p):
                    if p.kind == 37:
                        if p.value[0]:
                            self.visit_node(effect, p.value[0], p.value[1],
                                            context + f"/n{p.value[0]}[{i}]", reason)
                    else:
                        self.visit_action(effect, Action(p.value[0], p.value[1]),
                                          context + f"/a{p.value[0]}[{i}]", reason)
            return
        actions = layout["actions"]
        children = layout["children"]
        direct = layout["nodes"]
        for i, p in enumerate(pl.params):
            if is_node(p):
                nid2, sub = p.value
                if p.kind == 37:
                    if i in direct or i in children:
                        if nid2:
                            self.visit_node(effect, nid2, sub, context + f"/n{nid2}[{i}]")
                    elif nid2:
                        self.visit_node(effect, nid2, sub, context + f"/n{nid2}[{i}]",
                                        f"node slot {i} ignored by node {nid}")
                else:
                    action = Action(nid2, sub)
                    if i in actions:
                        self.handle_slot(effect, action, actions[i], context, i, nid)
                    elif i in children:
                        self.visit_child_action(effect, action, context + f"/a{action.id}[{i}]")
                    else:
                        self.mark_dropped(effect, action, context + f"/a{action.id}[{i}]",
                                          f"action slot {i} ignored by node {nid}")
            elif i not in actions and i not in children and not param_active(p):
                continue

    def handle_slot(self, effect, action, kind, context, slot, nid):
        path = context + f"/a{action.id}[{slot}]"
        kinds = kind.split("|")
        if kinds[0] == "look_or_sparks" and action.id in self.surface.sparks:
            read = SPARKS_SLOTS
            kind = "sparks"
        else:
            read = None
            for k in kinds:
                read = self.surface.handler(k, action.id)
                if read is not None:
                    kind = k
                    break
        if read is None:
            reason = f"action {action.id} has no {kind} handler"
            self.mark_dropped(effect, action, path, reason, kind)
            return
        reasons = []
        if action.id in self.surface.caveats:
            reasons.extend(self.surface.caveats[action.id])
        row = self.c.sheet.get(action.id)
        if row:
            ev = row.get("evidence") or ""
            if SHEET_CAVEAT_RE.search(ev):
                reasons.append(f"sheet caveat: {SHEET_CAVEAT_RE.search(ev).group(0).lower()}")
        ignored = _active_slots(action, read)
        if ignored:
            reasons.append(f"{kind} handler ignores non-zero slot(s) {ignored}")
        resolved_args = self.surface.arg_reads.get(action.id, set())
        unresolved_args = [i for i in _arg_slots(action.params) if i not in resolved_args]
        if unresolved_args:
            reasons.append(
                f"action contains unresolved Arg() spawner reference at slot(s) {unresolved_args}")
        if reasons:
            self.c.add(effect, action, "PARTIAL", reasons, path, kind)
        else:
            self.c.add(effect, action, "WIRED", ["handler consumes active slots"], path, kind)

    def effect(self, effect):
        # params1 nodes are read unconditionally by sfx.rs.
        self.visit_params(effect, effect.params1, "params1")
        if effect.states:
            for i, p in enumerate(effect.states[0].actions):
                self._state_action(effect, p, f"state0/a{p.id}[{i}]")
            for si, st in enumerate(effect.states[1:], 1):
                for i, action in enumerate(st.actions):
                    self.mark_dropped(effect, action, f"state{si}/a{action.id}[{i}]",
                                      f"later state {si} not evaluated (sfx.rs reads only the first state)")
        # params2 is never read by sfx.rs.
        for i, p in enumerate(effect.params2.params):
            if is_node(p):
                if p.kind == 37:
                    if p.value[0]:
                        self.visit_node(effect, p.value[0], p.value[1], f"params2/n{p.value[0]}[{i}]",
                                        "params2 not evaluated by sfx.rs")
                else:
                    self.mark_dropped(effect, Action(p.value[0], p.value[1]),
                                      f"params2/a{p.value[0]}[{i}]", "params2 not evaluated by sfx.rs")

    def _state_action(self, effect, action, context):
        if action.id == 95 and not any(is_node(p) and p.value[0] for p in action.params.params):
            # sfx.rs reads action-95 nodes from params1; its own params are a container shell.
            self.c.add(effect, action, "WIRED", ["action 95 reads effect params1"], context, "container")
            if any(param_active(p) for p in action.params.params):
                self.c.add(effect, action, "PARTIAL", ["action 95 container shell has non-zero params"],
                           context, "container")
            return
        nodes = [p for p in action.params.params if is_node(p) and p.kind == 37 and p.value[0]]
        if nodes:
            self.c.add(effect, action, "WIRED", ["container action"], context, "container")
            ignored = _active_slots(action, {i for i, p in enumerate(action.params.params)
                                             if is_node(p) and p.kind == 37})
            if ignored:
                self.c.add(effect, action, "PARTIAL",
                           [f"container ignores non-zero slot(s) {ignored}"], context, "container")
            self.visit_params(effect, action.params, context)
        else:
            self.visit_action(effect, action, context)


def any_has_arg(pl):
    for p in pl.params:
        if isinstance(p.value, tuple):
            if p.value and p.value[0] == "Arg":
                return True
            if p.value and p.value[0] in ("scaled", "scaledc") and any_has_arg(ParamList(0, [p.value[1]])):
                return True
        if is_node(p) and any_has_arg(p.value[1]):
            return True
    return False


def _arg_slots(pl):
    """Top-level slot indices holding an `Arg()` reference.

    Only an `sfx.rs::arg(l, slot)` read resolves the reference; the 360 banks are documented
    on `sfx.rs::arg`.
    """
    slots = []
    for i, p in enumerate(pl.params):
        if isinstance(p.value, tuple):
            if p.value and p.value[0] == "Arg":
                slots.append(i)
            elif p.value and p.value[0] in ("scaled", "scaledc") and any_has_arg(
                    ParamList(0, [p.value[1]])):
                slots.append(i)
    return slots


# ---------------------------------------------------------------------------------------------
# Reporting.

def bucket_summary(effects, coverage, melee_ids):
    rows = {}
    for bucket in BUCKETS:
        ids = [e.id for e in effects if assign_bucket(e.id, melee_ids) == bucket]
        blocked = [eid for eid in ids if coverage.effect_has_gap(eid)]
        actions = set()
        for eid in ids:
            actions.update(coverage.effect_status.get(eid, {}))
        counts = Counter(coverage.status(a) for a in actions)
        rows[bucket] = {
            "total_effects": len(ids),
            "fully_wired_effects": len(ids) - len(blocked),
            "blocked_effects": len(blocked),
            "wired_actions": counts["WIRED"],
            "partial_actions": counts["PARTIAL"],
            "unwired_actions": counts["UNWIRED"],
            "effects": ids,
            "blocked": blocked,
            "actions": sorted(actions),
        }
    total_ids = [e.id for e in effects]
    blocked = [eid for eid in total_ids if coverage.effect_has_gap(eid)]
    actions = set()
    for eid in total_ids:
        actions.update(coverage.effect_status.get(eid, {}))
    counts = Counter(coverage.status(a) for a in actions)
    rows["total"] = {
        "total_effects": len(total_ids),
        "fully_wired_effects": len(total_ids) - len(blocked),
        "blocked_effects": len(blocked),
        "wired_actions": counts["WIRED"],
        "partial_actions": counts["PARTIAL"],
        "unwired_actions": counts["UNWIRED"],
        "effects": total_ids,
        "blocked": blocked,
        "actions": sorted(actions),
    }
    return rows


def summary_table(rows):
    lines = [
        "bucket               total_effects  fully_wired_effects  blocked_effects  wired_actions  partial_actions  unwired_actions",
        "-------------------  -------------  -------------------  ---------------  -------------  ---------------  ---------------",
    ]
    for bucket in BUCKETS + ("total",):
        r = rows[bucket]
        lines.append(f"{bucket:<19}  {r['total_effects']:>13}  {r['fully_wired_effects']:>19}  "
                     f"{r['blocked_effects']:>15}  {r['wired_actions']:>13}  "
                     f"{r['partial_actions']:>15}  {r['unwired_actions']:>15}")
    return lines


def best_kind(coverage, aid):
    sample = coverage.samples.get(aid)
    if sample and sample.get("handler"):
        return sample["handler"]
    for occ in coverage.occurrences.get(aid, []):
        if occ.get("handler"):
            return occ["handler"]
    return None


def next_ticket(bucket, effects, coverage, refs, classes, melee_ids):
    ids = [e.id for e in effects if assign_bucket(e.id, melee_ids) == bucket]
    rankings = []
    for aid in {a for eid in ids for a in coverage.effect_status.get(eid, {})}:
        blocked = coverage.action_blocked.get(aid, set()) & set(ids)
        if blocked:
            rankings.append((len(blocked), len(coverage.occurrences.get(aid, [])), aid))
    if not rankings:
        return [f"{bucket}: no UNWIRED or PARTIAL actions"]
    blocked_count, uses, aid = max(rankings)
    status = coverage.status(aid)
    occ = coverage.occurrences.get(aid, [])
    used = sorted(coverage.action_effects.get(aid, set()) & set(ids))
    reasons = Counter(r for o in occ for r in o["reasons"])
    sample = next((coverage.effect_samples[(eid, aid)] for eid in used
                   if (eid, aid) in coverage.effect_samples), coverage.samples.get(aid))
    lines = [
        f"TICKET bucket={bucket} action={aid} status={status}",
        f"blocked_effects={blocked_count} uses={uses} effects_using={len(used)}",
        f"effect_ids={', '.join(f'f{eid:07d}' for eid in used[:24])}"
        + (f" ... (+{len(used) - 24})" if len(used) > 24 else ""),
    ]
    for reason, n in reasons.most_common(4):
        lines.append(f"reason[{n}]={reason}")
    if sample:
        lines.append(f"layout_sample=f{sample['effect']:07d} {sample['context']}")
        layout = sample["layout"]
        for i, text in layout[:20]:
            lines.append(f"  slot[{i}] {text}")
        if len(layout) > 20:
            lines.append(f"  ... (+{len(layout) - 20} slots)")
        arg_slots = [(i, t) for i, t in layout if "Arg(" in t]
        if arg_slots:
            lines.append("  args=" + ", ".join(f"[{i}]{t}" for i, t in arg_slots))
    row = coverage.sheet.get(aid)
    if row:
        lines.append(f"sheet_role={row.get('role', '')}; sheet_slots={row.get('slots', '')}")
    exact = sorted(refs.get(aid, set()), key=lambda x: int(x, 16))
    if exact:
        lines.append("360_addresses=" + " ".join(exact))
    else:
        lines.append("360_addresses=(no exact sheet/symbol address; candidates below)")
    kind = best_kind(coverage, aid)
    cands = candidate_classes(kind, classes)
    if cands:
        lines.append("360_class_candidates=" + "; ".join(
            f"{stem}=" + ",".join(a for a in addrs) for stem, addrs in cands[:8]))
    lines.append("dispatcher=" + ", ".join(f"{n}={a}" for n, a in DISPATCH_ADDRESSES))
    return lines


def write_reports(rows, effects, coverage, refs, classes, melee_ids, disc):
    OUT_MD.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "disc": str(disc),
        "effect_count": len(effects),
        "buckets": {},
        "actions": {},
    }
    for bucket in BUCKETS:
        r = rows[bucket]
        act = {}
        for aid in r["actions"]:
            occ = coverage.occurrences.get(aid, [])
            blocked = sorted(coverage.action_blocked.get(aid, set()) & set(r["effects"]))
            cands = candidate_classes(best_kind(coverage, aid), classes)
            act[str(aid)] = {
                "status": coverage.status(aid),
                "uses": len(occ),
                "blocked_effects": [f"f{eid:07d}" for eid in blocked],
                "reasons": dict(Counter(x for o in occ for x in o["reasons"])),
                "sample": coverage.samples.get(aid),
                "addresses": sorted(refs.get(aid, set()), key=lambda x: int(x, 16)),
                "candidate_classes": [{"class": stem, "addresses": addrs} for stem, addrs in cands],
                "dispatch": [{"name": name, "address": addr} for name, addr in DISPATCH_ADDRESSES],
            }
        payload["buckets"][bucket] = {k: v for k, v in r.items() if k not in ("effects", "actions")}
        payload["buckets"][bucket]["actions"] = act
    for aid in sorted(coverage.occurrences):
        occ = coverage.occurrences[aid]
        cands = candidate_classes(best_kind(coverage, aid), classes)
        payload["actions"][str(aid)] = {
            "status": coverage.status(aid),
            "uses": len(occ),
            "effects": sorted(coverage.action_effects.get(aid, set())),
            "blocked_effects": sorted(coverage.action_blocked.get(aid, set())),
            "reasons": dict(Counter(x for o in occ for x in o["reasons"])),
            "sample": coverage.samples.get(aid),
            "addresses": sorted(refs.get(aid, set()), key=lambda x: int(x, 16)),
            "candidate_classes": [{"class": stem, "addresses": addrs} for stem, addrs in cands],
            "dispatch": [{"name": name, "address": addr} for name, addr in DISPATCH_ADDRESSES],
        }
    OUT_JSON.write_text(json.dumps(payload, indent=2, sort_keys=True), encoding="utf-8")

    lines = ["# FFX coverage gaps", "",
             f"Disc: `{disc}`. Effects parsed: {len(effects)}.", "",
             "```", *summary_table(rows), "```", ""]
    for bucket in BUCKETS:
        r = rows[bucket]
        lines.extend([f"## {bucket}", "",
                      f"Effects: {r['total_effects']}, fully wired: {r['fully_wired_effects']}, "
                      f"blocked: {r['blocked_effects']}.", ""])
        for aid in sorted(r["actions"], key=lambda a: (-len(coverage.action_blocked.get(a, set())), a)):
            if not (coverage.action_blocked.get(aid, set()) & set(r["effects"])):
                continue
            lines.append(f"### action {aid} - {coverage.status(aid)}")
            lines.append(f"Uses: {len(coverage.occurrences.get(aid, []))}; "
                         f"effects: {', '.join(f'f{e:07d}' for e in sorted(coverage.action_effects.get(aid, set()))[:24])}")
            reasons = Counter(x for o in coverage.occurrences.get(aid, []) for x in o["reasons"])
            if reasons:
                lines.append("Reasons: " + "; ".join(f"{k} ({v})" for k, v in reasons.most_common(6)))
            sample = coverage.samples.get(aid)
            if sample:
                lines.append(f"Sample: `f{sample['effect']:07d}` `{sample['context']}`")
                lines.append("```")
                lines.extend(f"[{i}] {text}" for i, text in sample["layout"][:24])
                lines.append("```")
            exact = sorted(refs.get(aid, set()), key=lambda x: int(x, 16))
            if exact:
                lines.append("360 addresses: " + " ".join(exact))
            cands = candidate_classes(best_kind(coverage, aid), classes)
            if cands:
                lines.append("360 class candidates: " + "; ".join(
                    f"{stem}=" + ",".join(a for a in addrs) for stem, addrs in cands[:8]))
            lines.append("")
    OUT_MD.write_text("\n".join(lines) + "\n", encoding="utf-8")


# ---------------------------------------------------------------------------------------------
# CLI.

def build(disc):
    image, effects = load_effects(disc)
    surface = parse_sfx_surface(SFX_RS.read_text(encoding="utf-8"))
    sheet = load_action_sheet(SHEET_ACTIONS)
    coverage = Coverage(surface, sheet)
    Walker(coverage).run(effects)
    melee = load_melee_ids()
    rows = bucket_summary(effects, coverage, melee)
    refs, classes = load_reference_addresses()
    return effects, coverage, rows, refs, classes, melee


def main(argv=None):
    ap = argparse.ArgumentParser(description="Audit FFX action coverage in acvd-game::sfx")
    ap.add_argument("--next", metavar="BUCKET", choices=BUCKETS,
                    help="print the highest-impact gap ticket in a bucket")
    ap.add_argument("--disc", type=Path, default=X360_ISO)
    args = ap.parse_args(argv)
    if not args.disc.exists():
        print(f"disc not found: {args.disc}", file=sys.stderr)
        return 2
    effects, coverage, rows, refs, classes, melee = build(args.disc)
    write_reports(rows, effects, coverage, refs, classes, melee, args.disc)
    if args.next:
        print("\n".join(next_ticket(args.next, effects, coverage, refs, classes, melee)))
        return 0
    print("\n".join(summary_table(rows)))
    print(f"details: {OUT_MD.relative_to(ROOT)} / {OUT_JSON.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
