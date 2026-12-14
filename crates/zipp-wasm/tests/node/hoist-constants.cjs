// Shorten integer comparisons, pool frequent numeric literals and compact
// unpooled i64 and f64 literals. Encode repeated trap arguments as offsets.
// Run after Binaryen to avoid inlining the globals and folding conversions.
'use strict'

const fs = require('node:fs')

function leb(n) {
  const bytes = []
  while (n >= 128) {
    bytes.push(128 | (n & 127))
    n >>>= 7
  }
  return Buffer.from([...bytes, n])
}

function sized(bytes) {
  return Buffer.concat([leb(bytes.length), bytes])
}

// WebAssembly.validate checks the grammar and numeric bounds before parsing.
// Keep every read within its current section or function body as well.
class Reader {
  constructor(bytes, at = 0) {
    this.bytes = bytes
    this.at = at
  }
  byte() {
    if (this.at >= this.bytes.length) throw new Error('truncated WebAssembly field')
    return this.bytes[this.at++]
  }
  u32() {
    let value = 0
    for (let shift = 0; shift <= 28; shift += 7) {
      const b = this.byte()
      value |= (b & 127) << shift
      if (b < 128) return value >>> 0
    }
    throw new Error('unsupported integer width')
  }
  skipLeb() {
    while (this.byte() >= 128) {}
  }
  take(n) {
    if (this.at + n > this.bytes.length) throw new Error('truncated WebAssembly field')
    this.at += n
    return this.bytes.subarray(this.at - n, this.at)
  }
  valueType() {
    const type = this.byte()
    if (!(type >= 0x7c && type <= 0x7f) && type !== 0x70 && type !== 0x6f) {
      throw new Error('unsupported WebAssembly value type')
    }
  }
}

function signed(body, start, stop) {
  let n = body[stop - 1] & 64 ? -1n : 0n
  while (stop > start) n = (n << 7n) | BigInt(body[--stop] & 127)
  return n
}

// Emit a signed i32 immediate for either integer width.
function shortInt(op, x, ...suffix) {
  const ops = [op]
  while (x < -64 || x >= 64) {
    ops.push(128 | (x & 127))
    x >>= 7
  }
  return Buffer.from([...ops, x & 127, ...suffix])
}

function compactLiteral(bytes) {
  if (bytes[0] === 0x44) {
    const x = bytes.readDoubleLE(1)
    // All signed 32-bit integers are exact doubles and use at most five
    // signed LEB bytes. Object.is distinguishes -0 from integer zero.
    if (Object.is(x, x | 0)) return shortInt(0x42, x, 0xb9) // f64.convert_i64_s
    // scan excludes non-finite values. Promotion preserves signed zero,
    // subnormals and every other exactly representable f32.
    if (Math.fround(x) === x) {
      const ops = Buffer.from([0x43, 0, 0, 0, 0, 0xbb]) // f32.const, f64.promote_f32
      ops.writeFloatLE(x, 1)
      return ops
    }
    return
  }
  if (bytes[0] !== 0x42) return
  // A single signed LEB byte followed by a left shift takes five bytes.
  if (bytes.length >= 6 && bytes.length < 11) {
    const n = signed(bytes, 1, bytes.length)
    if (!n) return
    // Prefer shifts by whole nibbles so nearby masks share instruction
    // bytes. Use all trailing zeros when the multiplier would be too large.
    const zeros = (n & -n).toString(2).length - 1
    let shift = zeros & ~3
    let hi = n >> BigInt(shift)
    if (hi < -64n || hi >= 64n) {
      shift = zeros
      hi = n >> BigInt(shift)
    }
    if (hi >= -64n && hi < 64n) {
      return Buffer.from([0x42, Number(hi & 127n), 0x42, shift, 0x86])
    }
    // An all-ones low mask is a zero-filled shift of -1.
    if (n > 0n && (n & (n + 1n)) === 0n) {
      return Buffer.from([0x42, 127, 0x42, 64 - n.toString(2).length, 0x88])
    }
  }
  if (bytes.length < 7) return
  // A mask or tagged value may straddle the sign bit. Try each byte
  // boundary, keeping a rotation only when the entire expression shrinks.
  const n = BigInt.asUintN(64, signed(bytes, 1, bytes.length))
  let best = bytes
  for (let k = 8n; k < 64n; k += 8n) {
    const rotated = BigInt.asIntN(64, (n << k) | (n >> (64n - k)))
    if (rotated !== BigInt.asIntN(32, rotated)) continue
    const ops = shortInt(0x42, Number(rotated), 0x42, Number(k), 0x8a) // i64.rotr
    if (ops.length < best.length) best = ops
  }
  if (best !== bytes) return best
}

// Reduce unsigned bounds to x < 2^k or its complement.
function compactBound(body, at, end) {
  const op = body[at], wide = op === 0x42
  const bits = wide ? 64 : 32
  const cmp = body[end] - (wide ? 11 : 0) // i64.lt_u etc. follow i32 by 11
  if (cmp !== 0x49 && cmp !== 0x4b && cmp !== 0x4d && cmp !== 0x4f) return
  const n = BigInt.asUintN(bits, signed(body, at + 1, end))
  const limit = cmp === 0x4b || cmp === 0x4d ? n + 1n : n
  if (limit <= 1n || (limit & (limit - 1n)) !== 0n) return
  const k = limit.toString(2).length - 1
  if (k >= bits) return // Inclusive upper bound at the maximum unsigned value.
  const below = cmp === 0x49 || cmp === 0x4d

  // x < 2^k iff (x >>> k) == 0. For x >= 2^k, count leading
  // zeros and compare directly, saving the second eqz. Both k and
  // bits - k fit a single signed LEB byte, including for i64.
  const get = Buffer.from(below
    ? [op, k, wide ? 0x88 : 0x76, wide ? 0x50 : 0x45]
    : [wide ? 0x79 : 0x67, op, bits - k, wide ? 0x54 : 0x49])

  if (get.length < end + 1 - at) return { bytes: body.subarray(at, end + 1), get }
}

// When t has k zero low bits, (x & (-1 << k)) == t is equivalent
// to (x >>> k) == (t >>> k). The same holds for inequality.
function narrowComparison(body, at, end) {
  const rhs = new Reader(body, end + 2) // after i64.and, i64.const
  rhs.skipLeb()
  if (body[rhs.at] !== 0x51 && body[rhs.at] !== 0x52) return
  const mask = signed(body, at + 1, end)
  if (mask >= -1n || (mask & -mask) !== -mask) return
  const shift = (-mask).toString(2).length - 1
  const t = BigInt.asUintN(64, signed(body, end + 2, rhs.at))
  if ((t & mask) !== t) return
  const ops = [0x42, shift, 0x88, 0x42] // i64.const k, i64.shr_u, i64.const
  let tag = t >> BigInt(shift)
  while (tag >= 64n) {
    ops.push(128 | Number(tag & 127n))
    tag >>= 7n
  }
  ops.push(Number(tag))
  if (ops.length < rhs.at - at) return { bytes: body.subarray(at, rhs.at), get: Buffer.from(ops) }
}

// Record parameter counts by body so local slots can be renumbered.
// Only functions with a last i32 parameter and no external entry points can
// take a relative argument. The packager accepts only function imports.
// Keep unusual table, global and element initializers entirely unchanged.
function privateCalls(sections, arities) {
  const read = id => new Reader(sections.get(id) || Buffer.from([0]))
  const types = read(1), params = []
  for (let n = types.u32(); n; --n) {
    if (types.byte() !== 0x60) return
    const arity = types.u32()
    const at = types.at
    for (let k = 0; k < arity; k++) types.valueType()
    const results = types.u32()
    for (let k = 0; k < results; k++) types.valueType()
    params.push({ arity, trap: !results && arity > 0 && types.bytes[at + arity - 1] === 0x7f })
  }
  const funcs = read(3), imported = read(2).u32()
  const candidates = new Map()
  for (let i = 0, count = funcs.u32(); i < count; ++i) {
    const { arity, trap } = params[funcs.u32()]
    arities.push(arity)
    const last = arity - 1
    if (trap && last < 128) candidates.set(imported + i, { i, last, calls: [], traps: 0 })
  }
  const exports = read(7)
  for (let n = exports.u32(); n; --n) {
    exports.take(exports.u32())
    const kind = exports.byte(), index = exports.u32()
    if (kind === 0) candidates.delete(index)
  }
  if (sections.has(8)) candidates.delete(read(8).u32())
  const tables = read(4)
  for (let n = tables.u32(); n; --n) {
    if (![0x70, 0x6f].includes(tables.byte())) return
    const flags = tables.u32()
    if (flags > 1) return
    tables.u32()
    if (flags) tables.u32()
  }
  const globals = read(6)
  for (let n = globals.u32(); n; --n) {
    globals.valueType()
    globals.byte()
    const op = globals.byte()
    if (op === 0x41 || op === 0x42) globals.skipLeb()
    else if (op === 0x43 || op === 0x44) globals.take(op === 0x43 ? 4 : 8)
    else return
    if (globals.byte() !== 11) return
  }
  const elems = read(9)
  for (let n = elems.u32(); n; --n) {
    if (elems.u32() !== 0 || elems.byte() !== 0x41) return
    elems.skipLeb()
    if (elems.byte() !== 11) return
    for (let k = elems.u32(); k; --k) candidates.delete(elems.u32())
  }
  return candidates
}

// Keep the shared base for helpers that use it. Otherwise, count the
// offsets that fit a signed one- or two-byte LEB at each possible base.
// A value fits in one byte for bases in [value - 63, value + 64], and
// similarly at 14 bits. Overlapping both intervals saves two bytes.
function trapOrigin(calls, base, rotate) {
  if (calls.some(c => c.value === base)) return rotate(base)
  const events = new Map()
  for (const { value } of calls) {
    if (value === undefined) continue
    const n = rotate(value)
    for (const radius of [64, 8192]) {
      const start = n - radius + 1, end = n + radius + 1
      events.set(start, (events.get(start) || 0) + 1)
      events.set(end, (events.get(end) || 0) - 1)
    }
  }
  let score = 0, best = 0, origin = rotate(base)
  for (const [at, delta] of [...events].sort((a, b) => a[0] - b[0])) {
    score += delta
    if (score > best) {
      best = score
      origin = at | 0
    }
  }
  return origin
}

// A direct call followed by unreachable is a common Rust panic path.
// Encode the final i32 as an offset and restore it in the existing frame.
function compactTrapCalls(candidates, bodies, offsets, lite) {
  if (!candidates) return
  // Require a frequent helper with at least 90% terminal callers.
  const minimum = lite ? 32 : 16
  const cold = [...candidates.values()].filter(c => c.traps >= minimum && c.traps * 10 >= c.calls.length * 9)
  const histogram = new Map()
  for (const { calls } of cold) {
    for (const { value } of calls) {
      if (value !== undefined) histogram.set(value, 1 + (histogram.get(value) || 0))
    }
  }
  if (!histogram.size) return
  const base = [...histogram].sort((a, b) => b[1] - a[1])[0][0]
  for (const { i, last, calls } of cold) {
    // Factor common trailing zeros out of aligned source locations.
    // Rotate instead of shifting so computed arguments keep all 32 bits.
    const bits = calls.reduce((mask, c) => mask | (c.value ?? 0), base)
    const shift = bits ? 31 - Math.clz32(bits & -bits) : 0
    const rotate = x => (x >>> shift) | (x << (32 - shift))
    const origin = trapOrigin(calls, base, rotate)
    const add = shortInt(0x41, origin)
    const encode = Buffer.from([...(shift ? [0x41, shift, 0x78] : []), ...add, 0x6b]) // rotr, sub
    const restore = Buffer.from([0x20, last, ...add, 0x6a,
      ...(shift ? [0x41, shift, 0x77] : []), 0x21, last]) // add, rotl
    let saving = -restore.length
    for (const call of calls) {
      call.get = call.value === undefined ? encode : shortInt(0x41, (rotate(call.value) - origin) | 0)
      saving += call.site.entry.bytes.length - call.get.length
    }
    if (saving <= minimum) continue
    const target = bodies[i]
    target.sites.unshift({ at: target.start, entry: { bytes: Buffer.alloc(0), get: restore } })
    for (const { site, get, value } of calls) {
      // Replaced arguments can no longer benefit from a pooled literal.
      if (site.entry.saving) site.entry.saving -= site.entry.bytes.length - 2
      site.entry = { bytes: site.entry.bytes, get }
      // Only literal deltas can use a global. A computed argument
      // must execute the rotation and subtraction on its stack value.
      if (value !== undefined && get.length > 2) {
        site.entry.offset = pooled(offsets, get, true)
      }
    }
  }
}

function pooled(pool, bytes, canPool, reuse = false) {
  const key = (canPool || reuse ? '' : '!') + bytes.toString('hex')
  let entry = pool.get(key)
  if (!entry) {
    entry = { bytes, saving: 0, compact: compactLiteral(bytes) }
    pool.set(key, entry)
  }
  if (canPool) entry.saving += bytes.length - 2
  return entry
}

// if, br_if, select and typed select consume an i32 condition on top.
function condition(op) {
  return op === 0x04 || op === 0x0d || op === 0x1b || op === 0x1c
}

// Stack optimization can leave gaps in a function's locals. Drop a slot
// only when no local.get, local.set or local.tee refers to it, even in
// unreachable code. Preserve parameter indices and the remaining order.
function compactLocals(body, arity, ids, refs, sites) {
  const r = new Reader(body), groups = []
  let old = arity, next = arity
  for (let n = r.u32(); n; --n) {
    const end = old + r.u32(), type = r.byte()
    const first = next
    for (; old < end; ++old) {
      if (ids.has(old)) ids.set(old, next++)
    }
    if (next > first) groups.push(Buffer.from([...leb(next - first), type]))
  }
  for (const { index, at, end } of refs) {
    const id = ids.get(index)
    if (id !== index) sites.push({ at, entry: { bytes: body.subarray(at, end), get: leb(id) } })
  }
  sites.sort((a, b) => a.at - b.at)
  return Buffer.concat([leb(groups.length), ...groups])
}

// Decode the instruction boundaries for the features in optimize-wasm.sh.
// Never search for opcode bytes inside the immediates of other instructions.
function scan(body, pool, lite, candidates, arity) {
  // Keep masked comparisons available for folding in small Lite bodies.
  const narrowMasks = !lite || body.length >= 128
  const r = new Reader(body)
  const groups = r.u32()
  let count = 0
  for (let n = groups; n; --n) {
    count += r.u32()
    r.valueType()
  }
  // Target removable type groups or local indices with multi-byte LEBs.
  const ids = arity !== undefined && (groups > 1 || arity + count > 128) ? new Map() : null
  const refs = [], sites = [], start = r.at
  while (r.at < body.length) {
    const at = r.at
    const op = r.byte()
    if (op >= 0x41 && op <= 0x44) {
      if (op <= 0x42) r.skipLeb()
      else if (!Number.isFinite(op === 0x43 ? r.take(4).readFloatLE() : r.take(8).readDoubleLE())) continue
      const next = body[r.at]
      // In Lite, test the sign of an i64 via its leading zero count.
      // eqz gives an exact negative test. For a nonnegative branch
      // the raw count suffices, and even clz(0) fits in i32.
      if (lite && op === 0x42 && body[at + 1] === 0 &&
          (next === 0x53 || (next === 0x59 && condition(body[r.at + 1])))) {
        const get = Buffer.from([0x79, next === 0x53 ? 0x50 : 0xa7])
        r.at++
        sites.push({ at, entry: { bytes: body.subarray(at, r.at), get } })
        continue
      }
      // Signed x >= 0 iff i32.clz(x) is nonzero, including clz(0) = 32.
      // Only replace direct conditions. Lite also saves space compressing
      // the inverse test (x < 0) as i32.clz followed by i32.eqz.
      if (op === 0x41 && body[at + 1] === 0 &&
          (next === 0x4e || (lite && next === 0x48)) && condition(body[r.at + 1])) {
        const get = Buffer.from(next === 0x4e ? [0x67] : [0x67, 0x45])
        r.at++
        sites.push({ at, entry: { bytes: body.subarray(at, r.at), get } })
        continue
      }
      // ctz(x) is zero for odd x and ctz(0) is 32. An eqz after
      // ctz gives the exact low bit. Only use ctz alone when an
      // evenness test feeds a condition that just needs zero/nonzero.
      if (op === 0x41 && body[at + 1] === 1 && next === 0x71) {
        const even = body[r.at + 1] === 0x45 && condition(body[r.at + 2])
        // Full benefits from retaining AND for the remaining uses.
        if (even || lite) {
          const get = Buffer.from(even ? [0x68] : [0x68, 0x45])
          r.at += even ? 2 : 1
          sites.push({ at, entry: { bytes: body.subarray(at, r.at), get } })
          continue
        }
      }
      // x != 0 is eqz followed by i32.eqz, saving the literal byte.
      // The first eqz produces an i32 even when x is an i64. Keep the
      // i32 form in Full, where it compressed better than two i32.eqz.
      if (body[at + 1] === 0 &&
          ((op === 0x42 && next === 0x52) || (lite && op === 0x41 && next === 0x47))) {
        const get = Buffer.from([op === 0x41 ? 0x45 : 0x50, 0x45])
        r.at++
        sites.push({ at, entry: { bytes: body.subarray(at, r.at), get } })
        continue
      }
      // Nearby static loads can share one address and use a single unsigned
      // LEB byte for the offset. Wasm adds the offset without wrapping, so
      // check the full effective address before extracting its low bits.
      if (op === 0x41 && r.at - at >= 4 && next >= 0x28 && next <= 0x35) {
        const mem = new Reader(body, r.at + 1)
        const align = mem.u32()
        if (align >= 64) throw new Error('unsupported memory index')
        const addr = Number(BigInt.asUintN(32, signed(body, at + 1, r.at))) + mem.u32()
        if (addr >= 0x200000 && addr <= 0xffffffff) {
          const base = pooled(pool, shortInt(0x41, addr & ~127), true)
          const load = Buffer.from([next, align, addr & 127])
          sites.push({ at, entry: { bytes: body.subarray(at, mem.at), base, load } })
          r.at = mem.at
          continue
        }
      }
      const callArg = candidates && op === 0x41 && next === 0x10
      if (r.at - at <= 2 && !callArg) continue
      // For (x & 255) compared with a byte, sign-extend both operands.
      // In unsigned order, 0..127 stay put and 128..255 become the
      // highest 128 i32 values in the same order. Signed comparisons
      // would reverse the two groups. The same holds at 16 bits.
      if (op === 0x41 && next === 0x71 && body[r.at + 1] === 0x41) {
        const mask = Number(signed(body, at + 1, r.at))
        if (mask === 255 || mask === 65535) {
          const rhs = new Reader(body, r.at + 2)
          rhs.skipLeb()
          const cmp = body[rhs.at]
          const n = Number(signed(body, r.at + 2, rhs.at))
          if (n >= 0 && n <= mask && (cmp === 0x46 || cmp === 0x47 ||
              cmp === 0x49 || cmp === 0x4b || cmp === 0x4d || cmp === 0x4f)) {
            const extend = mask === 255 ? 0xc0 : 0xc1
            const bound = n > (mask >>> 1) ? n | ~mask : n
            const get = Buffer.from([extend, ...shortInt(0x41, bound)])
            sites.push({ at, entry: { bytes: body.subarray(at, rhs.at), get } })
            r.at = rhs.at
            continue
          }
        }
      }
      // Skip constants too short to save space even with one zero test.
      if (op <= 0x42 && r.at - at >= 4) {
        const entry = compactBound(body, at, r.at)
        if (entry) {
          sites.push({ at, entry })
          r.at++
          continue
        }
      }
      if (narrowMasks && op === 0x42 && next === 0x83 && body[r.at + 1] === 0x42) {
        const entry = narrowComparison(body, at, r.at)
        if (entry) {
          // The shift is a three-byte prefix. Pool its comparison
          // operand when a global.get would save bytes.
          if (entry.get.length > 5) entry.tag = pooled(pool, entry.get.subarray(3), true)
          sites.push({ at, entry })
          r.at = at + entry.bytes.length
          continue
        }
      }
      // INT32_MIN alone has exactly 31 trailing zero bits. ctz(0) is 32.
      if (op === 0x41 && (next === 0x46 || next === 0x47) &&
          r.at - at === 6 && signed(body, at + 1, r.at) === -2147483648n) {
        // Reuse a global selected by other sites. The ctz fallback
        // consumes the left operand and only applies to these equalities.
        const entry = pooled(pool, body.subarray(at, r.at), false, true)
        entry.compact = Buffer.from([0x68, 0x41, 31])
        sites.push({ at, entry, canCompact: true })
        continue
      }
      // Repeated i32 offsets in address arithmetic can justify a short
      // global even with a two-byte immediate. Keep short i64 operands in
      // Lite expressions available for folding.
      const canPool = !lite || op === 0x41 || r.at - at >= 4 || (next >= 0x36 && next <= 0x3e) || next === 0x21 ||
          next === 0x22 || next === 0x0b || next === 0x0f
      // Constant shifts and rotations can shorten i64 literals even in
      // small bodies. Keep doubles in those bodies available for folding.
      const canCompact = op === 0x44 ? body.length >= 128 : op === 0x42 && r.at - at >= 6
      if (!canPool && !canCompact && !callArg) continue
      // Reuse an existing global for long i64 comparisons and bitwise operations.
      // These uses do not add globals or affect pool rankings.
      const reuse = op === 0x42 && ((next >= 0x51 && next <= 0x5a) || (next >= 0x83 && next <= 0x85))
      const entry = pooled(pool, body.subarray(at, r.at), canPool, reuse)
      sites.push({ at, entry, canCompact, callArg })
    } else if (op <= 1 || op === 5 || op === 11 || op === 15 || op === 26 ||
               op === 27 || (op >= 0x45 && op <= 0xc4) || op === 0xd1) {
      // No immediates.
    } else if (op >= 2 && op <= 4) {
      // Block types are single-byte value types, empty, or a signed type index.
      if (body[r.at] === 0x63 || body[r.at] === 0x64) throw new Error('unsupported typed reference')
      r.skipLeb()
    } else if (op === 16 || op === 0xd2) {
      const index = r.u32()
      if (op === 0xd2) {
        candidates?.delete(index) // ref.func exposes this function
        continue
      }
      const callee = candidates?.get(index)
      if (!callee) continue
      if (body[r.at] === 0) callee.traps++
      const prev = sites.at(-1)
      if (prev?.callArg && prev.at + prev.entry.bytes.length === at) {
        callee.calls.push({ site: prev, value: Number(signed(body, prev.at + 1, at)) })
      } else {
        // Include computed arguments in the cost of changing the helper's
        // convention. Insert their reversible encoding immediately before call.
        const site = { at, entry: { bytes: Buffer.alloc(0) } }
        sites.push(site)
        callee.calls.push({ site })
      }
    } else if (op >= 0x20 && op <= 0x22) {
      const index = r.u32()
      if (ids && index >= arity) {
        ids.set(index, 0)
        refs.push({ index, at: at + 1, end: r.at })
      }
    } else if (op === 12 || op === 13 || (op >= 0x23 && op <= 0x26) ||
               op === 0x3f || op === 0x40 || op === 0xd0) {
      r.skipLeb()
    } else if (op === 14) {
      for (let n = r.u32() + 1; n; --n) r.u32() // br_table and default
    } else if (op === 17) {
      r.u32()
      r.u32()
    } else if (op === 28) {
      for (let n = r.u32(); n; --n) r.valueType() // typed select
    } else if (op >= 0x28 && op <= 0x3e) {
      if (r.u32() >= 64) throw new Error('unsupported memory index')
      r.u32()
    } else if (op === 0xfc) {
      const sub = r.u32()
      if (sub > 17) throw new Error('unsupported bulk instruction')
      if (sub >= 8) r.u32()
      if (sub === 8 || sub === 10 || sub === 12 || sub === 14) r.u32()
    } else {
      throw new Error('unsupported WebAssembly opcode 0x' + op.toString(16))
    }
  }
  const header = ids && ids.size < count && compactLocals(body, arity, ids, refs, sites)
  return { body, sites, start, header }
}

function rewrite({ body, sites, start: code, header }) {
  const chunks = header ? [header] : []
  let start = header ? code : 0
  for (const { at, entry, canCompact } of sites) {
    const get = entry.base?.get || entry.offset?.get || entry.get || (canCompact && entry.compact)
    if (!get) continue
    chunks.push(body.subarray(start, at))
    if (entry.tag?.get) chunks.push(get.subarray(0, 3), entry.tag.get)
    else chunks.push(get)
    if (entry.load) chunks.push(entry.load)
    start = at + entry.bytes.length
  }
  chunks.push(body.subarray(start))
  return sized(Buffer.concat(chunks))
}

function hoistConstants(input, lite = false) {
  if (!Buffer.isBuffer(input)) throw new TypeError('expected a WebAssembly Buffer')
  // Reserve some one-byte indices for frequent offsets on cold paths.
  // The actual room also depends on the globals present in the input.
  const limit = lite ? 123 : 120
  if (!WebAssembly.validate(input)) throw new Error('invalid WebAssembly input')
  const r = new Reader(input, 8)
  const sections = new Map()
  while (r.at < input.length) {
    const id = r.byte()
    if (!id || id > 12) throw new Error('expected a stripped WebAssembly module')
    const data = r.take(r.u32())
    sections.set(id, data)
    if (id === 2) {
      // Function imports cannot shift the global indices.
      const imports = new Reader(data)
      for (let n = imports.u32(); n; --n) {
        imports.take(imports.u32())
        imports.take(imports.u32())
        if (imports.byte() !== 0) throw new Error('expected only function imports')
        imports.u32()
      }
    } else if (id === 5) {
      const memory = new Reader(data)
      const count = memory.u32()
      if (count > 1 || (count && memory.u32() > 1)) throw new Error('unsupported memory layout')
    }
  }
  if (!sections.has(6) || !sections.has(10)) return input
  const globals = new Reader(sections.get(6))
  const count = globals.u32()
  if (count >= 128) return input
  const code = new Reader(sections.get(10))
  const arities = [], pool = new Map(), candidates = privateCalls(sections, arities)
  const bodies = Array.from({ length: code.u32() }, (_, i) =>
    scan(code.take(code.u32()), pool, lite, candidates, arities[i]))
  if (code.at !== code.bytes.length) throw new Error('unexpected code section length')
  const offsets = new Map()
  compactTrapCalls(candidates, bodies, offsets, lite)
  const best = (entries, n) => [...entries.values()]
    .filter(e => e.saving > e.bytes.length + 3)
    .sort((a, b) => b.saving - a.saving || Buffer.compare(a.bytes, b.bytes))
    .slice(0, n)
  const chosen = best(pool, Math.min(limit, 128 - count))
  // Fill spare one-byte indices with frequent offsets on cold paths.
  chosen.push(...best(offsets, 128 - count - chosen.length))
  if (count + chosen.length === 128) {
    // A two-byte index makes global.get three bytes. Count only actual
    // uses left after trap rewriting, against the encoding each site would
    // otherwise use. Each new definition also pays for type, mutability
    // and end. Both profiles can reuse any profitable numeric type.
    const gains = new Map()
    for (const { sites } of bodies) {
      for (const { entry, canCompact } of sites) {
        const literal = entry.base || entry.offset || entry.tag || entry
        if (literal.get || literal.bytes.length <= 2) continue
        literal.uses = (literal.uses || 0) + 1
        const fallback = (canCompact && literal.compact) || literal.bytes
        const previous = gains.get(literal) ?? -literal.bytes.length - 3
        gains.set(literal, previous + fallback.length - 3)
      }
    }
    const order = (a, b) => Buffer.compare(a.bytes, b.bytes)
    // Each short slot saves one more byte per use over a wide slot.
    // When a wide definition would lose space, compare against leaving
    // the literal inline instead. This includes three-byte i32 constants.
    const benefit = e => e.uses + Math.min(0, gains.get(e))
    const ranked = [...gains.keys()].filter(e => benefit(e) > 0)
      .sort((a, b) => benefit(b) - benefit(a) || order(a, b))
    chosen.length = 0
    chosen.push(...ranked.slice(0, 128 - count))
    for (const entry of chosen) gains.delete(entry)
    const wide = [...gains.keys()].filter(e => gains.get(e) > 0)
      .sort((a, b) => gains.get(b) - gains.get(a) || order(a, b))
      .slice(0, lite ? 384 : 1024)
    // Full groups wide constants by type and high bytes first, placing
    // nearby addresses together even across LEB continuation boundaries.
    if (!lite) for (const e of wide) e.reversed = Buffer.from(e.bytes).reverse()
    chosen.push(...wide.sort(lite ? order : (a, b) =>
      a.bytes[0] - b.bytes[0] || Buffer.compare(a.reversed, b.reversed)))
  }
  const defs = [leb(count + chosen.length), globals.bytes.subarray(globals.at)]
  chosen.forEach((entry, i) => {
    entry.get = Buffer.from([0x23, ...leb(count + i)])
    // i32/i64/f32/f64.const (41..44) correspond to value types 7f..7c.
    defs.push(Buffer.from([0x7f - (entry.bytes[0] - 0x41), 0]), entry.bytes, Buffer.from([11]))
  })
  if (!chosen.length && !bodies.some(b =>
    b.header || b.sites.some(s => s.entry.get || (s.canCompact && s.entry.compact)))) return input
  sections.set(6, Buffer.concat(defs))
  sections.set(10, Buffer.concat([leb(bodies.length), ...bodies.map(rewrite)]))
  const chunks = [input.subarray(0, 8)]
  for (const [id, bytes] of sections) chunks.push(Buffer.from([id]), sized(bytes))
  const output = Buffer.concat(chunks)
  if (!WebAssembly.validate(output)) throw new Error('invalid WebAssembly output')
  return output.length < input.length ? output : input
}

module.exports = { hoistConstants }

if (require.main === module) {
  const [src, dest, flag, ...extra] = process.argv.slice(2)
  const lite = flag === '--prefer-raw-size'
  if (!src || !dest || (flag !== undefined && !lite) || extra.length) {
    throw new Error('usage: node hoist-constants.cjs INPUT.wasm OUTPUT.wasm [--prefer-raw-size]')
  }
  const input = fs.readFileSync(src)
  const output = hoistConstants(input, lite)
  fs.writeFileSync(dest, output, { flag: 'wx' })
  console.log('constant optimization saved ' + (input.length - output.length) + ' bytes')
}
