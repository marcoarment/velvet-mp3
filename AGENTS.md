# For whoever works on this code

- **Clean room.** Never open, port or quote the source of LAME, of anything derived from it, or of the Helix encoder. Running those
  programs to compare is fine. The Huffman codes, the scalefactor bands and the prototype of the filterbank are derived from the
  CC0 decoder minimp3 (`tools/gen_tables.py`, `tools/window.c`). Everything else comes from the standard, published papers and our
  own measurements, and all of it must stay free to give away.
- **Work on speed must not change the output.** `tests/same.rs` holds checksums of whole files; they must pass untouched. New
  checksums belong only to deliberate changes of the sound.
- The output is the same on every platform and for any number of threads. So: the functions in `src/math.rs` instead of those of the
  standard library, no fused multiply-add, no reordering of float sums, no `-ffast-math` likes.
- No dependencies. `unsafe` is denied outside `capi`.
- Changes of the sound need measurements on clips that were not used for tuning, and ears; see "What the experiments say" and
  "Quality gates" in [DESIGN.md](DESIGN.md). The score alone has been badly wrong once.
- Decoders have bugs that the stream avoids on purpose (`safe_parts`, no mixed blocks, no scfsi, the name in the header). Leave
  those alone.

Before a commit: `cargo test --release`, `cargo clippy --release --all-targets -- -D warnings`. After changes in `capi`, also
`swift/build.sh` and `VELVET_LOCAL=1 swift test`. The Rust version must stay at 1.82 or below.

Where the time goes (one thread): mostly the quantizer in `src/quant.rs` (`curve`, `search`) and `src/huffman.rs`, about 15% analysis.
With many threads the serial `allocate` in `src/encoder.rs` limits.

To measure a change of the speed, run `tools/compare.py`: it compares the last commit with the working tree on several Macs, by
processor cycles, so it works while they do other things. Two copies of the same build came out within 0.3% of each other for each
mode; take smaller differences for noise. It also checks that the output is the same. Its Macs are M4s and it uses one thread, so
check large changes on other processors and with more threads as well. Give it only clips that may be copied to those machines.
