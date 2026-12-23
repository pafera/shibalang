// Runs a wasm32-wasip1 command module: node wasi_run.mjs <module.wasm> [args...]
import { WASI } from 'node:wasi';
import { readFileSync } from 'node:fs';

const [wasm, ...rest] = process.argv.slice(2);
// wasi-libc exits 71 when argv is empty, so argv[0] is the module.
const wasi = new WASI({
  version: 'preview1',
  args: [wasm, ...rest],
  // The runtime chdirs to PWD: wasi-libc's cwd starts at '/'.
  env: { ...process.env, PWD: process.cwd() },
  preopens: { '.': process.cwd(), '/': '/' },
  returnOnExit: true,
});
let code;
try {
  const { instance } = await WebAssembly.instantiate(readFileSync(wasm), wasi.getImportObject());
  code = wasi.start(instance);
} catch (e) {
  if (!(e instanceof WebAssembly.RuntimeError)) throw e;
  process.stderr.write(`wasm trap: ${e.message}\n`);
  code = 134;
}
process.exit(code);
