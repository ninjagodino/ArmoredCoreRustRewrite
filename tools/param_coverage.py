"""Audit generated PARAM fields against production Rust usage (Python stdlib only).

    py tools\\param_coverage.py
    py tools\\param_coverage.py --next weapons/bullets
    py tools\\param_coverage.py --orphans
    py tools\\param_coverage.py --orphan-apply
"""
import argparse, csv, json, re, sys, zlib
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUCKETS = ("weapons/bullets", "arms/legs/core", "fcs/lock", "gen/booster",
           "damage/defense", "camera/motion", "sfx/tae", "other")
BUCKET_RULES = (
    ("arms/legs/core", re.compile(r"^(?:GrowParts|AcCtrl|AcPart|PartsParam)")),
    ("weapons/bullets", re.compile(r"Bullet|Weapon|Armweapon|ArmAim|Missile|Blade|Atk|Aim")),
    ("fcs/lock", re.compile(r"Fcs|Lock|Radar|Scan|Target|Sight")),
    ("gen/booster", re.compile(r"^(?:Gen|Gene|Generator|Booster|Boost|AssaultArmor|PrimalArmor)")),
    ("damage/defense", re.compile(r"Damage|Defen|Armor|Destroy|BreakReward|Hit")),
    ("arms/legs/core", re.compile(r"Arm|Legs|Core|Head|Assembl|Parts|CustomGarage|Emblem|Coloring")),
    ("camera/motion", re.compile(r"Camera|Cam|Motion|Filter|Blur|Shake|Behavior|PathCost")),
    ("sfx/tae", re.compile(r"Sfx|Sound|SeSet|Tae|Anim|Event|Movie|Draw|Effect")),
)
STATUSES = ("PADDING", "DEAD", "DEFERRED", "WIRED", "UNWIRED")
KINDS = ("dead", "deferred")
PLACEHOLDER_RE = re.compile(r"TODO|FIXME|placeholder|approx|guessed|HACK", re.IGNORECASE)
IGNORE_HEADER = "struct,field,kind,reason,evidence"
STRUCT_RE = re.compile(r"pub struct (\w+)\s*\{(.*?)^\}", re.S | re.M)
FIELD_RE = re.compile(r"^\s*pub (\w+)\s*:\s*([^,]+),", re.M)
TABLE_RE = re.compile(r"pub static \w+\s*:\s*&\[Row<(\w+)>\]\s*=\s*&\[(.*?)^\];", re.S | re.M)
ROW_RE = re.compile(r"data:\s*\w+\s*\{(.*)\}\s*\},?\s*$")
VALUE_RE = re.compile(r"(\w+)\s*:\s*(\[[^\]]*\]|\"(?:[^\"\\]|\\.)*\"|[^,}]+)")
ACCESS_RE = re.compile(r"\.(\w+)")
HEX_RE = re.compile(r"[+-]?0[xX][0-9a-fA-F]+")
FILES_RE = re.compile(
    r"pub static \w+_FILES\s*:\s*&\[\(&str, &\[Row<(\w+)>\]\)\]\s*=\s*&\[(.*?)^\];",
    re.S | re.M)
PAIR_RE = re.compile(r'\("([^"]+)",\s*\w+\)')
PARAMDEF_RE = re.compile(r"/// `([A-Z0-9_]+)` from `([^`]+)`")
BIN_TAG_RE = re.compile(r"<Bin>(.*?)</Bin>", re.I | re.S)
PATHLIKE_RE = re.compile(r"\.(?:bin|param|xml|def)$", re.I)
XML_STRINGS = ("ParamList.xml 0x82005aa4", "BulletParamList.xml 0x820c19e8",
               "FilterParamList.xml 0x8200448c", "DrawGeneralParamList.xml 0x820ea9fc")


def norm(path):
    return path.replace("\\", "/").lower()


def basename(path):
    return norm(path).rsplit("/", 1)[-1]


def row_bodies(body):
    """Yield every `data: Type { ... }` body, single-line or pretty-printed."""
    pos = 0
    while True:
        match = re.search(r"data:\s*\w+\s*\{", body[pos:])
        if not match:
            return
        start = pos + match.end()
        depth, i, quote, escape = 1, start, False, False
        while i < len(body) and depth:
            c = body[i]
            if quote:
                if escape:
                    escape = False
                elif c == "\\":
                    escape = True
                elif c == '"':
                    quote = False
            elif c == '"':
                quote = True
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
            i += 1
        yield body[start:i - 1]
        pos = i


def parse_generated(gen_dir):
    structs, rows, tables, paramdefs = {}, defaultdict(list), defaultdict(set), {}
    for path in sorted(gen_dir.glob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for match in STRUCT_RE.finditer(text):
            name, body = match.group(1), match.group(2)
            fields = [(m.group(1), m.group(2).strip()) for m in FIELD_RE.finditer(body)]
            structs.setdefault(name, {"file": path.name, "fields": fields})
            doc = text[max(0, match.start() - 500):match.start()]
            found = PARAMDEF_RE.findall(doc)
            if found:
                paramdefs.setdefault(name, found[-1])
        for typ, body in TABLE_RE.findall(text):
            for data in row_bodies(body):
                rows[typ].append({k: v.strip() for k, v in VALUE_RE.findall(data)})
        for typ, body in FILES_RE.findall(text):
            tables[typ].update(PAIR_RE.findall(body))
    return structs, rows, tables, paramdefs


def ensure_ignore(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        path.write_text(IGNORE_HEADER + "\n", encoding="utf-8")


def load_ignore(path):
    with path.open(newline="", encoding="utf-8") as f:
        ignored = {}
        for row in csv.DictReader(f):
            struct = (row.get("struct") or "").strip()
            field = (row.get("field") or "").strip()
            if not struct or not field:
                continue
            kind = (row.get("kind") or "").strip().lower()
            if kind not in KINDS:
                raise ValueError(f"{path}: {struct}.{field} has kind {kind!r}; "
                                 f"expected one of {', '.join(KINDS)}")
            ignored[(struct, field)] = kind
        return ignored


def strip_test_modules(text):
    """Drop `#[cfg(test)] mod ... { .. }` blocks only.

    Splitting at the first `#[cfg(test)]` also discarded every line after a
    test-only `use` (garage.rs line 32), which hid thousands of live accesses.
    """
    out, pos = [], 0
    for match in re.finditer(r"#\[cfg\(test\)\]", text):
        if match.start() < pos:
            continue
        j = match.end()
        while True:
            ws = re.match(r"\s*", text[j:])
            j += ws.end()
            if text.startswith("#[", j):
                close = text.find("]", j)
                if close < 0:
                    break
                j = close + 1
                continue
            if text.startswith("//", j):
                newline = text.find("\n", j)
                j = len(text) if newline < 0 else newline + 1
                continue
            break
        if not re.match(r"mod\s+\w+", text[j:]):
            continue
        brace = text.find("{", j)
        if brace < 0:
            continue
        depth, k, quote, escape, block_comment = 0, brace, None, False, False
        while k < len(text):
            c = text[k]
            if block_comment:
                if text.startswith("*/", k):
                    block_comment = False
                    k += 2
                    continue
            elif quote:
                if escape:
                    escape = False
                elif c == "\\":
                    escape = True
                elif c == quote:
                    quote = None
            elif text.startswith("//", k):
                newline = text.find("\n", k)
                k = len(text) if newline < 0 else newline + 1
                continue
            elif text.startswith("/*", k):
                block_comment = True
                k += 2
                continue
            elif c in "\"'":
                if c == '"' or text.startswith("'", k) and (
                        (k + 2 < len(text) and text[k + 2] == "'")
                        or (k + 3 < len(text) and text[k + 1] == "\\" and text[k + 3] == "'")):
                    quote = c
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
                if depth == 0:
                    out.append(text[pos:match.start()])
                    pos = k + 1
                    break
            k += 1
    out.append(text[pos:])
    return "".join(out)


def load_production(root):
    texts, files = [], []
    for sub in ("crates/acvd-sim/src", "crates/acvd-game/src"):
        for path in sorted((root / sub).rglob("*.rs")):
            test_free = strip_test_modules(path.read_text(encoding="utf-8"))
            files.append((path.relative_to(root).as_posix(), test_free))
            texts.append(test_free)
    return "\n".join(texts), files


def bucket_for(struct):
    for bucket, pattern in BUCKET_RULES:
        if pattern.search(struct):
            return bucket
    return "other"


def numbers(raw):
    parts = raw[1:-1].split(",") if raw.startswith("[") else [raw]
    values = []
    for part in (p.strip() for p in parts):
        if not part or part.startswith('"'):
            continue
        try:
            values.append(int(part, 0) if HEX_RE.fullmatch(part) else float(part))
        except ValueError:
            continue
    return values


def observed_range(rows, field):
    values = [v for row in rows for v in numbers(row.get(field, "")) if v != 0]
    if not values:
        return None
    def fmt(v):
        if isinstance(v, int) or (v == int(v) and abs(v) < 1e15):
            return str(int(v))
        return f"{v:.6g}"
    return f"{fmt(min(values))}..{fmt(max(values))}"


def scan_placeholders(files):
    hits = []
    for rel, text in files:
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if not PLACEHOLDER_RE.search(line.replace("Entity::PLACEHOLDER", "")):
                continue
            context = "\n".join(lines[max(0, i - 2):i + 3])
            if "0x82" not in context and "sheets/" not in context:
                hits.append({"file": rel, "line": i + 1, "text": line.strip()[:160]})
    return hits


def build_audit(root):
    structs, rows, tables, paramdefs = parse_generated(root / "crates/acvd-data/src/generated")
    ignore_path = root / "sheets/param_ignore.csv"
    ensure_ignore(ignore_path)
    ignored = load_ignore(ignore_path)
    production, prod_files = load_production(root)
    wired = set(ACCESS_RE.findall(production))
    fields = []
    for struct, info in structs.items():
        bucket, table = bucket_for(struct), rows.get(struct, [])
        for field, ty in info["fields"]:
            values = [row.get(field) for row in table]
            constant = bool(table) and all(v is not None for v in values) and len(set(values)) == 1
            kind = ignored.get((struct, field))
            if field.startswith(("pad", "reserved", "_pad")) or constant:
                status = "PADDING"
            elif kind:
                status = kind.upper()
            elif field in wired:
                status = "WIRED"
            else:
                status = "UNWIRED"
            fields.append({"struct": struct, "field": field, "type": ty, "bucket": bucket,
                           "status": status, "table_rows": len(table),
                           "range": observed_range(table, field)})
    summary = {"structs": len(structs), "fields": len(fields),
               "rows": sum(len(v) for v in rows.values()),
               **{s: sum(f["status"] == s for f in fields) for s in STATUSES}}
    buckets = {b: {s: sum(f["bucket"] == b and f["status"] == s for f in fields)
                   for s in STATUSES} for b in BUCKETS}
    return {"summary": summary, "buckets": buckets, "fields": fields,
            "tables": {s: sorted(p) for s, p in tables.items()},
            "paramdefs": {s: list(v) for s, v in paramdefs.items()},
            "placeholders": scan_placeholders(prod_files)}


def format_summary(audit):
    s = audit["summary"]
    lines = [f"Param coverage: {s['structs']} structs, {s['fields']} fields, {s['rows']} rows",
             f"{'subsystem':<20}{'fields':>7}{'pad':>6}{'dead':>6}{'deferred':>9}"
             f"{'wired':>7}{'unwired':>9}"]
    for bucket in BUCKETS:
        c = audit["buckets"][bucket]
        lines.append(f"{bucket:<20}{sum(c.values()):>7}{c['PADDING']:>6}"
                     f"{c['DEAD']:>6}{c['DEFERRED']:>9}{c['WIRED']:>7}{c['UNWIRED']:>9}")
    lines += [f"{'TOTAL':<20}{s['fields']:>7}{s['PADDING']:>6}{s['DEAD']:>6}"
              f"{s['DEFERRED']:>9}{s['WIRED']:>7}{s['UNWIRED']:>9}",
              f"placeholder flags: {len(audit['placeholders'])} (private/audit/param_gaps.md)",
              "next: py tools\\param_coverage.py --next <subsystem>"]
    return "\n".join(lines)


def format_next(audit, subsystem, limit):
    picks = [f for f in audit["fields"]
             if f["bucket"] == subsystem and f["status"] == "UNWIRED"]
    by_struct = {}
    for field in picks:
        by_struct.setdefault(field["struct"], []).append(field)
    if not by_struct:
        return f"UNWIRED {subsystem}: none"
    struct = max(by_struct, key=lambda name: len(by_struct[name]))
    fields = by_struct[struct]
    n = max(1, min(limit, 20))
    lines = [f"UNWIRED {subsystem}: struct {struct} "
             f"({len(fields)} fields, showing {min(len(fields), n)})"]
    lines += [f"{f['struct']}.{f['field']}  {f['type']}  [{f['range'] or 'no table'}]  | "
              f"acvd-index q name {f['field']}; Grep '\\.{f['field']}\\b' in "
              f"crates/acvd-sim/src, crates/acvd-game/src" for f in fields[:n]]
    if len(fields) > n:
        lines.append(f"... {len(fields) - n} more in {struct}; "
                     f"run --next {subsystem} after resolving these")
    return "\n".join(lines)


def read_auto(path):
    raw = path.read_bytes()
    if raw.startswith(b"\xff\xfe"):
        return raw[2:].decode("utf-16-le", "replace")
    if raw.startswith(b"\xfe\xff"):
        return raw[2:].decode("utf-16-be", "replace")
    return raw.decode("utf-8-sig", "replace")


def bnd3_entries(data):
    if data[:4] not in (b"BND3", b"BHF3"):
        return []
    raw_fmt, bitbig = data[12], data[14]
    fmt = raw_fmt if (bitbig or (raw_fmt & 1 and not raw_fmt & 0x80)) else int(f"{raw_fmt:08b}"[::-1], 2)
    count = int.from_bytes(data[16:20], "big")
    ids, n1, n2, comp = 0x02, 0x04, 0x08, 0x20
    has = lambda bit: bool(fmt & bit)
    esize = 0x0C + 4 * has(ids) + 4 * (has(n1) or has(n2)) + 4 * has(comp)
    out = []
    for i in range(count):
        offset = 0x20 + i * esize
        if offset + esize > len(data):
            break
        flags = data[offset]
        stored = int.from_bytes(data[offset + 4:offset + 8], "big")
        start = int.from_bytes(data[offset + 8:offset + 12], "big")
        pos = offset + 12
        if has(ids):
            pos += 4
        name_offset = None
        if has(n1) or has(n2):
            name_offset = int.from_bytes(data[pos:pos + 4], "big")
            pos += 4
        if has(comp):
            pos += 4
        name = ""
        if name_offset:
            end = data.find(b"\0", name_offset)
            if end > 0:
                name = data[name_offset:end].decode("shift_jis", "replace")
        raw = data[start:start + stored]
        if flags & 1:
            try:
                raw = zlib.decompress(raw)
            except Exception:
                pass
        out.append((name, raw))
    return out


def path_hash(path):
    rooted = "/" + norm(path).lstrip("/")
    h = 0
    for c in rooted.encode("utf-8"):
        h = (h * 37 + c) & 0xffffffff
    return h


def build_evidence(root):
    ev = {"pe": None, "pe_lower": b"", "pe_strings": set(), "pe_paths": set(),
          "pe_basenames": set(), "xml_files": [], "xml_paths": set(), "xml_bins": set(),
          "reg_names": set(), "lua_files": 0, "lua_text": b"", "hashes": {},
          "dynamic": set()}
    pe_path = root / "private/x360/vd/ACV2.pe"
    if pe_path.exists():
        pe = pe_path.read_bytes()
        ev["pe"] = pe
        ev["pe_lower"] = pe.lower()
        for raw in re.findall(rb"[\x20-\x7e]{4,}", pe):
            text = norm(raw.decode("ascii"))
            ev["pe_strings"].add(text)
            if PATHLIKE_RE.search(text):
                ev["pe_paths"].add(text)
            if "%" in text or "*" in text:
                ev["dynamic"].add(text)
        ev["pe_basenames"] = {p.rsplit("/", 1)[-1] for p in ev["pe_strings"]}
    dump = root / "private/dump"
    for xml in sorted(dump.glob("*paramlist*.xml")):
        text = read_auto(xml)
        bins = [norm(b.strip()) for b in BIN_TAG_RE.findall(text)]
        ev["xml_files"].append(xml.name)
        ev["xml_paths"].update(bins)
        ev["xml_bins"].update(b.rsplit("/", 1)[-1] for b in bins)
    regulation = dump / "param_regulation.bin"
    if regulation.exists():
        for name, data in bnd3_entries(regulation.read_bytes()):
            if name:
                ev["reg_names"].add(basename(name))
            if data[:4] in (b"BND3", b"BHF3"):
                for inner, _ in bnd3_entries(data):
                    ev["reg_names"].add(basename(inner))
    lua = root / "private/lua360"
    if lua.exists():
        for script in lua.rglob("*"):
            if script.is_file():
                ev["lua_files"] += 1
                ev["lua_text"] += script.read_bytes().lower() + b"\n"
    names = root / "private/x360/dvdbnd_names.csv"
    if names.exists():
        with names.open(encoding="utf-8") as f:
            for row in csv.DictReader(f):
                try:
                    ev["hashes"][norm(row["path"])] = int(row["hash"], 16)
                except (KeyError, ValueError):
                    pass
    return ev


def pe_has_hash(pe, h):
    forms = (h.to_bytes(4, "big"), h.to_bytes(4, "little"))
    if any(form in pe for form in forms):
        return True
    hi, lo = (h >> 16) & 0xffff, h & 0xffff
    return any(a.to_bytes(2, "big") + b.to_bytes(2, "big") in pe for a, b in ((hi, lo), (lo, hi)))


def pe_has_string(ev, text):
    if not ev["pe"]:
        return False
    return (text.encode("ascii", "ignore").lower() in ev["pe_lower"]
            or text.encode("utf-16-le").lower() in ev["pe_lower"])


def pe_path_hit(ev, path):
    return norm(path) in ev["pe_strings"] or basename(path) in ev["pe_basenames"]


def table_hash(ev, path):
    if path.startswith("_unknown/param/"):
        try:
            return int(path.rsplit("/", 1)[-1].split(".")[0])
        except ValueError:
            pass
    return ev["hashes"].get(norm(path), path_hash(path))


def table_hits(ev, path, paramdef):
    hits = []
    if norm(path) in ev["xml_paths"] or basename(path) in ev["xml_bins"]:
        hits.append("xml")
    if basename(path) in ev["reg_names"]:
        hits.append("regulation")
    if ev["lua_text"] and basename(path).encode() in ev["lua_text"]:
        hits.append("lua")
    if ev["pe"]:
        if pe_path_hit(ev, path):
            hits.append("pe-path")
        if pe_has_hash(ev["pe"], table_hash(ev, path)):
            hits.append("pe-hash")
        if paramdef and pe_has_string(ev, paramdef):
            hits.append("pe-type")
    return hits


def orphan_report(audit, root):
    ev = build_evidence(root)
    counts = defaultdict(lambda: {s: 0 for s in STATUSES})
    for field in audit["fields"]:
        counts[field["struct"]][field["status"]] += 1
    orphans = []
    for struct, paths in sorted(audit["tables"].items()):
        paramdef = audit["paramdefs"].get(struct, ["", ""])[0]
        hits = []
        for path in sorted(paths):
            hits.extend(table_hits(ev, path, paramdef))
        if hits:
            continue
        row = {"struct": struct, "paramdef": paramdef, "paths": sorted(paths)}
        row.update({s.lower(): counts[struct][s] for s in STATUSES})
        row["total"] = sum(counts[struct].values())
        row["localized"] = any(norm(p).startswith("lang/") for p in paths)
        row["dynamic"] = sorted({p for path in paths for p in ev["dynamic"]
                                 if p.rsplit("/", 1)[0] and norm(path).startswith(p.rsplit("/", 1)[0] + "/")})
        orphans.append(row)
    return {"evidence": ev, "orphans": orphans}


def format_orphans(result):
    ev, rows = result["evidence"], result["orphans"]
    total = sum(r["total"] for r in rows)
    unwired = sum(r["unwired"] for r in rows)
    lines = [f"Table-level orphans: {len(rows)} structs, {total} fields ({unwired} UNWIRED)",
             f"checked: PE {'present' if ev['pe'] else 'MISSING'}, "
             f"{len(ev['xml_files'])} paramlist XMLs ({len(ev['xml_paths'])} Bin paths), "
             f"regulation {len(ev['reg_names'])} names, {ev['lua_files']} Lua files",
             f"{'struct':<32}{'paramdef':<34}{'unwired':>8}{'fields':>8}  paths"]
    for row in rows:
        note = "  localized" if row["localized"] else ""
        if row["dynamic"]:
            note += "  dynamic?"
        lines.append(f"{row['struct']:<32}{row['paramdef'] or '-':<34}"
                     f"{row['unwired']:>8}{row['total']:>8}  {', '.join(row['paths'])}{note}")
    return "\n".join(lines)


def load_paramdef_offsets(root):
    path = root / "private/index/names.csv"
    offsets = {}
    if not path.exists():
        return offsets
    with path.open(newline="", encoding="utf-8") as f:
        for row in csv.reader(f):
            if len(row) >= 4 and row[0] == "paramdef":
                offsets[(row[1], row[3])] = row[2]
    return offsets


def orphan_evidence(row, ev, offsets, field):
    paths = ", ".join(row["paths"])
    paramdef = row["paramdef"] or row["struct"]
    offset = offsets.get((row["paramdef"], field))
    head = f"paramdef {paramdef} +{offset} (names.csv); " if offset else f"paramdef {paramdef}; "
    return (
        head
        + f"table-level orphan: {paths} is listed by no ParamList/BulletParamList/"
          f"FilterParamList/DrawGeneralParamList Bin entry and is absent from the regulation "
          f"1.00-1.20 inner binders, {ev['lua_files']} Lua scripts, and the ACV2.pe "
          f"ASCII/UTF-16 path, BHD5-hash and type-string scans; ParamFile_find 0x829ed728 "
          f"has no typed reader ({'; '.join(XML_STRINGS)})"
    )


def apply_orphans(audit, result, ignore_path, root):
    offsets = load_paramdef_offsets(root)
    existing = load_ignore(ignore_path)
    new = []
    for row in result["orphans"]:
        if row["localized"]:
            continue
        fields = [f for f in audit["fields"]
                  if f["struct"] == row["struct"] and f["status"] == "UNWIRED"]
        for field in fields:
            if (row["struct"], field["field"]) in existing:
                continue
            new.append([row["struct"], field["field"], "dead",
                        "table-level orphan (never loaded on 360)",
                        orphan_evidence(row, result["evidence"], offsets, field["field"])])
    if new:
        with ignore_path.open("a", newline="", encoding="utf-8") as f:
            csv.writer(f, lineterminator="\n").writerows(new)
    return len(new)


def write_outputs(audit, root):
    out = root / "private/audit"
    out.mkdir(parents=True, exist_ok=True)
    (out / "param_gaps.json").write_text(json.dumps(audit, indent=2) + "\n", encoding="utf-8")
    s = audit["summary"]
    md = ["# PARAM coverage gaps", "", f"- structs: {s['structs']}",
          f"- fields: {s['fields']} (PADDING {s['PADDING']}, DEAD {s['DEAD']}, "
          f"DEFERRED {s['DEFERRED']}, WIRED {s['WIRED']}, UNWIRED {s['UNWIRED']})",
          f"- table rows parsed: {s['rows']}", ""]
    for bucket in BUCKETS:
        c = audit["buckets"][bucket]
        md.append(f"## {bucket} ({sum(c.values())} fields, {c['UNWIRED']} unwired)")
        for f in audit["fields"]:
            if f["bucket"] == bucket:
                rng = f" range `{f['range']}`" if f["range"] else ""
                md.append(f"- `{f['struct']}.{f['field']}` `{f['type']}` {f['status']}{rng}")
        md.append("")
    md.append("## Placeholder scan (no 0x82 / sheets reference within +/-2 lines)")
    md.extend([f"- `{h['file']}:{h['line']}`: {h['text']}" for h in audit["placeholders"]]
              or ["- (none)"])
    (out / "param_gaps.md").write_text("\n".join(md) + "\n", encoding="utf-8")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--next", dest="next_bucket", metavar="SUBSYSTEM")
    ap.add_argument("--limit", type=int, default=20)
    ap.add_argument("--orphans", action="store_true")
    ap.add_argument("--orphan-apply", action="store_true")
    ap.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    if args.next_bucket and args.next_bucket not in BUCKETS:
        print(f"unknown subsystem {args.next_bucket!r}; choose: {', '.join(BUCKETS)}",
              file=sys.stderr)
        return 2
    root = args.root.resolve()
    audit = build_audit(root)
    write_outputs(audit, root)
    if args.orphans or args.orphan_apply:
        pe = root / "private/x360/vd/ACV2.pe"
        xml = list((root / "private/dump").glob("*paramlist*.xml"))
        if not pe.exists() or not xml:
            print("orphan sweep needs private/x360/vd/ACV2.pe and the paramlist XML dumps "
                  "(run acvd-sheets dump); refusing to guess", file=sys.stderr)
            return 2
        result = orphan_report(audit, root)
        print(format_orphans(result))
        if args.orphan_apply:
            added = apply_orphans(audit, result, root / "sheets/param_ignore.csv", root)
            skipped = sum(1 for row in result["orphans"] if row["localized"])
            print(f"added {added} rows to sheets/param_ignore.csv "
                  f"({skipped} localized structs left for review)")
        return 0
    print(format_next(audit, args.next_bucket, args.limit) if args.next_bucket
          else format_summary(audit))
    return 0


if __name__ == "__main__":
    sys.exit(main())
