/**
 * What a language model spends its time in, as WebGPU kernels of its own.
 *
 * A decode step is one row through a stack of large matrices, and the general
 * kernels are built for the opposite shape: a 16x16 tile computes one useful
 * row in sixteen, a row's norm or softmax runs in a single invocation, and a
 * cache written "by arithmetic" (the protocol has no dynamic scatter) rewrites
 * and copies the whole cache to change one row of it. These are the same
 * operations laid out for that shape:
 *
 * - `rowMatmul`: a few rows times a weight stored [N, K], as float32 or as the
 *   checkpoint's Q4_K or Q6_K blocks, decoded 64 values at a time;
 * - `rms`: RMSNorm (x / sqrt(mean(x^2) + eps) * weight) in one dispatch;
 * - `attention`: scores, scale, mask, softmax and the weighted sum of one
 *   attention in one dispatch, over only the columns the mask leaves open;
 * - `cache`: a carried cache's written rows, in place;
 * - `softmaxWide`: a long row's softmax spread over a workgroup;
 * - `take`: rows of a table still in its blocks (`take_rows`);
 * - `chooseToken`: the next token, chosen where the logits are (`next_token`).
 *
 * The graph is unchanged: `llmGroups` recognises these where a plan spells
 * them out in the protocol's own operations, and only where nothing else reads
 * the values in between.
 *
 * Their sums are not the one-at-a-time sums of the general kernels: a row is
 * summed in a fixed partition (which invocation adds which values never
 * depends on the device or on how many rows are computed together), so
 * results agree with the other backends within float32 tolerance rather than
 * bit for bit. A quantized weight still gives exactly what the same product
 * over its decoded values gives here: both run `rowMatmul`, and only the
 * loading of a value differs.
 */

/** Invocations that share one output's sum, and outputs per workgroup. */
const SHARE = 16, OUTPUTS = 4;
const range = n => [...Array(n).keys()];
const sum4 = v => `((${v}.x + ${v}.y) + (${v}.z + ${v}.w))`;

/**
 * The 64 values of a weight row's unit `u`, by format: `head` reads what the
 * unit shares, then value vec4 `i` (0 to 7) of its first and second 32.
 * The decoders are src/quant.mjs's arithmetic exactly, two roundings a value.
 */
const UNITS = {
  f32: {
    type: 'vec4<f32>', fns: '',
    head: 'let at = (col * K + u * 64u) / 4u;',
    first: i => `B[at + ${i}]`, second: i => `B[at + 8u + ${i}]`,
  },
  // The same float32 weight stored [K, N]: four values of k, a row apart.
  plain: {
    type: 'f32', fns: 'fn four(at: u32, N: u32) -> vec4<f32> { return vec4<f32>(B[at], B[at + N], B[at + 2u * N], B[at + 3u * N]); }',
    head: 'let at = u * 64u * N + col;',
    first: i => `four(at + 4u * ${i} * N, N)`, second: i => `four(at + (32u + 4u * ${i}) * N, N)`,
  },
  q4_k: {
    type: 'u32',
    // The scales and minimums of sub-blocks 2p and 2p + 1, from the 12 bytes
    // they are packed in: (scale, scale, minimum, minimum). Their two bytes
    // are found by one shift of 0 or 16 and split by constant ones: with a
    // computed shift per sub-block, Direct3D's FXC misreads the fourth byte.
    fns: `const BYTES = vec4<u32>(0u, 8u, 16u, 24u);
fn scale_min(p: u32, a: u32, b: u32, c: u32) -> vec4<f32> {
  let half = (p & 1u) * 16u; let bytes = vec2<u32>(0u, 8u);
  let x = vec2<u32>(a >> half) >> bytes; let y = vec2<u32>(b >> half) >> bytes; let z = vec2<u32>(c >> half) >> bytes;
  if (p < 2u) { return vec4<f32>(vec4<u32>(x, y) & vec4<u32>(63u)); }
  return vec4<f32>((vec4<u32>(z, z >> vec2<u32>(4u)) & vec4<u32>(15u)) | ((vec4<u32>(x, y) >> vec4<u32>(2u)) & vec4<u32>(48u)));
}`,
    head: `let base = (col * (K / 256u) + u / 4u) * 36u; let p = u % 4u;
      let d = unpack2x16float(B[base]); let a = B[base + 1u]; let b = B[base + 2u]; let c = B[base + 3u];
      let m = scale_min(p, a, b, c);
      let s0 = d.x * m.x; let n0 = d.y * m.z; let s1 = d.x * m.y; let n1 = d.y * m.w; let at = base + 4u + 8u * p;`,
    word: i => `let w = B[at + ${i}];`,
    first: () => 's0 * vec4<f32>((vec4<u32>(w) >> BYTES) & vec4<u32>(15u)) - n0',
    second: () => 's1 * vec4<f32>((vec4<u32>(w >> 4u) >> BYTES) & vec4<u32>(15u)) - n1',
  },
  q6_k: {
    type: 'u32',
    // A block is 210 bytes, so every other one starts halfway through a word.
    fns: `const BYTES = vec4<u32>(0u, 8u, 16u, 24u);
fn word(at: u32, odd: bool) -> u32 {
  if (odd) { return (B[at] >> 16u) | (B[at + 1u] << 16u); }
  return B[at];
}
fn six(low: u32, high: u32) -> vec4<f32> {
  return vec4<f32>(vec4<i32>(((vec4<u32>(low) >> BYTES) & vec4<u32>(15u)) | (((vec4<u32>(high) >> BYTES) & vec4<u32>(3u)) << vec4<u32>(4u))) - vec4<i32>(32));
}`,
    head: `let first = (col * (K / 256u) + u / 4u) * 210u; let odd = (first & 2u) != 0u; let base = first / 4u;
      let half = (u % 4u) / 2u; let p = u % 2u;
      let d = select(unpack2x16float(B[base + 52u]).x, unpack2x16float(B[base + 52u]).y, odd);
      let sw = word(base + 48u + 2u * half + p, odd);
      let sc = d * vec4<f32>((vec4<i32>(vec4<u32>(sw) << vec4<u32>(24u, 16u, 8u, 0u))) >> vec4<u32>(24u));
      let at = base + 16u * half; let hi = base + 32u + 8u * half;`,
    word: i => `let l0 = word(at + ${i}, odd) >> (4u * p); let l1 = word(at + 8u + ${i}, odd) >> (4u * p); let h = word(hi + ${i}, odd) >> (4u * p);`,
    first: i => `select(sc.x, sc.y, ${i} > 3u) * six(l0, h)`,
    second: i => `select(sc.z, sc.w, ${i} > 3u) * six(l1, h >> 2u)`,
  },
};

/** WGSL `four(row, K, k)`: values k to k + 3 (k a multiple of 4) of row `row` of a weight stored as blocks. */
export function decodeFour(format) {
  const f = UNITS[format];
  return `${f.fns}
fn four(col: u32, K: u32, k: u32) -> vec4<f32> {
  let u = k / 64u; let i = (k % 32u) / 4u;
  ${f.head}
  ${f.word('i')}
  if (k % 64u < 32u) { return ${f.first('i')}; }
  return ${f.second('i')};
}
`;
}

/**
 * [rows, K] times a weight stored [N, K] (or `plain`, [K, N]), four of its N
 * outputs a row in each workgroup. Sixteen invocations share each output: the row's
 * units of 64 values are dealt to them in turn, each adds up its units'
 * products four lanes at a time, and the sixteen parts are added in order.
 * That partition is the same for every `rows` and every format.
 */
function rowMatmul(format, rows) {
  const f = UNITS[format], R = range(rows);
  const step = (value, offset) => `{ let v = ${value}; ${R.map(m => `c${m} = c${m} + A[x${m} + ${offset} + i] * v;`).join(' ')} }`;
  return [['A:vec4<f32>', `B:${f.type}`], `${f.fns}
var<workgroup> part: array<f32, ${SHARE * OUTPUTS * rows}>;
@compute @workgroup_size(${SHARE * OUTPUTS})
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
  let K = P.g.y; let N = P.g.z; let col = (wg.x + wg.y * nwg.x) * ${OUTPUTS}u + li / ${SHARE}u; let units = K / 64u;
  ${R.map(m => `var c${m} = vec4<f32>(0.0);`).join(' ')}
  if (col < N) {
    for (var u = li % ${SHARE}u; u < units; u = u + ${SHARE}u) {
      ${f.head}
      ${R.map(m => `let x${m} = (${m}u * K + u * 64u) / 4u;`).join(' ')}
      for (var i = 0u; i < 8u; i = i + 1u) {
        ${f.word?.('i') ?? ''}
        ${step(f.first('i'), '0u')}
        ${step(f.second('i'), '8u')}
      }
    }
  }
  ${R.map(m => `part[li + ${m * SHARE * OUTPUTS}u] = ${sum4(`c${m}`)};`).join(' ')}
  workgroupBarrier();
  if (li % ${SHARE}u < ${rows}u && col < N) {
    let m = li % ${SHARE}u; let start = m * ${SHARE * OUTPUTS}u + li - m;
    var s = part[start];
    for (var j = 1u; j < ${SHARE}u; j = j + 1u) { s = s + part[start + j]; }
    O[m * N + col] = s;
  }
}`];
}

/**
 * `v`, reduced over a workgroup's `size` invocations into `into` for all of them.
 * The barrier after the last read is part of it: `array` is written again by
 * the next `share`, and without one a quick invocation overwrites the result
 * before a slow one has read it.
 */
const share = (array, size, value, combine, into) => `${array}[li] = ${value};
  workgroupBarrier();
  if (li < 16u) { var t = ${array}[li]; for (var j = li + 16u; j < ${size}u; j = j + 16u) { let y = ${array}[j]; t = ${combine('t', 'y')}; } ${array}[li] = t; }
  workgroupBarrier();
  if (li == 0u) { var t = ${array}[0]; for (var j = 1u; j < 16u; j = j + 1u) { let y = ${array}[j]; t = ${combine('t', 'y')}; } ${array}[0] = t; }
  workgroupBarrier();
  let ${into} = ${array}[0];
  workgroupBarrier();`;
const add = (a, b) => `${a} + ${b}`;
/** The larger, a NaN winning (as the softmax kernel's own maximum does). */
const larger = (a, b) => `select(${a}, ${b}, ${b} > ${a} || is_nan(${b}))`;

/** RMSNorm of rows of `P.len` values (whole vec4s), a workgroup a row; f.x is eps. */
const RMS = [['A', 'W'], `var<workgroup> T: array<f32, 64>;
@compute @workgroup_size(64)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
  let width = P.len / 4u; let row = wg.x + wg.y * nwg.x; let base = row * width;
  if (row >= P.n) { return; }
  var c = vec4<f32>(0.0);
  for (var i = li; i < width; i = i + 64u) { let v = A[base + i]; c = c + v * v; }
  ${share('T', 64, sum4('c'), add, 'total')}
  let by = sqrt(total / f32(P.len) + P.f.x);
  for (var i = li; i < width; i = i + 64u) { O[base + i] = (A[base + i] / by) * W[i]; }
}`, ['O'], {vec4: true}];

/** softmax/log_softmax over rows of `P.len`, a workgroup a row. */
const SOFTMAX_WIDE = [['A'], `var<workgroup> T: array<f32, 64>;
@compute @workgroup_size(64)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
  let row = wg.x + wg.y * nwg.x; let base = row * P.len;
  if (row >= P.n) { return; }
  var m = A[base];
  for (var i = li; i < P.len; i = i + 64u) { let y = A[base + i]; m = ${larger('m', 'y')}; }
  ${share('T', 64, 'm', larger, 'top')}
  var c = 0.0;
  for (var i = li; i < P.len; i = i + 64u) { c = c + exp(A[base + i] - top); }
  ${share('T', 64, 'c', add, 'total')}
  if (P.mode == 1u) { let ls = log(total); for (var i = li; i < P.len; i = i + 64u) { O[base + i] = (A[base + i] - top) - ls; } }
  else { for (var i = li; i < P.len; i = i + 64u) { O[base + i] = exp(A[base + i] - top) / total; } }
}`];

/**
 * One attention: for query row r of head h, softmax(q . K[h, c] * scale +
 * mask[c]) over the open columns c, times V[h, c]. A workgroup a query row;
 * `columns` bounds the open columns (their weights live in workgroup memory).
 *
 * Params: d = (d0, d1, d2) the query rows' logical grid and w the rows a head
 * has; sa, sb, g = the grid's strides in Q (vec4s), Mask and the output
 * (vec4s); sa.w = the head width in vec4s, sb.w the open columns; n, mode the
 * strides of a head and a column in K, op, len in V (vec4s); f.x the scale.
 */
function attention(columns, masked) {
  return [['Q:vec4<f32>', 'K:vec4<f32>', 'V:vec4<f32>', ...(masked ? ['Mask:f32'] : [])], `var<workgroup> S: array<f32, ${columns}>;
var<workgroup> T: array<f32, 256>;
var<workgroup> U: array<vec4<f32>, 256>;
@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
  let row = wg.x + wg.y * nwg.x;
  if (row >= P.d.x * P.d.y * P.d.z) { return; }
  let grid = vec3<u32>(row / (P.d.y * P.d.z), (row / P.d.z) % P.d.y, row % P.d.z);
  let q = dot(grid, P.sa.xyz); let mask = dot(grid, P.sb.xyz); let out = dot(grid, P.g.xyz); let head = row / P.d.w;
  let dim = P.sa.w; let open = P.sb.w; let k0 = head * P.n; let v0 = head * P.op;
  var top = -3.4028234e38;
  for (var c = li; c < open; c = c + 256u) {
    let k = k0 + c * P.mode; var a = vec4<f32>(0.0);
    for (var j = 0u; j < dim; j = j + 1u) { a = a + Q[q + j] * K[k + j]; }
    let y = ${sum4('a')} * P.f.x${masked ? ' + Mask[mask + c]' : ''};
    S[c] = y; top = ${larger('top', 'y')};
  }
  ${share('T', 256, 'top', larger, 'most')}
  var part = 0.0;
  for (var c = li; c < open; c = c + 256u) { let e = exp(S[c] - most); S[c] = e; part = part + e; }
  ${share('T', 256, 'part', add, 'total')}
  // Each output vec4 is summed by \`ways\` invocations, every ways-th column each.
  let ways = max(1u, 256u / dim); let way = li / dim; let j = li % dim;
  var a = vec4<f32>(0.0);
  if (way < ways) { for (var c = way; c < open; c = c + ways) { a = a + (S[c] / total) * V[v0 + c * P.len + j]; } }
  U[li] = a;
  workgroupBarrier();
  if (li < dim) {
    var s = U[li];
    for (var w = 1u; w < ways; w = w + 1u) { s = s + U[li + w * dim]; }
    O[out + li] = s;
  }
}`, ['O'], {vec4: true}];
}

/**
 * The rows of a cache a step writes. `cache_rows` copies whole new rows
 * (g.x: where they start in the cache, sa.x a batch's stride there); a write
 * that is not plain one-hot rows runs the graph's own arithmetic on them,
 * cache * (1 - sum of the row's writes) + writes @ value (`cache_mix`). A -0
 * is stored as +0, as the next step's arithmetic would have made it.
 */
const CACHE_ROWS = [['V'], `@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
  let i = gid.x + gid.y * nwg.x * 64u;
  if (i >= P.n) { return; }
  let v = V[P.g.y * (i / P.len) + P.g.z + i % P.len];
  O[P.g.x + (i / P.len) * P.sa.x + i % P.len] = select(v, vec4<f32>(0.0), v == vec4<f32>(0.0));
}`, ['O'], {vec4: true, threads: 64}];
const CACHE_MIX = [['W', 'V'], `@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
  let i = gid.x + gid.y * nwg.x * 64u;
  if (i >= P.n) { return; }
  // Elements of [batch, rows (g.x from g.y), width (len)]; g.z writes a row, sa.x a batch's cache values.
  let e = i % P.len; let r = P.g.y + (i / P.len) % P.g.x; let b = i / (P.len * P.g.x);
  var written = 0.0; var fresh = 0.0;
  for (var t = 0u; t < P.g.z; t = t + 1u) {
    let w = W[r * P.g.z + t]; written = written + w; fresh = fresh + w * V[(b * P.g.z + t) * P.len + e];
  }
  let at = b * P.sa.x + r * P.len + e;
  O[at] = O[at] * (1.0 - written) + fresh;
}`, ['O'], {threads: 64}];

/** Whole rows of a [N = g.x, K = g.y] table in its blocks, by the index I. */
const take = format => [['B:u32', 'I'], `${decodeFour(format)}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
  let i = gid.x + gid.y * nwg.x * 64u;
  if (i >= P.n / 4u) { return; }
  let k = (i * 4u) % P.g.y; let row = u32(clamp(i32(I[(i * 4u) / P.g.y]), 0, i32(P.g.x) - 1));
  let v = four(row, P.g.y, k);
  for (var j = 0u; j < 4u; j = j + 1u) { O[i * 4u + j] = v[j]; }
}`, ['O'], {threads: 256}];

/**
 * `next_token` in four dispatches, none of which sorts the vocabulary. The
 * logits (n of them) are dealt to g.x groups, at least as many as are wanted:
 *
 * 1. `choose_max`: each group's highest, W;
 * 2. `choose_cut`: the K-th highest of those, T. K groups have a logit as high,
 *    so nothing below T is among the K highest logits;
 * 3. `choose_list`: the logits at or above T, C -- about K of them, as the
 *    groups interleave;
 * 4. `choose_pick`: those in order, then the nucleus, the softmax and the draw.
 *
 * A device adds and exponentiates in float32 where kernel-math.mjs's
 * `nextToken` does in double, so a draw within a rounding of the border between
 * two tokens may fall on the other one.
 */
const LISTED = 1024, KEPT = 256, GROUPS = 1024;
/** What every step reads: a logit (A) after the penalty on recent tokens (R), under the settings X. */
const SCORE = `
const HIGHEST = 3.4028234e38;
fn score(i: u32) -> f32 {
  let a = A[i];
  if (X[3] == 1.0) { return a; }
  for (var r = 0u; r < P.len; r = r + 1u) { if (R[r] == f32(i)) { return select(a * X[3], a / X[3], a > 0.0); } }
  return a;
}`;
const WANTED = 'fn wanted() -> u32 { if (X[0] == 0.0) { return 1u; } return clamp(u32(max(X[1], 0.0)), 1u, min(P.n, 256u)); }';
const CHOOSE = {
  choose_max: [['A', 'R', 'X'], `${SCORE}
var<workgroup> T: array<f32, 64>;
@compute @workgroup_size(64)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
  var m = -HIGHEST;
  for (var i = wg.x + li * P.g.x; i < P.n; i = i + 64u * P.g.x) {
    // A logit that is not finite is marked by the highest value there is.
    let y = select(score(i), HIGHEST, (bitcast<u32>(A[i]) & 0x7fffffffu) >= 0x7f7fffffu);
    m = select(m, y, y > m);
  }
  ${share('T', 64, 'm', (a, b) => `select(${a}, ${b}, ${b} > ${a})`, 'top')}
  if (li == 0u) { W[wg.x] = top; }
}`, ['W']],
  choose_cut: [['W', 'X'], `const HIGHEST = 3.4028234e38;
${WANTED}
@compute @workgroup_size(256)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
  let i = gid.x;
  if (i == 0u) { atomicStore(&C[0], 0u); }
  if (i >= P.g.x) { return; }
  let w = W[i]; var rank = 0u;
  for (var j = 0u; j < P.g.x; j = j + 1u) { let y = W[j]; rank = rank + select(0u, 1u, y > w || (y == w && j < i)); }
  if (rank == wanted() - 1u) { O[0] = w; }
  if (rank == 0u) { O[1] = select(0.0, 1.0, w == HIGHEST); }
}`, ['O', 'C:atomic<u32>']],
  choose_list: [['A', 'R', 'X', 'T'], `${SCORE}
@compute @workgroup_size(256)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
  let i = flat(gid, nwg);
  if (i >= P.n || T[1] != 0.0) { return; }
  if (score(i) >= T[0]) { let at = atomicAdd(&C[0], 1u); if (at < ${LISTED}u) { atomicStore(&C[at + 1u], i); } }
}`, ['C:atomic<u32>']],
  choose_pick: [['A', 'R', 'X', 'T', 'C:u32'], `${SCORE}
${WANTED}
var<workgroup> S: array<f32, ${LISTED}>;
var<workgroup> best: array<u32, ${KEPT}>;
@compute @workgroup_size(256)
fn main(@builtin(local_invocation_index) li: u32) {
  let listed = C[0]; let n = min(listed, ${LISTED}u); let want = wanted();
  for (var a = li; a < n; a = a + 256u) { S[a] = score(C[a + 1u]); }
  workgroupBarrier();
  for (var a = li; a < n; a = a + 256u) {
    var rank = 0u;
    for (var b = 0u; b < n; b = b + 1u) { rank = rank + select(0u, 1u, S[b] > S[a] || (S[b] == S[a] && C[b + 1u] < C[a + 1u])); }
    if (rank < want) { best[rank] = a; }
  }
  workgroupBarrier();
  if (li != 0u) { return; }
  if (T[1] != 0.0) { O[0] = -1.0; return; }
  if (listed > ${LISTED}u || n < want) { O[0] = -2.0; return; }
  let top = S[best[0]]; var kept = want;
  if (X[2] < 1.0) {
    var total = 0.0; for (var i = 0u; i < want; i = i + 1u) { total = total + exp(S[best[i]] - top); }
    var sum = 0.0; kept = 0u;
    while (kept < want && (kept == 0u || sum < X[2] * total)) { sum = sum + exp(S[best[kept]] - top); kept = kept + 1u; }
  }
  var at = 0u;
  if (kept > 1u) {
    var total = 0.0; for (var i = 0u; i < kept; i = i + 1u) { total = total + exp((S[best[i]] - top) / X[0]); }
    var pick = X[4] * total;
    for (at = 0u; at < kept - 1u; at = at + 1u) { pick = pick - exp((S[best[at]] - top) / X[0]); if (pick < 0.0) { break; } }
  }
  O[0] = f32(C[best[at] + 1u]);
}`],
};

/** Runs a `next_token` node on `gpu`, the WebGPU backend. */
export async function chooseToken(gpu, n, [logits, recent, settings], out) {
  const groups = Math.min(GROUPS, n.values), scratch = [groups, 2, LISTED + 1].map(size => gpu.alloc(size)), [W, T, C] = scratch;
  const fill = u => { u[0] = n.values; u[3] = n.recent; u[16] = groups; };
  try {
    await gpu.dispatch('choose_max', fill, [logits, recent, settings], W, 0, [groups, 1, 1]);
    await gpu.dispatch('choose_cut', fill, [W, settings], [T, C], groups);
    await gpu.dispatch('choose_list', fill, [logits, recent, settings, T], C, n.values);
    await gpu.dispatch('choose_pick', fill, [logits, recent, settings, T, C], out, 0, [1, 1, 1]);
  } finally { for (const h of scratch) gpu.free(h); }
}

/** Open columns an attention kernel is compiled for: a power of two, 256 up. */
const columnsFor = context => { let c = 256; while (c < context) c *= 2; return c; };
/** Workgroup memory of `attention(columns)`: its scores, and T and U. */
const attentionBytes = columns => columns * 4 + 256 * 4 + 256 * 16;

/** The kernel called `name`, compiled into source when first asked for, or undefined. */
export function llmKernel(name) {
  const row = /^row_(f32|plain|q4_k|q6_k)_(\d+)$/.exec(name);
  if (row) return rowMatmul(row[1], Number(row[2]));
  const attend = /^attention_(\d+)(_open)?$/.exec(name);
  if (attend) return attention(Number(attend[1]), !attend[2]);
  if (name.startsWith('take_')) return take(name.slice(5));
  if (Object.hasOwn(CHOOSE, name)) return CHOOSE[name];
  return {rms: RMS, softmax_wide: SOFTMAX_WIDE, cache_rows: CACHE_ROWS, cache_mix: CACHE_MIX}[name];
}

/**
 * The most rows `rowMatmul` takes. Per token on an RTX 5090, a 1024x3072 Q4_K
 * matmul: one row 5 us (the 16x16 tile 28), two 9, eight 31 -- where the
 * tile, staging each value once for sixteen rows, is ahead from four on.
 */
const MOST_ROWS = 2;
/**
 * How `rowMatmul` runs a matmul whose weight is stored [N, K] (`transB`) or
 * [K, N], or null where the square tiles do: a row or two, K in whole units
 * of 64. Which of the two depends on the product's size alone, never on how
 * the weight is stored or what is fused, so all of those agree in bits.
 */
export function rowPlan(n, transB, limit) {
  if (n.batch !== 1 || n.k % 64 !== 0 || n.m > MOST_ROWS) return null;
  const across = Math.ceil(n.n / OUTPUTS), x = Math.min(across, limit), y = Math.ceil(across / x);
  return y > limit ? null : {kernel: `row_${n.bQuant ? n.bQuant.dtype : transB ? 'f32' : 'plain'}_${n.m}`, groups: [x, y, 1]};
}

/**
 * The language-model groups of a plan (see fusion.mjs for what a group is).
 * `at(id)` is the node that computes `id`'s storage, `only(id, by)` that
 * nothing but node `by` reads it.
 */
export function llmGroups(plan, {live, session, consumers, outputs, groups, elided}, storage) {
  const nodes = plan.nodes, root = plan.root, at = id => nodes[root[id]];
  const taken = new Set(groups.flatMap(g => [g.id, ...g.exposed]));
  const only = (id, by) => !outputs.has(root[id]) && consumers[root[id]].every(([c]) => c === by);
  const usable = n => live[n.id] && !n.alias && !taken.has(n.id) && !elided.has(n.id);
  const push = (group, inside) => { groups.push(group); taken.add(group.id); for (const id of inside) elided.add(id); };
  /** A binary node's operands as [scalar constant's value, the other's id], or null. */
  const withConstant = n => {
    const value = id => { const c = at(id); return c.op === 'full' && c.size === 1 ? c.value : null; };
    if (n.mode === 'bScalar' || (n.mode === 'same' && n.size === 1)) { const v = value(n.b); if (v !== null) return [v, n.a]; }
    if (n.mode === 'aScalar' || (n.mode === 'same' && n.size === 1)) { const v = value(n.a); if (v !== null) return [v, n.b]; }
    return null;
  };

  // ---- RMSNorm: mul(div(x, sqrt(add(mean(mul(x, x), last axis), eps))), weight)
  const rms = n => {
    if (n.op !== 'mul' || n.mode === 'aScalar' || n.mode === 'bScalar') return false;
    for (const [left, right] of [[n.a, n.b], [n.b, n.a]]) {
      const div = at(left), weight = at(right), width = nodes[n.id].shape[nodes[n.id].shape.length - 1];
      if (div.op !== 'div' || width % 4 !== 0 || weight.size !== width || div.size !== n.size || !only(left, n.id)) continue;
      const root2 = at(div.b), eps = root2.op === 'sqrt' && only(div.b, div.id) ? at(root2.a) : null;
      const plus = eps?.op === 'add' && only(root2.a, root2.id) ? withConstant(eps) : null;
      const mean = plus ? at(plus[1]) : null;
      if (mean?.op !== 'mean' || mean.whole || mean.len !== width || mean.inner !== 1 || !only(plus[1], eps.id)) continue;
      const square = at(mean.refs[0]), x = root[div.a];
      if (square.op !== 'mul' || root[square.a] !== x || root[square.b] !== x || !only(mean.refs[0], mean.id)) continue;
      if (div.size % width !== 0 || nodes[div.a].size !== div.size || mean.size !== div.size / width) continue;
      push({kind: 'rms', id: n.id, rows: n.size / width, width, eps: plus[0], refs: [div.a, right], exposed: [n.id]},
        [div.id, root2.id, eps.id, mean.id, square.id]);
      return true;
    }
    return false;
  };

  // ---- A carried cache written at the rows a fed one-hot column marks:
  // add(mul(cache, keep), matmul(write, value)), keep = 1 - write (or, for
  // several columns, 1 - write @ ones), carried straight back into `cache`.
  const keeps = (id, write) => {
    const n = at(id);
    if (n.op !== 'sub') return false;
    const one = at(n.a);
    if (one.op !== 'full' || one.size !== 1 || one.value !== 1) return false;
    if (root[n.b] === write.id) return write.shape[1] === 1;
    const all = at(n.b);
    return all.op === 'matmul' && !all.transposed && root[all.a] === write.id && at(all.b).op === 'full' && at(all.b).value === 1 && all.n === 1;
  };
  const cache = n => {
    if (!session || n.op !== 'add' || n.mode !== 'same') return false;
    for (const [kept, fresh] of [[n.a, n.b], [n.b, n.a]]) {
      const mul = at(kept), put = at(fresh);
      if (mul.op !== 'mul' || put.op !== 'matmul' || put.transposed || put.bQuant || !only(kept, n.id) || !only(fresh, n.id)) continue;
      const write = at(put.a);
      if (write.op !== 'input' || write.carry !== undefined || write.shape.length !== 2 || put.m !== write.shape[0] || put.k !== write.shape[1]) continue;
      if (put.aBatchStride !== 0 && put.batch !== 1) continue;
      for (const [held, keep] of [[mul.a, mul.b], [mul.b, mul.a]]) {
        const input = at(held);
        if (input.op !== 'input' || input.carry === undefined || input.size !== n.size || !keeps(keep, write) || !only(held, mul.id)) continue;
        // keep broadcasts as [rows, 1] against [.., rows, width].
        const s = nodes[mul.id].shape, k = nodes[keep].shape;
        if (s.length < 2 || s[s.length - 2] !== put.m || s[s.length - 1] !== put.n || k[k.length - 1] !== 1 || k[k.length - 2] !== put.m || nodes[keep].size !== put.m) continue;
        const into = plan.outputs.filter(o => root[o.id] === n.id).map(o => o.name);
        const readers = nodes.filter(c => c.op === 'input' && c.carry !== undefined && into.includes(c.carry));
        if (readers.length !== 1 || readers[0].id !== input.id) continue;
        push({kind: 'cache', id: n.id, input: input.id, write: write.id, rows: put.m, writes: put.k, width: put.n, batch: put.batch,
          refs: [held, put.a, put.b], exposed: [n.id]}, [mul.id, put.id]);
        return true;
      }
    }
    return false;
  };

  // ---- Attention: matmul(softmax(matmul(q, K) [* scale] + mask), V), and the
  // permutes that only lay out its operands and result.
  const gridOf = (strides, dims) => strides.slice(0, 3).every((s, i) => dims[i] === 1 || s % 4 === 0);
  const attend = n => {
    if (n.op !== 'matmul' || n.transposed || n.bQuant) return false;
    const soft = at(n.a);
    if (soft.op !== 'softmax' || soft.cols !== n.k || !only(n.a, n.id)) return false;
    const inside = [soft.id];
    let from = soft.refs[0], by = soft.id, scale = 1, mask = null, plus = at(from);
    if (plus.op === 'add' && !plus.aScalar && !plus.bScalar && only(from, by)) {
      const wide = nodes[plus.a].size === plus.size ? [plus.a, plus.b, plus.bStrides] : nodes[plus.b].size === plus.size ? [plus.b, plus.a, plus.aStrides] : null;
      if (!wide || plus.dims[3] !== n.k || wide[2][3] !== 1) return false;
      mask = {ref: wide[1], strides: wide[2], dims: plus.dims}; inside.push(plus.id); from = wide[0]; by = plus.id;
    }
    const times = at(from);
    if (times.op === 'mul' && only(from, by)) {
      const c = withConstant(times);
      if (!c) return false;
      scale = c[0]; inside.push(times.id); from = c[1]; by = times.id;
    }
    const score = at(from);
    if (score.op !== 'matmul' || score.transposed || score.bQuant || !only(from, by)) return false;
    // score: [heads, rows, dim] @ [heads, dim, columns]; n: [heads, rows, columns] @ [heads, columns, dim].
    const heads = score.batch, rows = score.m, dim = score.k, columns = score.n;
    if (n.batch !== heads || n.m !== rows || n.k !== columns || n.n !== dim || dim % 4 !== 0 || dim > 1024) return false;
    if (heads > 1 && (score.aBatchStride === 0 || score.bBatchStride === 0 || n.bBatchStride === 0 || n.aBatchStride === 0)) return false;
    inside.push(score.id);
    // Keys and values, read where they lie: a head's column is `dim` consecutive values.
    const keyView = at(score.b), key = keyView.op === 'permute' || keyView.op === 'transpose' ? keyView : null;
    if (!key || key.dims[1] !== heads || key.dims[2] !== dim || key.dims[3] !== columns || (dim > 1 && key.srcStrides[2] !== 1)) return false;
    const kStrides = [key.srcStrides[1], key.srcStrides[3]];
    const valueView = at(n.b), value = valueView.op === 'permute' && valueView.dims[1] === heads && valueView.dims[2] === columns &&
      valueView.dims[3] === dim && valueView.srcStrides[3] === 1 ? valueView : null;
    const vStrides = value ? [value.srcStrides[1], value.srcStrides[2]] : [columns * dim, dim];
    if ([...kStrides, ...vStrides].some(s => s % 4 !== 0)) return false;
    // The query rows' logical grid: the mask's, or the permutes' around them.
    const query = at(score.a), laid = query.op === 'permute' && query.dims[3] === dim && query.srcStrides[3] === 1 && only(score.a, score.id) ? query : null;
    const after = consumers[n.id].length === 1 && !outputs.has(n.id) ? nodes[consumers[n.id][0][0]] : null;
    const put = after?.op === 'permute' && usable(after) && after.dims[3] === dim && after.srcStrides[3] === 1 ? after : null;
    const total = heads * rows;
    // `put`'s own dims are the output's; its source grid is what it reads.
    const putGrid = put && (() => {
      const src = nodes[put.a].shape, padded = [...Array(4 - src.length).fill(1), ...src];
      const own = [0, 0, 0, 1]; for (let d = 2, s = dim; d >= 0; d--) { own[d] = s; s *= put.dims[d]; }
      const shift = 4 - src.length, strides = [0, 0, 0];
      put.perm.forEach((p, d) => { if (p + shift < 3) strides[p + shift] = own[d + shift]; });
      return {dims: padded, strides};
    })();
    const grids = [mask && {dims: mask.dims, strides: mask.strides}, laid && {dims: laid.dims, strides: laid.srcStrides}, putGrid];
    const grid = grids.find(Boolean)?.dims.slice(0, 3) ?? [1, heads, rows];
    if (grid[0] * grid[1] * grid[2] !== total) return false;
    const plain = [grid[1] * grid[2] * dim, grid[2] * dim, dim], same = g => g.dims.slice(0, 3).every((d, i) => d === grid[i]);
    if (grids.some(g => g && !same(g))) return false;
    const qStrides = laid ? laid.srcStrides.slice(0, 3) : plain, oStrides = putGrid ? putGrid.strides : plain;
    if (!gridOf(qStrides, grid) || !gridOf(oStrides, grid)) return false;
    const size = columnsFor(columns);
    if (attentionBytes(size) > storage) return false;
    for (const [view, by2] of [[key, score.id], [value, n.id]]) if (view && only(view.id, by2)) inside.push(view.id);
    if (laid) inside.push(laid.id);
    if (put) inside.push(n.id);
    const id = put ? put.id : n.id;
    push({kind: 'attention', id, kernel: `attention_${size}${mask ? '' : '_open'}`, grid, rowsPerHead: rows, dim, columns, scale,
      size: n.size, kStrides, vStrides, qStrides, oStrides, maskStrides: mask ? mask.strides.slice(0, 3) : [0, 0, 0], mask: mask?.ref ?? null,
      refs: [laid ? laid.refs[0] : score.a, key.refs[0], value ? value.refs[0] : n.b, ...(mask ? [mask.ref] : [])], exposed: [id]}, inside);
    return true;
  };
  for (const n of nodes) if (usable(n)) rms(n) || cache(n) || attend(n);
}

/**
 * How many leading columns of an additive mask can weigh anything: past them
 * every row masks (by 1e8 or more, against which a softmax over scores of any
 * ordinary size gives exactly zero). All of them when some row masks everything.
 */
export function openColumns(mask, columns) {
  if (!mask) return columns;
  let open = 0;
  for (let row = 0; row < mask.length; row += columns) {
    let c = columns;
    while (c > 0 && mask[row + c - 1] <= -1e8) c--;
    if (c === 0) return columns;
    if (c > open) open = c;
  }
  return open;
}

/**
 * The rows [first, last) a write [rows, writes] touches, and whether they are
 * plain: consecutive rows each taking the next column's value whole (`from`
 * the first of those columns).
 */
export function writtenRows(write, rows, writes) {
  let first = -1, last = -1, plain = true, from = 0;
  for (let r = 0; r < rows; r++) {
    let hit = -1, any = false;
    for (let t = 0; t < writes; t++) {
      const w = write[r * writes + t];
      if (w === 0) continue;
      if (any || w !== 1) plain = false;
      any = true; hit = t;
    }
    if (!any) continue;
    if (first < 0) { first = r; from = hit; } else if (r !== last || hit !== from + (r - first)) plain = false;
    last = r + 1;
  }
  return first < 0 ? null : {first, last, plain, from};
}
