// node tests/node/php-record-ids.mjs <wasm-bindgen --target web output directory>
// Each request gets a fresh PHP runtime, as in the SoftN sandbox.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {execFileSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const folder = resolve(process.argv[2] || 'run-php');
if (process.argv[3] === '--request') {
  const {initSync, PhpApp} = await import(pathToFileURL(resolve(folder, 'zipp_wasm.js')));
  initSync({module:readFileSync(resolve(folder, 'zipp_wasm_bg.wasm'))});
  const app = new PhpApp();
  try {
    app.mountFiles({'index.php':'<?php echo "rec_" . bin2hex(random_bytes(8));'});
    const response = app.handleRequest('index.php', JSON.stringify({
      server:{REQUEST_METHOD:'POST', REQUEST_URI:'/records'}, query:'', cookies:{}, body:'',
    }));
    const meta = JSON.parse(response.metaJson);
    assert.equal(meta.status, 200);
    const record = response.bodyBase64 ? Buffer.from(response.bodyBase64,'base64').toString() : meta.body;
    assert.match(record, /^rec_[0-9a-f]{16}$/);
    process.stdout.write(record);
  } finally {
    app.free();
  }
} else {
  const ids = Array.from({length:4}, () => execFileSync(process.execPath, [
    fileURLToPath(import.meta.url), folder, '--request'
  ], {encoding:'utf8'}));
  assert.equal(new Set(ids).size, ids.length, 'Duplicate application record on a subsequent request');
  console.log('PASS: distinct PHP record IDs across four independent WebAssembly requests');
}
