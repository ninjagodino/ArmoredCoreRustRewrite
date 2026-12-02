"""Audit generated PARAM fields against production Rust usage (Python stdlib only).

    py tools\\param_coverage.py
    py tools\\param_coverage.py --next weapons/bullets --limit 5
"""
import argparse, csv, json, re, sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUCKETS = ("weapons/bullets", "arms/legs/core", "fcs/lock", "gen/booster",
           "damage/defense", "camera/motion", "sfx/tae", "other")
BUCKET_RULES = (
    ("weapons/bullets", re.compile(r"Bullet|Weapon|Armweapon|ArmAim|Missile|Blade|Atk|Aim")),
    ("fcs/lock", re.compile(r"Fcs|Lock|Radar|Scan|Target|Sight")),
    ("gen/booster", re.compile(r"^(?:Gen|Gene|Generator|Booster|Boost|AssaultArmor|PrimalArmor)")),
    ("damage/defense", re.compile(r"Damage|Defen|Armor|Destroy|BreakReward|Hit")),
    ("arms/legs/core", re.compile(r"Arm|Legs|Core|Head|Assembl|Parts|CustomGarage|Emblem|Coloring")),
    ("camera/motion", re.compile(r"Camera|Cam|Motion|Filter|Blur|Shake|Behavior|PathCost")),
    ("sfx/tae", re.compile(r"Sfx|Sound|SeSet|Tae|Anim|Event|Movie|Draw|Effect")),
)
STATUSES = ("PADDING", "IGNORED", "WIRED", "UNWIRED")
PLACEHOLDER_RE = re.compile(r"TODO|FIXME|placeholder|approx|guessed|HACK", re.IGNORECASE)
IGNORE_HEADER = "struct,field,reason,evidence"
STRUCT_RE = re.compile(r"pub struct (\w+)\s*\{(.*?)^\}", re.S | re.M)
FIELD_RE = re.compile(r"^\s*pub (\w+)\s*:\s*([^,]+),", re.M)
TABLE_RE = re.compile(r"pub static \w+\s*:\s*&\[Row<(\w+)>\]\s*=\s*&\[(.*?)^\];", re.S | re.M)
ROW_RE = re.compile(r"data:\s*\w+\s*\{(.*)\}\s*\},?\s*$")
VALUE_RE = re.compile(r"(\w+)\s*:\s*(\[[^\]]*\]|\"(?:[^\"\\]|\\.)*\"|[^,}]+)")
ACCESS_RE = re.compile(r"\.(\w+)")
HEX_RE = re.compile(r"[+-]?0[xX][0-9a-fA-F]+")


def parse_generated(gen_dir):
    structs, rows = {}, defaultdict(list)
    for path in sorted(gen_dir.glob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for name, body in STRUCT_RE.findall(text):
            fields = [(m.group(1), m.group(2).strip()) for m in FIELD_RE.finditer(body)]
            structs.setdefault(name, {"file": path.name, "fields": fields})
        for typ, body in TABLE_RE.findall(text):
            for line in body.splitlines():
                m = ROW_RE.search(line)
                if m:
                    rows[typ].append({k: v.strip() for k, v in VALUE_RE.findall(m.group(1))})
    return structs, rows


def ensure_ignore(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        path.write_text(IGNORE_HEADER + "\n", encoding="utf-8")


def load_ignore(path):
    with path.open(newline="", encoding="utf-8") as f:
        return {((r.get("struct") or "").strip(), (r.get("field") or "").strip())
                for r in csv.DictReader(f) if (r.get("struct") or "").strip()
                and (r.get("field") or "").strip()}


def load_production(root):
    texts, files = [], []
    for sub in ("crates/acvd-sim/src", "crates/acvd-game/src"):
        for path in sorted((root / sub).rglob("*.rs")):
            test_free = path.read_text(encoding="utf-8").split("#[cfg(test)]", 1)[0]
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
    structs, rows = parse_generated(root / "crates/acvd-data/src/generated")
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
            if field.startswith(("pad", "reserved", "_pad")) or constant:
                status = "PADDING"
            elif (struct, field) in ignored:
                status = "IGNORED"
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
            "placeholders": scan_placeholders(prod_files)}


def format_summary(audit):
    s = audit["summary"]
    lines = [f"Param coverage: {s['structs']} structs, {s['fields']} fields, {s['rows']} rows",
             f"{'subsystem':<20}{'fields':>7}{'pad':>7}{'ignore':>8}{'wired':>7}{'unwired':>9}"]
    for bucket in BUCKETS:
        c = audit["buckets"][bucket]
        lines.append(f"{bucket:<20}{sum(c.values()):>7}{c['PADDING']:>7}"
                     f"{c['IGNORED']:>8}{c['WIRED']:>7}{c['UNWIRED']:>9}")
    lines += [f"{'TOTAL':<20}{s['fields']:>7}{s['PADDING']:>7}{s['IGNORED']:>8}"
              f"{s['WIRED']:>7}{s['UNWIRED']:>9}",
              f"placeholder flags: {len(audit['placeholders'])} (private/audit/param_gaps.md)",
              "next: py tools\\param_coverage.py --next <subsystem> --limit 5"]
    return "\n".join(lines)


def format_next(audit, subsystem, limit):
    picks = [f for f in audit["fields"]
             if f["bucket"] == subsystem and f["status"] == "UNWIRED"]
    n = max(1, min(limit, 30))
    lines = [f"UNWIRED {subsystem}: showing {min(len(picks), n)} of {len(picks)}"]
    lines += [f"{f['struct']}.{f['field']}  {f['type']}  [{f['range'] or 'no table'}]  | "
              f"acvd-index q name {f['field']}; Grep '\\.{f['field']}\\b' in "
              f"crates/acvd-sim/src, crates/acvd-game/src" for f in picks[:n]]
    return "\n".join(lines)


def write_outputs(audit, root):
    out = root / "private/audit"
    out.mkdir(parents=True, exist_ok=True)
    (out / "param_gaps.json").write_text(json.dumps(audit, indent=2) + "\n", encoding="utf-8")
    s = audit["summary"]
    md = ["# PARAM coverage gaps", "", f"- structs: {s['structs']}",
          f"- fields: {s['fields']} (PADDING {s['PADDING']}, IGNORED {s['IGNORED']}, "
          f"WIRED {s['WIRED']}, UNWIRED {s['UNWIRED']})",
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
    ap.add_argument("--limit", type=int, default=5)
    ap.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    if args.next_bucket and args.next_bucket not in BUCKETS:
        print(f"unknown subsystem {args.next_bucket!r}; choose: {', '.join(BUCKETS)}",
              file=sys.stderr)
        return 2
    root = args.root.resolve()
    audit = build_audit(root)
    write_outputs(audit, root)
    print(format_next(audit, args.next_bucket, args.limit) if args.next_bucket
          else format_summary(audit))
    return 0


if __name__ == "__main__":
    sys.exit(main())
