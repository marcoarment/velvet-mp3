// node build.mjs velvetmp3.wasm OUT.html: a page that needs no server and no other file
import fs from "node:fs";
const here = new URL(".", import.meta.url);
const [wasm, out] = process.argv.slice(2);
const read = (name) => fs.readFileSync(new URL(name, here), "utf8");
const worker = read("velvetmp3.js").replaceAll(/^export /gm, "") + read("worker.js");
const literal = (s) => JSON.stringify(s).replaceAll("</", "<\\/");
const inputWorker = read("input/worker.js").replace('/*DECODER*/""', () =>
  literal(fs.readFileSync(new URL("input/decoder.wasm", here), "base64")));
const notices = read("input/NOTICES").replaceAll("&", "&amp;").replaceAll("<", "&lt;");
fs.writeFileSync(out, read("page.html")
  .replace("<!--INPUT_NOTICES-->", () => notices)
  .replace('/*INPUT_WORKER*/""', () => literal(inputWorker))
  .replace('/*WORKER*/""', () => literal(worker))
  .replace('/*WASM*/""', () => literal(fs.readFileSync(wasm).toString("base64"))));
