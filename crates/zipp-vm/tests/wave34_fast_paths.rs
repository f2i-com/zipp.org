fn run_js_expect(src: &str, want: &str) {
    let out = zipp_vm::run(src).expect("run");
    assert_eq!(out.error, None, "errput: {:?}", out.errput);
    assert_eq!(out.output, [want]);
}

#[test]
fn fn_name_override_semantics_and_gc() {
    let src = r#"
        "use strict";
        const __name = (target, value) => Object.defineProperty(target, "name", { value, configurable: true });
        function makeFns(k) {
            const f1 = __name(() => k + 1, "fn_" + k);
            const f2 = __name(function() { return k + 2; }, "named_" + k);
            return [f1, f2];
        }
        let ok = 0;
        for (let i = 0; i < 400; i++) {
            const [a, b] = makeFns(i);
            if (a.name === "fn_" + i && b.name === "named_" + i) ok++;
            if (a() !== i + 1 || b() !== i + 2) throw new Error("call mismatch");
        }
        // Descriptor check, delete, bind, redefine, freeze
        const g = __name(function orig() {}, "renamed");
        const d1 = Object.getOwnPropertyDescriptor(g, "name");
        if (!d1 || d1.value !== "renamed" || d1.writable !== false || d1.enumerable !== false || d1.configurable !== true) {
            throw new Error("bad desc1: " + JSON.stringify(d1));
        }
        const bound = g.bind(null);
        if (bound.name !== "bound renamed") throw new Error("bad bound name: " + bound.name);
        // Redefine with non-default attrs (writable: true) must materialize cleanly
        Object.defineProperty(g, "name", { value: "mut", writable: true, configurable: true });
        g.name = "mut2";
        if (g.name !== "mut2") throw new Error("bad mut name: " + g.name);
        // Delete on overridden fresh fn
        const h = __name(() => 1, "temp");
        if (h.name !== "temp") throw new Error("bad temp name");
        if (!delete h.name) throw new Error("delete failed");
        if (h.name !== "") throw new Error("post-delete name: " + h.name);
        // Freeze on overridden fresh fn
        const fz = __name(() => 2, "frozenName");
        Object.freeze(fz);
        if (fz.name !== "frozenName") throw new Error("frozen name lost");
        if (Object.getOwnPropertyDescriptor(fz, "name").configurable !== false) throw new Error("still configurable");
        console.log(ok);
    "#;
    run_js_expect(src, "400");
}

#[test]
fn array_subclass_new_and_spread_fast_paths() {
    let src = r#"
        "use strict";
        class NodeList extends Array {}
        function makeAndSpread(n) {
            const nl = new NodeList();
            for (let i = 0; i < n; i++) nl.push(i);
            const copy = [...nl];
            const withExtra = [99, ...nl, 100];
            return copy.length * 1000 + withExtra.length + copy[n - 1] + withExtra[0] + withExtra[withExtra.length - 1];
        }
        let sum = 0;
        for (let i = 0; i < 600; i++) {
            const r = makeAndSpread(5);
            if (r !== 5000 + 7 + 4 + 99 + 100) throw new Error("bad result " + r);
            sum += r;
        }
        // Custom @@iterator on Array subclass MUST override fast spread!
        class CustomIterList extends Array {
            *[Symbol.iterator]() { yield 10; yield 20; }
        }
        function spreadCustom(x) { return [...x]; }
        for (let i = 0; i < 300; i++) {
            const cl = new CustomIterList();
            cl.push(1, 2, 3);
            const sp = spreadCustom(cl);
            if (sp.length !== 2 || sp[0] !== 10 || sp[1] !== 20) {
                throw new Error("custom iterator bypassed: " + JSON.stringify(sp));
            }
        }
        // Set spread and holey array spread
        function spreadSet(s) { return [...s]; }
        const st = new Set([7, 8, 9]);
        st.delete(7);
        for (let i = 0; i < 300; i++) {
            const a = spreadSet(st);
            if (a.length !== 2 || a[0] !== 8 || a[1] !== 9) throw new Error("set spread bad");
        }
        // Holey array inherits from Array.prototype
        function spreadHoley(a) { return [...a]; }
        const holey = new Array(3);
        holey[0] = 1; holey[2] = 3;
        for (let i = 0; i < 300; i++) {
            const out = spreadHoley(holey);
            if (out.length !== 3 || out[0] !== 1 || out[1] !== undefined || out[2] !== 3) {
                throw new Error("holey spread bad");
            }
        }
        console.log(sum);
    "#;
    run_js_expect(src, &(600 * (5000 + 7 + 4 + 99 + 100)).to_string());
}

#[test]
fn d3_tainted_any_and_coll_memo_negative_objects() {
    let src = r#"
        "use strict";
        // 1. D3 predicate tree with occasional deopt/taint
        function mkTag(want) {
            return (el) => el.tag === want;
        }
        function or(a, b) {
            return (el) => a(el) || b(el);
        }
        let pred = mkTag("a");
        for (const t of ["b", "c", "d", "e", "f", "g", "h"]) {
            pred = or(pred, mkTag(t));
        }
        const getterEl = { get tag() { return "h"; } };
        let hits = 0;
        for (let i = 0; i < 800; i++) {
            const el = (i === 401) ? getterEl : { tag: (i % 2 === 0) ? "h" : "z" };
            if (pred(el)) hits++;
        }
        if (hits !== 401) throw new Error("bad d3 hits: " + hits);

        // 2. Map/Set/WeakMap negative object lookups followed by set/add alongside hot string Set
        const tags = new Set(["div", "p", "span", "a", "li"]);
        const cache = new Map();
        const wm = new WeakMap();
        const seen = new Set();
        let total = 0;
        for (let i = 0; i < 600; i++) {
            const node = { id: i };
            if (cache.get(node) !== undefined) throw new Error("unexpected cache hit");
            cache.set(node, i * 2);
            if (cache.get(node) !== i * 2) throw new Error("cache miss after set");
            if (wm.get(node) !== undefined) throw new Error("unexpected wm hit");
            wm.set(node, i * 3);
            if (wm.get(node) !== i * 3) throw new Error("wm miss after set");
            if (seen.has(node)) throw new Error("unexpected seen");
            seen.add(node);
            if (!seen.has(node)) throw new Error("seen miss after add");
            if (tags.has("div") && !tags.has("table")) total++;
        }
        console.log(total);
    "#;
    run_js_expect(src, "600");
}

#[test]
fn array_reproto_and_custom_proto_latches() {
    let src = r#"
        "use strict";
        function buildAndUse(n, mutProto) {
            const tokens = [];
            for (let i = 0; i < n; i++) {
                tokens.push(i + 1);
            }
            let sum = 0;
            for (const x of tokens) sum += x;
            const oob = tokens[9];
            if (mutProto) {
                Object.setPrototypeOf(tokens, {
                    push() { return 777; },
                    9: 9000,
                    *[Symbol.iterator]() { yield 50; yield 60; }
                });
                const p = tokens.push(1);
                let s2 = 0;
                for (const y of tokens) s2 += y;
                return p + s2 + tokens[9];
            }
            const last = tokens.pop();
            const at0 = tokens.at(0);
            const has2 = tokens.includes(2) ? 1 : 0;
            return sum + (oob === undefined ? 0 : 100000) + last + at0 + has2;
        }
        // Phase 1: any_array_custom_proto == 0, array_reproto == 0
        let acc = 0;
        for (let i = 0; i < 600; i++) {
            const r = buildAndUse(4, false);
            if (r !== 10 + 4 + 1 + 1) throw new Error("phase1 bad: " + r);
            acc += r;
        }
        // Phase 2: Array subclass flips any_array_custom_proto = 1, array_reproto STILL 0
        class SubArr extends Array {}
        const sa = new SubArr();
        sa.push(10, 20);
        if (sa.length !== 2 || sa.pop() !== 20 || sa.at(0) !== 10 || !sa.includes(10)) {
            throw new Error("subarr bad");
        }
        for (let i = 0; i < 600; i++) {
            const r = buildAndUse(4, false);
            if (r !== 16) throw new Error("phase2 bad: " + r);
            acc += r;
        }
        // Phase 3: Object.setPrototypeOf on a NewArrayLit flips array_reproto = 1
        for (let i = 0; i < 200; i++) {
            const r = buildAndUse(4, true);
            if (r !== 777 + 110 + 9000) throw new Error("phase3 bad: " + r);
        }
        // And plain arrays still work cleanly after array_reproto == 1
        for (let i = 0; i < 200; i++) {
            const r = buildAndUse(4, false);
            if (r !== 16) throw new Error("phase4 bad: " + r);
            acc += r;
        }
        console.log(acc);
    "#;
    run_js_expect(src, &(1400 * 16).to_string());
}

#[test]
fn fn_props_gen_selective_invalidation_and_instanceof() {
    let src = r#"
        function Base() {}
        function Sub() {}
        Sub.prototype = Object.create(Base.prototype);
        const s = new Sub();
        const check = (x, C) => x instanceof C;

        // Warm instanceof pair memo and overwrite unrelated fn properties
        let ok = 0;
        const queries = [];
        for (let i = 0; i < 600; i++) {
            const q = (el) => el === s;
            q.shouldTestNextSiblings = (i & 1) === 0;
            q.shouldTestNextSiblings = (i & 2) === 0;
            queries.push(q);
            if (check(s, Sub) && check(s, Base)) ok++;
        }

        // Mutating Sub.prototype twice must still invalidate instanceof immediately
        const altProto = {};
        Sub.prototype = altProto;
        const after1 = check(s, Sub);
        Sub.prototype = Object.getPrototypeOf(s);
        const after2 = check(s, Sub);
        Sub.prototype = altProto;
        const after3 = check(s, Sub);

        // Defining Symbol.hasInstance must immediately invalidate instanceof
        function Custom() {}
        const c = new Custom();
        let preCustom = 0;
        for (let i = 0; i < 300; i++) {
            if (check(c, Custom)) preCustom++;
        }
        Object.defineProperty(Custom, Symbol.hasInstance, {
            value: () => false,
            configurable: true,
        });
        const postCustom = check(c, Custom);
        delete Custom[Symbol.hasInstance];
        const postDelete = check(c, Custom);

        console.log(`${ok},${after1},${after2},${after3},${preCustom},${postCustom},${postDelete}`);
    "#;
    run_js_expect(src, "600,false,true,false,300,false,true");
}

#[test]
fn tierc_pow_fast_and_general_paths() {
    let src = r#"
        function scoreLike(arr, depth, base) {
            const internal = base ** depth - 1;
            let sum = 0;
            for (let i = 0; i < arr.length; i++) {
                sum += arr[i] + internal;
            }
            return sum;
        }
        const a = new Float32Array([1, 2, 3, 4]);
        let acc = 0;
        for (let i = 0; i < 600; i++) {
            acc += scoreLike(a, 5, 2);
        }
        const p0 = scoreLike(a, 0, 2);
        const p30 = scoreLike(new Float32Array([0]), 30, 2);
        const p31 = scoreLike(new Float32Array([0]), 31, 2);
        const pNeg = scoreLike(new Float32Array([0]), -1, 2);
        const p3 = scoreLike(new Float32Array([0]), 4, 3);
        const pBig = (() => {
            function bp(x, y) { return x ** y; }
            let r = 0n;
            for (let i = 0; i < 400; i++) r = bp(2n, 10n);
            return r;
        })();
        console.log(`${acc},${p0},${p30},${p31},${pNeg},${p3},${pBig}`);
    "#;
    // internal for depth=5, base=2 is 31; each call adds (1+2+3+4) + 4*31 = 134; 600 * 134 = 80400
    // p0: internal=0 -> 10; p30: 2**30 - 1 = 1073741823; p31: 2147483647; pNeg: -0.5; p3: 80; pBig: 1024
    run_js_expect(src, "80400,10,1073741823,2147483647,-0.5,80,1024");
}

#[test]
fn tiero_chained_typeof_is_predicates() {
    let src = r#"
        const isElement = (n) => typeof n === "object" && n !== null && n.type === "element";
        const isParent = (n) => typeof n === "object" && n !== null && Array.isArray(n.children);
        function visit(node) {
            if (node && node.type === "text") return node.value.length;
            if (!isParent(node)) return -1;
            let s = 0;
            if (isElement(node)) s += 10;
            for (const c of node.children) {
                s += visit(c);
                if (isElement(c)) s += 1;
            }
            if (isElement(node) && node.tagName === "a") s += 100;
            return s;
        }
        const tree = {
            type: "root",
            children: [
                { type: "element", tagName: "p", children: [{ type: "text", value: "hi" }] },
                { type: "element", tagName: "a", children: [{ type: "text", value: "go!" }] },
            ],
        };
        let total = 0;
        for (let i = 0; i < 600; i++) {
            total += visit(tree);
        }
        // Also test non-objects, null, functions, arrays, dict objects after warming Tier O
        const dictObj = { type: "element", tagName: "a", children: [], extra: 1 };
        delete dictObj.extra;
        const edge = [
            visit(null),
            visit(undefined),
            visit(42),
            visit("str"),
            visit(() => {}),
            visit([]),
            visit(dictObj),
        ].join(":");
        console.log(`${total}|${edge}`);
    "#;
    // p: 10 + 2 = 12, +1 = 13; a: 10 + 3 + 100 = 113, +1 = 114; root: 127; 600 * 127 = 76200
    // dictObj: isParent=true, isElement=true (+10), tagName==="a" (+100) => 110
    run_js_expect(src, "76200|-1:-1:-1:-1:-1:-1:110");
}

#[test]
fn has_own_call_tiero_and_d3_fast_paths() {
    let src = r#"
        const own = Object.prototype.hasOwnProperty;
        // D3-eligible leaf function
        function hasPropD3(obj, k) {
            return own.call(obj, k);
        }
        // Windowed Tier-O function (loop + array literal)
        function countOwn(objs, keys) {
            let n = 0;
            const out = [];
            for (let i = 0; i < objs.length; i++) {
                const o = objs[i];
                for (let j = 0; j < keys.length; j++) {
                    if (own.call(o, keys[j])) n++;
                }
            }
            out.push(n);
            return out[0];
        }
        const proto = { inherited: 1 };
        const a = Object.assign(Object.create(proto), { tag: "div", id: "main" });
        const b = { tag: "p", className: "body" };
        const arr = [10, , 30];
        let d3Hits = 0;
        let winHits = 0;
        for (let i = 0; i < 600; i++) {
            if (hasPropD3(a, "tag")) d3Hits++;
            if (hasPropD3(a, "inherited")) d3Hits += 10000;
            if (hasPropD3(arr, 0) && !hasPropD3(arr, 1)) d3Hits++;
            winHits += countOwn([a, b], ["tag", "id", "inherited", "className"]);
        }
        // Rope key & null receiver TypeError after warming
        const ropeKey = ("cl" + "ass") + ("Na" + "me");
        const ropeHit = hasPropD3(b, ropeKey);
        let threwNull = false;
        try {
            hasPropD3(null, "a");
        } catch (e) {
            threwNull = e instanceof TypeError;
        }
        // Monkey-patching own.call must bypass the fast path
        own.call = () => "patched";
        const patched = hasPropD3(a, "tag");
        delete own.call;
        const restored = hasPropD3(a, "tag");
        console.log(`${d3Hits},${winHits},${ropeHit},${threwNull},${patched},${restored}`);
    "#;
    // d3Hits = 600 * 2 = 1200; winHits = 600 * (2 + 2) = 2400
    run_js_expect(src, "1200,2400,true,true,patched,true");
}

#[test]
fn tiero_shape_edge_and_paired_keyed_reads() {
    let src = r#"
        const NEXT = Symbol("next");
        const END = Symbol("end");

        function makeElem(localName, next, end) {
            return { nodeType: 1, localName, [NEXT]: next, [END]: end };
        }
        function makeText(data, next) {
            return { nodeType: 3, data, [NEXT]: next };
        }
        function makeAttr(name, value, next) {
            return { nodeType: 2, name, value, [NEXT]: next };
        }

        // Mirrors linkedom `getAttributeNode` (D3 + GetPropPoly -> GetPropShape -> StrictEqId -> GetIndex)
        function findAttr(head, target) {
            let next = head[NEXT];
            while (next.nodeType === 2) {
                if (next.name === target) return next.value;
                next = next[NEXT];
            }
            return null;
        }

        // Mirrors linkedom `querySelectorAll` (GetPropPoly -> GetPropShape -> StrictEqAtom -> GetIndex)
        function walkElems(root, matches) {
            let hits = 0;
            let next = root[NEXT];
            const end = root[END];
            while (next !== end) {
                if (next.nodeType === 1 && matches(next)) hits++;
                next = next.nodeType === 1 && next.localName === "template" ? next[END] : next[NEXT];
            }
            return hits;
        }

        const end = { nodeType: 99 };
        const t1 = makeText("hello", end);
        const insideTpl = makeElem("div", t1, t1);
        const tpl = makeElem("template", insideTpl, t1);
        const a2 = makeAttr("data-x", "ok", tpl);
        const a1 = makeAttr("id", "hero", a2);
        const e1 = makeElem("p", a1, end);
        const root = { [NEXT]: e1, [END]: end };

        const matchP = (el) => el.localName === "p";
        let sum = 0;
        for (let i = 0; i < 600; i++) {
            sum += walkElems(root, matchP);
            if (findAttr(e1, "data-x") === "ok") sum++;
            if (findAttr(e1, "missing") === null) sum++;
        }

        // Edge cases after Tier-O + D3 warm-up:
        // 1) Getter on `localName` (miss GetPropShape -> must NOT reuse stale paired r10!)
        // 2) Getter on `nodeType` that mutates `NEXT`
        // 3) Rope string `localName` ("temp" + "late") -> StrictEqAtom cold path
        // 4) Non-string `target` and getter `name` in `findAttr`
        let getterCalls = 0;
        const afterGetter = makeElem("p", end, end);
        const weirdElem = {
            nodeType: 1,
            [NEXT]: afterGetter,
            [END]: end,
            get localName() {
                getterCalls++;
                return "span";
            },
        };
        const ropeTpl = makeElem(("temp" + "la") + "te", makeElem("p", end, end), end);
        const weirdRoot = { [NEXT]: weirdElem, [END]: end };
        const ropeRoot = { [NEXT]: ropeTpl, [END]: end };
        const wHits = walkElems(weirdRoot, matchP);
        const rHits = walkElems(ropeRoot, matchP);

        let attrGetterCalls = 0;
        const weirdAttr = {
            nodeType: 2,
            value: "v2",
            [NEXT]: end,
            get name() {
                attrGetterCalls++;
                return "dyn";
            },
        };
        const weirdHead = { [NEXT]: weirdAttr };
        const gFound = findAttr(weirdHead, "dyn");
        const gMiss = findAttr(weirdHead, "nope");
        const ropeTarget = ("da" + "ta") + "-x";
        const rFound = findAttr(e1, ropeTarget);
        console.log(`${sum},${wHits},${rHits},${getterCalls},${gFound},${gMiss},${attrGetterCalls},${rFound}`);
    "#;
    // sum = 600 * (1 + 1 + 1) = 1800
    // wHits = 1 (afterGetter matches "p"), rHits = 0 (ropeTpl skips inner "p" via END), getterCalls = 2 (matchP + template check)
    // gFound = "v2", gMiss = null, attrGetterCalls = 2, rFound = "ok"
    run_js_expect(src, "1800,1,0,2,v2,null,2,ok");
}

#[test]
fn tiero_d3_multihop_phi_tail_call() {
    let src = r#"
        const trueFunc = () => true;
        function wrap(fn) {
            return (el) => el.nodeType === 1 && fn(el);
        }
        const isDiv = (el) => el.tag === "div";
        const isSpan = (el) => el.tag === "span";
        const wTrue = wrap(trueFunc);
        const wDiv = wrap(isDiv);
        const wSpan = wrap(isSpan);
        const div = { nodeType: 1, tag: "div" };
        const span = { nodeType: 1, tag: "span" };
        const txt = { nodeType: 3, tag: "div" };

        // Warm `wrap` with `trueFunc` first so `trueFunc` inlines with a 2-hop Phi
        let n = 0;
        for (let i = 0; i < 400; i++) {
            if (wTrue(div)) n++;
            if (wTrue(txt)) n += 10000;
        }
        for (let i = 0; i < 600; i++) {
            if (wDiv(div)) n++;
            if (wDiv(span)) n += 10000;
            if (wSpan(span)) n++;
            if (wSpan(txt)) n += 10000;
        }
        // Test dynamic non-D3 fallback through the same wrapper after D3 tail-call compilation
        let side = 0;
        const wEval = wrap((el) => { side++; return el.tag === "div"; });
        const dynRes = wEval(div) && !wEval(span);
        console.log(`${n},${side},${dynRes}`);
    "#;
    // 400 + 600 + 600 = 1600
    run_js_expect(src, "1600,2,true");
}

#[test]
fn tiero_ta_hoist_pinned_set_index_and_for_of_addbag() {
    let src = r#"
        const CRC = new Uint32Array(256);
        for (let i = 0; i < 256; i++) CRC[i] = ((i * 2654435761) >>> 0);

        // Mirrors webforai `crcUpdate` with inlined `push` + charCodeAt + Uint32Array dedup/hoist
        function hashStr(crc, text) {
            let state = crc;
            const push = (b) => { state = CRC[(state ^ b) & 255] ^ (state >>> 8); };
            for (let i = 0; i < text.length; i++) {
                const c = text.charCodeAt(i);
                if (c < 128) push(c);
                else {
                    push(192 | (c >> 6));
                    push(128 | (c & 63));
                }
            }
            return state >>> 0;
        }

        // Mirrors webforai `addBag`: outer for..of + inner Float32Array read/write loop
        function addBag(table, tokens, out, offset) {
            const width = table.cols;
            const inv = 1 / tokens.length;
            for (const tok of tokens) {
                const base = tok * width;
                for (let k = 0; k < width; k++) {
                    out[offset + k] += table.values[base + k] * inv;
                }
            }
        }

        // Mirrors webforai `scoreBlocksNeural` / `runGru` Math + Float32Array pinned store loop
        function reluScale(src, dst, n) {
            for (let k = 0; k < n; k++) {
                dst[k] = Math.max(0, Math.tanh(src[k]));
            }
        }

        const table = { cols: 8, values: new Float32Array(32) };
        for (let i = 0; i < 32; i++) table.values[i] = (i - 10) * 0.25;
        const out = new Float32Array(16);
        const dst = new Float32Array(16);
        const tokens = [0, 1, 2, 3];

        let h = 0;
        for (let i = 0; i < 400; i++) {
            h = hashStr(0xffffffff, "hello");
            out.fill(0);
            addBag(table, tokens, out, 4);
            reluScale(out, dst, 12);
        }
        // Verify non-TypedArray plain Array fallback still works through the same hoisted functions
        const plainOut = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        addBag({ cols: 4, values: [1, 2, 3, 4, 5, 6, 7, 8] }, [0, 1], plainOut, 2);
        console.log(`${h}|${out[4].toFixed(2)},${out[11].toFixed(2)}|${dst[4].toFixed(3)},${dst[11].toFixed(3)}|${plainOut.slice(2, 6).join(",")}`);
    "#;
    // out[4] = avg(-2.5, -0.5, 1.5, 3.5) = 0.50; out[11] = avg(-0.75, 1.25, 3.25, 5.25) = 2.25
    // tanh(0.5) = 0.462117 -> 0.462; tanh(2.25) = 0.978026 -> 0.978
    // plainOut[2..6] = [3, 4, 5, 6]
    let expected_crc = {
        let mut tbl = [0u32; 256];
        for (i, slot) in tbl.iter_mut().enumerate() {
            *slot = (i as u32).wrapping_mul(2654435761);
        }
        let mut s: u32 = 0xffff_ffff;
        for b in b"hello" {
            s = tbl[((s ^ u32::from(*b)) & 255) as usize] ^ (s >> 8);
        }
        s
    };
    let expected = format!("{expected_crc}|0.50,2.25|0.462,0.978|3,4,5,6");
    run_js_expect(src, &expected);
}

#[test]
fn tiero_strict_eq_h_proven_str_fast_path() {
    let src = r#"
        function checkTag(raw, target) {
            const lower = raw.toLowerCase();
            return lower === target;
        }
        const f = () => {};
        let hits = 0;
        for (let i = 0; i < 600; i++) {
            if (checkTag("DIV", "div")) hits++;
            if (checkTag("SPAN", "div")) hits += 10000;
            if (checkTag("p", "p")) hits++;
            if (checkTag("LONG_ELEMENT_NAME", "long_element_name")) hits++;
        }
        const rope = ("di" + "v");
        const r1 = checkTag("DIV", rope);
        const r2 = checkTag("DIV", f);
        const r3 = checkTag("DIV", null);
        const r4 = checkTag("DIV", 42);
        const r5 = checkTag("a\0", "a");
        console.log(`${hits},${r1},${r2},${r3},${r4},${r5}`);
    "#;
    // hits = 600 * 3 = 1800
    run_js_expect(src, "1800,true,false,false,false,false");
}

#[test]
fn wave89_global_string_regex_prefilter_frozen_fns_iter_to_array_and_obj_create() {
    let src = r####"
        // 1. GlobalFn::String in Tier-O (hot + cold branch + Symbol + overridden)
        function fmt(x, flag) {
            if (flag) return String(x);
            return x + 1;
        }
        let sSum = 0;
        for (let i = 0; i < 500; i++) sSum += fmt(i, false);
        const s1 = fmt(42, true);
        const s2 = fmt(Symbol("k"), true);

        // 2. RegExpAsciiPrefilter MustStartLut & quantified ^-prefix (markdownEscapes + edge cases)
        const reEq = /^(=+)/g;
        const reH = /^(#{1,6}) /g;
        const reNum = /^(\d+)\. /g;
        const reMulti = /^(\d+)\. /gm;
        const reCi = /^([a-z]+):/i;
        function esc(s) {
            return s.replace(reEq, "\\$1").replace(reH, "\\$1 ").replace(reNum, "$1\\. ");
        }
        let nomatch = 0;
        for (let i = 0; i < 600; i++) {
            const p = "Hello world. Foo = bar # baz 123. ";
            if (esc(p) === p) nomatch++;
        }
        const e1 = esc("==title");
        const e2 = esc("### head");
        const e3 = esc("42. item");
        const e4 = "a\n7. b".replace(reMulti, "$1\\. ");
        const e5 = "FOO:bar".replace(reCi, "$1=");
        const e6 = esc("");

        // 3. Frozen / non-extensible function export tables folded to ConstTagged + StrictEqBits
        const ns = Object.freeze({
            trueFunc: function trueFunc() { return true; },
            falseFunc: function falseFunc() { return false; },
        });
        function checkNs(fn) {
            if (fn === ns.falseFunc) return 0;
            if (fn === ns.trueFunc) return 1;
            return fn() ? 2 : 3;
        }
        let nsSum = 0;
        for (let i = 0; i < 600; i++) {
            nsSum += checkNs(ns.falseFunc) + checkNs(ns.trueFunc);
        }
        // Non-extensible but writable table must deopt on overwrite
        const mutNs = Object.preventExtensions({
            f: function () { return 10; },
            g: function () { return 20; },
        });
        function callMut(k) { return k ? mutNs.f() : mutNs.g(); }
        let mSum = 0;
        for (let i = 0; i < 400; i++) mSum += callMut(true);
        mutNs.f = function () { return 99; };
        const mAfter = callMut(true);

        // 4. Inline Op::IterToArray (plain dense array, arguments, own @@iterator, subclass)
        function take2(xs) {
            const [a, b] = xs;
            return a + b;
        }
        let itSum = 0;
        for (let i = 0; i < 600; i++) itSum += take2([i, 1]);
        function testArgs() { return take2(arguments); }
        const itArgs = testArgs(10, 20);
        const customArr = [1, 2];
        customArr[Symbol.iterator] = function* () { yield 70; yield 7; };
        const itCustom = take2(customArr);
        class SubArr extends Array {}
        const sa = new SubArr();
        sa.push(30, 4);
        const itSub = take2(sa);

        // 5. Object.create(null) pooled allocation + writes + null proto
        let nullOk = 0;
        for (let i = 0; i < 600; i++) {
            const d = Object.create(null);
            d.a = i;
            if (Object.getPrototypeOf(d) === null && d.a === i && !("toString" in d)) nullOk++;
        }

        // 6. Loop-invariant GetPropShape LICM split with 0-iter and shape/getter change
        function sumProp(box, n) {
            let acc = 0;
            for (let i = 0; i < n; i++) acc += box.vals[i];
            return acc;
        }
        const b1 = { vals: new Float32Array([1, 2, 3, 4]) };
        let sp = 0;
        for (let i = 0; i < 500; i++) sp += sumProp(b1, 4);
        const sp0 = sumProp(null, 0);
        let gCalls = 0;
        const bGet = { get vals() { gCalls++; return [5, 6]; } };
        const spGet = sumProp(bGet, 2);

        console.log(`${sSum},${s1},${s2}|${nomatch},${e1},${e2},${e3},${e4.replace("\n","/")},${e5},${e6 === ""}|${nsSum},${mSum},${mAfter}|${itSum},${itArgs},${itCustom},${itSub}|${nullOk}|${sp},${sp0},${spGet},${gCalls}`);
    "####;
    // sSum = sum(1..=500) = 125250
    // itSum = sum(1..=600) = 180300
    // sp = 500 * 10 = 5000, spGet = 11, gCalls = 2
    run_js_expect(
        src,
        "125250,42,Symbol(k)|600,\\==title,\\### head,42\\. item,a/7\\. b,FOO=bar,true|600,4000,99|180300,30,77,34|600|5000,0,11,2",
    );
}

#[test]
fn wave10_es5_proto_poly_bind_and_str_eq() {
    let src = r####"
        // 1. Zero-deopt 0-arg Function.prototype.bind(thisArg) + chained .bind(a).bind(b)
        const svc = {
            prefix: "[",
            suffix: "]",
            wrap(s) { return this.prefix + s + this.suffix; }
        };
        const bound1 = svc.wrap.bind(svc);
        const other = { prefix: "<", suffix: ">" };
        // Innermost bind's `this` wins per ES spec.
        const bound2 = bound1.bind(other);
        const boundStrict = (function () { "use strict"; return this; }).bind(null);
        function callBound(fn, x) { return fn(x); }
        let bOk = 0;
        for (let i = 0; i < 600; i++) {
            if (callBound(bound1, "x") === "[x]" && callBound(bound2, "y") === "[y]") bOk++;
        }
        const bStrictNull = boundStrict() === null;

        // 2. ES5 prototype `in` operator (KSM_ES5_PROTO) across sibling prototypes + invalidation
        function BaseHas() {}
        BaseHas.prototype.getAttribute = function () { return 1; };
        function SibA() { this.k = 1; }
        SibA.prototype = Object.create(BaseHas.prototype);
        function SibB() { this.k = 2; }
        SibB.prototype = Object.create(BaseHas.prototype);
        SibB.prototype.extra = 42;
        function SibNo() { this.k = 3; }
        SibNo.prototype = Object.create(Object.prototype);
        function hasGetAttr(o) { return ("getAttribute" in o) ? 1 : 0; }
        function hasExtra(o) { return ("extra" in o) ? 1 : 0; }
        const ha = new SibA(), hb = new SibB(), hn = new SibNo();
        let hasSum = 0;
        for (let i = 0; i < 600; i++) {
            hasSum += hasGetAttr(ha) + hasGetAttr(hb) + hasGetAttr(hn) + hasExtra(ha) + hasExtra(hb);
        }
        delete BaseHas.prototype.getAttribute;
        const hasAfterDel = hasGetAttr(ha) + hasGetAttr(hb);
        Object.defineProperty(BaseHas.prototype, "getAttribute", { value: function () { return 2; }, configurable: true });
        const hasAfterDef = hasGetAttr(ha);
        Object.setPrototypeOf(ha, Object.prototype);
        const hasAfterSetProto = hasGetAttr(ha);
        ha.getAttribute = 99;
        const hasAfterOwn = hasGetAttr(ha);

        // 3. Deep 6-hop ES5 prototype hierarchy (Domino-style) exercising:
        //    - ProtoGetterPoly + 1-hop 3-op forwarding getter (nodeName -> tagName)
        //    - Lazy partial-inline getter (`if (this._tagName === undefined)` -> ChainDeepMiss)
        //    - >10 distinct receiver shapes & >10 distinct subclass prototypes (O(1) memo fallback)
        //    - 6-hop deep getter (ChainDeepAcc) & inherited primitive/heap data (ProtoDataPoly)
        //    - ProtoMethodPoly + nested ES5 getter inside inlined callee (findRule -> filterValue)
        //    - StrictEqHSlow pinned-length fast path (>8B vs 1..8B non-atom)
        function L0() {}
        Object.defineProperty(L0.prototype, "deepFlag", {
            get: function () { return this._deep || "D0"; },
            configurable: true,
        });
        function L1() {} L1.prototype = Object.create(L0.prototype);
        function L2() {} L2.prototype = Object.create(L1.prototype);
        L2.prototype.nodeType = 1;
        L2.prototype.sharedMeta = { tag: "M1" };
        function L3() {} L3.prototype = Object.create(L2.prototype);
        Object.defineProperty(L3.prototype, "tagName", {
            get: function tagName() {
                if (this._tagName === undefined) {
                    this._tagName = this.localName.toUpperCase();
                }
                return this._tagName;
            },
            configurable: true,
        });
        Object.defineProperty(L3.prototype, "nodeName", {
            get: function () { return this.tagName; },
            configurable: true,
        });
        L3.prototype.getAttr = function (k) { return this._attrs ? this._attrs[k] : null; };
        function L4() {} L4.prototype = Object.create(L3.prototype);

        // Create 12 distinct subclass prototypes + 12 distinct receiver shapes
        const subs = [];
        const tags = ["div", "p", "span", "a", "h1", "h2", "ul", "li", "pre", "code", "section", "blockquote"];
        for (let s = 0; s < 12; s++) {
            const C = function () {};
            C.prototype = Object.create(L4.prototype);
            subs.push(C);
        }
        const nodes = [];
        for (let i = 0; i < 24; i++) {
            const n = new subs[i % 12]();
            n.localName = tags[i % 12];
            // Distinct shapes via unique dynamic property per subclass
            n["s" + (i % 12)] = i;
            if (i % 2 === 0) n._attrs = { id: "id" + i };
            // Leave half without _tagName initially to exercise ChainDeepMiss + lazy fill
            if (i < 12) n._tagName = tags[i % 12].toUpperCase();
            nodes.push(n);
        }
        // Non-Element sibling node (Text-like, different prototype + data nodeName)
        function TextNode() { this.localName = ""; }
        TextNode.prototype = Object.create(L1.prototype);
        TextNode.prototype.nodeName = "#text";
        TextNode.prototype.nodeType = 3;
        const txtNode = new TextNode();

        function filterValue(rule, node) {
            const f = rule.filter;
            if (typeof f === "string") {
                if (f === node.nodeName.toLowerCase()) return true;
            } else if (Array.isArray(f)) {
                if (f.indexOf(node.nodeName.toLowerCase()) > -1) return true;
            }
            return false;
        }
        function findRule(rules, node) {
            for (let i = 0; i < rules.length; i++) {
                if (filterValue(rules[i], node)) return rules[i].id;
            }
            return -1;
        }
        function readAll(n) {
            const nn = n.nodeName;
            const nt = n.nodeType;
            const df = n.deepFlag;
            const mt = n.sharedMeta ? n.sharedMeta.tag : "none";
            const id = n.getAttr ? n.getAttr("id") : null;
            return (nn === "BLOCKQUOTE" ? 10 : 1) + nt + (df === "D0" ? 1 : 0) + (mt === "M1" ? 1 : 0) + (id ? 1 : 0);
        }
        const rules = [
            { id: 1, filter: "blockquote" },
            { id: 2, filter: "figcaption" },
            { id: 3, filter: ["h1", "h2", "h3"] },
            { id: 4, filter: "section" },
            { id: 5, filter: "p" },
        ];
        let ruleSum = 0, readSum = 0;
        for (let iter = 0; iter < 80; iter++) {
            for (let i = 0; i < nodes.length; i++) {
                ruleSum += findRule(rules, nodes[i]);
                readSum += readAll(nodes[i]);
            }
            ruleSum += findRule(rules, txtNode);
            readSum += readAll(txtNode);
        }
        // Verify invalidation paths:
        // (a) Writable prototype method overwrite (`check_slot_addr`)
        L3.prototype.getAttr = function () { return "OVER"; };
        const mOver = nodes[0].getAttr("id");
        // (b) Inherited heap data live mutation (`Op::LoadProtoSlot`)
        L2.prototype.sharedMeta = { tag: "M2" };
        const dataOver = readAll(nodes[0]);
        // (c) Own property shadowing on receiver (must use defineProperty over getter-only proto)
        Object.defineProperty(nodes[1], "nodeName", { value: "CUSTOM", configurable: true });
        const shadowName = nodes[1].nodeName;
        // (d) Getter redefinition via Object.defineProperty (`chain_epoch` bump)
        Object.defineProperty(L3.prototype, "nodeName", { get: function () { return "REDEF"; }, configurable: true });
        const redefName = nodes[0].nodeName;

        console.log(`${bOk},${bStrictNull}|${hasSum},${hasAfterDel},${hasAfterDef},${hasAfterSetProto},${hasAfterOwn}|${ruleSum},${readSum},${mOver},${dataOver},${shadowName},${redefName}`);
    "####;
    // bOk = 600, bStrictNull = true
    // hasSum: per iter ha(1)+hb(1)+hn(0)+extra_ha(0)+extra_hb(1) = 3 * 600 = 1800
    // hasAfterDel = 0, hasAfterDef = 1, hasAfterSetProto = 0, hasAfterOwn = 1
    // Per iter over 24 nodes:
    //   rule hits per 12 tags: p(5), h1(3), h2(3), section(4), blockquote(1) = 16, remaining 7 tags return -1 => 16-7 = 9 per 12 => 18 per 24, plus txtNode(-1) = 17 => 17 * 80 = 1360
    //   readAll per 24 nodes:
    //     base: 22*(1) + 2*(10) = 42 (nn) + 24*1 (nt) + 24*1 (df) + 24*1 (mt) + 12*1 (id on even) = 126
    //     txtNode: nn(1) + nt(3) + df(1) + mt(0) + id(0) = 5
    //     total per iter = 131 => 131 * 80 = 10480
    // mOver = "OVER"
    // dataOver on nodes[0] (div, even, sharedMeta="M2", getAttr="OVER"): 1 + 1 + 1 + 0 + 1 = 4
    // shadowName = "CUSTOM", redefName = "REDEF"
    run_js_expect(
        src,
        "600,true|1800,0,1,0,1|1360,10480,OVER,4,CUSTOM,REDEF",
    );
}
