//! Pin each search and acceleration path separately. The signal is made of integers, so that it is the same as well.
//! After a change that is meant to alter the output, run with `--nocapture` and copy the new sums.

use fmp3::{encode, Mode, Settings};

fn signal(samples: usize, channels: usize) -> Vec<Vec<f32>> {
    let mut seed = 1u32;
    // tones from a recursion with rounded integers: y = c * y1 - y2
    let mut tones = [(2_145_386_496i64, 0i64, 40_000_000i64), (2_131_000_000, 0, 90_000_000), (1_900_000_000, 0, 200_000_000)];
    let mut out = vec![Vec::with_capacity(samples); channels];
    for i in 0..samples {
        let mut sum = 0;
        for (c, y2, y1) in &mut tones {
            let y = ((*c * *y1) >> 30) - *y2;
            (*y2, *y1) = (*y1, y.clamp(-(1 << 40), 1 << 40));
            sum += y >> 15;
        }
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = (seed >> 16) as i64 - 32768;
        let burst = noise * (9000 - i as i64 % 9000).pow(2) / (9000 * 9000);
        for (ch, out) in out.iter_mut().enumerate() {
            let quiet = (i / 30_000 % 3 == 2) as i64 * 6;
            out.push((((sum * (3 + ch as i64) / 4 + burst) >> quiet) as f32 / 65536.0).clamp(-1.0, 1.0));
        }
    }
    out
}

#[test]
fn output_is_the_same_everywhere() {
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    let cases = [
        (44100, 2, Mode::Cbr(128), 0x98880f41d8a8290c),
        (44100, 2, Mode::Cbr(48), 0x001d8a81715915ca),
        (48000, 1, Mode::Cbr(64), 0x6041dae5f886d1c3),
        (96000, 2, Mode::Cbr(320), 0x48cc27d4afee2f71),
        (32000, 2, Mode::Abr(100), 0xd9399f8f8d1ec632),
        (44100, 2, Mode::Vbr(0.0), 0xad98dd61dcf0867d),
        (48000, 1, Mode::Vbr(5.0), 0x33c8c5655fb810e6),
    ];
    #[cfg(not(all(feature = "apple", target_vendor = "apple")))]
    let cases = [
        (44100, 2, Mode::Cbr(128), 0x7cdaa64a210a00d4),
        (44100, 2, Mode::Cbr(48), 0xc332924d67627a2e),
        (48000, 1, Mode::Cbr(64), 0x2c75fd8c4d22d25c),
        (96000, 2, Mode::Cbr(320), 0x3422d3395a8200cf),
        (32000, 2, Mode::Abr(100), 0xb4ce002be5df4244),
        (44100, 2, Mode::Vbr(0.0), 0xc57c95779d6b4862),
        (48000, 1, Mode::Vbr(5.0), 0x1b8158be1c0a8856),
    ];
    let mut wrong = 0;
    for (rate, channels, mode, sum) in cases {
        let s = Settings { mode, ..Default::default() };
        let mp3 = encode(&signal(150_000, channels), rate, &s).unwrap().0;
        // FNV-1a
        let is = mp3.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        println!("{rate} {channels} {mode:?} {is:#018x}");
        wrong += (is != sum) as u32;
    }
    assert_eq!(wrong, 0);
}
