// Name every defined function of a finished WebAssembly module by its place
// in a content order, so that `wasm-opt --reorder-functions-by-name` lays the
// code section out in that order (optimize-wasm.sh, which then drops the
// names again).
//
// Binaryen has already assigned short indices to frequently referenced
// functions. Sort only within a given LEB128 width to keep those calls
// compact. Group by body prefix for the small one-byte group and by
// signature then body for larger groups. Lite first separates small
// bodies and groups by signature and 4 KiB size bands. Both builds then
// group bodies with common byte sequences, skipping Lite's small bodies.
//
// The input must have no name section (wasm-opt writes none without -g), and
// the output path must be distinct and absent. The order is a pure function
// of the module's bytes, so the same input always gives the same output.

'use strict'
const fs = require('fs')
const path = require('path')

const [inputArg, outputArg, flag, ...extra] = process.argv.slice(2)
const lite = flag === '--prefer-raw-size'
if (!inputArg || !outputArg || (flag !== undefined && !lite) || extra.length) {
  throw new Error('usage: node order-functions.cjs INPUT.wasm OUTPUT.wasm [--prefer-raw-size]')
}
const inputPath = path.resolve(inputArg)
const outputPath = path.resolve(outputArg)
if (inputPath === outputPath) throw new Error('input and output paths must differ')
if (fs.existsSync(outputPath)) throw new Error(`refusing to overwrite existing output: ${outputPath}`)

const input = fs.readFileSync(inputPath)
new WebAssembly.Module(input)
if (input.length < 8 || input.subarray(0, 8).toString('hex') !== '0061736d01000000') {
  throw new Error('not a WebAssembly 1.0 module')
}

function readU32Leb(bytes, start, limit) {
  let value = 0
  let shift = 0
  let offset = start
  for (let count = 0; count < 5; count++) {
    if (offset >= limit) throw new Error('truncated unsigned LEB128')
    const byte = bytes[offset++]
    value |= (byte & 0x7f) << shift
    if ((byte & 0x80) === 0) return { value: value >>> 0, offset }
    shift += 7
  }
  throw new Error('invalid u32 LEB128')
}

function u32Leb(value) {
  const out = []
  do {
    let byte = value & 0x7f
    value >>>= 7
    if (value !== 0) byte |= 0x80
    out.push(byte)
  } while (value !== 0)
  return Buffer.from(out)
}

function nameBytes(text) {
  const bytes = Buffer.from(text, 'utf8')
  return Buffer.concat([u32Leb(bytes.length), bytes])
}

// Skip a limits structure (table or memory) and return the offset after it.
function skipLimits(bytes, offset, limit) {
  const flags = readU32Leb(bytes, offset, limit)
  let at = readU32Leb(bytes, flags.offset, limit).offset
  if (flags.value & 1) at = readU32Leb(bytes, at, limit).offset
  return at
}

let importedFunctions = 0
let types = null
let bodies = null
let offset = 8
while (offset < input.length) {
  const id = input[offset++]
  const size = readU32Leb(input, offset, input.length)
  const start = size.offset
  const end = start + size.value
  if (end > input.length) throw new Error('section extends beyond module')
  if (id === 0) {
    const nameLength = readU32Leb(input, start, end)
    const name = input.subarray(nameLength.offset, nameLength.offset + nameLength.value).toString('utf8')
    if (name === 'name') throw new Error('the input already has a name section')
  } else if (id === 2) {
    const count = readU32Leb(input, start, end)
    let at = count.offset
    for (let i = 0; i < count.value; i++) {
      for (let field = 0; field < 2; field++) {
        const length = readU32Leb(input, at, end)
        at = length.offset + length.value
      }
      const kind = input[at++]
      if (kind === 0) {
        importedFunctions++
        at = readU32Leb(input, at, end).offset
      } else if (kind === 1) {
        at = skipLimits(input, at + 1, end)
      } else if (kind === 2) {
        at = skipLimits(input, at, end)
      } else if (kind === 3) {
        at += 2
      } else if (kind === 4) {
        at = readU32Leb(input, at + 1, end).offset
      } else {
        throw new Error(`unknown import kind ${kind}`)
      }
    }
    if (at !== end) throw new Error('import section parse did not end at its boundary')
  } else if (id === 3) {
    const count = readU32Leb(input, start, end)
    types = []
    let at = count.offset
    for (let i = 0; i < count.value; i++) {
      const type = readU32Leb(input, at, end)
      types.push(type.value)
      at = type.offset
    }
    if (at !== end) throw new Error('function section parse did not end at its boundary')
  } else if (id === 10) {
    const count = readU32Leb(input, start, end)
    bodies = []
    let at = count.offset
    for (let i = 0; i < count.value; i++) {
      const length = readU32Leb(input, at, end)
      bodies.push(input.subarray(length.offset, length.offset + length.value))
      at = length.offset + length.value
    }
    if (at !== end) throw new Error('code section parse did not end at its boundary')
  }
  offset = end
}
if (offset !== input.length) throw new Error('section parser did not consume the module')
if (!types || !bodies || types.length !== bodies.length) {
  throw new Error('function and code sections disagree')
}

// Imported functions also occupy slots in the one-byte range (0..127).
const indices = bodies.map((_, i) => u32Leb(importedFunctions + i))
const order = bodies.map((_, i) => i)
const minGroupBytes = lite ? 1024 : 12
order.sort((a, b) => (indices[a].length - indices[b].length) ||
  (lite ? Number(bodies[a].length >= minGroupBytes) - Number(bodies[b].length >= minGroupBytes) : 0) ||
  (lite || indices[a].length > 1 ? types[a] - types[b] : 0) ||
  (lite ? (bodies[a].length >>> 12) - (bodies[b].length >>> 12) : 0) ||
  Buffer.compare(bodies[a], bodies[b]) || (a - b))
// Keep repeated sequences close enough for gzip's 32 KiB window.
// Index all 12-byte windows in eligible bodies, ignoring boilerplate.
// A collision can only change placement within the same index width.
{
  // Common sequences tend to group unrelated functions. Limit the
  // number of candidates a single window contributes to the search.
  const maxGroup = lite ? 32 : 24
  // Use one-based links so that zero denotes an empty bucket. Each
  // (hash, function) pair appears once, in that function's contiguous run.
  const limit = bodies.reduce((n, body) => body.length < minGroupBytes ? n : n + body.length - 11, 1)
  // Even if every window is distinct, one slot stays empty.
  const capacity = 2 ** Math.ceil(Math.log2(limit))
  const keys = new Uint32Array(capacity)
  const heads = new Uint32Array(capacity)
  const counts = new Uint8Array(capacity)
  const slots = new Uint32Array(limit)
  const owner = new Uint32Array(limit)
  const prev = new Uint32Array(limit)
  const start = new Uint32Array(bodies.length + 1)
  let used = 1
  bodies.forEach((body, i) => {
    start[i] = used
    if (body.length < minGroupBytes) return
    for (let at = 0; at + 12 <= body.length; at++) {
      const hash = (Math.imul(body.readUInt32LE(at), 0x6c8e9cf5) ^
        Math.imul(body.readUInt32LE(at + 4), 0x9e3779b1) ^
        Math.imul(body.readUInt32LE(at + 8), 0x85ebca77)) >>> 0
      let slot = hash & (capacity - 1)
      while (heads[slot] && keys[slot] !== hash) slot = (slot + 1) & (capacity - 1)
      const head = heads[slot]
      if (counts[slot] > maxGroup || (head && owner[head] === i)) continue
      if (++counts[slot] > maxGroup) continue
      keys[slot] = hash
      prev[used] = head
      owner[used] = i
      slots[used] = slot
      heads[slot] = used++
    }
  })
  start[bodies.length] = used

  // Prefer the original order on ties and when no two hashes match.
  const seeds = order.slice()
  const priority = new Uint32Array(order.length)
  seeds.forEach((fn, i) => { priority[fn] = i })
  const emitted = new Uint8Array(order.length)
  // Only clear counters for matches in this round.
  const seen = new Uint32Array(order.length)
  const shared = new Uint32Array(order.length)
  let placed = 0
  for (let i of seeds) {
    while (i >= 0 && !emitted[i]) {
      emitted[i] = 1
      order[placed++] = i
      let next = -1
      let best = 1
      for (let k = start[i]; k < start[i + 1]; k++) {
        const slot = slots[k]
        if (counts[slot] === 1 || counts[slot] > maxGroup) continue
        for (let item = heads[slot]; item; item = prev[item]) {
          const j = owner[item]
          if (emitted[j] || indices[j].length !== indices[i].length) continue
          if (seen[j] !== placed) {
            seen[j] = placed
            shared[j] = 0
          }
          const count = ++shared[j]
          if (count > best || (count === best && next >= 0 && priority[j] < priority[next])) {
            best = count
            next = j
          }
        }
      }
      i = next
    }
  }
  if (placed !== order.length) throw new Error('incomplete function order')
}

const rank = new Array(bodies.length)
order.forEach((fn, place) => { rank[fn] = place })

const width = String(bodies.length).length
const entries = [u32Leb(bodies.length)]
for (let fn = 0; fn < bodies.length; fn++) {
  entries.push(indices[fn], nameBytes(String(rank[fn]).padStart(width, '0')))
}
const functionNames = Buffer.concat(entries)
const payload = Buffer.concat([nameBytes('name'), Buffer.from([1]), u32Leb(functionNames.length), functionNames])
const output = Buffer.concat([input, Buffer.from([0]), u32Leb(payload.length), payload])
new WebAssembly.Module(output)
fs.writeFileSync(outputPath, output, { flag: 'wx' })
console.log(`ordered ${bodies.length} functions by index width and content`)
