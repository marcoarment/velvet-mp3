//! Pin each search and acceleration path separately. The signal is made of integers, so that it is the same as well.
//! After a change that is meant to alter the output, run with `--nocapture` and copy the new sums.

use velvet::{encode, Mode, Settings};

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
        (44100, 2, Mode::Cbr(128), 0xe2ecce5ab3595950),
        (44100, 2, Mode::Cbr(48), 0xdba9204a0d4553f2),
        (48000, 1, Mode::Cbr(64), 0x59f12870cef7850e),
        (96000, 2, Mode::Cbr(320), 0x5fccc2e26e6f4df1),
        (32000, 2, Mode::Abr(100), 0x872541467d25ed06),
        (44100, 2, Mode::Vbr(0.0), 0xe59bf3a6d80d3fdd),
        (48000, 1, Mode::Vbr(5.0), 0xebddc8fe8b774eda),
    ];
    #[cfg(not(all(feature = "apple", target_vendor = "apple")))]
    let cases = [
        (44100, 2, Mode::Cbr(128), 0x15eaca79d7c04f74),
        (44100, 2, Mode::Cbr(48), 0x0a8f8ce2d7511aea),
        (48000, 1, Mode::Cbr(64), 0x30cf99de40b4e691),
        (96000, 2, Mode::Cbr(320), 0xccbb36fe34b61577),
        (32000, 2, Mode::Abr(100), 0xf1c6410d7683c18c),
        (44100, 2, Mode::Vbr(0.0), 0xc2b0bd69d482363a),
        (48000, 1, Mode::Vbr(5.0), 0xe1156a68fd82db32),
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
