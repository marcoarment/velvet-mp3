"""Static README figures using the same means as the offline report."""

from math import log
from xml.etree import ElementTree as ET

from matrix import HERE

# Light and dark colors follow the report.
SERIES = {
    "velvet": ("Velvet MP3", "#c52254", "#ff789d", ""),
    "lame": ("LAME", "#60697c", "#b7bfd0", "7 4"),
    "flame": ("FLAME", "#bf6507", "#ffa43d", ""),
    "heaac": ("HE-AAC", "#8644bf", "#cf9bff", "2 4"),
    "opus": ("Opus", "#1168c2", "#62b3ff", ""),
    "opus_vbr": ("Opus (VBR)", "#008372", "#56d8bc", "5 4"),
}

# A panel gives the metric, label, y ticks and whether to use a logarithmic y axis.
FIGURES = {
    "cbr": [
        ("equiv", "LAME equivalent · kbps ↑", [32, 48, 64, 96, 128, 192, 256, 320], True),
    ],
    "cbr-metrics": [
        ("visqol", "ViSQOL Audio ↑", [1.5, 2, 2.5, 3, 3.5, 4, 4.5, 5], False),
        ("cdpam", "CDPAM × 1,000 ↓", [0.8, 2, 5, 10, 25, 50, 100, 300], True),
        ("lsd", "Spectral error · dB ↓", [0.05, 0.1, 0.2, 0.5, 1, 2, 5, 10, 20], True),
        ("mag_nmr", "Magnitude NMR · dB ↓", [-30, -25, -20, -15, -10, -5, 0, 5], False),
    ],
    "music-high": [
        ("visqol", "ViSQOL Audio ↑", [4.2, 4.3, 4.4, 4.5, 4.6, 4.7, 4.8], False),
        ("cdpam", "CDPAM × 1,000 ↓", [2, 4, 6, 8, 10, 12], False),
        ("zimt", "Zimtohrli × 1,000 ↓", [0, 0.1, 0.2, 0.3, 0.4, 0.5], False),
        ("lsd", "Spectral error · dB ↓", [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7], False),
    ],
    "music-vbr": [
        ("visqol", "ViSQOL Audio ↑", [2.5, 3, 3.5, 4, 4.5, 5], False),
        ("points_mb", "Quality per MB · points ↑", [5, 10, 15, 20, 25, 30], False),
    ],
}


def plotted(row):
    # Only the CBR suite has a second Opus run. Keep hard CBR in the source CSVs.
    return not (row["suite"] == "cbr" and row["codec"] == "opus")


def scale(ticks, start, end, logarithmic):
    def transform(value):
        return log(value) if logarithmic else value

    low, high = transform(ticks[0]), transform(ticks[-1])

    def position(value):
        if not ticks[0] <= value <= ticks[-1]:
            raise ValueError(f"Expand axis {ticks} to include {value}")
        return round(start + (end - start) * (transform(value) - low) / (high - low), 2)

    return position


def figure(means, name, dark):
    panels = FIGURES[name]
    wide = len(panels) == 1
    music = name.startswith("music")
    high = name == "music-high"
    rate = "kbps" if music else "setting"
    rows = [
        r
        for r in means
        if r["suite"] == ("vbr" if music else "cbr")
        and plotted(r)
        and r["group"] == "all"
        and (not high or r[rate] >= 160)
    ]
    codes = [c for c in SERIES if any(r["codec"] == c for r in rows)]
    if music:
        v0 = next(r["kbps"] for r in rows if r["codec"] == "lame" and r["setting"] == 0)
        ticks = [160, 200, v0, 280, 320] if high else [60, 120, 180, v0, 320]
        caption = "Actual file bitrate (kbps)   ·   V0 marks the average bitrate of LAME V0"
    else:
        ticks = (
            [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320]
            if wide
            else [32, 48, 64, 96, 128, 192, 320]
        )
        caption = "Target bitrate (kbps, log scale)"
    width = 920
    height = 442 if wide else 98 + 272 * (len(panels) // 2)
    ink, dim, grid, paper = (
        ("#f0f3f6", "#b7c1ce", "#323c48", "#0d1117")
        if dark
        else ("#1f2328", "#53616f", "#dce2e9", "#ffffff")
    )
    svg = ET.Element(
        "svg",
        xmlns="http://www.w3.org/2000/svg",
        width=str(width),
        height=str(height),
        viewBox=f"0 0 {width} {height}",
        role="img",
    )
    ET.SubElement(svg, "title").text = (
        ("Music VBR" if music else "Balanced CBR") + " · " + ", ".join(p[1] for p in panels)
    )
    ET.SubElement(svg, "rect", width="100%", height="100%", fill=paper, rx="12")

    def text(x, y, label, size=14, color=dim, align="middle", weight=400):
        ET.SubElement(
            svg,
            "text",
            x=str(x),
            y=str(y),
            fill=color,
            **{
                "font-size": str(size),
                "font-weight": str(weight),
                "text-anchor": align,
                "font-family": "-apple-system, BlinkMacSystemFont, Segoe UI, sans-serif",
            },
        ).text = str(label)

    def line(points, color, stroke=1, dash=""):
        attrs = {"stroke-dasharray": dash} if dash else {}
        ET.SubElement(
            svg,
            "polyline",
            points=" ".join(f"{x},{y}" for x, y in points),
            stroke=color,
            fill="none",
            **{
                "stroke-width": str(stroke),
                "stroke-linecap": "round",
                "stroke-linejoin": "round",
                **attrs,
            },
        )

    def series(code, points):
        _, light, night, dash = SERIES[code]
        color = night if dark else light
        line(points, color, 3.2 if code == "velvet" else 2.3, dash)
        for x, y in points:
            ET.SubElement(
                svg,
                "circle",
                cx=str(x),
                cy=str(y),
                r="3.7" if code == "velvet" else "2.8",
                fill=color,
                stroke=paper,
                **{"stroke-width": "0.8"},
            )

    for code, x in zip(codes, [253, 425, 560] if music else [72, 267, 420, 573, 733]):
        label = SERIES[code][0]
        series(code, [(x, 29), (x + 28, 29)])
        text(x + 38, 35, label, 16, ink, "start", 600)

    for i, (metric, title, yticks, ylog) in enumerate(panels):
        left = 65 + 455 * (i % 2)
        right = left + (822 if wide else 368)
        top = 98 + 272 * (i // 2)
        bottom = top + (270 if wide else 184)
        x = scale(ticks, left, right, not music)
        y = scale(yticks, bottom, top, ylog)
        text(left, top - 22, title + ("   (log scale)" if ylog else ""), 17, ink, "start", 600)
        for tick in yticks:
            line([(left, y(tick)), (right, y(tick))], grid)
            text(left - 12, y(tick) + 5, tick, align="end")
        for tick in ticks:
            reference = music and tick == v0
            if reference:
                line([(x(tick), top), (x(tick), bottom)], dim, 1.3, "4 5")
            text(
                x(tick),
                bottom + 24,
                "V0" if reference else tick,
                color=ink if reference else dim,
                weight=700 if reference else 400,
            )
        for code in reversed(codes):
            values = sorted((r[rate], r[metric]) for r in rows if r["codec"] == code)
            series(code, [(x(a), y(b)) for a, b in values])
    text(width // 2, height - 18, caption, 15)
    ET.indent(svg)
    return ET.tostring(svg, encoding="unicode") + "\n"


def charts(means):
    for name in FIGURES:
        for theme in ("light", "dark"):
            yield HERE / f"{name}-{theme}.svg", figure(means, name, theme == "dark")
