"""Settings shared by the runner and the report validator."""

import csv
import hashlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
RATES = (32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320)
OPUS = (64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 288, 320)


# One fixed pair of settings per LAME budget, chosen using file sizes alone.
MATCHES = {
    0: (0.212, 248.004),
    2: (2.506, 181.588),
    4: (4.343, 144.481),
    6: (6.554, 108.008),
    8: (8.115, 81.87),
}


def jobs(audio=None):
    with (HERE / "samples.csv").open() as f:
        for row in csv.DictReader(f):
            if audio:
                src = audio / row["folder"] / (row["clip"] + ".wav")
                if hashlib.sha256(src.read_bytes()).hexdigest() != row["sha256"]:
                    raise ValueError(src)
            if row["suite"] == "cbr":
                for rate in RATES:
                    for codec in ("velvet", "lame", "flame", "opus", "opus_vbr", "heaac"):
                        if codec != "heaac" or rate <= 80:
                            yield row, codec, rate
            else:
                for quality in range(10):
                    for codec in ("velvet", "lame"):
                        yield row, codec, quality
                for rate in OPUS:
                    yield row, "opus", rate
                for velvet, opus in MATCHES.values():
                    yield row, "velvet", velvet
                    yield row, "opus", opus
