// node build.mjs velvetmp3.wasm OUT.html: a page that needs no server and no other file
import fs from "node:fs";
const here = new URL(".", import.meta.url);
const [wasm, out] = process.argv.slice(2);
const read = (name) => fs.readFileSync(new URL(name, here), "utf8");
const worker = read("velvetmp3.js").replaceAll(/^export /gm, "") + read("worker.js");
const text = JSON.stringify(worker).replaceAll("</", "<\\/");
fs.writeFileSync(out, read("page.html")
  .replace('/*WORKER*/""', () => text)
  .replace('/*WASM*/""', () => JSON.stringify(fs.readFileSync(wasm).toString("base64"))));
