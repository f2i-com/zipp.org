'use strict';
const assert = require('node:assert/strict');
const {chooseCandidate, codeSplits} = require('./select-smaller-wasm.cjs');
const before = {raw:2931051, brotli11:753271};
const wideTag = {raw:2827053, brotli11:753477};
assert.equal(chooseCandidate(before, wideTag), false, 'full builds retain the strict download rule');
assert.equal(chooseCandidate(before, wideTag, true), true, 'Lite saves 104 KB raw for 206 compressed bytes');
assert.equal(chooseCandidate(before, {raw:before.raw-1000, brotli11:before.brotli11+1}, true), false, 'small raw savings do not justify a tradeoff');
assert.equal(chooseCandidate(before, {raw:wideTag.raw, brotli11:before.brotli11+754}, true), false, 'relative download cap applies');
assert.equal(chooseCandidate({raw:5000000,brotli11:2000000}, {raw:4900000,brotli11:2001025}, true), false, 'absolute download cap also applies');
for (const preferRawSize of [false, true]) {
  assert.equal(chooseCandidate(before, {raw:before.raw+1,brotli11:before.brotli11-1000}, preferRawSize), false, 'raw size must shrink');
  assert.equal(chooseCandidate(before, {raw:before.raw-1,brotli11:before.brotli11}, preferRawSize), true, 'no download penalty needs no allowance');
}
// A rejected candidate must never supply the compressed download.
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const {execFileSync} = require('node:child_process');
const dir = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'zipp-br-'));
try {
  const empty = Buffer.from('0061736d01000000', 'hex');
  const padded = Buffer.concat([empty, Buffer.from([0, 65, 0]), Buffer.alloc(64)]);
  // An empty code section followed by an empty data section exercises
  // the extra Brotli boundaries. A custom section before them contains the
  // code id in its payload and has a multibyte length.
  const split = Buffer.concat([empty, Buffer.from([0, 128, 1, 0]), Buffer.alloc(127, 10),
    Buffer.from([10, 1, 0, 11, 1, 0])]);
  const input = path.join(dir, 'in.wasm');
  const candidate = path.join(dir, 'candidate.wasm');
  // A custom section with an empty name and a 4 MiB payload exercises
  // the window above the default as well as the smaller Lite window.
  const wide = Buffer.concat([empty, Buffer.from([0, 0x81, 0x80, 0x80, 2, 0]), Buffer.alloc(1 << 22)]);
  // 128 empty functions put a two-byte function count at the start of
  // the code payload. Include trailing data to exercise both split points.
  const many = Buffer.concat([wide, Buffer.from([1, 4, 1, 0x60, 0, 0, 3, 130, 1, 128, 1]),
    Buffer.alloc(128), Buffer.from([10, 130, 3, 128, 1]),
    ...Array(128).fill(Buffer.from([2, 0, 11])), Buffer.from([11, 1, 0])]);
  assert.deepEqual(codeSplits(empty), []);
  assert.deepEqual(codeSplits(split.subarray(0, -3)), []); // no trailing data
  const start = split.length - 6, end = split.length - 3;
  assert.deepEqual(codeSplits(split), [
    [start, end, 12, 0], [start, end, 13, 0], [start, end, 14, 0], [start, end, 24, 1],
  ]);
  const section = wide.length + 6 + 5 + 128, data = many.length - 3;
  assert.equal(many[section], 10);
  assert.deepEqual(codeSplits(many), [
    [section, data, 12, 0], [section, data, 13, 0],
    [section + 5, data, 11, 0], [section + 5, data, 12, 0],
  ]);
  for (const [original, trialBytes, accepted, window] of [
    [many, many, false, 23],
    [wide, split, true, 21], [split, split, false, 21], [padded, empty, true, 21], [empty, padded, false, 21], [wide, wide, false, 23],
  ]) {
    const expected = accepted ? trialBytes : original;
    fs.writeFileSync(input, original);
    fs.writeFileSync(candidate, trialBytes);
    const output = execFileSync(process.execPath, [require.resolve('./select-smaller-wasm.cjs'), input, candidate],
      {env: {...process.env, ZIPP_WASM_PRECOMPRESS: '1'}});
    assert.equal(JSON.parse(output).accepted, accepted);
    assert.deepEqual(fs.readFileSync(input), expected);
    const br = fs.readFileSync(input + '.br');
    assert.deepEqual(zlib.brotliDecompressSync(br), expected);
    assert.ok(br.length <= zlib.brotliCompressSync(expected).length);
    const c = zlib.constants;
    for (const [block, mode, win = 22, direct = 0, postfix = 0] of [
      [17, c.BROTLI_MODE_GENERIC], [16, c.BROTLI_MODE_FONT],
      [17, c.BROTLI_MODE_FONT], [17, c.BROTLI_MODE_FONT, window],
      [17, c.BROTLI_MODE_GENERIC, Math.max(22, window), window === 23 ? 8 : 12],
      ...(window === 23 ? [[17, c.BROTLI_MODE_GENERIC, window, 22, 1]] : []),
    ]) {
      const trial = zlib.brotliCompressSync(expected, {params: {
        [c.BROTLI_PARAM_QUALITY]: 11, [c.BROTLI_PARAM_LGBLOCK]: block, [c.BROTLI_PARAM_MODE]: mode,
        [c.BROTLI_PARAM_LGWIN]: win, [c.BROTLI_PARAM_NDIRECT]: direct, [c.BROTLI_PARAM_NPOSTFIX]: postfix,
      }});
      assert.ok(br.length <= trial.length);
    }
    fs.unlinkSync(input + '.br');
  }
} finally {
  fs.rmSync(dir, {recursive: true, force: true});
}
console.log('WASM size policy and compressed downloads passed');
