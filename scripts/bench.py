#!/usr/bin/env python3
"""Thin driver that generates workloads and shells out to `xc bench`.

Measurement lives in Rust (`xc bench`); this script is orchestration only.
Workload generators (`generate_many_small`, `generate_large_bin`) will be
ported to Rust under B12 — they are the genuinely reusable part.

Workloads (plan.md M6):
  many-small  linux-source-shaped tree (nested dirs, tiny .c files)
  large-bin   one incompressible blob

Sweeps:
  --tune-buf  XC_BUF_SIZE in {64k, 256k, 1M, 4M} at -3 -T0
  default     level 3 vs 19, -T1 vs -T0, both workloads

New path: `xc bench --json` measures wall time inside the process via
`Instant` and reports archive size; this script parses that and builds the
markdown tables. Old path (subprocess wall time) is retired.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def run(cmd: list[str], env: dict[str, str] | None = None) -> None:
    subprocess.check_call(cmd, env=env)


def bench_via_xc(
    xc: Path, src: str, flags: list[str], env: dict[str, str] | None = None, repeats: int = 1
) -> tuple[float, int]:
    """Shell out to `xc bench --json` and parse wall time + archive size.

    Repeats take the best (min) wall time, matching the old script's
    best-of-N. B5 will replace this with median/warmup inside Rust.
    """
    best_dt: float | None = None
    best_size = 0
    merged = os.environ.copy()
    if env:
        merged.update(env)
    for _ in range(repeats):
        cmd = [str(xc), "bench", "--json", "--zstd", *flags, src]
        result = subprocess.run(
            cmd, env=merged, capture_output=True, text=True, check=True
        )
        data = json.loads(result.stdout.strip().splitlines()[-1])
        dt = float(data["wall_ms"]) / 1000.0
        size = int(data["archive_bytes"])
        if best_dt is None or dt < best_dt:
            best_dt = dt
            best_size = size
    assert best_dt is not None
    return best_dt, best_size


def generate_many_small(root: Path, dirs: int = 40, files_per: int = 50) -> None:
    """~2000 small C-like files in nested directories."""
    for i in range(dirs):
        d = root / f"d{i:02d}" / "src"
        d.mkdir(parents=True)
        for j in range(files_per):
            body = (
                f"/* d{i} f{j} */\n"
                f"int foo_{i}_{j}(int x) {{\n"
                f"    return x + {i * 100 + j};\n"
                f"}}\n"
            ).encode()
            (d / f"f{j:03d}.c").write_bytes(body * 3)  # ~450 bytes
        (d / "empty.h").write_bytes(b"")
    (root / "README").write_text("synthetic linux-source-shaped tree\n")


def generate_large_bin(path: Path, mib: int = 32) -> None:
    # /dev/urandom: incompressible, stresses the encoder not the ratio.
    with open("/dev/urandom", "rb") as inf, open(path, "wb") as out:
        remaining = mib * 1024 * 1024
        while remaining:
            chunk = inf.read(min(remaining, 1024 * 1024))
            if not chunk:
                break
            out.write(chunk)
            remaining -= len(chunk)


def fmt_s(s: float) -> str:
    if s < 1:
        return f" {s * 1000:6.1f} ms"
    return f" {s:6.3f} s"


def fmt_bytes(n: int) -> str:
    if n >= 1024 * 1024:
        return f" {n / (1024 * 1024):6.2f} MiB"
    if n >= 1024:
        return f" {n / 1024:6.1f} KiB"
    return f" {n:6d} B"


def build_xc(repo: Path) -> Path:
    run(["cargo", "build", "--release", "-q"], env={**os.environ})
    return repo / "target" / "release" / "xc"


def bench_matrix(xc: Path, work: Path) -> list[tuple[str, str, float, int]]:
    many = work / "many-small"
    many.mkdir()
    generate_many_small(many)
    blob = work / "blob.bin"
    generate_large_bin(blob, mib=32)

    rows: list[tuple[str, str, float, int]] = []
    configs = [
        ("-3 -T1", ["-3", "-T1"]),
        ("-3 -T0", ["-3", "-T0"]),
        ("-19 -T1", ["-19", "-T1"]),
        ("-19 -T0", ["-19", "-T0"]),
    ]
    workloads = [
        ("many-small", str(many)),
        ("large-bin", str(blob)),
    ]
    for wname, src in workloads:
        for label, flags in configs:
            repeats = 1 if "-19" in flags else 2
            dt, size = bench_via_xc(xc, src, flags, repeats=repeats)
            rows.append((wname, label, dt, size))
            print(f"  {wname:12} {label:10} {fmt_s(dt)}  {fmt_bytes(size)}", flush=True)
    return rows


def bench_buf(xc: Path, work: Path) -> list[tuple[str, str, float, int]]:
    blob = work / "blob.bin"
    generate_large_bin(blob, mib=32)
    many = work / "many-small"
    many.mkdir()
    generate_many_small(many)

    sizes = [
        ("64 KiB", str(64 * 1024)),
        ("256 KiB", str(256 * 1024)),
        ("1 MiB", str(1024 * 1024)),
        ("4 MiB", str(4 * 1024 * 1024)),
    ]
    rows: list[tuple[str, str, float, int]] = []
    for wname, src in [
        ("large-bin", str(blob)),
        ("many-small", str(many)),
    ]:
        for label, nbytes in sizes:
            dt, size = bench_via_xc(
                xc, src, ["-3", "-T0"], env={"XC_BUF_SIZE": nbytes}, repeats=2
            )
            rows.append((wname, label, dt, size))
            print(f"  {wname:12} buf={label:8} {fmt_s(dt)}  {fmt_bytes(size)}", flush=True)
    return rows


def markdown(rows: list[tuple[str, str, float, int]], col: str) -> str:
    lines = [
        f"| workload | {col} | time | archive |",
        "|---|---|---|---|",
    ]
    for w, lab, dt, size in rows:
        lines.append(f"| `{w}` | `{lab}` | {fmt_s(dt).strip()} | {fmt_bytes(size).strip()} |")
    return "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser(description="Thin driver: generate workloads, shell out to `xc bench`")
    ap.add_argument("--tune-buf", action="store_true")
    args = ap.parse_args()

    repo = Path(__file__).resolve().parent.parent
    print("building release xc…", flush=True)
    xc = build_xc(repo)
    work = Path(tempfile.mkdtemp(prefix="xc-bench-"))
    try:
        print(f"work: {work}", flush=True)
        if args.tune_buf:
            print("buffer sweep (-3 -T0) via `xc bench`:", flush=True)
            rows = bench_buf(xc, work)
            print()
            print(markdown(rows, "XC_BUF_SIZE"))
        else:
            print("matrix (zstd, create) via `xc bench`:", flush=True)
            rows = bench_matrix(xc, work)
            print()
            print(markdown(rows, "flags"))
    finally:
        shutil.rmtree(work, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
