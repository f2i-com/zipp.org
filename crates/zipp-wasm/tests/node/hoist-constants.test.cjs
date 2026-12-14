'use strict'

const assert = require('node:assert/strict')
const { hoistConstants } = require('./hoist-constants.cjs')

// A small module with one pre-existing mutable global, one private memory
// and a multi-value result exposing both original and pooledWide constants.
function leb(n) {
  return n < 128 ? [n] : [128 | (n & 127), ...leb(n >>> 7)]
}

function section(id, bytes) {
  return [id, ...leb(bytes.length), ...bytes]
}

const i32 = [0x41, 128, 128, 128, 128, 120] // INT32_MIN
const i64 = [0x42, ...Array(9).fill(128), 127] // INT64_MIN
const f32 = [0x43, 0, 0, 0, 128] // -0
const f64 = [0x44, 0, 0, 0, 0, 0, 0, 10, 64] // 3.25
const nan = [0x44, 65, 66, 67, 68, 0, 0, 248, 127]

function fixture(prefix = [], imports = [], globals = 1, wide = i64, double = f64) {
  const literals = [i32, wide, f32, double, nan]
  const ops = [
    1, 1, 0x7f, // one i32 local
    ...prefix,
    ...Array(20).fill(literals.flatMap(x => [...x, 26])).flat(),
    0x41, 7, 0x24, 0, 0x23, 0, // set global 0 and read it back
    ...literals.flat(), 0xbd, // reinterpret the NaN to check its payload
    11,
  ]
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 0, 6, 127, 127, 126, 125, 124, 126]),
    ...imports,
    ...section(3, [1, 0]),
    ...section(4, [1, 0x70, 0, 1]),
    ...section(5, [1, 1, 1, 1]),
    ...section(6, [...leb(globals), ...Array(globals).fill([127, 1, 65, 0, 11]).flat()]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(ops.length), ...ops]),
  ])
}

function run(bytes) {
  return new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f()
}

const prefix = [
  2, 64, 65, 0, 14, 65, ...Array(66).fill(0), 11, // br_table with 65 targets
  65, 0, 40, 2, 66, 26, // i32.load with offset 66
  65, 0, 65, 0, 65, 0, 252, 10, 0, 0, // memory.copy
  65, 0, 4, 64, 65, 0, 17, 0, 0, ...Array(6).fill(26), 11, // untaken call_indirect
  208, 112, 208, 112, 65, 0, 28, 1, 112, 26, // typed select of funcrefs
  ...Array(20).fill([65, 0, ...nan, 0x39, 3, 0]).flat(), // f64.store
]
const input = fixture(prefix)
const expected = [7, -2147483648, -(1n << 63n), -0, 3.25, 0x7ff8000044434241n]
assert.deepEqual(run(input), expected)
const output = hoistConstants(input)
assert.deepEqual(run(output), expected)
assert.deepEqual(hoistConstants(input), output)
// Long i64 and f64 values now share globals even in expressions. They
// should beat compacting every occurrence separately, without touching
// the NaN payload. Repeated finite i32 and f32 literals also qualify.
const rotatedMin = [0x42, 0x80, 0x80, 2, 0x42, 16, 0x8a]
const promoted = [0x43, 0, 0, 80, 64, 0xbb] // 3.25 as an exact f32
const pooledWide = hoistConstants(input, true)
assert(pooledWide.length < fixture(prefix, [], 1, rotatedMin, promoted).length)
for (const [literal, count] of [[i64, 1], [f64, 1], [nan, 41], [i32, 1], [f32, 1]]) {
  const occurrences = pooledWide.toString('hex').split(Buffer.from(literal).toString('hex')).length - 1
  assert.equal(occurrences, count)
}
assert.deepEqual(run(hoistConstants(input, true)), expected)
const assignments = Array(20).fill([
  ...i32, 0x21, 0, // local.set
  65, 0, ...i64, 0x37, 3, 0, // i64.store
]).flat()
const stores = fixture(assignments)
const lite = hoistConstants(stores, true)
assert(lite.length < stores.length)
assert.deepEqual(run(lite), expected)
assert(hoistConstants(stores).length < stores.length)
function countNaNs(bytes) {
  return bytes.toString('hex').split(Buffer.from(nan).toString('hex')).length - 1
}
assert.equal(countNaNs(output), countNaNs(input), 'leave all NaN literals in place')

const almostFull = fixture(assignments, [], 127)
const lastSlot = hoistConstants(almostFull)
assert(lastSlot.length < almostFull.length)
assert.deepEqual(run(lastSlot), expected)
assert.deepEqual(hoistConstants(lastSlot), lastSlot)
const full = fixture(assignments, [], 128)
assert.deepEqual(hoistConstants(full), full)
assert.throws(() => hoistConstants(new Uint8Array(input)), /Buffer/)
assert.throws(() => hoistConstants(input.subarray(0, -1)), /invalid WebAssembly/)
assert.throws(() => hoistConstants(fixture([], section(2, [1, 1, 109, 1, 103, 3, 127, 1]))), /imports/)
assert.throws(() => hoistConstants(Buffer.concat([input, Buffer.from([0, 2, 1, 120])])), /stripped/)
assert.throws(() => hoistConstants(fixture([253, 12, ...Array(16).fill(0), 26])), /opcode/)

function literal(n) {
  const bytes = [0x42]
  n = BigInt.asIntN(64, n)
  for (; n < -64n || n > 63n; n >>= 7n) bytes.push(128 | Number(n & 127n))
  return [...bytes, Number(n & 127n)]
}

// Use different constant pointers to the same 128-byte region, including
// unaligned loads, offsets crossing regions and a 33-bit effective address.
function staticLoads(origin, offset) {
  const body = [0, 0x41, 0]
  for (let i = 0; i < 24; ++i) {
    const address = BigInt.asIntN(32, BigInt(origin + 5 * i))
    body.push(0x41, ...literal(address).slice(1))
    const [op, align, ...cast] = [
      [0x28, 2], [0x29, 0, 0xa7], [0x2d, 0], [0x2f, 1],
    ][i % 4]
    body.push(op, align, ...leb(offset), ...cast, 0x6a)
  }
  body.push(11)
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 0, 1, 127]),
    ...section(3, [1, 0]),
    ...section(5, [1, 0, 33]),
    ...section(6, [0]),
    ...section(7, [2, 1, 102, 0, 0, 1, 109, 2, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}
for (const lite of [false, true]) {
  const source = staticLoads(0x1fff00, 257)
  const packed = hoistConstants(source, lite)
  assert(packed.length < source.length)
  assert(packed.includes(Buffer.from([0x23, 0, 0x28, 2, 1])))
  assert(packed.includes(Buffer.from([0x23, 0, 0x29, 0, 6])))
  const evaluate = bytes => {
    const { f, m } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
    const data = new Uint8Array(m.buffer, 0x200000, 128)
    for (let i = 0; i < data.length; ++i) data[i] = i * 23
    return f()
  }
  assert.equal(evaluate(packed), evaluate(source))
  for (const input of [staticLoads(0x20fffc, 1), staticLoads(0xf0000000, 0x10200001)]) {
    assert.throws(() => evaluate(input), WebAssembly.RuntimeError)
    assert.throws(() => evaluate(hoistConstants(input, lite)), WebAssembly.RuntimeError)
  }
}

function singleLiteral(n, size = 0, globals = 1) {
  const body = [0, ...(Array.isArray(n) ? n : literal(n)), 11]
  if (size) body.splice(1, 0, ...Array(size - body.length).fill(1)) // nop
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 0, 1, 126]),
    ...section(3, [1, 0]),
    ...section(6, [...leb(globals), ...Array(globals).fill([127, 1, 65, 0, 11]).flat()]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}

// Compare the actual boolean value. A high bit alone is nonzero for i64
// but disappears when the input is wrapped to i32.
for (const lite of [false, true]) {
  for (const [cast, op, ne] of [[[0xa7], 0x41, 0x47], [[], 0x42, 0x52]]) {
    const high = [0x42, 1, 0x42, 32, 0x86] // 1n << 32n
    for (const x of [literal(0n), literal(-1n), literal(2n), high]) {
      for (const rhs of [0, 1]) {
        const src = singleLiteral([...x, ...cast, op, rhs, ne, 0xad])
        const packed = hoistConstants(src, lite)
        assert.equal(src.length - packed.length, rhs === 0 && (lite || op === 0x42) ? 1 : 0)
        assert.equal(run(packed), run(src))
      }
    }
  }
}

// A repeated narrowed mask comparison can pool its synthesized tag.
for (const op of [0x51, 0x52]) {
  const expr = [0x42, 127, ...literal(-1n << 48n), 0x83, ...literal(-1n << 48n), op, 0xad, 0x7c]
  const src = singleLiteral([0x42, 0, ...Array(20).fill(expr).flat()])
  for (const lite of [false, true]) {
    const packed = hoistConstants(src, lite)
    assert(packed.includes(Buffer.from([0x42, 48, 0x88, 0x23, 1, op])))
    assert.equal(run(packed), run(src))
  }
}

// Lite pools repeated long operands with or without block results.
const blocks = Array(3).fill([2, 0x7e, ...i64, 11, 26]).flat()
for (const op of [0x51, 0x52, 0x84]) {
  const expr = [0x42, 1, ...i64, op]
  const extend = op === 0x84 ? [] : [0xad] // i64.extend_i32_u
  const src = singleLiteral([...blocks, ...expr, ...extend])
  const packed = hoistConstants(src, true)
  assert(packed.includes(Buffer.from([0x23, 1, op])))
  assert.equal(run(packed), run(src))
  const alone = singleLiteral([...Array(8).fill([...expr, 26]).flat(), ...expr, ...extend])
  const reused = hoistConstants(alone, true)
  assert(reused.includes(Buffer.from([0x23, 1, op])))
  assert.equal(run(reused), run(alone))
}

// The signed LEB payload grows from two to three bytes at these limits.
// A four-byte instruction is worth pooling even inside a Lite expression.
for (const n of [8191n, -8192n, 8192n, -8193n]) {
  const terms = Array(20).fill([...literal(n), 0x7c]).flat()
  const src = singleLiteral([0x42, 0, ...terms])
  const packed = hoistConstants(src, true)
  assert.equal(run(packed), 20n * n)
  assert.equal(src.length - packed.length, n >= -8192n && n < 8192n ? 0 : 33)
}

// Give 121 distinct constants the same saving. The first 120 fit the Full
// pool. Sum the values so that an incorrect global index changes the result.
const sums = [], repetitions = 10
let total = 0n
for (let i = 0n; i < 121n; ++i) {
  const value = 0x12345678n + i
  for (let j = 0; j < repetitions; ++j) {
    sums.push(...literal(value), 0x7c) // i64.add
    total += value
  }
}
const many = singleLiteral([...literal(0n), ...sums])
const pooled = hoistConstants(many)
assert.equal(run(pooled), total)
// Each hoisted literal removes four bytes per use and adds a nine-byte
// global definition. The global section grows from 6 to 1086 bytes,
// adding one byte to its LEB length field.
assert.equal(many.length - pooled.length, 120 * (4 * repetitions - 9) - 1)

// With a single short slot left, the first operand gets index 127. Both
// builds pool the second at 128. The third would only break even and the
// fourth is cheaper as a shift than its definition plus three wide gets.
{
  const add = (n, count) => Array(count).fill([...literal(n), 0x7c]).flat()
  const src = singleLiteral([
    ...literal(0n), ...add(0x12345678n, 10), ...add(0x12345679n, 6),
    ...add(0x1234567an, 3), ...add(1n << 48n, 3),
  ], 300, 127)
  const full = hoistConstants(src)
  const lite = hoistConstants(src, true)
  assert.equal(run(full), run(src))
  assert.equal(run(lite), run(src))
  assert(full.includes(Buffer.from([0x23, 0x80, 1, 0x7c])))
  assert(!full.includes(Buffer.from([0x23, 0x81, 1, 0x7c])))
  assert.equal(lite.length, full.length)
  assert(lite.includes(Buffer.from([0x23, 0x80, 1, 0x7c])))
  assert(!lite.includes(Buffer.from([0x23, 0x81, 1, 0x7c])))

  // The longer literal wins the original savings ranking but the shorter
  // one is used more often. Give its six references the last short index.
  const ranked = singleLiteral([
    ...literal(0n), ...add((1n << 48n) + 3n, 5), ...add(0x12345679n, 6),
  ], 300, 127)
  const reordered = hoistConstants(ranked)
  assert.equal(run(reordered), run(ranked))
  assert(reordered.includes(Buffer.from(Array(6).fill([0x23, 127, 0x7c]).flat())))
  assert(reordered.includes(Buffer.from(Array(5).fill([0x23, 0x80, 1, 0x7c]).flat())))

  // The same long operand without its low bits fits a five-byte shift.
  // Five uses would save ten bytes with a wide index but cost twelve
  // for the definition. Keep the shift and give the other literal slot 127.
  const compact = singleLiteral([
    ...literal(0n), ...add(1n << 48n, 5), ...add(0x12345679n, 6),
  ], 300, 127)
  const shifted = hoistConstants(compact)
  assert.equal(run(shifted), run(compact))
  assert(shifted.includes(Buffer.from(Array(6).fill([0x23, 127, 0x7c]).flat())))
  assert(shifted.includes(Buffer.from(Array(5).fill([0x42, 1, 0x42, 48, 0x86, 0x7c]).flat())))

  // Leave one profitable literal beyond the cap. The last selected
  // global must use index 1151 and the rest remain inline.
  const terms = Array.from({ length: 1026 }, (_, i) => add(0x12345679n + 2n * BigInt(i), 5))
  const large = singleLiteral([...literal(0n), ...terms.flat()], 0, 127)
  const capped = hoistConstants(large)
  assert.equal(run(capped), run(large))
  assert(capped.includes(Buffer.from([0x23, ...leb(1151), 0x7c])))
  assert(!capped.includes(Buffer.from([0x23, ...leb(1152), 0x7c])))
}

// A three-byte i32 offset saves one byte only with a short global index.
// Put its fourteen uses at 127 and six uses of the longer operand at 128.
// Ranking just by the initial saving would put the longer operand first.
{
  const add = (n, count) => Array(count).fill([0x41, ...literal(n).slice(1), 0x6a]).flat()
  const src = singleLiteral([
    0x41, 0, ...add(0x12345678n, 6), ...add(512n, 14), 0xad,
  ], 0, 127)
  for (const lite of [false, true]) {
    const packed = hoistConstants(src, lite)
    assert.equal(run(packed), run(src))
    assert(packed.includes(Buffer.from(Array(14).fill([0x23, 127, 0x6a]).flat())))
    assert(packed.includes(Buffer.from(Array(6).fill([0x23, 128, 1, 0x6a]).flat())))
  }
}

// Lite fills the last short slot and adds at most 384 wide numeric globals,
// even when one more literal would save space.
{
  const terms = Array.from({ length: 386 }, (_, i) => {
    const n = literal(0x12345679n + BigInt(i))
    n[0] = 0x41 // Fits signed i32.
    return Array(5).fill([...n, 0xad, 0x7c]).flat() // Extend to i64 and add.
  })
  const src = singleLiteral([...literal(0n), ...terms.flat()], 0, 127)
  const packed = hoistConstants(src, true)
  assert.equal(run(packed), run(src))
  assert(packed.includes(Buffer.from([0x23, ...leb(511), 0xad, 0x7c])))
  assert(!packed.includes(Buffer.from([0x23, ...leb(512), 0xad, 0x7c])))
  assert.deepEqual(hoistConstants(packed, true), packed)
}

// Reinterpret the result as i64 so negative zero and all NaN bits matter.
for (const n of [0, -0, -1, 1, 63, 64, -64, -65, 127, -128, 0.5, -1.75, 1 / 3,
                 2 ** -149, 2 ** -150, Number.MIN_VALUE, Number.MAX_VALUE,
                 -2147483649, -2147483648, 2147483647, 2147483648, NaN, Infinity, -Infinity]) {
  const bits = Buffer.alloc(8)
  bits.writeDoubleLE(n)
  const op = [0x44, ...bits, 0xbd]
  const small = singleLiteral(op, 127)
  assert.deepEqual(hoistConstants(small), small)
  assert.deepEqual(hoistConstants(small, true), small)
  const input = singleLiteral(op, 128)
  const result = hoistConstants(input)
  const eligible = (Number.isInteger(n) && n >= -2147483648 && n <= 2147483647) ||
    (Number.isFinite(n) && Object.is(Math.fround(n), n))
  assert.equal(result.length < input.length, eligible)
  assert.equal(run(result), bits.readBigInt64LE())
  assert.deepEqual(hoistConstants(input, true), result)
}

// One literal, no pool. Include nonzero low bits and both signs of the
// rotated immediate, including values requiring a fourth immediate byte.
for (const n of [0x7ffd000000000001n, 0x7ff900000000000fn, 0x8000fffffffffff0n,
                 0x8000ffffffffffffn, 0x7ffd000000000010n, 0x8000ffffffffffefn]) {
  const src = singleLiteral(n)
  const dst = hoistConstants(src)
  assert(dst.length < src.length)
  assert.equal(run(dst), BigInt.asIntN(64, n))
  const small = singleLiteral(n, 127)
  assert.deepEqual(hoistConstants(small, true), hoistConstants(small))
  assert.equal(run(hoistConstants(src, true)), BigInt.asIntN(64, n))
  const large = singleLiteral(n, 128)
  assert.deepEqual(hoistConstants(large, true), hoistConstants(large))
}
// Byte rotations must preserve the entire sign-extended value.
for (let k = 8n; k < 64n; k += 8n) {
  for (const n of [-2147483648n, -8193n, 8192n, 2147483647n]) {
    const bits = BigInt.asUintN(64, n)
    const value = BigInt.asIntN(64, (bits >> k) | (bits << (64n - k)))
    const src = singleLiteral(value)
    const dst = hoistConstants(src)
    if (literal(n).length + 3 < literal(value).length) assert(dst.length < src.length)
    assert.equal(run(dst), value)
  }
}
const dense = singleLiteral(0x123456789abcdef0n)
assert.deepEqual(hoistConstants(dense), dense)

// A left shift can factor out trailing zeros in the multiplier.
// Low masks can use an unsigned right shift of -1.
for (const k of [30n, 32n, 48n, 55n]) {
  for (const n of [-65n, -64n, -1n, 1n, 63n, 64n, 65n]) {
    const value = n << k
    const src = singleLiteral(value)
    const dst = hoistConstants(src)
    assert.equal(dst.length < src.length, n !== -65n || k >= 48n)
    assert.equal(run(dst), value)
    const odd = singleLiteral(value + 1n)
    const packed = hoistConstants(odd)
    assert.equal(packed.length < odd.length, k >= 48n)
    assert.equal(run(packed), value + 1n)
    assert.deepEqual(hoistConstants(src, true), dst)
    const large = singleLiteral(value, 128)
    const lite = hoistConstants(large, true)
    assert.deepEqual(lite, hoistConstants(large))
    assert.equal(run(lite), value)
  }
  const mask = (1n << k) - 1n
  const src = singleLiteral(mask)
  const dst = hoistConstants(src)
  assert(dst.length < src.length)
  assert.deepEqual(hoistConstants(src, true), dst)
  assert.equal(run(dst), mask)
}

// Lite uses the same immutable sign bit as its block results, even
// when the equality is encountered before the first pool nomination.
for (const op of [0x46, 0x47]) {
  const blocks = Array(4).fill([2, 0x7f, ...i32, 11, 26]).flat()
  const src = singleLiteral([0x41, 1, ...i32, op, 0xad, ...blocks])
  const dst = hoistConstants(src, true)
  assert(dst.includes(Buffer.from([0x23, 1, op])))
  assert.equal(run(dst), run(src))
}

// Long i32 literals before a second constant can share a global.
const long = [0x41, ...literal(0x1010000n).slice(1)]
const pair = [...long, 0x41, 3, 0x6a, 0xad, 0x7c] // add, widen, accumulate
const pairs = singleLiteral([0x42, 0, ...Array(20).fill(pair).flat()])
const shortPairs = hoistConstants(pairs, true)
assert(shortPairs.includes(Buffer.from([0x23, 1, 0x41, 3, 0x6a])))
assert.equal(run(shortPairs), run(pairs))

function integerComparison(ops, inputType = 127) {
  const body = [0, 0x20, 0, ...ops, 11]
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 1, inputType, 1, 127]), // integer -> i32
    ...section(3, [1, 0]),
    ...section(6, [1, 127, 1, 65, 0, 11]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}

const evaluateI32 = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f
// The condition is the top operand for branches and both forms of select.
// br_if also carries the original input to the function result.
{
  const nonnegative = [0x41, 0, 0x4e]
  const even = [0x41, 1, 0x71, 0x45]
  const choose = [0x04, 0x7f, 0x41, 11, 0x05, 0x41, 17, 0x0b]
  // Unlike i32.clz, i64.clz produces i64. A direct condition needs
  // i32.wrap_i64, while the exact negative test must use i64.eqz.
  for (const [ops, saving] of [
    [[0x42, 0, 0x53], 1], // negative, returned as data
    [[0x42, 0, 0x53, ...choose], 1],
    [[0x42, 0, 0x59, ...choose], 1],
    [[0x1a, 0x41, 11, 0x41, 17, 0x20, 0, 0x42, 0, 0x59, 0x1b], 1], // select
    [[0x42, 0, 0x59, 0x41, 17, 0x41, 1, 0x1b], 0], // selected data
    [[0x42, 0, 0x52], 1], // nonzero, returned as data
    [[0x42, 0, 0x59], 0], // nonnegative, exact data
    [[0x42, 0x80, 0, 0x53, ...choose], 0], // padded zero
    [[0x42, 1, 0x53, ...choose], 0], // nonzero bound
    [[0x42, 0, 0x5a, ...choose], 0], // unsigned
  ]) {
    const src = integerComparison(ops, 126)
    const before = evaluateI32(src)
    for (const lite of [false, true]) {
      const dst = hoistConstants(src, lite)
      assert.equal(src.length - dst.length, saving)
      const after = evaluateI32(dst)
      for (const x of [0n, 1n, -1n, 1n << 40n, -(1n << 63n), (1n << 63n) - 1n]) {
        assert.equal(after(x), before(x))
      }
    }
  }
  for (const [ops, saving, liteSaving = saving] of [
    [[...nonnegative, ...choose], 2],
    [[0x20, 0, ...nonnegative, 0x0d, 0, 0x1a, 0x41, 17], 2],
    [[0x41, 17, 0x20, 0, ...nonnegative, 0x1b], 2],
    [[0x41, 17, 0x20, 0, ...nonnegative, 0x1c, 1, 0x7f], 2],
    [nonnegative, 0], // exact boolean value
    [[0x41, 0, 0x48, ...choose], 0, 1], // signed negative
    [[0x41, 0, 0x48], 0], // comparison as data
    [[0x41, 0, 0x49, ...choose], 0], // unsigned less than
    [[0x41, 0x80, 0, 0x48, ...choose], 0], // padded zero
    [[...nonnegative, 0x41, 17, 0x41, 1, 0x1b], 0], // selected data
    [[0x41, 0, 0x4f, ...choose], 0], // unsigned
    [[0x41, 1, 0x4e, ...choose], 0], // nonzero bound
    [[0x41, 0x80, 0, 0x4e, ...choose], 0], // padded zero
    [[0x41, 0x80, 1, 0x4e, ...choose], 0], // bound 128
    [[0xac, 0x42, 0, 0x59, ...choose], 1], // i64.ge_s
    [[...even, ...choose], 3],
    [[0x20, 0, ...even, 0x0d, 0, 0x1a, 0x41, 17], 3],
    [[0x41, 17, 0x20, 0, ...even, 0x1b], 3],
    [[0x41, 17, 0x20, 0, ...even, 0x1c, 1, 0x7f], 3],
    [[0x41, 1, 0x71, ...choose], 1], // odd
    [even, 1], // exact boolean value
    [[0x41, 1, 0x71], 1], // low bit as a number
    [[0x41, 0x81, 0, 0x71, 0x45, ...choose], 0], // padded one
    [[0x41, 0x81, 1, 0x71, 0x45, ...choose], 0], // mask 129
    [[0xad, 0x42, 1, 0x83, 0x50, ...choose], 0], // i64
  ]) {
    const src = integerComparison(ops)
    const before = evaluateI32(src)
    for (const lite of [false, true]) {
      const dst = hoistConstants(src, lite)
      assert.equal(src.length - dst.length, lite ? liteSaving : saving)
      const after = evaluateI32(dst)
      for (const x of [0, 1, 2, 3, 4, 8, 129, -1, -2, -4, 1 << 30, 1 << 31, 0x7fffffff]) {
        assert.equal(after(x), before(x))
      }
    }
  }
}

// Test every low byte with nonzero upper bits. Include signed comparisons
// and out-of-range bounds, where extending the low byte would be wrong.
for (let op = 0x46; op <= 0x4f; ++op) {
  for (const mask of [255, 65535]) {
    const half = mask >>> 1
    for (const n of [-1, 0, 63, 64, half, half + 1, mask - 64, mask - 63, mask, mask + 1]) {
      const imm = n => [0x41, ...literal(BigInt(n)).slice(1)]
      const src = integerComparison([...imm(mask), 0x71, ...imm(n), op])
      const before = evaluateI32(src)
      const compact = n >= 0 && n <= mask && (op <= 0x47 || op % 2 === 1)
      for (const lite of [false, true]) {
        const packed = hoistConstants(src, lite)
        // The RHS may independently shrink via compactBound.
        const extend = mask === 255 ? 0xc0 : 0xc1
        assert.equal(packed.includes(Buffer.from([0x20, 0, extend])), compact)
        const after = evaluateI32(packed)
        for (let x = 0; x <= mask; ++x) assert.equal(after(x | ~mask), before(x | ~mask))
      }
    }
  }
}

// Only the sign bit alone has 31 trailing zero bits. In particular zero
// has 32, and other powers of two have fewer.
for (const op of [0x46, 0x47, 0x48]) {
  const src = integerComparison([...i32, op])
  const dst = hoistConstants(src, true)
  assert.equal(dst.length < src.length, op !== 0x48)
  assert.deepEqual(hoistConstants(src), dst)
  const before = evaluateI32(src), after = evaluateI32(dst)
  for (const x of [0, 1, -1, 1 << 30, 1 << 31, -2147483647, 2147483647]) {
    assert.equal(after(x), before(x))
  }
}

// No repeated constants here. The comparison must shrink on its own.
function comparison(mask, target, op, size = 0) {
  const body = [0, 0x20, 0, ...literal(mask), 0x83, ...literal(target), op, 11]
  if (size) body.splice(1, 0, ...Array(size - body.length).fill(1)) // nop
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 1, 126, 1, 127]), // (i64) -> i32
    ...section(3, [1, 0]),
    ...section(6, [1, 127, 1, 65, 0, 11]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}

for (const [k, tag] of [[47n, 65527n], [48n, 32765n], [57n, 127n], [63n, 1n]]) {
  const mask = -1n << k
  const t = tag << k
  for (const op of [0x51, 0x52]) {
    const src = comparison(mask, t, op)
    const dst = hoistConstants(src)
    assert(dst.length < src.length)
    const small = comparison(mask, t, op, 127)
    const large = comparison(mask, t, op, 128)
    // Small Lite functions retain the AND. With all tag bits set the mask and tag
    // have identical encodings, so both can use the same pooled value.
    const smallDst = hoistConstants(small, true)
    assert(smallDst.includes(Buffer.from([0x83, BigInt.asIntN(64, t) === mask ? 0x23 : 0x42])))
    const largeDst = hoistConstants(large, true)
    assert(largeDst.length < large.length)
    assert(largeDst.includes(Buffer.from([0x88, 0x42]))) // i64.shr_u, i64.const
    const evaluate = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f
    const before = evaluate(src)
    const variants = [dst, smallDst, largeDst].map(evaluate)
    for (const x of [0n, -1n, t, t + 1n, t | ~mask, t ^ (1n << k), t ^ (1n << 63n)]) {
      for (const after of variants) assert.equal(after(x), before(x))
    }
  }
}
for (const src of [
  comparison(-3n << 48n, 0n, 0x51), // noncontiguous mask
  comparison(-1n << 48n, 1n, 0x52), // target outside mask
  comparison(-1n << 48n, 0n, 0x53), // signed ordering
]) {
  // The mask itself may shrink, but the comparison must retain its AND.
  const dst = hoistConstants(src)
  const signed = src.at(-2) === 0x53
  assert(dst.includes(Buffer.from(signed ? [0x83, 0x79, 0x50] : [0x83, 0x42])))
  const evaluate = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f
  const before = evaluate(src), after = evaluate(dst)
  for (const x of [0n, 1n, -1n, -1n << 48n, 1n << 48n]) assert.equal(after(x), before(x))
}
// At a power of two, unsigned less-than and its three variants can
// use the high bits of the input. Compare the original and packed code.
function boundFixture(bits, k, cmp) {
  const limit = 1n << BigInt(k)
  const rhs = cmp === 0x4b || cmp === 0x4d ? limit - 1n : limit
  const wide = bits === 64
  const body = [0, 0x20, 0, wide ? 0x42 : 0x41,
    ...literal(BigInt.asIntN(bits, rhs)).slice(1), cmp + (wide ? 11 : 0), 11]
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 1, wide ? 126 : 127, 1, 127]),
    ...section(3, [1, 0]), ...section(6, [0]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}
for (const bits of [32, 64]) {
  for (const k of [0, 1, 12, 13, 14, 23, bits - 2, bits - 1, bits]) {
    for (const cmp of [0x49, 0x4b, 0x4d, 0x4f]) {
      const src = boundFixture(bits, k, cmp)
      const evaluate = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f
      const before = evaluate(src)
      for (const lite of [false, true]) {
        const dst = hoistConstants(src, lite)
        // A three-byte immediate leaves room for just one byte of savings.
        if (k >= 14 && k < bits) assert(dst.length < src.length)
        const after = evaluate(dst)
        const t = 1n << BigInt(k)
        for (const v of [0n, 1n, t - 1n, t, t + 1n, -1n, -2n, -t]) {
          const x = bits === 64 ? v : Number(v)
          assert.equal(after(x), before(x))
        }
      }
    }
  }
}

// The helper records both arguments before each trap. Keep one computed
// argument on a returning path and one unchanged import with the same type.
function trapFixture(exposure, aligned, globals = 1) {
  // A padded -1 and a padded function index exercise both LEB readers.
  const arg = n => n === -1 ? [0x41, 255, 255, 255, 255, 127] : [0x41, ...literal(BigInt(n)).slice(1)]
  const values = Array.from({ length: 56 }, (_, i) => 0x1000000 + i * 4)
  if (exposure === 'constant') {
    values.fill(values[0], 0, 20)
    values.fill(0x1020000, 20, 36) // repeated nonzero offset
  }
  if (aligned) values.push(0x10000fc, 0x7ffffffc, -2147483648, -4)
  else values.push(0x10000ff, 0x7fffffff, -2147483648, -1)
  // A rewritten comparison immediately before call is still a computed argument.
  const final = exposure === 'bound' ? [0x20, 0, ...arg(1 << 24), 0x49]
    : exposure === 'constant' ? arg(values[0]) : [0x20, 0]
  const body = [
    0,
    ...values.flatMap((value, i) => [
      0x20, 0, ...arg(i), 0x46, 4, 64, // if (parameter == i)
      ...arg(7), ...arg(value), 16, 0x81, 0, 0, 11,
    ]),
    ...arg(7), ...final, 16, 1,
    11,
  ]
  const helper = [1, 1, 127, 0x20, 0, 0x20, 1, 0x73, 0x24, 0, 11]
  const exported = exposure === 'export'
  const bytes = Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [2, 96, 2, 127, 127, 0, 96, 1, 127, 0]),
    ...section(2, [1, 1, 109, 1, 103, 0, 0]),
    ...section(3, [2, 0, 1]),
    ...section(4, [1, 0x70, 0, 1]),
    ...section(6, [...leb(globals + (exposure === 'global' ? 1 : 0)),
      ...Array(globals).fill([127, 1, 65, 0, 11]).flat(),
      ...(exposure === 'global' ? [0x70, 0, 0xd2, 1, 11] : [])]),
    ...section(7, [exported ? 3 : 2, 1, 102, 0, 2, 1, 103, 3, 0, ...(exported ? [1, 104, 0, 1] : [])]),
    ...(exposure === 'table' ? section(9, [1, 0, 65, 0, 11, 1, 1]) : []),
    ...(exposure === 'passive' ? section(9, [1, 1, 0, 1, 1]) : []),
    ...section(10, [2, ...leb(helper.length), ...helper, ...leb(body.length), ...body]),
  ])
  return { bytes, values }
}
for (const aligned of [false, true]) for (const lite of [false, true]) {
  for (const exposure of ['constant', 'private', 'bound', 'export', 'table', 'passive', 'global']) {
    const { bytes, values } = trapFixture(exposure, aligned)
    const output = hoistConstants(bytes, lite)
    const privateCall = ['bound', 'constant', 'private'].includes(exposure)
    if (privateCall) assert(output.length < bytes.length)
    else assert.deepEqual(output, bytes)
    if (exposure === 'constant') {
      // Pool the repeated offset at index 1, keeping the padded call index.
      assert(output.includes(Buffer.from([0x23, 1, 16, 0x81, 0])))
      // Rewritten calls no longer need a global containing the original argument.
      assert(!output.includes(Buffer.from([0x7f, 0, 0x41, ...literal(BigInt(values[0])).slice(1), 11])))
    }
    const rotated = aligned && privateCall
    assert.equal(output.includes(Buffer.from([0x41, 2, 0x77, 0x21, 1])), rotated)
    const { f, g, h } = new WebAssembly.Instance(new WebAssembly.Module(output), { m: { g() {} } }).exports
    for (const [i, value] of values.entries()) {
      assert.throws(() => f(i), WebAssembly.RuntimeError)
      assert.equal(g.value, value ^ 7)
    }
    for (const v of [-2147483648, -1, 65, 101, 2147483647]) {
      f(v)
      const expected = exposure === 'bound' ? Number((v >>> 0) < (1 << 24)) : exposure === 'constant' ? values[0] : v
      assert.equal(g.value, expected ^ 7)
      if (h) {
        h(v, 42)
        assert.equal(g.value, v ^ 42)
      }
    }
  }
}
// A second private helper uses a different cluster of source locations.
// Its first and last dense offsets span exactly the signed byte range.
// The final computed call must also recover its original argument.
{
  const arg = n => [0x41, ...literal(BigInt(n)).slice(1)]
  const values = [
    ...Array(40).fill(0x1000001),
    ...Array.from({ length: 38 }, (_, i) => 0x2000001 + i),
    0x2000080, 0x2002040,
  ]
  const helper = [0, 0x20, 0, 0x24, 0, 11]
  const body = [
    0,
    ...values.flatMap((v, i) => [
      0x20, 0, ...arg(i), 0x46, 4, 64, ...arg(v), 16, i < 40 ? 0 : 1, 0, 11,
    ]),
    0x20, 0, 16, 1, 11,
  ]
  const input = Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 1, 127, 0]),
    ...section(3, [3, 0, 0, 0]),
    ...section(6, [1, 127, 1, 65, 0, 11]),
    ...section(7, [2, 1, 102, 0, 2, 1, 103, 3, 0]),
    ...section(10, [3, helper.length, ...helper, helper.length, ...helper, ...leb(body.length), ...body]),
  ])
  for (const lite of [false, true]) {
    const packed = hoistConstants(input, lite)
    assert(input.length - packed.length >= 200)
    const { f, g } = new WebAssembly.Instance(new WebAssembly.Module(packed)).exports
    for (const [i, value] of values.entries()) {
      assert.throws(() => f(i), WebAssembly.RuntimeError)
      assert.equal(g.value, value)
    }
    for (const value of [-2147483648, -1, 2147483647]) {
      f(value)
      assert.equal(g.value, value)
    }
  }
}

// Cold offsets use only spare one-byte indices, including the final one.
for (const lite of [false, true]) {
  const last = trapFixture('constant', true, 127).bytes
  assert(hoistConstants(last, lite).includes(Buffer.from([0x23, 127, 16, 0x81, 0])))
  const full = trapFixture('constant', true, 128).bytes
  assert.deepEqual(hoistConstants(full, lite), full)
}
// A parameter, gaps across type groups, a padded local index and a
// reference after return. Even unreachable code must still type-check.
function localFixture(body) {
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 96, 1, 127, 1, 127]),
    ...section(3, [1, 0]),
    ...section(6, [0]),
    ...section(7, [1, 1, 102, 0, 0]),
    ...section(10, [1, ...leb(body.length), ...body]),
  ])
}
const sparseLocals = localFixture([
  3, ...leb(128), 0x7f, 1, 0x7c, 2, 0x7e,
  0x20, 0, 0x21, 0x80, 0x81, 0, 0x20, ...leb(128), 0xac,
  0x22, ...leb(130), 0x20, ...leb(130), 0x7c, 0xa7, 15,
  0x20, ...leb(131), 26, 11,
])
const denseLocals = localFixture([
  2, 1, 0x7f, 2, 0x7e,
  0x20, 0, 0x21, 1, 0x20, 1, 0xac,
  0x22, 2, 0x20, 2, 0x7c, 0xa7, 15,
  0x20, 3, 26, 11,
])
for (const lite of [false, true]) {
  const compact = hoistConstants(sparseLocals, lite)
  assert.deepEqual(compact, denseLocals)
  const instantiate = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f
  const before = instantiate(sparseLocals), after = instantiate(compact)
  for (const x of [0, 1, -1, 0x7fffffff]) assert.equal(after(x), before(x))
}
console.log('constant optimization tests passed')
