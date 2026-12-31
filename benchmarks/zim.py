"""Additional cross-codec metric using the lab's Zimtohrli CLI."""

import os
import subprocess
from concurrent.futures import ProcessPoolExecutor

import numpy as np
import soxr
from matrix import jobs
from run import AUDIO, key, read, write


def measure(job):
    x, y, sr = read(job)
    planes = [soxr.resample(z, sr, 48000) if sr != 48000 else z for z in (x, y)]
    payload = np.concatenate([z.T for z in planes]).astype("<f4").tobytes()
    result = subprocess.run(
        [os.environ["ZIMT"], "2"], input=payload, capture_output=True, check=True
    )
    scores = list(map(float, result.stdout.split()))
    assert len(scores) == 2
    return dict(**key(job), zimt=1000 * np.mean(scores))


if __name__ == "__main__":
    with ProcessPoolExecutor(int(os.environ.get("WORKERS", "4"))) as pool:
        write("zim", pool.map(measure, jobs(AUDIO)))
