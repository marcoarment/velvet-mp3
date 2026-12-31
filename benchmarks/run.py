"""Measure in an empty work directory on macOS. See README for the toolchain."""

import csv
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np
import soundfile as sf
import soxr
from common import align
from matrix import jobs
from mp3_frames import validate_mp3
from quality import spectral, visqol

AUDIO = Path(os.environ["AUDIO"])


def key(job):
    row, codec, setting = job
    return {"clip": row["clip"], "codec": codec, "setting": setting}


def paths(job):
    row, codec, setting = job
    stem = f"{row['clip']}-{codec}-{setting}"
    suffix = "opus" if codec.startswith("opus") else "m4a" if codec == "heaac" else "mp3"
    return (
        AUDIO / row["folder"] / (row["clip"] + ".wav"),
        Path("encoded", stem + "." + suffix),
        Path("pcm", stem + ".wav"),
    )


def prepare(job):
    row, codec, setting = job
    src, dest, pcm = paths(job)
    vbr = row["suite"] == "vbr"
    n = str(setting)
    if codec == "velvet":
        args = [os.environ["VELVET"], "-q", "-t", "1", "-V" if vbr else "-b", n]
    elif codec in ("lame", "flame"):
        args = [os.environ[codec.upper()], "--silent"]
        args += (
            ["-V", n] if vbr else ["--cbr", "-q", "2", "-m", "j", "-b", n, "--resample", row["sr"]]
        )
    elif codec == "heaac":
        args = [
            "afconvert",
            "-f",
            "m4af",
            "-d",
            "aach",
            "-s",
            "0",
            "-q",
            "127",
            "-b",
            str(setting * 1000),
        ]
    else:
        mode = "--vbr" if vbr or codec == "opus_vbr" else "--hard-cbr"
        args = ["opusenc", "--quiet", mode, "--comp", "10", "--bitrate", n]
    subprocess.run([*args, src, dest], check=True)
    ref, sr = sf.read(src)
    assert sr == int(row["sr"]) and ref.shape == (int(row["frames"]), 2)
    with tempfile.TemporaryDirectory() as td:
        if dest.suffix == ".mp3":
            deg, dsr = sf.read(dest)
            if not vbr:
                assert dsr == sr
                validate_mp3(dest, setting, sr, 2, len(ref))
        else:
            out = Path(td, "decode.wav")
            cmd = (
                ["afconvert", "-f", "WAVE", "-d", "LEF32"]
                if codec == "heaac"
                else ["opusdec", "--quiet", "--float", "--rate", str(sr)]
            )
            subprocess.run([*cmd, dest, out], check=True)
            deg, dsr = sf.read(out)
    if dsr != sr:
        deg = soxr.resample(deg, dsr, sr)
    pre, dur = int(row["pre"]), int(row["dur"])
    lag = align(ref, deg, pre, dur)
    x = ref[pre : pre + dur]
    y = deg[pre + lag : pre + lag + dur]
    assert x.shape == y.shape == (dur, 2) and abs(lag) < 4500, dest
    gain = np.sum(x * y) / np.sum(y * y)
    assert 0.3 < gain < 1.7, dest
    sf.write(pcm, y * gain, sr, subtype="FLOAT")
    return dict(**key(job), bytes=dest.stat().st_size, decoded_hz=dsr, lag=lag, gain=gain)


def read(job):
    row = job[0]
    src, _, pcm = paths(job)
    x, sr = sf.read(src, start=int(row["pre"]), frames=int(row["dur"]))
    y, dsr = sf.read(pcm)
    assert sr == dsr and x.shape == y.shape
    return x, y, sr


def measure(job):
    x, y, sr = read(job)
    return dict(**key(job), visqol=visqol(x, y, sr), **spectral(x, y, sr, False))


def distance(tasks):
    import cdpam
    import torch
    from distance import pack

    device = "mps" if torch.backends.mps.is_available() else "cpu"
    model = cdpam.CDPAM(dev="cpu").model.to(device)

    def embed(z, sr):
        wav = torch.from_numpy(pack(z, sr)).to(device).unsqueeze(1)
        return torch.nn.functional.normalize(model.base_encoder.forward(wav)[1], dim=1)

    refs = {}
    with torch.no_grad():
        for job in tasks:
            x, y, sr = read(job)
            clip = job[0]["clip"]
            if clip not in refs:
                refs[clip] = embed(x, sr)
            score = model.model_dist.forward(refs[clip], embed(y, sr)).mean().item()
            yield dict(**key(job), cdpam=1000 * score)


def write(name, records):
    with open(name + ".csv", "w") as f:
        for i, rec in enumerate(records):
            if i == 0:
                fields = (
                    list(rec)
                    if name != "measure"
                    else [
                        "clip",
                        "codec",
                        "setting",
                        "visqol",
                        "lsd",
                        "lsd_mid",
                        "lsd_hi",
                        "mag_nmr",
                        "hole_8_16",
                    ]
                )
                writer = csv.DictWriter(f, fields, lineterminator="\n")
                writer.writeheader()
            writer.writerow(rec)
            f.flush()


if __name__ == "__main__":
    stage = sys.argv[1]
    tasks = list(jobs(AUDIO))
    if stage == "distance":
        write(stage, distance(tasks))
    else:
        for folder in ("encoded", "pcm"):
            Path(folder).mkdir(exist_ok=True)
        with ProcessPoolExecutor(int(os.environ.get("WORKERS", "15"))) as pool:
            write(stage, pool.map({"prepare": prepare, "measure": measure}[stage], tasks))
