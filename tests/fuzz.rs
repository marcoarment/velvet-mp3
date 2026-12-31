//! Random signals, settings and cuts; the streams must keep the rules of the format.
//! CASES=100000 cargo test --release --test fuzz looks for longer, SEED= elsewhere.

use velvet::{Encoder, Mode, Settings, INPUT_RATES};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let x = self.0 ^ self.0 >> 29;
        x.wrapping_mul(0xbf58476d1ce4e5b9) >> 20
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn unit(&mut self) -> f32 {
        self.below(1 << 24) as f32 / (1 << 24) as f32
    }
}

const KBPS: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];

/// Pieces of very different signals, one after the other.
fn signal(r: &mut Random, len: usize) -> Vec<f32> {
    let mut x = Vec::with_capacity(len);
    while x.len() < len {
        let most = 2 << r.below(15);
        let n = (1 + r.below(most)).min(len - x.len());
        let level = [1.0, 1.0, 0.3, 0.01, 1e-4, 1e-7, 1e-30, 4.0][r.below(8)];
        let (kind, f, period) = (r.below(10), r.unit() * 3.1, 1 + r.below(3000));
        x.extend((0..n).map(|i| {
            level * match kind {
                0 => 0.0,
                1 => 1.0,
                2 => 2.0 * r.unit() - 1.0,
                3 => (i as f32 * f).sin(),
                4 => if i % period == 0 { 1.0 } else { 0.0 },
                5 => if (i / period) % 2 == 0 { 1.0 } else { -1.0 },
                6 => (i as f32 * i as f32 * 1e-5).sin(),
                7 => if r.below(50) == 0 { [f32::NAN, f32::INFINITY, -1e38, 1e-45][r.below(4)] } else { 0.1 },
                8 => (2.0 * r.unit() - 1.0) * (-((i % period) as f32) / 100.0).exp(),
                _ => (i as f32 * f).sin() * 0.5 + (i as f32 * f * 1.01).sin() * 0.5,
            }
        }));
    }
    x
}

struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn take(&mut self, n: usize) -> usize {
        let v = (0..n).fold(0, |v, i| v << 1 | (self.0[(self.1 + i) / 8] >> (7 - (self.1 + i) % 8) & 1) as usize);
        self.1 += n;
        v
    }
}

/// Reads all headers and side information.
fn check(mp3: &[u8], cbr: Option<u32>) -> usize {
    let (mut at, mut frames, mut held, mut spent) = (0, 0, 0usize, 0usize);
    while at < mp3.len() {
        let mut b = Bits(&mp3[at..], 0);
        assert_eq!(b.take(16), 0xfffb);
        let kbps = KBPS[b.take(4) - 1];
        let rate = [44100, 48000, 32000][b.take(2)];
        let pad = b.take(1);
        b.take(1);
        let mode = b.take(2);
        b.take(6);
        let channels = if mode == 3 { 1 } else { 2 };
        assert!(cbr.is_none_or(|k| k == kbps || frames == 0));
        let size = (144_000 * kbps / rate) as usize + pad;
        let main = size - 4 - if channels == 1 { 17 } else { 32 };
        if frames > 0 {
            let begin = b.take(9);
            assert_eq!(b.take(if channels == 1 { 5 } else { 3 }), 0, "private bits");
            assert_eq!(b.take(4 * channels), 0, "shared scalefactors");
            // the data starts behind that of the frame before
            assert!(begin <= held, "{begin} bytes back, {held} there");
            assert!(held - begin >= spent.div_ceil(8), "overlap");
            let mut bits = Vec::new();
            for _ in 0..2 * channels {
                let part = b.take(12);
                let big = b.take(9);
                assert!(big <= 288);
                b.take(8);
                b.take(4);
                if b.take(1) == 1 {
                    let block = b.take(2);
                    assert!(block != 0);
                    assert_eq!(b.take(1), 0, "mixed block");
                    assert!((0..2).all(|_| ![4, 14].contains(&b.take(5))));
                    b.take(9);
                } else {
                    assert!((0..3).all(|_| ![4, 14].contains(&b.take(5))));
                    b.take(7);
                }
                b.take(3);
                bits.push(part);
            }
            let total: usize = bits.iter().sum();
            assert!(total.div_ceil(8) <= begin + main, "data beyond the frame");
            assert!(size + begin <= 1440 + 511, "decoder's buffer");
            // libmpg123 loses its place otherwise
            let last = bits.iter().rposition(|&n| n > 0).unwrap_or(0);
            let before: usize = bits[..last].iter().sum();
            assert!(last == 0 || (begin + main) * 8 - before >= 32, "a part ends too late");
            spent = total;
            held = begin + main;
        }
        frames += 1;
        at += size;
    }
    assert_eq!(at, mp3.len());
    frames
}

#[test]
fn random_streams_keep_the_rules() {
    let env = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (cases, seed) = (env("CASES", 300), env("SEED", 1));
    let next = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(|| loop {
                let case = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if case >= cases {
                    return;
                }
                let done = std::panic::catch_unwind(|| one(seed * 1_000_000_007 + case));
                assert!(done.is_ok(), "SEED={seed}, case {case}");
            });
        }
    });
}

fn one(seed: u64) {
    let r = &mut Random(seed.wrapping_mul(0x9e3779b97f4a7c15));
    for _ in 0..4 {
        r.next();
    }
    let rate = INPUT_RATES[r.below(INPUT_RATES.len())];
    let channels = 1 + r.below(2);
    let mode = match r.below(4) {
        0 | 1 => Mode::Cbr(KBPS[r.below(14)]),
        2 => Mode::Abr(32 + r.below(289) as u32),
        _ => Mode::Vbr(r.unit() * 9.99),
    };
    let s = Settings { mode, threads: [1, 2, 5][r.below(3)], live: r.below(2) == 0, output_rate: [None, Some(32000), Some(44100), Some(48000)][r.below(4)] };
    let len = [0, 1, 1000, 20_000, 60_000, 200_000][r.below(6)] + r.below(2000);
    let mut pcm = vec![signal(r, len)];
    if channels == 2 {
        pcm.push(match r.below(4) {
            0 => pcm[0].clone(),
            1 => pcm[0].iter().map(|v| -v).collect(),
            2 => vec![0.0; len],
            _ => signal(r, len),
        });
    }
    let mut e = Encoder::new(rate, channels, &s).unwrap();
    let mut out = Vec::new();
    let mut at = 0;
    while at < len {
        let to = (at + 1 + r.below(50_000)).min(len);
        let part: Vec<&[f32]> = pcm.iter().map(|x| &x[at..to]).collect();
        e.push(&part, &mut out).unwrap();
        at = to;
    }
    let end = e.finish(&mut out);
    out[..end.header.len()].copy_from_slice(&end.header);
    let cbr = if let Mode::Cbr(k) = mode { Some(k) } else { None };
    assert_eq!(check(&out, cbr), end.stats.frames + 1);
}
