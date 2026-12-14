// Full builds require raw savings without Brotli growth. Lite can allow
// a tiny Brotli increase for a substantial raw saving. Semantic and boundary
// tests still run on the selected artifact before release.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const zlib = require('node:zlib');
function chooseCandidate(before, after, preferRawSize = false) {
  const saved = before.raw - after.raw;
  if (saved <= 0) return false;
  const growth = after.brotli11 - before.brotli11;
  return growth <= 0 || (preferRawSize && saved >= 65536 &&
    growth <= Math.min(1024, Math.floor(before.brotli11 / 1000)));
}
module.exports = {chooseCandidate, codeSplits};

// The caller validated the module. Skip each section by its unsigned
// LEB length, so a 0x0a byte inside an instruction is never a section id.
function codeSplits(bytes) {
  for (let at = 8; at < bytes.length;) {
    const start = at, id = bytes[at++];
    let len = 0, shift = 0;
    do {
      len += (bytes[at] & 127) * 2 ** shift;
      shift += 7;
    } while (bytes[at++] >= 128);
    if (id === 10) {
      const end = at + len;
      // The function count is another unsigned LEB, before any bodies.
      while (bytes[at++] & 128) {}
      if (end === bytes.length) return [];
      // Large modules benefit from starting at the first function body
      // as well. For smaller modules try one postfix bit, which allows
      // 24 direct distances instead of the 15 available with no postfix.
      const choices = bytes.length > (1 << 22)
        ? [[start, 12], [start, 13], [at, 11], [at, 12]]
        : [[start, 12], [start, 13], [start, 14], [start, 24, 1]];
      return choices.filter(([cut]) => cut < end)
        .map(([cut, direct, postfix = 0]) => [cut, end, direct, postfix]);
    }
    at += len;
  }
  return [];
}

if (require.main === module) main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});

async function main() {
  const [originalPath, candidatePath, ...extra] = process.argv.slice(2);
  if (!originalPath || !candidatePath || extra.length > 1 ||
      (extra.length && extra[0] !== '--prefer-raw-size') ||
      path.resolve(originalPath) === path.resolve(candidatePath)) {
    throw new Error('usage: node select-smaller-wasm.cjs ORIGINAL.wasm CANDIDATE.wasm [--prefer-raw-size]');
  }
  const preferRawSize = extra.length === 1;
  const original = fs.readFileSync(originalPath);
  const candidate = fs.readFileSync(candidatePath);
  const modules = [original, candidate].map(bytes => new WebAssembly.Module(bytes));
  for (const surface of ['imports', 'exports']) {
    const describe = module => WebAssembly.Module[surface](module).map(item => JSON.stringify(item)).sort();
    assert.deepEqual(describe(modules[1]), describe(modules[0]), `optimizer changed ${surface}`);
  }
  const c = zlib.constants;
  const options = (block = 0, mode = c.BROTLI_MODE_GENERIC, window = 22, direct = 0, postfix = 0) => ({
    params: { [c.BROTLI_PARAM_QUALITY]: 11, [c.BROTLI_PARAM_LGBLOCK]: block,
      [c.BROTLI_PARAM_MODE]: mode, [c.BROTLI_PARAM_LGWIN]: window,
      [c.BROTLI_PARAM_NDIRECT]: direct, [c.BROTLI_PARAM_NPOSTFIX]: postfix },
  });
  const compress = (bytes, ...params) => zlib.brotliCompressSync(bytes, options(...params));
  const originalBr = compress(original);
  const candidateBr = compress(candidate);
  const before = { raw: original.length, brotli11: originalBr.length };
  const after = { raw: candidate.length, brotli11: candidateBr.length };
  const accepted = chooseCandidate(before, after, preferRawSize);
  if (accepted) fs.writeFileSync(originalPath, candidate);
  if (process.env.ZIPP_WASM_PRECOMPRESS === '1') {
    // Only pay for these trials when producing a download. Brotli's font
    // mode also works well on binary tables embedded in Wasm.
    const selected = accepted ? candidate : original;
    let download = accepted ? candidateBr : originalBr;
    // Try one adjacent window. Only larger modules can use references
    // beyond the default 4 MiB, and a shorter window can help Lite.
    const adjacent = selected.length > (1 << 22) ? 23 : 21;
    function consider(...options) {
      const trial = compress(selected, ...options);
      if (trial.length < download.length) download = trial;
    }
    consider(17, c.BROTLI_MODE_GENERIC);
    consider(16, c.BROTLI_MODE_FONT);
    consider(17, c.BROTLI_MODE_FONT);
    consider(17, c.BROTLI_MODE_FONT, adjacent);
    // Reserve direct codes for short distances between repeated instructions.
    // Test the adjacent window with a larger block for modules over 4 MiB.
    consider(adjacent === 23 ? 18 : 17, c.BROTLI_MODE_GENERIC, adjacent, 12);
    consider(17, c.BROTLI_MODE_GENERIC, 22, 12);
    consider(17, c.BROTLI_MODE_GENERIC, 22, 13);
    if (adjacent === 23) {
      consider(17, c.BROTLI_MODE_GENERIC, adjacent, 8);
      consider(17, c.BROTLI_MODE_GENERIC, adjacent, 10);
      consider(17, c.BROTLI_MODE_GENERIC, adjacent, 22, 1);
    } else {
      consider(16, c.BROTLI_MODE_GENERIC, adjacent, 12);
    }
    // Give code and data their own Brotli blocks. Preserve the
    // compression history and keep the ordinary stream if it was smaller.
    for (const [start, end, direct, postfix] of codeSplits(selected)) {
      const encoder = zlib.createBrotliCompress(options(
        17, c.BROTLI_MODE_GENERIC, Math.max(22, adjacent), direct, postfix));
      const chunks = [];
      encoder.on('data', chunk => chunks.push(chunk));
      const finished = require('node:events').once(encoder, 'end');
      encoder.write(selected.subarray(0, start));
      encoder.flush(c.BROTLI_OPERATION_FLUSH);
      encoder.write(selected.subarray(start, end));
      encoder.flush(c.BROTLI_OPERATION_FLUSH);
      encoder.end(selected.subarray(end));
      await finished;
      const split = Buffer.concat(chunks);
      if (split.length < download.length) download = split;
    }
    assert.ok(zlib.brotliDecompressSync(download).equals(selected));
    fs.writeFileSync(originalPath + '.br', download);
  }
  const optimizer = 'Binaryen 125 DAE, three rounds of precompute + RSE + -O1' +
    ' with code folding before the second and third -O1' +
    (preferRawSize
      ? ', GUFA and a fourth folding round, then dead argument and duplicate function elimination and inlining at size 1 or 14 for single callers'
      : ', merged similar functions, DAE, fourth folding round and inlining at size 1 or 34 for single callers') +
    ', then a fifth folding round with ' + (preferRawSize ? '-O1' : '-Os') +
    ', ordered by reference count then by content within each index width' +
    (preferRawSize ? ' with bodies below 1 KiB first, then signature and 4 KiB size groups, grouping shared sequences in larger bodies' : ' with shared byte sequences grouped') +
    ', followed by block and local cleanup, folding, ' + (preferRawSize ? 'branch cleanup, ' : '') +
    'local merging and reordering and stack IR optimization at shrink level 2' +
    (preferRawSize ? '' : ', with a final branch, block and local cleanup on the emitted module') +
    ', then pruning unreferenced locals, shortening masked comparisons and unsigned power-of-two bounds, pooling numeric constants in private immutable globals' +
    ' and compacting unpooled i64 literals with shifts or rotations and f64 literals with exact conversions' +
    ', including clz for sign checks and i32.ctz for low-bit and sign-bit equality tests' +
    ', and encoding repeated arguments to private trap helpers as relative offsets';
  console.log(JSON.stringify({ optimizer, preferRawSize, accepted, before, candidate: after }));
}
