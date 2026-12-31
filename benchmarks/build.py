"""Validate the full paired matrix, export means and build an offline report."""

import csv
import json
import math
import sys
from collections import defaultdict
from pathlib import Path
from statistics import mean, median

from charts import charts, plotted
from matrix import HERE, MATCHES, jobs

METRICS = ["visqol", "cdpam", "zimt", "lsd", "mag_nmr", "lsd_mid", "lsd_hi", "hole_8_16"]
CORE = ("visqol", "cdpam", "lsd", "mag_nmr")
COLUMNS = ["clip", "codec", "setting", "bytes", "decoded_hz", "lag", "gain"] + METRICS
OUTPUT = HERE.parent / "VELVET-COMPARISON.html"


def read(path):
    with path.open() as f:
        return list(csv.DictReader(f))


def write(path, rows):
    with path.open("w") as f:
        writer = csv.DictWriter(f, list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def index(rows):
    result = {}
    for row in rows:
        key = (row["clip"], row["codec"], float(row["setting"]))
        if key in result:
            raise ValueError(f"Duplicate {key}")
        result[key] = row
    return result


def collect(folder):
    stages = [
        index(read(folder / (stage + ".csv")))
        for stage in ("prepare", "measure", "distance", "zim")
    ]
    if any(stage.keys() != stages[0].keys() for stage in stages):
        raise ValueError("Stage keys differ")
    rows = []
    for k in stages[0]:
        row = {col: value for stage in stages for col, value in stage[k].items()}
        for col in METRICS + ["gain"]:
            if row.get(col):
                row[col] = round(float(row[col]), 9)
        rows.append({col: row.get(col, "") for col in COLUMNS})
    return rows


def validate(rows):
    by_key = index(rows)
    expected = {(m["clip"], c, n): m for m, c, n in jobs()}
    if expected.keys() != by_key.keys():
        raise ValueError(f"Missing or unexpected rows: {list(expected.keys() ^ by_key.keys())[:5]}")
    scores = []
    for k, m in expected.items():
        row = by_key[k]
        size = int(row["bytes"])
        values = {name: float(row[name]) if row[name] != "" else None for name in METRICS}
        for name, v in values.items():
            if v is None and name in ("hole_8_16", "lsd_hi", "lsd_mid"):
                continue
            if v is None or not math.isfinite(v):
                raise ValueError((k, name, v))
        if not (
            size > 0
            and 1 <= values["visqol"] <= 5
            and 0.3 < float(row["gain"]) < 1.7
            and abs(int(row["lag"])) < 4500
        ):
            raise ValueError(k)
        kbps = size * 0.008 * int(m["sr"]) / int(m["frames"])
        scores.append(
            dict(
                suite=m["suite"],
                group=m["group"],
                clip=k[0],
                codec=k[1],
                setting=k[2],
                bytes=size,
                kbps=kbps,
                **values,
            )
        )
    return scores


def isotonic(values):
    """Pool adjacent violators with equal weight per bitrate."""
    blocks = []
    for v in values:
        blocks.append([v])
        while len(blocks) > 1 and mean(blocks[-2]) > mean(blocks[-1]):
            blocks[-2:] = [blocks[-2] + blocks[-1]]
    return [mean(block) for block in blocks for _ in block]


def invert(rates, fitted, value):
    if value < fitted[0]:
        return rates[0], -1
    if value > fitted[-1]:
        return rates[-1], 1
    i = next(i for i, y in enumerate(fitted) if y >= value)
    if value == fitted[i]:
        return rates[i], 0
    part = (value - fitted[i - 1]) / (fitted[i] - fitted[i - 1])
    return rates[i - 1] * (rates[i] / rates[i - 1]) ** part, 0


def equivalents(rows):
    base = sorted((r for r in rows if r["codec"] == "lame"), key=lambda r: r["setting"])
    rates = [r["setting"] for r in base]
    curves = {}
    for k in CORE:
        sign = 1 if k == "visqol" else -1
        curves[k] = (isotonic([sign * r[k] for r in base]), sign)
    for r in rows:
        if r["codec"] == "lame":
            r["equiv"] = r["setting"]
            continue
        estimates = sorted(invert(rates, y, sign * r[k]) for k, (y, sign) in curves.items())
        r["equiv"] = median(v for v, _ in estimates)
        r["bound"] = "".join(
            {-1: "<", 1: ">"}[s] for s in sorted({s for _, s in estimates[1:3] if s})
        )


def summarize(scores):
    bins = defaultdict(list)
    for r in scores:
        for group in ("all", r["group"]):
            bins[r["suite"], group, r["codec"], r["setting"]].append(r)
    groups = defaultdict(list)
    for (suite, group, codec, setting), batch in bins.items():
        row = {
            "suite": suite,
            "group": group,
            "codec": codec,
            "setting": setting,
            "clips": len(batch),
        }
        for k in ["bytes", "kbps"] + METRICS:
            values = [r[k] for r in batch if r[k] is not None]
            row[k] = mean(values) if values else None
        row.update(equiv=None, bound="", points_mb=None, vs_v0_pct=None)
        groups[suite, group].append(row)
    for (suite, group), rows in groups.items():
        if suite == "cbr":
            equivalents(rows)
        else:
            for r in rows:
                r["points_mb"] = (r["visqol"] - 1) * 1e6 / r["bytes"]
            v0 = next(r for r in rows if r["codec"] == "lame" and r["setting"] == 0)
            for r in rows:
                r["vs_v0_pct"] = r["points_mb"] / v0["points_mb"] * 100
            if group == "all":
                sizes = {(r["codec"], r["setting"]): r["bytes"] for r in rows}
                for q, pair in MATCHES.items():
                    for c, setting in zip(("velvet", "opus"), pair):
                        if abs(sizes[c, setting] / sizes["lame", q] - 1) > 0.0004:
                            raise ValueError(f"Check {c} match to V{q}")
    return [r for group in groups.values() for r in group]


def build():
    rows = collect(Path(sys.argv[1])) if len(sys.argv) > 1 else read(HERE / "scores.csv")
    scores = validate(rows)
    means = summarize(scores)
    if len(sys.argv) > 1:
        write(HERE / "scores.csv", rows)
    for r in means:
        for k, v in r.items():
            if isinstance(v, float):
                r[k] = round(v, 8)
    for path, svg in charts(means):
        path.write_text(svg)
    write(HERE / "means.csv", means)
    # Store clip-level observations once, indexed by the column list.
    data = {
        "means": [r for r in means if plotted(r)],
        "keys": list(scores[0]),
        "clips": [list(r.values()) for r in scores if plotted(r)],
        "matches": MATCHES,
    }
    payload = json.dumps(data, separators=(",", ":"), allow_nan=False).replace("<", "\\u003c")
    template = (HERE / "report.html").read_text()
    OUTPUT.write_text(template.replace("REPORT_DATA", payload))
    print(f"{len(scores)} scores, {len(means)} means -> {OUTPUT}")


if __name__ == "__main__":
    build()
