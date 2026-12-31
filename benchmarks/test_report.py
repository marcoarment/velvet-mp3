"""Run with python3 -m unittest discover -s benchmarks."""

import math
import unittest
from collections import Counter
from xml.etree import ElementTree as ET

from build import HERE, invert, isotonic, read, summarize, validate
from charts import charts, plotted
from matrix import MATCHES


class ReportTests(unittest.TestCase):
    def test_monotone_fit_and_inversion(self):
        rates = [32, 64, 128, 256]
        fitted = isotonic([1, 4, 2, 5])
        self.assertEqual(fitted, [1, 3, 3, 5])
        self.assertEqual(invert(rates, fitted, 3), (64, 0))
        self.assertAlmostEqual(invert(rates, fitted, 4)[0], math.sqrt(128 * 256))
        self.assertEqual(invert(rates, fitted, 0), (32, -1))
        self.assertEqual(invert(rates, fitted, 6), (256, 1))

    def test_matrix(self):
        rows = read(HERE / "scores.csv")
        scores = validate(rows)
        counts = Counter(r["suite"] for r in scores)
        self.assertEqual(counts, {"cbr": 1824, "vbr": 1440})
        opus = Counter(
            (r["suite"], r["codec"])
            for r in scores
            if r["codec"].startswith("opus") and plotted(r)
        )
        self.assertEqual(opus, {("cbr", "opus_vbr"): 336, ("vbr", "opus"): 640})
        with self.assertRaises(ValueError):
            validate(rows[:-1])
        with self.assertRaises(ValueError):
            validate(rows + rows[:1])

    def test_readme_charts(self):
        readme = (HERE.parent / "README.md").read_text()
        means = summarize(validate(read(HERE / "scores.csv")))
        for path, svg in charts(means):
            with self.subTest(chart=path.name):
                self.assertIn(f'"benchmarks/{path.name}"', readme)
                self.assertEqual(path.read_text(), svg)
                root = ET.fromstring(svg)
                self.assertTrue(root.findall("{*}polyline"))
                labels = [t.text for t in root.findall("{*}text") if t.text.startswith("Opus")]
                self.assertEqual(labels, ["Opus (VBR)" if path.name.startswith("cbr") else "Opus"])

    def test_report(self):
        scores = validate(read(HERE / "scores.csv"))
        rows = summarize(scores)
        self.assertEqual(len(rows), 484)
        for row in rows:
            if row["suite"] == "cbr":
                self.assertTrue(32 <= row["equiv"] <= 320)
                if row["codec"] == "lame":
                    self.assertEqual(row["setting"], row["equiv"])
                continue
            if row["group"] != "all":
                continue
            matching = [
                s
                for s in scores
                if s["suite"] == "vbr"
                and s["codec"] == row["codec"]
                and s["setting"] == row["setting"]
            ]
            self.assertEqual(len(matching), 32)
            total_bytes = sum(s["bytes"] for s in matching)
            self.assertAlmostEqual(row["kbps"], total_bytes * 8 / (32 * 15 * 1000))
            self.assertAlmostEqual(
                row["points_mb"], sum(s["visqol"] - 1 for s in matching) * 1e6 / total_bytes
            )
        index = {
            (r["codec"], r["setting"]): r
            for r in rows
            if r["suite"] == "vbr" and r["group"] == "all"
        }
        self.assertAlmostEqual(index["lame", 0]["vs_v0_pct"], 100)
        for level, (velvet, opus) in MATCHES.items():
            target = index["lame", level]["bytes"]
            for c, n in (("velvet", velvet), ("opus", opus)):
                self.assertLess(abs(index[c, n]["bytes"] / target - 1), 0.0004)


if __name__ == "__main__":
    unittest.main()
