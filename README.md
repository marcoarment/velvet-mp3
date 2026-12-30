# fmp3

An MP3 encoder in Rust, written from the standard and in the public domain.

- Better sound than LAME at the same sample rate, at every bitrate, by several objective measures ([results](#quality)). One person
  has listened blind so far, which found and fixed a bug.
- CBR, ABR and VBR; 32, 44.1 and 48 kHz; mono and stereo. The input may have any usual sample rate.
- Gapless playback, exact seeking, ID3 tags with cover and chapters.
- Uses all processor cores. The output is the same on every platform and for any number of threads.
- Safe Rust without dependencies; `unsafe` only at the C boundary.
- For Rust, C, Swift, browsers, and the command line.

Not made for: MPEG-2 and 2.5 (output below 32 kHz), 32-bit processors, being a drop-in replacement for the interface of LAME.

## Command line

```
cargo build --release          # makes target/release/fmp3
fmp3 in.wav                    # in.mp3 with VBR quality 2, about 175 kbps for music in stereo
fmp3 -V 0 in.wav out.mp3       # best VBR quality, about 230 kbps
fmp3 -b 128 in.wav out.mp3     # constant bitrate
fmp3 -b 64 -m --title "Episode 1" --cover art.jpg --chapters chapters.txt talk.wav
fmp3 -a 160 in.flac out.mp3     # average bitrate; reads WAV, AIFF and FLAC
fmp3 -V 4 -o mp3s *.flac       # many files at once
ffmpeg -i in.m4a -f wav - | fmp3 - out.mp3
```

`fmp3 --help` lists the options.

## Rust

```rust
let settings = fmp3::Settings { mode: fmp3::Mode::Cbr(128), ..Default::default() };
let mut encoder = fmp3::Encoder::new(44100, 2, &settings)?;
let mut mp3 = Vec::new();
encoder.push_interleaved(&samples, &mut mp3)?;       // f32 with a full scale of 1; as often as needed
let end = encoder.finish(&mut mp3);
mp3[..end.header.len()].copy_from_slice(&end.header); // length, seek points, what to cut for gapless playback
```

## C

[`capi/include/fmp3.h`](capi/include/fmp3.h) has an example at the top. `cargo build --release` in `capi` makes a static and a
dynamic library. Every push replaces the output, a refused one with nothing; after `fmp3_finish` the last output and the header
stay readable until `fmp3_free`.

## Swift

Run `swift/build.sh`, then add this folder as a package.

```swift
var tag = MP3Tag()
tag.title = "Episode 1"
tag.chapters = [.init(start: 0, title: "Intro"), .init(start: 62.5, title: "News")]
try MP3FileWriter.convert(wavURL, to: mp3URL, mode: .constant(kbps: 96), tag: tag)
```

`convert` reads what the system can read, with one or two channels and a sample rate that the encoder takes (the usual ones from
8 to 192 kHz). It writes beside the destination and moves the file there at the end, so a failure leaves nothing behind and an
older file whole. `MP3Encoder` takes samples or `AVAudioPCMBuffer`s of `Float32` or `Int16` and returns `Data`.

## Browser

`cargo build --release --target wasm32-unknown-unknown` in `capi`, then
`node web/build.mjs capi/target/wasm32-unknown-unknown/release/fmp3.wasm web/fmp3.html`, makes one file that encodes, compares and
runs blind tests without a server.
[`web/fmp3.js`](web/fmp3.js) is the module behind it: `encode` for a whole file, or an `Encoder` that takes one `Float32Array` per
channel piece by piece and must end with `finish()` or `free()`. `node web/check.mjs FMP3.wasm` tests it.

## Choices it makes for you

- CBR and ABR keep a sample rate of 32, 44.1 or 48 kHz at every bitrate, and treble up to 14 kHz at 32 kbps in stereo, 18.5 at 64 and
  20 at 96. Below about 80 kbps, `-r 32000` trades treble for fewer artifacts. VBR of low quality does that by itself.
- Input beyond full scale is clipped.
- The encoder name in the file is `LAME/fmp3`. No code of LAME is involved; FFmpeg and browsers cut the padding for gapless
  playback only if the name starts like that.

## Quality

Measured on 78 to 80 clips per bitrate that were never used for tuning: music of many kinds, known problem clips, test
recordings of single instruments, speech; stereo and mono. LAME is version 4.1 beta with
`-q 2`.

The score is a blend of 15 measures fitted to the listening tests of ODAQ, in points on a scale from 0 to 100. Twice the bitrate
is worth about 40 points at 48 kbps, 32 at 128 and 25 at 256. The table shows points above LAME and the share of clips
on which fmp3 is ahead.

| kbps | points | clips | | kbps | points | clips |
|---:|---:|---:|---|---:|---:|---:|
| 32 | +11.0 | 70 of 78 | | 112 | +11.6 | 78 of 78 |
| 40 | +18.0 | 75 of 77 | | 128 | +14.1 | 77 of 77 |
| 48 | +23.5 | 79 of 80 | | 160 | +15.6 | 80 of 80 |
| 56 | +22.5 | 78 of 78 | | 192 | +13.1 | 78 of 78 |
| 64 | +21.2 | 78 of 78 | | 224 | +12.2 | 78 of 78 |
| 80 | +18.0 | 78 of 78 | | 256 | +11.3 | 78 of 78 |
| 96 | +15.1 | 77 of 77 | | 320 | +12.2 | 77 of 77 |

LAME had to keep the sample rate of the input here. When it may go down to 24 kHz, where fmp3 cannot follow, the lead
is gone at 32 kbps (38 of 78 clips) and 8.0 points at 40 kbps.

VBR at the sizes of LAME's: `-V 0` +8.0 (90 of 91 clips), `-V 2` +9.5 (89 of 91), `-V 4` +11.7 (90 of 91), `-V 9` +32.8 (91 of 91).
Against Helix Ultra's VBR, at the same average size from 96 to 200 kbps: +3.8 points, ahead on 414 of 474.

A second model that had no part in the tuning (the 2f-model) agrees, on a scale from 0 to 100:

| kbps | LAME | fmp3 |
|---:|---:|---:|
| 48 | 35.0 | 43.0 |
| 64 | 44.9 | 55.2 |
| 96 | 66.6 | 75.6 |
| 128 | 80.5 | 88.9 |
| 192 | 99.4 | 99.6 |

Encoding a file five times in a row at 128 kbps, by the same model on 27 tuning clips: LAME falls from 80 to 31 points, fmp3 from 91 to 90,
as it finds its own values again. With a cut between the generations, which prevents that, LAME falls to 40 and fmp3 to 67.

These are predictions, not ears, and they can miss short moments: a voice made of rapid pulses had the highest score and
sounded worst, until a listener said so. From 192 kbps up nearly everything is hard to tell from the original anyway. The clips on which
LAME or Helix wins are mostly fast, dense attacks (castanets, hi-hats).

## Speed

On an Apple M6, times faster than real time for one stereo file at 44.1 kHz:

| | 1 thread | 12 threads |
|---|---:|---:|
| `-b 128` | 52 | 238 |
| `-b 320` | 42 | 213 |
| `-V 2` | 68 | 393 |

LAME `-q 2`, which has one thread, reaches 148. So for one file on a whole computer fmp3 is faster, and per core it is
three times slower.

## License

fmp3 is dedicated to the public domain under [CC0 1.0](LICENSE-CC0). If you prefer a license, you may use it
under [0BSD](LICENSE-0BSD) instead. Do whatever you want with it. No credit is needed, and there is no warranty.

[`tools/minimp3.h`](https://github.com/lieff/minimp3) is also CC0. It is only used to generate tables and to check output.
