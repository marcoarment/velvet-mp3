// A fresh worker per fallback decode releases the module's linear memory with the file.
// Only planar PCM crosses back to the page. The decoder has no file or network imports.
onmessage = async ({ data: input }) => {
  try {
    const binary = Uint8Array.from(atob(/*DECODER*/""), (c) => c.charCodeAt(0));
    const blocks = [];
    let rate, channels, length = 0;
    const { instance } = await WebAssembly.instantiate(binary, { env: {
      emit(ptr, frames, count, hz) {
        if (length && (rate !== hz || channels !== count)) throw new Error("The audio format changed.");
        rate = hz;
        channels = count;
        // The next packet may reuse the buffer or grow the WASM memory.
        blocks.push(new Float32Array(instance.exports.memory.buffer, ptr, frames * channels).slice());
        length += frames;
      }
    } });
    const lib = instance.exports;
    const ptr = lib.input(input.byteLength);
    new Uint8Array(lib.memory.buffer, ptr, input.byteLength).set(new Uint8Array(input));
    if (!lib.decode() || !length) throw new Error("No supported audio track.");
    const pcm = Array.from({ length: channels }, () => new Float32Array(length));
    let at = 0;
    for (const block of blocks) {
      const frames = block.length / channels;
      pcm.forEach((plane, c) => plane.set(block.subarray(c * frames, (c + 1) * frames), at));
      at += frames;
    }
    postMessage({ rate, pcm }, pcm.map((plane) => plane.buffer));
  } catch (error) {
    postMessage({ error: error.message });
  }
};
