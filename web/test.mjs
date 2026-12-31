// node test.mjs velvetmp3.wasm IN.wav OUT.mp3 MODE VALUE: encodes a WAV file, to compare with the native encoder.
// Reads 16 and 24 bits and 32-bit floats, one or two channels.
import fs from "node:fs";
import { load } from "./velvetmp3.js";
const [wasm, input, output, mode, value] = process.argv.slice(2);
const fail = (why) => {
  console.error(why);
  process.exit(1);
};
if (value === undefined) fail("usage: node test.mjs velvetmp3.wasm IN.wav OUT.mp3 cbr|abr|vbr VALUE");
const d = fs.readFileSync(input);
const id = (p) => d.toString("latin1", p, p + 4);
if (d.length < 12 || id(0) !== "RIFF" || id(8) !== "WAVE") fail(`${input}: not a WAV file`);
let at = 12, format, data;
while (at + 8 <= d.length) {
  const n = d.readUInt32LE(at + 4), p = at + 8;
  if (id(at) === "fmt " && n >= 16 && p + n <= d.length) {
    let tag = d.readUInt16LE(p);
    // the extensible format keeps the real tag further back
    if (tag === 0xfffe && n >= 26) tag = d.readUInt16LE(p + 24);
    format = { tag, channels: d.readUInt16LE(p + 2), sampleRate: d.readUInt32LE(p + 4), bits: d.readUInt16LE(p + 14) };
  }
  if (id(at) === "data") data = d.subarray(p, p + n);
  at = p + n + (n & 1);
}
if (!format) fail(`${input}: no "fmt " chunk`);
if (!data) fail(`${input}: no "data" chunk`);
const { tag, channels, sampleRate, bits } = format;
const get = {
  "1/16": (i) => data.readInt16LE(i) / 32768,
  "1/24": (i) => data.readIntLE(i, 3) / 8388608,
  "3/32": (i) => data.readFloatLE(i),
}[`${tag}/${bits}`];
if (!get) fail(`${input}: format ${tag} with ${bits} bits is not supported, only 16 and 24 bits and 32-bit floats`);
if (channels !== 1 && channels !== 2) fail(`${input}: ${channels} channels are not supported, only 1 or 2`);
const width = bits / 8, frames = Math.floor(data.length / width / channels);
const pcm = Array.from({ length: channels }, (_, ch) => Float32Array.from({ length: frames }, (_, i) => get((i * channels + ch) * width)));
const { encode } = await load(fs.readFileSync(wasm));
const start = performance.now();
const mp3 = encode(pcm, { sampleRate, mode, kbps: +value, quality: +value });
console.log(`${(frames / sampleRate / (performance.now() - start) * 1000).toFixed(0)}x real time`);
fs.writeFileSync(output, mp3);
