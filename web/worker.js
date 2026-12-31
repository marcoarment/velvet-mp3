// Encodes in the background. The page puts velvetmp3.js in front of this.
let codec;
onmessage = async ({ data: { id, wasm, pcm, settings } }) => {
  try {
    codec ??= await load(wasm);
    const start = performance.now();
    // encode() frees its encoder also when it fails
    const mp3 = codec.encode(pcm, settings, (done) => postMessage({ id, done }));
    postMessage({ id, mp3, seconds: (performance.now() - start) / 1000 }, [mp3.buffer]);
  } catch (e) {
    // after a trap the memory of the instance is in an unknown state: the next job gets a new one
    const trap = e instanceof WebAssembly.RuntimeError;
    if (trap) codec = undefined;
    postMessage({ id, error: trap ? `The encoder failed (${e.message}). Out of memory, perhaps.` : String(e.message ?? e) });
  }
};
