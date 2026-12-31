#!/usr/bin/env python3
"""Compares the speed and the output of two builds on Macs that are busy with something else.

    tools/compare.py                         the last commit against the working tree
    tools/compare.py v0.1.0 HEAD             any two revisions, or paths of finished programs; "." is the working tree
    tools/compare.py --hosts 10 --modes "-b 128,-V 2" --clips a.wav

Elapsed time is useless on a busy machine, so this counts processor cycles (/usr/bin/time -l), of one thread, in pairs
of runs right after each other. Pairs in which one run was on a slower kind of core than the other are left out.
A ratio below 1 means that the new build is faster. It holds for the kind of processor it was measured on.

The machines come from --on (user@host, with commas) or from the file ~/.config/velvetmp3/fleet, one per line; "local"
is this Mac. Each gets one job at a time with low priority, and none while it is less than --idle percent idle. Nothing
is installed: the files are in /tmp/velvet-compare and are deleted at the end. Clips are copied to those machines, so
name only what may be there; without --clips they are generated.
"""
import argparse, array, math, os, pathlib, queue, random, shutil, signal, statistics, subprocess, sys
import tempfile, threading, wave

ROOT = pathlib.Path(__file__).resolve().parent.parent
FLEET = pathlib.Path("~/.config/velvetmp3/fleet").expanduser()
MODES = "-b 64,-b 128,-b 320,-a 128,-V 2,-V 0,-m -b 64"
DIR = "/tmp/velvet-compare"

# Runs on the machine: run.sh PRIORITY IDLE PAIRS CLIP FLAGS...
RUN = r"""
cd /tmp/velvet-compare || exit 3
priority=$1 least=$2 pairs=$3 clip=$4
shift 4
idle=$(top -l 2 -s 2 -n 0 | sed -n 's/^CPU usage.* \([0-9]*\)[0-9.]*% idle.*/\1/p' | tail -1)
echo "idle $idle"
[ "$idle" -ge "$least" ] || exit 4
measure() {
    build=$1
    shift
    /usr/bin/time -l $priority "./$build" -t 1 -q "$@" "$clip" "$build.mp3" 2> "$build.txt" || { cat "$build.txt"; exit 5; }
    awk -v b="$build" '/ real /{u=$3} /instructions retired/{i=$1} /cycles elapsed/{c=$1} END{print "run", b, u, i, c}' "$build.txt"
}
measure old "$@" > /dev/null; measure new "$@" > /dev/null
k=0
while [ $k -lt "$pairs" ]; do
    if [ $((k % 2)) = 0 ]; then measure old "$@"; measure new "$@"; else measure new "$@"; measure old "$@"; fi
    k=$((k + 1))
done
echo "sum old $(shasum -a 256 < old.mp3)"
echo "sum new $(shasum -a 256 < new.mp3)"
"""

# A machine takes one comparison at a time. What an interrupted one left behind is removed after three hours.
CLAIM = f"""find {DIR} -maxdepth 0 -user "$(id -un)" -mmin +180 -exec rm -rf {{}} + 2>/dev/null
mkdir -m 700 {DIR} 2>/dev/null || {{ echo busy; exit 3; }}
sysctl -n machdep.cpu.brand_string; tar xf - -C {DIR}"""


def build(what, to, work):
    path = pathlib.Path(what)
    if path.is_file():
        shutil.copy(path, to)
        return
    source = ROOT
    if what != ".":
        source = work / ("source-" + to.name)
        source.mkdir()
        tar = subprocess.run(["git", "-C", ROOT, "archive", what], stdout=subprocess.PIPE, check=True).stdout
        subprocess.run(["tar", "xf", "-", "-C", source], input=tar, check=True)
    print(f"building {to.name}: {what}", file=sys.stderr)
    target = work / ("target-" + to.name)
    subprocess.run(["cargo", "build", "--release", "--quiet", "--bin", "velvetmp3", "--target", "aarch64-apple-darwin",
                    "--target-dir", target], cwd=source, check=True)
    shutil.copy(target / "aarch64-apple-darwin/release/velvetmp3", to)


def generate(folder):
    """Three clips of 30 seconds: chords with drums, something like a voice, and noise with swells."""
    rate, seconds = 44100, 30
    rnd = random.Random(1)

    def save(name, sample):
        pcm = array.array("h")
        for i in range(rate * seconds):
            for x in sample(i / rate):
                pcm.append(int(max(-1, min(1, x)) * 32000))
        if sys.byteorder == "big":
            pcm.byteswap()
        with wave.open(str(folder / name), "wb") as w:
            w.setparams((2, 2, rate, 0, "NONE", ""))
            w.writeframes(pcm.tobytes())

    def music(t):
        beat, step = t * 2 % 1, int(t * 2)
        root = (220, 174.6, 261.6, 196)[step // 4 % 4]
        chord = sum(math.sin(2 * math.pi * root * r * t) / (n + 2) for n, r in enumerate((1, 1.25, 1.5, 2.01, 5.02)))
        drum = rnd.uniform(-1, 1) * math.exp(-18 * beat) * (0.5 if step % 2 else 0.2)
        return 0.35 * chord + drum, 0.3 * chord * math.cos(0.7 * t) + 0.7 * drum

    phase = [0.0, 0.0]

    def voice(t):
        phase[0] += (120 + 25 * math.sin(2.1 * t)) / rate
        p = phase[0] % 1
        loud = max(0.0, math.sin(2 * math.pi * 1.7 * t)) ** 0.5 if t % 5 < 4.2 else 0
        phase[1] = 0.93 * phase[1] + 0.07 * (math.exp(-9 * p) * math.sin(2 * math.pi * (4 + 2 * math.sin(3 * t)) * p) * 6)
        hiss = rnd.uniform(-1, 1) * (0.12 if t * 1.7 % 1 > 0.85 else 0.002)
        x = loud * phase[1] + hiss
        return x, x

    def noise(t):
        a = 0.02 + 0.3 * math.sin(0.4 * t) ** 2
        m = rnd.gauss(0, 0.5)
        return a * (m + rnd.gauss(0, 0.3)), a * (m + rnd.gauss(0, 0.3))

    for name, sample in ("music.wav", music), ("voice.wav", voice), ("noise.wav", noise):
        save(name, sample)
    return [folder / n for n in ("music.wav", "voice.wav", "noise.wav")]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("old", nargs="?", default="HEAD")
    p.add_argument("new", nargs="?", default=".")
    p.add_argument("--modes", default=MODES, help=f"options of velvetmp3, with commas between the modes; default: {MODES}")
    p.add_argument("--clips", nargs="+", type=pathlib.Path, help="audio files that may be copied to the machines")
    p.add_argument("--on", help="machines, as user@host,user@host")
    p.add_argument("--hosts", type=int, default=10, help="how many machines to use at most; default: 10")
    p.add_argument("--pairs", type=int, default=6, help="pairs of runs for each clip, mode and machine; default: 6")
    p.add_argument("--repeat", type=int, default=2, help="on how many machines to measure each clip and mode; default: 2")
    p.add_argument("--idle", type=int, default=50, help="least idle percentage of a machine; default: 50")
    p.add_argument("--priority", default="nice -n 20", help="command in front of each run; default: nice -n 20")
    a = p.parse_args()

    if a.on:
        machines = a.on.split(",")
    elif FLEET.exists():
        machines = [l.split("#")[0].strip() for l in FLEET.read_text().splitlines() if l.split("#")[0].strip()]
        random.shuffle(machines)  # the same few should not do all the work
    else:
        sys.exit(f"no machines: use --on or write them into {FLEET}")
    modes = [" ".join(m.split()) for m in a.modes.split(",")]
    for s in signal.SIGINT, signal.SIGTERM:  # the machines are cleaned up on the way out
        signal.signal(s, lambda *_: sys.exit("stopped"))

    with tempfile.TemporaryDirectory(prefix="vc-", dir="/tmp") as work:
        work = pathlib.Path(work)
        kit = work / "kit"
        kit.mkdir()
        build(a.old, kit / "old", work)
        build(a.new, kit / "new", work)
        clips = []
        for i, c in enumerate(a.clips or generate(work)):
            name = f"clip{i}{c.suffix.lower()}"  # no name of a file reaches the other machine
            shutil.copy(c, kit / name)
            clips.append((name, c.stem))
        (kit / "run.sh").write_text(RUN)
        tar = subprocess.run(["tar", "--no-xattrs", "-cf", "-", "-C", kit, "."], stdout=subprocess.PIPE, check=True,
                             env={**os.environ, "COPYFILE_DISABLE": "1"}).stdout
        ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "-o", "ServerAliveInterval=15",
               "-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o", f"ControlPath={work}/%C"]

        def shell(machine, command, data=None, timeout=900):
            run = ["sh", "-c", command] if machine == "local" else [*ssh, machine, command]
            feed = {"input": data} if data is not None else {"stdin": subprocess.DEVNULL}
            try:
                r = subprocess.run(run, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout, **feed)
            except subprocess.TimeoutExpired:
                return -1, "no answer in time"
            return r.returncode, r.stdout.decode(errors="replace")

        jobs = queue.Queue()
        for _ in range(a.repeat):
            for clip in clips:
                for mode in modes:
                    jobs.put((clip, mode))
        total = jobs.qsize()
        done, notes, used, claimed = [], [], {}, set()
        lock, stop, spare = threading.Lock(), threading.Event(), queue.Queue()
        for m in machines:
            spare.put(m)

        def note(text):
            with lock:
                notes.append(text)
                print(text, file=sys.stderr)

        def work_on(machine):
            """Does jobs on a machine until there are none, or it has something better to do."""
            code, text = shell(machine, f"[ $(top -l 2 -s 2 -n 0 | sed -n 's/^CPU usage.* \\([0-9]*\\)[0-9.]*% idle.*/\\1/p' "
                                        f"| tail -1) -ge {a.idle} ]", timeout=60)
            if code:
                return note(f"{machine}: skipped, " + (text.strip() if code in (-1, 255) else "too busy"))
            with lock:
                claimed.add(machine)
            code, text = shell(machine, CLAIM, tar, timeout=300)
            if code:
                if text.strip() == "busy":
                    with lock:
                        claimed.discard(machine)
                    text = "another comparison is there"
                return note(f"{machine}: skipped, {text.strip()}")
            chip = text.splitlines()[0]
            while not stop.is_set():
                try:
                    job = jobs.get_nowait()
                except queue.Empty:
                    break
                (name, _), mode = job
                # Another machine for the repetition, where there is one.
                with lock:
                    again = any(d[0] == machine and d[2] == job for d in done) and len(claimed) > 1
                    turns = used.setdefault((machine, "turns", job), 0)
                    used[machine, "turns", job] = turns + 1
                if again and turns < 20:
                    jobs.put(job)
                    stop.wait(0.5)
                    continue
                code, text = shell(machine, f"sh {DIR}/run.sh '{a.priority}' {a.idle} {a.pairs} {name} {mode}")
                if code:
                    jobs.put(job)
                    reason = "became busy" if code == 4 else f"failed: {text.strip()[-300:]}"
                    return note(f"{machine}: left, {reason}")
                runs, sums = {"old": [], "new": []}, {}
                for line in text.splitlines():
                    f = line.split()
                    if f[0] == "run":
                        runs[f[1]].append(tuple(map(float, f[2:])))
                    elif f[0] == "sum":
                        sums[f[1]] = f[2]
                with lock:
                    done.append((machine, chip, job, runs, sums))
                    print(f"\r{len(done)} of {total}", end="", file=sys.stderr, flush=True)

        def clean(machine):
            code, text = shell(machine, f"rm -rf {DIR}", timeout=60)
            if code:
                note(f"{machine}: {DIR} could not be deleted: {text.strip()}")

        def worker():
            while not stop.is_set() and not jobs.empty():
                try:
                    machine = spare.get_nowait()
                except queue.Empty:
                    return
                try:
                    work_on(machine)
                finally:
                    if machine in claimed:
                        clean(machine)

        threads = [threading.Thread(target=worker) for _ in range(min(a.hosts, len(machines)))]
        try:
            for t in threads:
                t.start()
            for t in threads:
                while t.is_alive():
                    t.join(0.5)
        finally:
            stop.set()
            for t in threads:
                t.join()
            print(file=sys.stderr)

    report(done, total, modes, clips)
    different = any(len(set(s.values())) > 1 for *_, s in done)
    sys.exit(2 if len(done) < total else 1 if different else 0)


def ratios(runs):
    """new / old of cycles and instructions, for the pairs in which both ran on the same kind of core."""
    out = []
    for o, n in zip(runs["old"], runs["new"]):
        speed = [cycles / max(seconds, 0.01) for seconds, _, cycles in (o, n)]
        if max(speed) < 1.12 * min(speed):
            out.append((n[2] / o[2], n[1] / o[1]))
    return out


def report(done, total, modes, clips):
    def mean(values):
        return math.exp(statistics.fmean(map(math.log, values)))

    machines, chips = {d[0] for d in done}, {d[1] for d in done}
    print(f"\n{len(done)} of {total} measurements, {len(machines)} machines, {', '.join(sorted(chips))}\n")
    print("Mode          Cycles new/old  Speed    Machines differ by  Instructions  Output")
    everything, kept, pairs = [], 0, 0
    for mode in modes:
        cycles, instructions, spread, outputs = [], [], [], []
        for name, title in clips:
            each = []
            for _, _, job, runs, sums in done:
                if job != ((name, title), mode):
                    continue
                outputs.append((sums["old"], sums["new"], name))
                r = ratios(runs)
                pairs += len(runs["old"])
                kept += len(r)
                if r:
                    each.append(statistics.median(x[0] for x in r))
                    instructions.append(statistics.median(x[1] for x in r))
            if each:
                cycles.append(mean(each))
                spread.append(max(each) / min(each) - 1)
        if not cycles:
            print(f"{mode:12s}  no result")
            continue
        changed = sorted({t for o, n, c in outputs if o != n for c2, t in clips if c2 == c})
        # The same build must give the same file everywhere.
        unstable = any(len({x[i] for x in outputs if x[2] == c}) > 1 for i in (0, 1) for c, _ in clips)
        verdict = "DIFFERS BETWEEN MACHINES" if unstable else "DIFFERS: " + ", ".join(changed) if changed else "identical"
        m = mean(cycles)
        everything.append(m)
        print(f"{mode:12s}  {m:14.4f}  {100 * (1 / m - 1):+6.1f}%  {100 * max(spread):17.1f}%  {mean(instructions):12.4f}  {verdict}")
    if everything:
        m = mean(everything)
        print(f"{'all':12s}  {m:14.4f}  {100 * (1 / m - 1):+6.1f}%")
        print(f"\n{kept} of {pairs} pairs used; the others ran on different kinds of cores.")


if __name__ == "__main__":
    main()
