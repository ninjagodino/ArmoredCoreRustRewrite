"""Rename verified functions in the resident Ghidra project from sheets/symbols.csv.

    py tools\\sync_symbols.py                 # dry run (default-safe)
    py tools\\sync_symbols.py --apply         # requires `ghidra status` reachable
"""
import argparse, csv, re, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ADDR_RE = re.compile(r"^0x8[23][0-9a-fA-F]{6}$")
STATUS_TIMEOUT, RENAME_TIMEOUT = 2.5, 10


def load_symbols(path):
    valid, invalid = [], []
    with path.open(newline="", encoding="utf-8-sig") as f:
        for lineno, row in enumerate(csv.DictReader(f), start=2):
            addr = (row.get("addr") or "").strip()
            name = (row.get("name") or "").strip()
            if ADDR_RE.fullmatch(addr) and name:
                valid.append((addr, name))
            else:
                invalid.append((lineno, addr, name))
    return valid, invalid


def bridge_status(exe):
    if not exe.exists():
        return False, f"{exe} not found"
    try:
        run = subprocess.run([str(exe), "status"], capture_output=True, text=True,
                             timeout=STATUS_TIMEOUT)
    except subprocess.TimeoutExpired:
        return False, f"ghidra status timed out after {STATUS_TIMEOUT:g}s"
    except OSError as exc:
        return False, str(exc)
    text = (run.stdout + run.stderr).strip().replace("\r", "")
    tail = text.splitlines()[-1] if text else f"status exit {run.returncode}"
    idle = any(w in text.lower() for w in
               ("not running", "no bridge", "disconnected", "not connected", "not started"))
    return (False, tail) if run.returncode != 0 or idle else (True, tail)


def dry_run(exe, valid, invalid):
    print(f"valid symbols: {len(valid)}")
    print(f"invalid rows: {len(invalid)}")
    for lineno, addr, name in invalid[:10]:
        print(f"  line {lineno}: bad addr/name: {addr!r} {name!r}")
    for addr, name in valid[:5]:
        print(f"  {exe.name} rename {addr} {name}")
    if len(valid) > 5:
        print(f"  ... {len(valid) - 5} more")
    print("dry run; pass --apply with the Ghidra bridge running")
    return 0


def apply_symbols(exe, valid):
    reachable, detail = bridge_status(exe)
    if not reachable:
        print(f"sync_symbols: Ghidra bridge not reachable: {detail}", file=sys.stderr)
        return 2
    failed = 0
    for addr, name in valid:
        try:
            run = subprocess.run([str(exe), "rename", addr, name], capture_output=True,
                                 text=True, timeout=RENAME_TIMEOUT)
        except (subprocess.TimeoutExpired, OSError) as exc:
            print(f"rename {addr} {name}: {type(exc).__name__}", file=sys.stderr)
            print("aborting: Ghidra bridge stopped responding", file=sys.stderr)
            return 2
        if run.returncode != 0:
            out = (run.stdout + run.stderr).strip().splitlines()
            print(f"rename {addr} {name}: {out[-1] if out else run.returncode}", file=sys.stderr)
            failed += 1
    print(f"renamed {len(valid) - failed}/{len(valid)} symbols")
    return 1 if failed else 0


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="print commands only (default)")
    mode.add_argument("--apply", action="store_true", help="rename through ghidra-cli")
    ap.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    root = args.root.resolve()
    symbols = root / "sheets/symbols.csv"
    if not symbols.exists():
        print(f"sync_symbols: {symbols} not found", file=sys.stderr)
        return 1
    exe = root / "external/ghidra-cli/ghidra.exe"
    valid, invalid = load_symbols(symbols)
    if args.apply and invalid:
        print(f"skipping {len(invalid)} invalid symbol rows", file=sys.stderr)
    return apply_symbols(exe, valid) if args.apply else dry_run(exe, valid, invalid)


if __name__ == "__main__":
    sys.exit(main())
