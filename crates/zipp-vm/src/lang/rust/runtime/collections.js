/* ZIPP Rust runtime — String/&str, char, numbers, Option, Result, Vec/slice,
 * Iterator adapters/consumers, HashMap/BTreeMap (with Entry API), HashSet/BTreeSet,
 * VecDeque, BinaryHeap, Range, and unified method/associated-function dispatch. Apache-2.0.
 */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const deref = rt.deref;
    const strVal = rt.strVal;
    const eq = rt.eq;
    const cmpVal = rt.cmpVal;
    const cloneVal = rt.cloneVal;
    const mapKeyOf = rt.mapKeyOf;
    const ITER_DONE = R.ITER_DONE;
    const Some = R.Some;
    const None = R.None;
    const Ok = R.Ok;
    const Err = R.Err;

    // ---- Map & Set low-level helpers ----
    function mkMap(ordered) {
        return { __rs: 10, ordered: !!ordered, map: new Map() };
    }
    function mkSet(ordered) {
        return { __rs: 11, ordered: !!ordered, set: new Map() };
    }
    function mapGetRaw(m, k) {
        const e = m.map.get(mapKeyOf(k, m.map));
        return e ? e[1] : undefined;
    }
    function typedNone(valType) {
        return valType ? { __rs: 2, __enum: "Option", __var: "None", __kind: 0, __disc: null, __defaultType: valType } : None;
    }
    function mapGetOpt(m, k) {
        const e = m.map.get(mapKeyOf(k, m.map));
        return e ? Some(e[1]) : typedNone(m.valType);
    }
    function mapSetRaw(m, k, v) {
        const mk = mapKeyOf(k, m.map);
        const prev = m.map.get(mk);
        m.map.set(mk, [prev ? prev[0] : k, v]);
        return prev ? Some(prev[1]) : None;
    }
    // All mutable map references resolve their key at use time. Sharing
    // accessors avoids creating two capturing closures for each update.
    function mapRefGet() { return this.map.get(this.mk)[1]; }
    function mapRefSet(val) { this.map.get(this.mk)[1] = val; }
    function mapRef(m, mk) {
        const cur = m.map.get(mk)[1];
        if (rt.isPlace(cur)) return cur;
        return { __rs: 6, map: m.map, mk: mk, get: mapRefGet, set: mapRefSet };
    }
    rt.mapRef = mapRef;
    // The RHS has already run. For numeric updates no user code can run
    // between reading and writing, so resolve the map entry just once.
    R.addAssignRef = function (ref, rhs, max, ty) {
        if (ref && ref.__rs === 6 && ref.get === mapRefGet) {
            const pair = ref.map.get(ref.mk);
            const sum = typeof pair[1] === "number" && typeof rhs === "number" ? pair[1] + rhs : NaN;
            if (sum <= max && sum >= 0) { pair[1] = sum; return; }
        }
        R.rset(ref, addTyped(R.rget(ref), rhs, ty));
    };
    function addTyped(a, b, ty) {
        a = deref(a); b = deref(b);
        if (ty === "f64") return a + b;
        if (ty === "f32") return Math.fround(a + b);
        return ty ? R.iop("add", a, b, ty) : R.add(a, b);
    }
    function mapEntries(m) {
        const out = Array.from(m.map.values());
        if (m.ordered) out.sort(function (a, b) { return cmpVal(a[0], b[0]); });
        return out;
    }
    function setAddRaw(s, v) {
        const mk = mapKeyOf(v, s.set);
        if (s.set.has(mk)) return false;
        s.set.set(mk, v);
        return true;
    }
    rt.setAddRaw = setAddRaw;
    function setHasRaw(s, k) {
        return s.set.has(mapKeyOf(k, s.set));
    }
    function setItems(s) {
        const out = Array.from(s.set.values());
        if (s.ordered) out.sort(cmpVal);
        return out;
    }
    rt.mkMap = mkMap;
    rt.mkSet = mkSet;
    rt.mapGetRaw = mapGetRaw;
    rt.mapGetOpt = mapGetOpt;
    rt.mapSetRaw = mapSetRaw;
    rt.mapEntries = mapEntries;
    R.listEntries = mapEntries;
    // The [key, value] pair of a key, if there is one.
    R.mapFind = function (m, k) {
        return m.map.get(mapKeyOf(k, m.map));
    };
    R.mapHas = function (m, k) {
        return m.map.has(mapKeyOf(k, m.map));
    };
    R.setHas = function (s, k) {
        return s.set.has(mapKeyOf(k, s.set));
    };
    rt.setHasRaw = setHasRaw;
    rt.setItems = setItems;
    // Items of a set or deque as an array, to read one by one.
    R.listItems = function (v) {
        return v.__rs === 12 ? rt.dequeToArray(v) : setItems(v);
    };

    // ---- Iterators ----
    // Iterator methods that take `&mut self`: they use up part of the range.
    const RANGE_STEPS = new Set([
        "next", "next_back", "nth", "nth_back", "by_ref", "any", "all", "find", "find_map", "position",
        "rfind", "try_fold", "try_for_each"
    ]);
    function mkIter(nextFn) {
        return { __rs: 8, next: nextFn };
    }
    rt.mkIter = mkIter;

    // The frontend can advance these iterators directly. Both paths use
    // the same cursor, including when a partially consumed iterator enters
    // a for loop or returns to an adapter after a break.
    function nextArrayItem() {
        return this.cursor < this.items.length ? this.items[this.cursor++] : ITER_DONE;
    }
    function arrayIter(items) {
        return { __rs: 8, next: nextArrayItem, items: items, cursor: 0 };
    }
    rt.arrayIter = arrayIter;
    function charsIter(s, i) {
        const it = mkIter(function () {
            if (i >= s.length) return ITER_DONE;
            const c = R.charAt(s, i);
            i += c.ch.length;
            return c;
        });
        it.asStr = function () { return s.slice(i); };
        it.copy = function () { return charsIter(s, i); };
        return it;
    }
    // A second iterator over what is left. Items that are made on the way are
    // made once and kept until both have seen them.
    function cloneIter(it) {
        if (it.next === nextArrayItem) return arrayIter(it.items.slice(it.cursor));
        if (it.copy) return it.copy();
        const made = [], own = it.next;
        let ended = false;
        const reader = function () {
            let i = 0;
            return function () {
                if (i === made.length && !ended) {
                    const x = own.call(it);
                    if (x === ITER_DONE) ended = true;
                    else made.push(x);
                }
                return i < made.length ? made[i++] : ITER_DONE;
            };
        };
        it.next = reader();
        return mkIter(reader());
    }
    rt.cloneIter = cloneIter;
    // Take from the back: whatever is left is collected once and served from
    // the array by both ends.
    function nextBack(it) {
        if (it.next !== nextArrayItem) {
            it.items = drainIter(it);
            it.cursor = 0;
            it.next = nextArrayItem;
        } else if (!it.owned) {
            it.items = it.items.slice(it.cursor);
            it.cursor = 0;
        }
        it.owned = true;
        return it.cursor < it.items.length ? it.items.pop() : ITER_DONE;
    }

    function intoIter(v) {
        const raw = v;
        v = deref(v);
        if (v && v.__rs === 8) return v;
        if (v && v.__rs === 7) return arrayIter(v.items);
        if (v && v.__rs === 12) {
            let i = 0;
            const n = v.len, b = v.buf, m = b.length - 1, h = v.head;
            return mkIter(function () {
                if (i >= n) return ITER_DONE;
                return b[(h + i++) & m];
            });
        }
        if (v && v.__rs === 13) {
            return arrayIter(v.items);
        }
        if (v && v.__rs === 9) {
            // Range / RangeInclusive (supports numbers, BigInt, and char!)
            if (v.start && v.start.__rs === 5) {
                let cur = v.start.cp;
                const end = v.end ? v.end.cp : 0x10FFFF;
                const inc = v.inclusive;
                return mkIter(function () {
                    if (inc ? cur > end : cur >= end) return ITER_DONE;
                    return R.mkChar(cur++);
                });
            }
            if (typeof v.start === "bigint" || typeof v.end === "bigint") {
                let cur = v.start === null ? 0n : BigInt(v.start);
                const end = v.end === null ? null : BigInt(v.end);
                const inc = v.inclusive;
                return mkIter(function () {
                    if (end !== null && (inc ? cur > end : cur >= end)) return ITER_DONE;
                    const out = rt.canon(cur);
                    cur += 1n;
                    return out;
                });
            }
            let cur = v.start === null ? 0 : Number(v.start);
            const end = v.end === null ? Infinity : Number(v.end);
            const inc = v.inclusive;
            return mkIter(function () {
                if (inc ? cur > end : cur >= end) return ITER_DONE;
                return cur++;
            });
        }
        if (v && v.__rs === 10) {
            const entries = mapEntries(v);
            let i = 0;
            return mkIter(function () {
                if (i >= entries.length) return ITER_DONE;
                const e = entries[i++];
                return R.mkTuple([e[0], e[1]]);
            });
        }
        if (v && v.__rs === 11) {
            const items = setItems(v);
            let i = 0;
            return mkIter(function () {
                if (i >= items.length) return ITER_DONE;
                return items[i++];
            });
        }
        if (v && v.__rs === 2 && (v.__enum === "Option" || v.__enum === "Result")) {
            let done = v.__var === "None" || v.__var === "Err";
            const item = done ? undefined : v.__data[0];
            return mkIter(function () {
                if (done) return ITER_DONE;
                done = true;
                return item;
            });
        }
        if (v && v.__rs === 15 && v.kind === "tcp_listener") {
            return rt.tcpIncomingIter(v);
        }
        if (v && v.__rs === 1) {
            const fn = rt.lookupUserMethod(v.__type, "into_iter") || rt.lookupUserMethod(v.__type, "next");
            if (fn) {
                if (rt.lookupUserMethod(v.__type, "into_iter")) return intoIter(fn(raw));
                return mkIter(function () {
                    const r = fn(raw);
                    if (r && r.__rs === 2 && r.__var === "Some") return r.__data[0];
                    return ITER_DONE;
                });
            }
        }
        R.panic("value is not iterable: " + rt.fmtDebug(v));
    }
    R.intoIter = intoIter;
    R.iterNext = function (it) {
        return it.next();
    };

    function drainIter(it) {
        const out = [];
        for (;;) {
            const x = it.next();
            if (x === ITER_DONE) break;
            out.push(x);
        }
        return out;
    }

    function callIterMethod(it, name, args, typeArgs) {
        switch (name) {
            case "clone": return cloneIter(it);
            case "next": {
                const x = it.next();
                return x === ITER_DONE ? None : Some(x);
            }
            case "map": {
                const f = args[0];
                return mkIter(function () {
                    const x = it.next();
                    return x === ITER_DONE ? ITER_DONE : f(x);
                });
            }
            case "filter": {
                const f = args[0];
                return mkIter(function () {
                    for (;;) {
                        const x = it.next();
                        if (x === ITER_DONE) return ITER_DONE;
                        if (deref(f(x))) return x;
                    }
                });
            }
            case "filter_map": {
                const f = args[0];
                return mkIter(function () {
                    for (;;) {
                        const x = it.next();
                        if (x === ITER_DONE) return ITER_DONE;
                        const r = deref(f(x));
                        if (r && r.__rs === 2 && r.__var === "Some") return r.__data[0];
                    }
                });
            }
            case "flat_map": {
                const f = args[0];
                let inner = null;
                return mkIter(function () {
                    for (;;) {
                        if (inner) {
                            const y = inner.next();
                            if (y !== ITER_DONE) return y;
                            inner = null;
                        }
                        const x = it.next();
                        if (x === ITER_DONE) return ITER_DONE;
                        inner = intoIter(f(x));
                    }
                });
            }
            case "flatten": {
                let inner = null;
                return mkIter(function () {
                    for (;;) {
                        if (inner) {
                            const y = inner.next();
                            if (y !== ITER_DONE) return y;
                            inner = null;
                        }
                        const x = it.next();
                        if (x === ITER_DONE) return ITER_DONE;
                        inner = intoIter(x);
                    }
                });
            }
            case "enumerate": {
                let idx = 0;
                return mkIter(function () {
                    const x = it.next();
                    if (x === ITER_DONE) return ITER_DONE;
                    return R.mkTuple([idx++, x]);
                });
            }
            case "zip": {
                const other = intoIter(args[0]);
                return mkIter(function () {
                    const a = it.next();
                    if (a === ITER_DONE) return ITER_DONE;
                    const b = other.next();
                    if (b === ITER_DONE) return ITER_DONE;
                    return R.mkTuple([a, b]);
                });
            }
            case "chain": {
                const other = intoIter(args[0]);
                let firstDone = false;
                return mkIter(function () {
                    if (!firstDone) {
                        const a = it.next();
                        if (a !== ITER_DONE) return a;
                        firstDone = true;
                    }
                    return other.next();
                });
            }
            case "take": {
                let rem = Number(deref(args[0]));
                return mkIter(function () {
                    if (rem <= 0) return ITER_DONE;
                    rem--;
                    return it.next();
                });
            }
            case "skip": {
                let rem = Number(deref(args[0]));
                return mkIter(function () {
                    while (rem > 0) {
                        rem--;
                        if (it.next() === ITER_DONE) return ITER_DONE;
                    }
                    return it.next();
                });
            }
            case "take_while": {
                const f = args[0];
                let stopped = false;
                return mkIter(function () {
                    if (stopped) return ITER_DONE;
                    const x = it.next();
                    if (x === ITER_DONE || !deref(f(x))) { stopped = true; return ITER_DONE; }
                    return x;
                });
            }
            case "skip_while": {
                const f = args[0];
                let skipping = true;
                return mkIter(function () {
                    for (;;) {
                        const x = it.next();
                        if (x === ITER_DONE) return ITER_DONE;
                        if (skipping) {
                            if (deref(f(x))) continue;
                            skipping = false;
                        }
                        return x;
                    }
                });
            }
            case "step_by": {
                const step = Number(deref(args[0]));
                if (step <= 0) R.panic("step_by(0)");
                let first = true;
                return mkIter(function () {
                    if (first) { first = false; return it.next(); }
                    for (let i = 1; i < step; i++) {
                        if (it.next() === ITER_DONE) return ITER_DONE;
                    }
                    return it.next();
                });
            }
            case "rev": {
                if (it.next === nextArrayItem) return arrayIter(it.items.slice(it.cursor).reverse());
                return arrayIter(drainIter(it).reverse());
            }
            case "next_back": {
                const x = nextBack(it);
                return x === ITER_DONE ? None : Some(x);
            }
            case "nth_back": {
                for (let i = Number(deref(args[0])); i > 0; i--) if (nextBack(it) === ITER_DONE) return None;
                const x = nextBack(it);
                return x === ITER_DONE ? None : Some(x);
            }
            case "rfind": {
                for (let x = nextBack(it); x !== ITER_DONE; x = nextBack(it)) if (deref(args[0](x))) return Some(x);
                return None;
            }
            case "rfold": {
                let acc = args[0];
                for (let x = nextBack(it); x !== ITER_DONE; x = nextBack(it)) acc = args[1](acc, x);
                return acc;
            }
            case "len": case "size_hint": {
                const left = it.next === nextArrayItem ? it.items : drainIter(it);
                if (it.next !== nextArrayItem) { it.items = left; it.cursor = 0; it.next = nextArrayItem; it.owned = true; }
                const n = left.length - it.cursor;
                return name === "len" ? n : R.mkTuple([n, Some(n)]);
            }
            case "by_ref": return it;
            case "to_string": return R.mkString(rt.fmtDisplay(it));
            case "as_str": return it.asStr ? it.asStr() : R.panic("unknown Iterator method `as_str`");
            case "map_while": {
                const f = args[0];
                let done = false;
                return mkIter(function () {
                    const x = done ? ITER_DONE : it.next();
                    if (x === ITER_DONE) return x;
                    const r = deref(f(x));
                    if (r.__var === "Some") return r.__data[0];
                    done = true;
                    return ITER_DONE;
                });
            }
            case "next_if": case "next_if_eq": {
                const p = it.peek();
                if (p.__var === "None") return None;
                const ok = name === "next_if" ? deref(args[0](p.__data[0])) : eq(p.__data[0], args[0]);
                return ok ? Some(it.next()) : None;
            }
            case "eq": case "ne": case "cmp": case "partial_cmp": case "lt": case "le": case "gt": case "ge": {
                const a = { __rs: 7, items: drainIter(it) }, b = { __rs: 7, items: drainIter(intoIter(args[0])) };
                if (name === "eq") return eq(a, b);
                if (name === "ne") return !eq(a, b);
                if (name === "cmp") return rt.mkOrdering(cmpVal(a, b));
                const c = rt.partialCmp(a, b);
                if (name === "partial_cmp") return c === null ? None : Some(rt.mkOrdering(c));
                return c !== null && (name === "lt" ? c < 0 : name === "le" ? c <= 0 : name === "gt" ? c > 0 : c >= 0);
            }
            case "is_sorted": {
                let last = it.next();
                for (let x = it.next(); last !== ITER_DONE && x !== ITER_DONE; x = it.next()) {
                    const c = rt.partialCmp(last, x);
                    if (c === null || c > 0) return false;
                    last = x;
                }
                return true;
            }
            case "cycle": {
                const buf = [];
                let filled = false;
                let i = 0;
                return mkIter(function () {
                    if (!filled) {
                        const x = it.next();
                        if (x !== ITER_DONE) { buf.push(x); return x; }
                        filled = true;
                        if (buf.length === 0) return ITER_DONE;
                    }
                    const out = buf[i];
                    i = (i + 1) % buf.length;
                    return out;
                });
            }
            case "inspect": {
                const f = args[0];
                return mkIter(function () {
                    const x = it.next();
                    if (x === ITER_DONE) return ITER_DONE;
                    f(x);
                    return x;
                });
            }
            case "cloned":
            case "copied":
                return mkIter(function () {
                    const x = it.next();
                    return x === ITER_DONE ? ITER_DONE : cloneVal(x);
                });
            case "fuse":
                return it;
            case "peekable": {
                let hasPeek = false;
                let peekVal = ITER_DONE;
                const p = mkIter(function () {
                    if (hasPeek) { hasPeek = false; return peekVal; }
                    return it.next();
                });
                p.peek = function () {
                    if (!hasPeek) { peekVal = it.next(); hasPeek = true; }
                    return peekVal === ITER_DONE ? None : Some(peekVal);
                };
                return p;
            }
            case "peek":
                return it.peek ? it.peek() : None;
            case "collect": return collectInto(it, rt.parseTy(typeArgs && typeArgs[0] ? typeArgs[0] : "Vec"));
            case "sum": return total(it, "add", 0, typeArgs && typeArgs[0]);
            case "product": return total(it, "mul", 1, typeArgs && typeArgs[0]);
            case "count": {
                let c = 0;
                while (it.next() !== ITER_DONE) c++;
                return c;
            }
            case "last": {
                let last = ITER_DONE;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    last = x;
                }
                return last === ITER_DONE ? None : Some(last);
            }
            case "nth": {
                const idx = Number(deref(args[0]));
                for (let i = 0; i < idx; i++) {
                    if (it.next() === ITER_DONE) return None;
                }
                const x = it.next();
                return x === ITER_DONE ? None : Some(x);
            }
            case "fold": {
                let acc = args[0];
                const f = args[1];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    acc = f(acc, x);
                }
                return acc;
            }
            case "reduce": {
                const f = args[0];
                let acc = it.next();
                if (acc === ITER_DONE) return None;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    acc = f(acc, x);
                }
                return Some(acc);
            }
            case "for_each": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    f(x);
                }
                return undefined;
            }
            case "any": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return false;
                    if (deref(f(x))) return true;
                }
            }
            case "all": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return true;
                    if (!deref(f(x))) return false;
                }
            }
            case "find": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return None;
                    if (deref(f(x))) return Some(x);
                }
            }
            case "find_map": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return None;
                    const r = deref(f(x));
                    if (r && r.__rs === 2 && r.__var === "Some") return r;
                }
            }
            case "position": {
                const f = args[0];
                let i = 0;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return None;
                    if (deref(f(x))) return Some(i);
                    i++;
                }
            }
            case "max": {
                let best = it.next();
                if (best === ITER_DONE) return None;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    if (cmpVal(x, best) >= 0) best = x;
                }
                return Some(best);
            }
            case "min": {
                let best = it.next();
                if (best === ITER_DONE) return None;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    if (cmpVal(x, best) < 0) best = x;
                }
                return Some(best);
            }
            case "max_by_key": {
                const f = args[0];
                let best = it.next();
                if (best === ITER_DONE) return None;
                let bestK = f(best);
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const k = f(x);
                    if (cmpVal(k, bestK) >= 0) { best = x; bestK = k; }
                }
                return Some(best);
            }
            case "min_by_key": {
                const f = args[0];
                let best = it.next();
                if (best === ITER_DONE) return None;
                let bestK = f(best);
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const k = f(x);
                    if (cmpVal(k, bestK) < 0) { best = x; bestK = k; }
                }
                return Some(best);
            }
            case "max_by": {
                const f = args[0];
                let best = it.next();
                if (best === ITER_DONE) return None;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const ord = deref(f(best, x));
                    if (ord && ord.__rs === 2 && ord.__var !== "Greater") best = x;
                }
                return Some(best);
            }
            case "min_by": {
                const f = args[0];
                let best = it.next();
                if (best === ITER_DONE) return None;
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const ord = deref(f(best, x));
                    if (ord && ord.__rs === 2 && ord.__var === "Greater") best = x;
                }
                return Some(best);
            }
            case "rposition": {
                const f = args[0];
                const all = drainIter(it);
                for (let i = all.length - 1; i >= 0; i--) {
                    if (deref(f(all[i]))) return Some(i);
                }
                return None;
            }
            case "try_fold": {
                let acc = args[0], opt = typeArgs && typeArgs[0] && typeArgs[0].indexOf("Option") === 0;
                const f = args[1];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return opt ? Some(acc) : Ok(acc);
                    const r = deref(f(acc, x));
                    if (r && r.__rs === 2 && (r.__var === "Err" || r.__var === "None")) return r;
                    if (r && r.__rs === 2) opt = r.__var === "Some";
                    acc = r && r.__rs === 2 ? r.__data[0] : r;
                }
            }
            case "try_for_each": {
                const f = args[0];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) return Ok(undefined);
                    const r = deref(f(x));
                    if (r && r.__rs === 2 && (r.__var === "Err" || r.__var === "None")) return r;
                }
            }
            case "scan": {
                const state = R.mkRef(args[0]);
                const f = args[1];
                return mkIter(function () {
                    const x = it.next();
                    if (x === ITER_DONE) return ITER_DONE;
                    const r = deref(f(state, x));
                    return (r && r.__rs === 2 && r.__var === "Some") ? r.__data[0] : ITER_DONE;
                });
            }
            case "partition": {
                const f = args[0];
                const left = [], right = [];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    if (deref(f(x))) left.push(x); else right.push(x);
                }
                return pairOf(left, right, typeArgs);
            }
            case "unzip": {
                const left = [], right = [];
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const t = deref(x);
                    left.push(t.__items[0]);
                    right.push(t.__items[1]);
                }
                return pairOf(left, right, typeArgs);
            }
            case "into_iter":
                return it;
        }
        R.panic("unknown Iterator method `" + name + "`");
    }

    // The two collections that `unzip` and `partition` give, by their types.
    function pairOf(left, right, typeArgs) {
        const t = rt.parseTy(typeArgs && typeArgs[0] || ""), of = t.n === "(" ? t.a : [];
        return R.mkTuple([left, right].map(function (items, i) {
            return of[i] && of[i].n !== "Vec" ? collectInto(arrayIter(items), of[i]) : { __rs: 7, items: items };
        }));
    }
    rt.collectInto = collectInto;
    // Build the collection `t` from an iterator.
    function collectInto(it, t) {
        const inner = t.a.length ? t.a[0] : { n: "Vec", a: [] };
        const own = rt.lookupTraitMethod("FromIterator", t.n, "from_iter");
        if (own) return own(it);
        switch (t.n) {
            case "String": {
                let s = "";
                for (let x = it.next(); x !== ITER_DONE; x = it.next()) s += strVal(x);
                return R.mkString(s);
            }
            case "HashMap": case "BTreeMap": {
                const m = mkMap(t.n === "BTreeMap");
                for (let x = it.next(); x !== ITER_DONE; x = it.next()) {
                    const pair = deref(x);
                    if (pair && pair.__rs === 3) mapSetRaw(m, pair.__items[0], pair.__items[1]);
                }
                return m;
            }
            case "HashSet": case "BTreeSet": {
                const s = mkSet(t.n === "BTreeSet");
                for (let x = it.next(); x !== ITER_DONE; x = it.next()) setAddRaw(s, x);
                return s;
            }
            case "VecDeque": return rt.mkDeque(drainIter(it));
            case "BinaryHeap": {
                const h = { __rs: 13, items: [] };
                for (let x = it.next(); x !== ITER_DONE; x = it.next()) callHeapMethod(h, "push", [x]);
                return h;
            }
            case "Box": case "Rc": case "Arc": return collectInto(it, inner);
            case "Result": case "Option": {
                // Stops at the first `Err` or `None` and returns that.
                let stop = null;
                const good = mkIter(function () {
                    const x = stop ? ITER_DONE : it.next();
                    if (x === ITER_DONE) return x;
                    const r = deref(x);
                    if (r.__var === "Err" || r.__var === "None") { stop = r; return ITER_DONE; }
                    return r.__data[0];
                });
                const got = inner.n === "(" ? (drainIter(good), undefined) : collectInto(good, inner);
                return stop || (t.n === "Result" ? Ok(got) : Some(got));
            }
        }
        return { __rs: 7, items: drainIter(it) };
    }
    function total(it, op, start, type) {
        const t = rt.parseTy(type || "");
        if (t.n === "Option" || t.n === "Result") {
            let stop = null;
            const good = mkIter(function () {
                const x = stop ? ITER_DONE : it.next();
                if (x === ITER_DONE) return x;
                const r = deref(x);
                if (r.__var === "Err" || r.__var === "None") { stop = r; return ITER_DONE; }
                return r.__data[0];
            });
            const sum = total(good, op, start, t.a[0] && t.a[0].n);
            return stop || (t.n === "Result" ? Ok(sum) : Some(sum));
        }
        const int = rt.INTS[t.n], add = op === "add";
        const own = int ? null : rt.lookupTraitMethod(add ? "Sum" : "Product", t.n, add ? "sum" : "product");
        if (own) return own(it);
        let acc = start;
        if (t.n === "f64" || t.n === "f32") {
            const single = t.n === "f32";
            // An empty float sum is -0.0 in Rust.
            if (add) acc = -0;
            for (let x = it.next(); x !== ITER_DONE; x = it.next()) {
                const v = deref(x);
                acc = add ? acc + v : acc * v;
                if (single) acc = Math.fround(acc);
            }
            return acc;
        }
        if (int) {
            const max = int.bits <= 32 ? Number(int.max) : 9007199254740991;
            const min = int.bits <= 32 ? Number(int.min) : int.signed ? -9007199254740991 : 0;
            for (let x = it.next(); x !== ITER_DONE; x = it.next()) {
                const v = deref(x);
                if (typeof v === "number" && typeof acc === "number") {
                    const r = add ? acc + v : acc * v;
                    if (r <= max && r >= min) { acc = r; continue; }
                }
                acc = R.iop(op, acc, v, t.n);
            }
            return acc;
        }
        let first = true;
        for (let x = it.next(); x !== ITER_DONE; x = it.next()) {
            const v = deref(x);
            if (first && v && v.__rs === 15 && v.kind === "duration" && add) acc = v;
            else acc = add ? R.add(acc, v) : R.mul(acc, v);
            first = false;
        }
        return acc;
    }

    // ---- String / &str methods ----
    function numErr(type, kind, msg) {
        return Err({ __rs: 15, kind: "std_error", type: type, msg: msg, dbg: type + " { kind: " + kind + " }" });
    }
    rt.numErr = numErr;
    // The digits of `s` in `radix` as an integer of type `t`.
    function parseInteger(s, radix, t) {
        const fail = function (kind, msg) { return numErr("ParseIntError", kind, msg); };
        if (s === "") return fail("Empty", "cannot parse integer from empty string");
        const neg = s[0] === "-" && t.signed;
        const digits = neg || s[0] === "+" ? s.slice(1) : s;
        if (digits === "") return fail("InvalidDigit", "invalid digit found in string");
        let small = 0, wide = null;
        for (let i = 0; i < digits.length; i++) {
            let c = digits.charCodeAt(i);
            c = c >= 48 && c <= 57 ? c - 48 : c >= 97 && c <= 122 ? c - 87 : c >= 65 && c <= 90 ? c - 55 : 99;
            if (c >= radix) return fail("InvalidDigit", "invalid digit found in string");
            if (wide === null) {
                const next = small * radix + c;
                if (next <= 9007199254740991) { small = next; continue; }
                wide = BigInt(small);
            }
            wide = wide * BigInt(radix) + BigInt(c);
        }
        let v = wide === null ? small : wide;
        if (neg) v = v === 0 ? 0 : -v;
        if (v > t.max) return fail("PosOverflow", "number too large to fit in target type");
        if (v < t.min) return fail("NegOverflow", "number too small to fit in target type");
        return Ok(v);
    }
    rt.parseInteger = parseInteger;
    function parseStrAs(s, target) {
        const ints = rt.INTS[target];
        if (ints) return parseInteger(s, 10, ints);
        if (target === "NonZero") target = "";
        if (target === "bool") {
            if (s === "true") return Ok(true);
            if (s === "false") return Ok(false);
            return Err({ __rs: 15, kind: "std_error", type: "ParseBoolError", msg: "provided string was not `true` or `false`", dbg: "ParseBoolError" });
        }
        if (target === "char") {
            const cs = Array.from(s);
            if (cs.length === 1) return Ok(R.mkChar(s));
            return Err({
                __rs: 15, kind: "std_error", type: "ParseCharError",
                msg: cs.length ? "too many characters in string" : "cannot parse char from empty string",
                dbg: cs.length ? "TooManyChars" : "EmptyString"
            });
        }
        if (target === "f32" || target === "f64") {
            if (s === "") return numErr("ParseFloatError", "Empty", "cannot parse float from empty string");
            if (/^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/.test(s)) {
                const n = Number(s);
                return Ok(target === "f32" ? Math.fround(n) : n);
            }
            const word = /^([+-]?)(inf|infinity|nan)$/i.exec(s);
            if (!word) return numErr("ParseFloatError", "Invalid", "invalid float literal");
            const n = word[2].toLowerCase() === "nan" ? NaN : Infinity;
            return Ok(word[1] === "-" ? -n : n);
        }
        const t = s.trim();
        if (target === "String") return Ok(R.mkString(s));
        if (target === "SocketAddr" || target === "std::net::SocketAddr") {
            return rt.parseSocketAddr ? rt.parseSocketAddr(t) : Err(R.mkString("invalid socket address: " + s));
        }
        if (target === "IpAddr" || target === "Ipv4Addr" || target === "Ipv6Addr") {
            return rt.parseIpAddr ? rt.parseIpAddr(t, target) : Err(R.mkString("invalid ip address: " + s));
        }
        if (target === "Uuid" || target === "uuid::Uuid") {
            return rt.parseUuid ? rt.parseUuid(t) : Ok({ __rs: 15, kind: "uuid", s: t });
        }
        const user = target && rt.lookupTraitMethod("FromStr", target.split("<")[0], "from_str");
        if (user) return user(s);
        if (!target || target === "_") {
            R.panic("ZIPP could not determine what type `parse` should return at compile time; write `parse::<T>()`");
        }
        R.panic("`" + target + "` does not implement `FromStr`");
    }

    // A pattern is a string, a char, a set of chars, or a closure.
    function charTest(pat) {
        if (typeof pat === "function") return function (c) { return !!deref(pat(R.mkChar(c))); };
        const p = deref(pat);
        if (typeof p === "function") return charTest(p);
        if (p && p.__rs === 7) {
            const set = p.items.map(strVal);
            return function (c) { return set.indexOf(c) >= 0; };
        }
        return null;
    }
    function findMatches(s, pat, limit) {
        const out = [], test = charTest(pat);
        if (test) {
            let at = 0;
            for (const c of s) {
                if (out.length >= limit) break;
                if (test(c)) out.push([at, at + c.length]);
                at += c.length;
            }
            return out;
        }
        const p = strVal(pat);
        if (p === "") {
            let at = 0;
            for (const c of s) {
                if (out.length >= limit) return out;
                out.push([at, at]);
                at += c.length;
            }
            if (out.length < limit) out.push([at, at]);
            return out;
        }
        for (let i = s.indexOf(p); i >= 0 && out.length < limit; i = s.indexOf(p, i + p.length)) out.push([i, i + p.length]);
        return out;
    }
    function lastMatch(s, pat) {
        const test = charTest(pat);
        if (!test) {
            const p = strVal(pat), i = s.lastIndexOf(p);
            return i < 0 ? null : [i, i + p.length];
        }
        const all = findMatches(s, pat, Infinity);
        return all.length ? all[all.length - 1] : null;
    }
    // Length of a match at the start or the end of `s`, or -1.
    function prefixLen(s, pat) {
        const test = charTest(pat);
        if (!test) { const p = strVal(pat); return s.startsWith(p) ? p.length : -1; }
        if (s === "") return -1;
        const c = String.fromCodePoint(s.codePointAt(0));
        return test(c) ? c.length : -1;
    }
    function suffixLen(s, pat) {
        const test = charTest(pat);
        if (!test) { const p = strVal(pat); return s.endsWith(p) ? p.length : -1; }
        if (s === "") return -1;
        const lo = s.charCodeAt(s.length - 1);
        const c = s.slice(lo >= 0xDC00 && lo <= 0xDFFF && s.length > 1 ? -2 : -1);
        return test(c) ? c.length : -1;
    }
    function cutAt(s, matches) {
        const out = [];
        let from = 0;
        for (let i = 0; i < matches.length; i++) {
            out.push(s.slice(from, matches[i][0]));
            from = matches[i][1];
        }
        out.push(s.slice(from));
        return out;
    }
    function trimStart(s) {
        return /[\u0085\uFEFF]/.test(s) ? s.replace(/^\p{White_Space}+/u, "") : s.trimStart();
    }
    function trimEnd(s) {
        return /[\u0085\uFEFF]/.test(s) ? s.replace(/\p{White_Space}+$/u, "") : s.trimEnd();
    }
    function asciiLower(s) {
        return s.replace(/[A-Z]+/g, function (m) { return m.toLowerCase(); });
    }
    function asciiUpper(s) {
        return s.replace(/[a-z]+/g, function (m) { return m.toUpperCase(); });
    }
    function byteAt(s, i, what) {
        const at = rt.charOffset(s, Number(deref(i)));
        if (at < 0) R.panic(what || "assertion failed: self.is_char_boundary(idx)");
        return at;
    }
    // `Ok` with the string, or where the first bad byte sequence is.
    function utf8Check(bytes) {
        const n = bytes.length;
        let i = 0;
        const bad = function (len) {
            return Err({
                __rs: 15, kind: "std_error", type: "Utf8Error",
                msg: len ? "invalid utf-8 sequence of " + len + " bytes from index " + i : "incomplete utf-8 byte sequence from index " + i,
                dbg: "Utf8Error { valid_up_to: " + i + ", error_len: " + (len ? "Some(" + len + ")" : "None") + " }",
                validUpTo: i
            });
        };
        while (i < n) {
            const b = bytes[i];
            if (b < 0x80) { i++; continue; }
            const need = b >= 0xC2 && b <= 0xDF ? 1 : b >= 0xE0 && b <= 0xEF ? 2 : b >= 0xF0 && b <= 0xF4 ? 3 : 0;
            if (!need) return bad(1);
            for (let k = 1; k <= need; k++) {
                if (i + k >= n) return bad(0);
                const c = bytes[i + k];
                const lo = k > 1 ? 0x80 : b === 0xE0 ? 0xA0 : b === 0xF0 ? 0x90 : 0x80;
                const hi = k > 1 ? 0xBF : b === 0xED ? 0x9F : b === 0xF4 ? 0x8F : 0xBF;
                if (c < lo || c > hi) return bad(k);
            }
            i += need + 1;
        }
        return Ok(rt.utf8BytesToStr(bytes));
    }
    rt.utf8Check = utf8Check;
    rt.utf8Lossy = function (bytes) {
        let out = "", rest = Array.from(bytes);
        for (;;) {
            const r = utf8Check(rest);
            if (r.__var === "Ok") return out + r.__data[0];
            const e = r.__data[0], len = /Some\((\d)\)/.exec(e.dbg);
            out += rt.utf8BytesToStr(rest.slice(0, e.validUpTo)) + "\uFFFD";
            if (!len) return out;
            rest = rest.slice(e.validUpTo + Number(len[1]));
        }
    };

    function splitByPat(s, pat) {
        const p = charTest(pat) ? null : strVal(pat);
        return p ? s.split(p) : cutAt(s, findMatches(s, pat, Infinity));
    }

    // Rust splits on Unicode White_Space. JavaScript's \s includes U+FEFF
    // and omits U+0085. Matching words avoids trim and empty edge fields.
    const whitespaceWords = /\P{White_Space}+/gu;
    function callStrMethod(obj, name, args, typeArgs) {
        const isOwned = obj && typeof obj === "object" && obj.__rs === 4;
        const s = isOwned ? obj.s : obj;
        switch (name) {
            case "len": return rt.utf8ByteLen(s);
            case "is_empty": return s.length === 0;
            case "as_str": return s;
            case "to_string":
            case "to_owned":
            case "clone": return R.mkString(s);
            case "push_str":
                if (!isOwned) R.panic("cannot call push_str on &str");
                obj.s += strVal(args[0]);
                return undefined;
            case "push":
                if (!isOwned) R.panic("cannot call push on &str");
                obj.s += strVal(args[0]);
                return undefined;
            case "pop":
                if (!isOwned) R.panic("cannot call pop on &str");
                {
                    const n = obj.s.length;
                    if (n === 0) return None;
                    let take = 1;
                    const lo = obj.s.charCodeAt(n - 1);
                    if (lo >= 0xDC00 && lo <= 0xDFFF && n >= 2) {
                        const hi = obj.s.charCodeAt(n - 2);
                        if (hi >= 0xD800 && hi <= 0xDBFF) take = 2;
                    }
                    const last = obj.s.slice(n - take);
                    obj.s = obj.s.slice(0, n - take);
                    return Some(R.mkChar(last));
                }
            case "clear":
                if (isOwned) obj.s = "";
                return undefined;
            case "truncate":
                if (Number(deref(args[0])) < rt.utf8ByteLen(s)) obj.s = s.slice(0, byteAt(s, args[0], "assertion failed: self.is_char_boundary(new_len)"));
                return undefined;
            case "trim": return trimStart(trimEnd(s));
            case "trim_ascii": return s.replace(/^[ \t\n\f\r]+|[ \t\n\f\r]+$/g, "");
            case "trim_start": case "trim_left": return trimStart(s);
            case "trim_end": case "trim_right": return trimEnd(s);
            case "trim_matches": case "trim_start_matches": case "trim_end_matches": {
                let out = s;
                if (name !== "trim_end_matches") {
                    for (let n = prefixLen(out, args[0]); n > 0; n = prefixLen(out, args[0])) out = out.slice(n);
                }
                if (name !== "trim_start_matches") {
                    for (let n = suffixLen(out, args[0]); n > 0; n = suffixLen(out, args[0])) out = out.slice(0, -n);
                }
                return out;
            }
            case "insert":
            case "insert_str": {
                const at = byteAt(s, args[0]);
                obj.s = s.slice(0, at) + strVal(args[1]) + s.slice(at);
                return undefined;
            }
            case "remove": {
                const at = byteAt(s, args[0], "cannot remove a char from the end of a string");
                if (at >= s.length) R.panic("cannot remove a char from the end of a string");
                const c = String.fromCodePoint(s.codePointAt(at));
                obj.s = s.slice(0, at) + s.slice(at + c.length);
                return R.mkChar(c);
            }
            case "drain": {
                const k = deref(args[0]);
                const part = rt.sliceStr(s, k), at = k.start === null ? 0 : rt.charOffset(s, Number(k.start));
                obj.s = s.slice(0, at) + s.slice(at + part.length);
                return mapChars(part);
            }
            case "replace_range": {
                const k = deref(args[0]);
                const part = rt.sliceStr(s, k), at = k.start === null ? 0 : rt.charOffset(s, Number(k.start));
                obj.s = s.slice(0, at) + strVal(args[1]) + s.slice(at + part.length);
                return undefined;
            }
            case "split_off": {
                const at = byteAt(s, args[0], "assertion failed: self.is_char_boundary(at)");
                obj.s = s.slice(0, at);
                return R.mkString(s.slice(at));
            }
            case "split_at": {
                const at = byteAt(s, args[0], "failed to slice string");
                return R.mkTuple([s.slice(0, at), s.slice(at)]);
            }
            case "split_at_checked": {
                const at = rt.charOffset(s, Number(deref(args[0])));
                return at < 0 ? None : Some(R.mkTuple([s.slice(0, at), s.slice(at)]));
            }
            case "is_char_boundary": return rt.charOffset(s, Number(deref(args[0]))) >= 0;
            case "extend": {
                for (let it = intoIter(args[0]), x = it.next(); x !== ITER_DONE; x = it.next()) obj.s += strVal(x);
                return undefined;
            }
            case "capacity": return rt.utf8ByteLen(s);
            case "reserve": case "shrink_to_fit": return undefined;
            case "make_ascii_lowercase": obj.s = asciiLower(s); return undefined;
            case "make_ascii_uppercase": obj.s = asciiUpper(s); return undefined;
            case "write_str": obj.s += strVal(args[0]); return Ok(undefined);
            case "write_char": obj.s += strVal(args[0]); return Ok(undefined);
            case "alternate": return !!(obj.fmt && obj.fmt.alt);
            case "width": return obj.fmt && obj.fmt.width >= 0 ? Some(obj.fmt.width) : None;
            case "precision": return obj.fmt && obj.fmt.prec >= 0 ? Some(obj.fmt.prec) : None;
            case "sign_plus": return !!(obj.fmt && obj.fmt.plus);
            case "fill": return R.mkChar(obj.fmt ? obj.fmt.fill : " ");
            case "pad": obj.s += obj.fmt ? rt.padStr(strVal(args[0]), obj.fmt) : strVal(args[0]); return Ok(undefined);
            case "pad_integral": obj.s += rt.fmtNumber(BigInt((deref(args[0]) ? "" : "-") + strVal(args[2])), obj.fmt, null, ""); return Ok(undefined);
            case "debug_struct": case "debug_tuple": case "debug_list": case "debug_set": case "debug_map":
                return { __rs: 15, kind: "debug_builder", form: name, name: args.length ? strVal(args[0]) : "", out: obj, parts: [], key: null };
            case "retain": {
                if (isOwned) {
                    const f = args[0];
                    const arr = Array.from(obj.s);
                    let out = "";
                    for (let i = 0; i < arr.length; i++) {
                        if (deref(f(R.mkChar(arr[i])))) out += arr[i];
                    }
                    obj.s = out;
                }
                return undefined;
            }
            case "matches": case "rmatches": {
                const out = findMatches(s, args[0], Infinity).map(function (m) { return s.slice(m[0], m[1]); });
                return arrayIter(name === "matches" ? out : out.reverse());
            }
            case "match_indices": case "rmatch_indices": {
                const out = findMatches(s, args[0], Infinity).map(function (m) {
                    return R.mkTuple([rt.utf8ByteLen(s.slice(0, m[0])), s.slice(m[0], m[1])]);
                });
                return arrayIter(name === "match_indices" ? out : out.reverse());
            }
            case "to_lowercase": return R.mkString(s.toLowerCase());
            case "to_uppercase": return R.mkString(s.toUpperCase());
            case "to_ascii_lowercase": return R.mkString(asciiLower(s));
            case "to_ascii_uppercase": return R.mkString(asciiUpper(s));
            case "eq_ignore_ascii_case": return asciiLower(s) === asciiLower(strVal(args[0]));
            case "is_ascii": {
                for (let i = 0; i < s.length; i++) if (s.charCodeAt(i) > 127) return false;
                return true;
            }
            case "contains":
                return charTest(args[0]) ? findMatches(s, args[0], 1).length > 0 : s.indexOf(strVal(args[0])) >= 0;
            case "starts_with": return prefixLen(s, args[0]) >= 0;
            case "ends_with": return suffixLen(s, args[0]) >= 0;
            case "find": case "rfind": {
                const m = name === "find" ? findMatches(s, args[0], 1)[0] : lastMatch(s, args[0]);
                return m ? Some(rt.utf8ByteLen(s.slice(0, m[0]))) : None;
            }
            case "strip_prefix": {
                const n = prefixLen(s, args[0]);
                return n >= 0 ? Some(s.slice(n)) : None;
            }
            case "strip_suffix": {
                const n = suffixLen(s, args[0]);
                return n >= 0 ? Some(s.slice(0, s.length - n)) : None;
            }
            case "replace": return R.mkString(splitByPat(s, args[0]).join(strVal(args[1])));
            case "replacen": return R.mkString(cutAt(s, findMatches(s, args[0], Number(deref(args[2])))).join(strVal(args[1])));
            case "repeat": return R.mkString(s.repeat(Number(deref(args[0]))));
            case "split": return arrayIter(splitByPat(s, args[0]));
            case "rsplit": return arrayIter(splitByPat(s, args[0]).reverse());
            case "split_terminator": {
                const parts = splitByPat(s, args[0]);
                if (parts[parts.length - 1] === "") parts.pop();
                return arrayIter(parts);
            }
            case "split_inclusive": {
                const at = findMatches(s, args[0], Infinity).map(function (m) { return [m[1], m[1]]; });
                const parts = cutAt(s, at);
                if (parts[parts.length - 1] === "") parts.pop();
                return arrayIter(parts);
            }
            case "splitn": {
                const n = Number(deref(args[0]));
                return arrayIter(n > 0 ? cutAt(s, findMatches(s, args[1], n - 1)) : []);
            }
            case "rsplitn": {
                const n = Number(deref(args[0])), all = findMatches(s, args[1], Infinity);
                return arrayIter(n > 0 ? cutAt(s, n > 1 ? all.slice(-(n - 1)) : []).reverse() : []);
            }
            case "split_once": case "rsplit_once": {
                const m = name === "split_once" ? findMatches(s, args[0], 1)[0] : lastMatch(s, args[0]);
                return m ? Some(R.mkTuple([s.slice(0, m[0]), s.slice(m[1])])) : None;
            }
            case "split_ascii_whitespace":
            case "split_whitespace": return arrayIter(s.match(whitespaceWords) || []);
            case "lines": {
                if (s.length === 0) return arrayIter([]);
                const trimmed = s.endsWith("\r\n") ? s.slice(0, -2) : (s.endsWith("\n") ? s.slice(0, -1) : s);
                return arrayIter(trimmed.split(/\r?\n/));
            }
            case "chars": return charsIter(s, 0);
            case "char_indices": {
                const arr = Array.from(s);
                let i = 0, byteOff = 0;
                return mkIter(function () {
                    if (i >= arr.length) return ITER_DONE;
                    const ch = arr[i++];
                    const cur = byteOff;
                    byteOff += rt.utf8ByteLen(ch);
                    return R.mkTuple([cur, R.mkChar(ch)]);
                });
            }
            case "encode_utf16": {
                let i = 0;
                return mkIter(function () { return i >= s.length ? ITER_DONE : s.charCodeAt(i++); });
            }
            case "bytes": {
                const bs = rt.strToUtf8Bytes(s);
                let i = 0;
                return mkIter(function () { return i >= bs.length ? ITER_DONE : bs[i++]; });
            }
            case "as_bytes":
            case "into_bytes":
                return { __rs: 7, items: rt.strToUtf8Bytes(s) };
            case "as_os_str":
            case "to_string_lossy":
            case "into_owned":
                return R.mkString(s);
            case "encode_wide": {
                const codes = [];
                for (let i = 0; i < s.length; i++) codes.push(s.charCodeAt(i));
                let idx = 0;
                return mkIter(function () { return idx >= codes.length ? ITER_DONE : codes[idx++]; });
            }
            case "into_response":
                return rt.mkResponse(200, s, "text/plain; charset=utf-8");
            case "into": {
                const dst = typeArgs && typeArgs[0] ? typeArgs[0] : "";
                return dst ? R.convertInto(obj, dst) : R.mkString(s);
            }
            case "parse":
                return parseStrAs(s, typeArgs && typeArgs[0] ? typeArgs[0] : "");
            case "cmp": return rt.mkOrdering(cmpVal(s, args[0]));
            case "partial_cmp": return Some(rt.mkOrdering(cmpVal(s, args[0])));
            case "eq": return s === strVal(args[0]);
            case "ne": return s !== strVal(args[0]);
            case "max": return cmpVal(s, args[0]) > 0 ? obj : args[0];
            case "min": return cmpVal(s, args[0]) <= 0 ? obj : args[0];
            case "as_ref": case "borrow": case "as_mut_str": case "into_boxed_str": case "into_string": case "as_mut": return obj;
            case "escape_debug": case "escape_default": case "escape_unicode": return mapChars(rt.escapeText(s, name));
            case "get": {
                const k = deref(args[0]);
                if (k && k.__rs === 9) {
                    const st = k.start === null ? 0 : rt.charOffset(s, Number(k.start));
                    const en = k.end === null ? s.length : rt.charOffset(s, k.inclusive ? Number(k.end) + 1 : Number(k.end));
                    return st < 0 || en < st ? None : Some(s.slice(st, en));
                }
                return None;
            }
        }
        return userBuiltin(obj, isOwned ? "String,str" : "str,String", name, args);
    }

    // ---- char methods ----

    function mapChars(s) {
        return arrayIter(Array.from(s).map(function (c) { return R.mkChar(c); }));
    }
    function callCharMethod(c, name, args) {
        const ch = c.ch, cp = c.cp;
        const digit = cp >= 48 && cp <= 57, upper = cp >= 65 && cp <= 90, lower = cp >= 97 && cp <= 122;
        switch (name) {
            case "is_alphabetic": return upper || lower || (cp > 127 && /\p{Alphabetic}/u.test(ch));
            case "is_numeric": return digit || (cp > 127 && /\p{N}/u.test(ch));
            case "is_alphanumeric": return upper || lower || digit || (cp > 127 && /[\p{Alphabetic}\p{N}]/u.test(ch));
            case "is_whitespace": return /\p{White_Space}/u.test(ch);
            case "is_lowercase": return lower || (cp > 127 && /\p{Lowercase}/u.test(ch));
            case "is_uppercase": return upper || (cp > 127 && /\p{Uppercase}/u.test(ch));
            case "is_control": return cp < 32 || (cp >= 127 && cp < 160);
            case "is_ascii": return cp <= 0x7F;
            case "is_ascii_alphabetic": return upper || lower;
            case "is_ascii_alphanumeric": return digit || upper || lower;
            case "is_ascii_digit": return digit;
            case "is_ascii_hexdigit": return digit || (cp >= 65 && cp <= 70) || (cp >= 97 && cp <= 102);
            case "is_ascii_whitespace": return cp === 32 || cp === 9 || cp === 10 || cp === 12 || cp === 13;
            case "is_ascii_punctuation": return cp > 32 && cp < 127 && !digit && !upper && !lower;
            case "is_ascii_graphic": return cp > 32 && cp < 127;
            case "is_ascii_control": return cp < 32 || cp === 127;
            case "is_ascii_lowercase": return lower;
            case "is_ascii_uppercase": return upper;
            case "is_digit": {
                const v = digitOf(cp);
                return v >= 0 && v < Number(deref(args[0]));
            }
            case "to_ascii_lowercase": return upper ? R.mkChar(cp + 32) : c;
            case "to_ascii_uppercase": return lower ? R.mkChar(cp - 32) : c;
            case "eq_ignore_ascii_case": return asciiLower(ch) === asciiLower(strVal(args[0]));
            case "escape_debug": case "escape_default": case "escape_unicode": return mapChars(rt.escapeText(ch, name));
            case "to_lowercase": return mapChars(ch.toLowerCase());
            case "to_uppercase": return mapChars(ch.toUpperCase());
            case "to_digit": {
                const v = digitOf(cp);
                return v >= 0 && v < Number(deref(args[0])) ? Some(v) : None;
            }
            case "len_utf8": return rt.utf8ByteLen(ch);
            case "len_utf16": return ch.length;
            case "encode_utf8": {
                const bs = rt.strToUtf8Bytes(ch), buf = deref(args[0]);
                if (bs.length > buf.items.length) R.panic("encode_utf8: need " + bs.length + " bytes to encode U+" + cp.toString(16) + " but buffer has just " + buf.items.length);
                for (let i = 0; i < bs.length; i++) buf.items[i] = bs[i];
                return ch;
            }
            case "to_string": return R.mkString(ch);
            case "clone": case "to_owned": return c;
            case "into": return c;
            case "cmp": return rt.mkOrdering(cp - deref(args[0]).cp);
            case "partial_cmp": return Some(rt.mkOrdering(cp - deref(args[0]).cp));
            case "max": return cp > deref(args[0]).cp ? c : deref(args[0]);
            case "min": return cp <= deref(args[0]).cp ? c : deref(args[0]);
            case "eq": return cp === deref(args[0]).cp;
        }
        return userBuiltin(c, "char", name, args);
    }
    function digitOf(cp) {
        return cp >= 48 && cp <= 57 ? cp - 48 : cp >= 97 && cp <= 122 ? cp - 87 : cp >= 65 && cp <= 90 ? cp - 55 : -1;
    }
    // A method from a user trait implemented for a built-in type.
    function userBuiltin(v, types, name, args) {
        const list = types.split(",");
        for (let i = 0; i < list.length; i++) {
            const m = rt.lookupUserMethod(list[i], name);
            if (m) return m.apply(null, [v].concat(args));
        }
        R.panic("no method `" + name + "` found on value of type `" + list[0] + "`");
    }

    // ---- Numeric methods ----
    const INT_MODE = /^(wrapping|checked|saturating|overflowing)_(add|sub|mul|div|rem|neg|abs|shl|shr|pow|div_euclid|rem_euclid)$/;
    const intTypes = "i32,i64,u32,u64,usize,u8,i8,i16,u16,isize,i128,u128";
    // `ty` is the receiver's type. Without it, only methods that mean the same
    // for every number type are answered.
    function callNumMethod(v, name, args, ty) {
        const t = ty ? rt.INTS[ty] : undefined;
        const a0 = args.length > 0 ? deref(args[0]) : undefined;
        const a1 = args.length > 1 ? deref(args[1]) : undefined;
        switch (name) {
            case "to_string": return R.mkString(rt.fmtDisplay(v, ty));
            case "clone": case "to_owned": return v;
            case "min": return v !== v ? a0 : a0 !== a0 ? v : a0 < v ? a0 : v;
            case "max": return v !== v ? a0 : a0 !== a0 ? v : a0 >= v ? a0 : v;
            case "clamp": return v < a0 ? a0 : v > a1 ? a1 : v;
            case "cmp": return rt.mkOrdering(v < a0 ? -1 : v > a0 ? 1 : 0);
            case "total_cmp": return rt.mkOrdering(v < a0 ? -1 : v > a0 ? 1 : v === a0 ? Number(Object.is(a0, -0)) - Number(Object.is(v, -0)) : 0);
            case "partial_cmp": return v !== v || a0 !== a0 ? None : Some(rt.mkOrdering(v < a0 ? -1 : v > a0 ? 1 : 0));
            case "eq": return v == a0;
            case "ne": return v != a0;
            case "lt": return v < a0;
            case "gt": return v > a0;
            case "le": return v <= a0;
            case "ge": return v >= a0;
            case "borrow": case "as_ref": return v;
            // `http::StatusCode` is a plain number.
            case "as_u16": return Number(v) | 0;
            case "as_str": return String(Number(v) | 0);
            case "is_informational": return v >= 100 && v < 200;
            case "is_success": return v >= 200 && v < 300;
            case "is_redirection": return v >= 300 && v < 400;
            case "is_client_error": return v >= 400 && v < 500;
            case "is_server_error": return v >= 500 && v < 600;
            case "canonical_reason": return rt.statusReason ? Some(rt.statusReason(Number(v) | 0)) : None;
        }
        if (t) {
            const r = callIntMethod(v, name, a0, a1, ty, t);
            if (r !== NO_METHOD) return r;
        } else if (ty === "f32" && name === "to_bits") {
            return new Uint32Array(new Float32Array([v]).buffer)[0];
        } else {
            const r = callFloatMethod(Number(v), name, a0, a1, ty);
            if (r !== NO_METHOD) {
                if (!ty && name === "signum" && v === 0) R.panic("ZIPP could not determine the number type that `signum` is called on at compile time; add a type annotation");
                return ty === "f32" && typeof r === "number" ? Math.fround(r) : r;
            }
        }
        const known = ty ? ty : "f64," + intTypes;
        const list = known.split(",");
        for (let i = 0; i < list.length; i++) if (rt.lookupUserMethod(list[i], name)) return userBuiltin(v, list[i], name, args);
        if (!ty) R.panic("ZIPP could not determine the number type that `" + name + "` is called on at compile time; add a type annotation");
        R.panic("no method `" + name + "` found for `" + ty + "`");
    }
    const NO_METHOD = {};
    function bitsOf(v, t) {
        return BigInt.asUintN(t.bits, BigInt(v)).toString(2).padStart(t.bits, "0");
    }
    function fromBits(s, t) {
        return rt.wrapInt(BigInt("0b" + s), t);
    }
    function intBytes(v, t) {
        const out = [];
        for (let x = BigInt.asUintN(t.bits, BigInt(v)), i = 0; i < t.bits; i += 8, x >>= 8n) out.push(Number(x & 255n));
        return out;
    }
    rt.intFromBytes = function (bytes, big, ty) {
        const list = big ? Array.from(bytes) : Array.from(bytes).reverse();
        return rt.wrapInt(BigInt("0x" + list.map(function (b) { return b.toString(16).padStart(2, "0"); }).join("")), rt.INTS[ty]);
    };
    function callIntMethod(v, name, a0, a1, ty, t) {
        const mode = INT_MODE.exec(name);
        if (mode) return rt.intMode(mode[1], mode[2], v, a0, ty);
        switch (name) {
            case "abs": case "pow": case "rem_euclid": case "div_euclid":
                return R.iop(name, v, a0, ty);
            case "abs_diff": case "unsigned_abs": {
                const d = name === "abs_diff" ? BigInt(v) - BigInt(a0) : BigInt(v);
                return rt.canon(d < 0n ? -d : d);
            }
            case "signum": return v > 0 ? 1 : v < 0 ? -1 : 0;
            case "is_positive": return v > 0;
            case "is_negative": return v < 0;
            case "count_ones": return bitsOf(v, t).replace(/0/g, "").length;
            case "count_zeros": return bitsOf(v, t).replace(/1/g, "").length;
            case "leading_zeros": return /^0*/.exec(bitsOf(v, t))[0].length;
            case "leading_ones": return /^1*/.exec(bitsOf(v, t))[0].length;
            case "trailing_zeros": return /0*$/.exec(bitsOf(v, t))[0].length;
            case "trailing_ones": return /1*$/.exec(bitsOf(v, t))[0].length;
            case "rotate_left": case "rotate_right": {
                const s = bitsOf(v, t), k = Number(a0) % t.bits, n = name === "rotate_left" ? k : t.bits - k;
                return fromBits(s.slice(n) + s.slice(0, n), t);
            }
            case "swap_bytes": case "to_be": return rt.intFromBytes(intBytes(v, t), true, ty);
            case "to_le": return v;
            case "reverse_bits": return fromBits(bitsOf(v, t).split("").reverse().join(""), t);
            case "is_power_of_two": return bitsOf(v, t).replace(/0/g, "").length === 1;
            case "next_power_of_two": case "checked_next_power_of_two": {
                let p = 1n;
                while (p < BigInt(v)) p <<= 1n;
                if (name[0] === "c") return p > t.max ? None : Some(rt.canon(p));
                if (p > t.max) R.panic("attempt to add with overflow");
                return rt.canon(p);
            }
            case "ilog2": case "ilog10": case "ilog": case "checked_ilog2": case "checked_ilog10": {
                const opt = name[0] === "c";
                if (v <= 0) { if (opt) return None; R.panic("argument of integer logarithm must be positive"); }
                const base = name === "ilog" ? BigInt(a0) : name.slice(-2) === "10" ? 10n : 2n;
                let n = 0;
                for (let x = BigInt(v); x >= base; x /= base) n++;
                return opt ? Some(n) : n;
            }
            case "isqrt": {
                const x = BigInt(v);
                if (x < 0n) R.panic("argument of integer square root cannot be negative");
                let r = BigInt(Math.floor(Math.sqrt(Number(x))));
                while (r * r > x) r--;
                while ((r + 1n) * (r + 1n) <= x) r++;
                return rt.canon(r);
            }
            case "div_ceil": {
                if (a0 == 0) R.panic("attempt to divide by zero");
                const q = BigInt(v) / BigInt(a0), r = BigInt(v) % BigInt(a0);
                return rt.canon(r !== 0n && (r > 0n) === (BigInt(a0) > 0n) ? q + 1n : q);
            }
            case "next_multiple_of": {
                const r = R.iop("rem_euclid", v, a0, ty);
                return r === 0 ? v : R.iop("add", v, R.iop("sub", a0, r, ty), ty);
            }
            case "is_multiple_of": return a0 == 0 ? v == 0 : R.iop("rem", v, a0, ty) === 0;
            case "midpoint": return rt.canon((BigInt(v) + BigInt(a0)) >> 1n);
            case "saturating_add_signed": case "wrapping_add_signed": case "checked_add_signed":
                return rt.intMode(name.slice(0, name.indexOf("_")), "add", v, a0, ty);
            case "to_le_bytes": case "to_ne_bytes": return { __rs: 7, items: intBytes(v, t) };
            case "to_be_bytes": return { __rs: 7, items: intBytes(v, t).reverse() };
            case "get": return v;
        }
        if (ty === "u8" && (name.indexOf("is_ascii") === 0 || name === "to_ascii_lowercase" || name === "to_ascii_uppercase" || name === "eq_ignore_ascii_case")) {
            const arg = a0 === undefined ? [] : [R.mkChar(a0)];
            const r = callCharMethod(R.mkChar(v), name, arg);
            return r && r.__rs === 5 ? r.cp : r;
        }
        return NO_METHOD;
    }
    // Halves go away from zero, unlike `Math.round`.
    function roundAway(n) {
        const r = Math.trunc(n);
        return Math.abs(n - r) >= 0.5 ? r + Math.sign(n) : r;
    }
    function callFloatMethod(n, name, a0, a1, ty) {
        if (typeof a0 === "bigint") a0 = Number(a0);
        switch (name) {
            case "abs": return Math.abs(n);
            case "signum": return n !== n ? n : n < 0 || Object.is(n, -0) ? -1 : 1;
            case "copysign": return (a0 < 0 || Object.is(a0, -0)) === (n < 0 || Object.is(n, -0)) ? n : -n;
            case "powi": case "powf": return n === 1 ? 1 : Math.pow(n, a0);
            case "sqrt": return Math.sqrt(n);
            case "cbrt": return Math.cbrt(n);
            case "hypot": return Math.hypot(n, a0);
            case "recip": return 1 / n;
            case "mul_add": return fusedMulAdd(n, a0, a1);
            case "floor": return Math.floor(n);
            case "ceil": return Math.ceil(n);
            case "round": return roundAway(n);
            case "round_ties_even": {
                const r = Math.trunc(n), d = Math.abs(n - r);
                return d > 0.5 || (d === 0.5 && r % 2 !== 0) ? r + Math.sign(n) : r;
            }
            case "trunc": return Math.trunc(n);
            case "fract": return n - Math.trunc(n);
            case "exp": return Math.exp(n);
            case "exp2": return Math.pow(2, n);
            case "exp_m1": return Math.expm1(n);
            case "ln": return Math.log(n);
            case "ln_1p": return Math.log1p(n);
            case "log": return Math.log(n) / Math.log(a0);
            case "log2": return Math.log2(n);
            case "log10": return Math.log10(n);
            case "sin": return Math.sin(n);
            case "cos": return Math.cos(n);
            case "tan": return Math.tan(n);
            case "sin_cos": return R.mkTuple([Math.sin(n), Math.cos(n)]);
            case "asin": return Math.asin(n);
            case "acos": return Math.acos(n);
            case "atan": return Math.atan(n);
            case "atan2": return Math.atan2(n, a0);
            case "sinh": return Math.sinh(n);
            case "cosh": return Math.cosh(n);
            case "tanh": return Math.tanh(n);
            case "asinh": return Math.asinh(n);
            case "acosh": return Math.acosh(n);
            case "atanh": return Math.atanh(n);
            case "to_degrees": return n * (180 / Math.PI);
            case "to_radians": return n * (Math.PI / 180);
            case "rem_euclid": {
                const r = n % a0;
                return r < 0 ? r + Math.abs(a0) : r;
            }
            case "div_euclid": {
                const q = Math.trunc(n / a0);
                return n % a0 < 0 ? (a0 > 0 ? q - 1 : q + 1) : q;
            }
            case "is_nan": return n !== n;
            case "is_infinite": return n === Infinity || n === -Infinity;
            case "is_finite": return Number.isFinite(n);
            case "is_normal": return Number.isFinite(n) && Math.abs(n) >= (ty === "f32" ? 1.1754943508222875e-38 : 2.2250738585072014e-308);
            case "is_sign_positive": return n > 0 || Object.is(n, 0);
            case "is_sign_negative": return n < 0 || Object.is(n, -0);
            case "to_bits": {
                const b = new BigUint64Array(new Float64Array([n]).buffer);
                return rt.canon(b[0]);
            }
        }
        return NO_METHOD;
    }
    // `a * b + c` with one rounding. The exact error of the product is known
    // from splitting; outside the range where that is exact the plain sum is
    // the best available.
    function fusedMulAdd(a, b, c) {
        const p = a * b;
        if (!Number.isFinite(p) || Math.abs(p) > 1e300 || Math.abs(p) < 1e-250 || Math.abs(a) > 1e150 || Math.abs(b) > 1e150) return p + c;
        const split = function (x) { const t = 134217729 * x, h = t - (t - x); return [h, x - h]; };
        const x = split(a), y = split(b);
        const e = ((x[0] * y[0] - p) + x[0] * y[1] + x[1] * y[0]) + x[1] * y[1];
        const s = p + c, z = s - p;
        return s + (((p - (s - z)) + (c - z)) + e);
    }

    // ---- Option & Result methods ----
    function callOptionMethod(opt, name, args, rawRecv, typeArgs) {
        const isSome = opt.__var === "Some";
        const inner = isSome ? opt.__data[0] : undefined;
        switch (name) {
            case "is_some": return isSome;
            case "is_none": return !isSome;
            case "is_some_and": return isSome && !!deref(args[0](inner));
            case "is_none_or": return !isSome || !!deref(args[0](inner));
            case "context":
                return isSome ? Ok(inner) : Err(rt.mkAnyhow(rt.fmtDisplay(args[0]), null));
            case "with_context":
                return isSome ? Ok(inner) : Err(rt.mkAnyhow(rt.fmtDisplay(args[0]()), null));
            case "unwrap":
                if (!isSome) R.panic("called `Option::unwrap()` on a `None` value");
                return inner;
            case "expect":
                if (!isSome) R.panic(strVal(args[0]));
                return inner;
            case "insert": R.rset(rawRecv, Some(args[0])); return optionSlot(deref(rawRecv));
            case "get_or_insert": case "get_or_insert_with":
                if (!isSome) R.rset(rawRecv, Some(name === "get_or_insert" ? args[0] : args[0]()));
                return optionSlot(deref(rawRecv));
            case "take_if": {
                if (!isSome || !deref(args[0](optionSlot(opt)))) return None;
                const old = Some(inner);
                R.rset(rawRecv, None);
                return old;
            }
            case "xor": {
                const other = deref(args[0]);
                return isSome === (other.__var === "Some") ? None : isSome ? opt : other;
            }
            case "unzip": return isSome ? R.mkTuple([Some(inner.__items[0]), Some(inner.__items[1])]) : R.mkTuple([None, None]);
            case "cmp": return rt.mkOrdering(cmpVal(opt, args[0]));
            case "partial_cmp": {
                const c = rt.partialCmp(opt, args[0]);
                return c === null ? None : Some(rt.mkOrdering(c));
            }
            case "eq": return eq(opt, args[0]);
            case "ne": return !eq(opt, args[0]);
            case "max": return cmpVal(opt, args[0]) > 0 ? opt : args[0];
            case "min": return cmpVal(opt, args[0]) <= 0 ? opt : args[0];
            case "into_iter": case "iter_mut": return arrayIter(isSome ? [name === "into_iter" ? inner : optionSlot(opt)] : []);
            case "unwrap_or": return isSome ? inner : args[0];
            case "unwrap_or_else": return isSome ? inner : args[0]();
            case "unwrap_or_default": return isSome ? inner : rt.defaultOf((typeArgs && typeArgs[0]) || opt.__defaultType || "");
            case "map": return isSome ? Some(args[0](inner)) : None;
            case "map_or": return isSome ? args[1](inner) : args[0];
            case "map_or_else": return isSome ? args[1](inner) : args[0]();
            case "and_then": return isSome ? args[0](inner) : None;
            case "or": return isSome ? opt : args[0];
            case "or_else": return isSome ? opt : args[0]();
            case "and": return isSome ? args[0] : None;
            case "ok_or": return isSome ? Ok(inner) : Err(args[0]);
            case "ok_or_else": return isSome ? Ok(inner) : Err(args[0]());
            case "filter": return (isSome && deref(args[0](inner))) ? opt : None;
            case "flatten": return isSome ? inner : None;
            case "transpose": {
                if (!isSome) return Ok(None);
                const r = deref(inner);
                if (r && r.__rs === 2 && r.__enum === "Result") {
                    return r.__var === "Ok" ? Ok(Some(r.__data[0])) : Err(r.__data[0]);
                }
                return Ok(Some(inner));
            }
            case "zip": {
                const other = deref(args[0]);
                return (isSome && other && other.__rs === 2 && other.__var === "Some")
                    ? Some(R.mkTuple([inner, other.__data[0]])) : None;
            }
            case "as_ref": return opt;
            case "as_deref": return isSome ? Some(deref(inner)) : None;
            case "copied":
            case "cloned": return isSome ? Some(cloneVal(deref(inner))) : None;
            case "as_deref_mut":
            case "as_mut": return isSome ? Some(optionSlot(opt)) : None;
            case "take": {
                if (!isSome) return None;
                const old = Some(inner);
                R.rset(rawRecv, None);
                return old;
            }
            case "replace": {
                const old = isSome ? Some(inner) : None;
                R.rset(rawRecv, Some(args[0]));
                return old;
            }
            case "inspect": { if (isSome) args[0](inner); return opt; }
            case "iter": return intoIter(opt);
            case "clone": return cloneVal(opt);
        }
        return userBuiltin(opt, "Option", name, args);
    }
    // The payload of `Some` or `Ok` as a `&mut`.
    function optionSlot(opt) {
        return rt.itemRef(opt.__data, 0);
    }

    function callResultMethod(res, name, args, typeArgs) {
        const isOk = res.__var === "Ok";
        const inner = res.__data[0];
        switch (name) {
            case "is_ok": return isOk;
            case "is_err": return !isOk;
            case "is_ok_and": return isOk && !!deref(args[0](inner));
            case "is_err_and": return !isOk && !!deref(args[0](inner));
            case "context":
                return isOk ? res : Err(rt.withContext(inner, args[0]));
            case "with_context":
                return isOk ? res : Err(rt.withContext(inner, args[0]()));
            case "as_deref":
                return isOk ? Ok(deref(inner)) : res;
            case "unwrap":
                if (!isOk) R.panic("called `Result::unwrap()` on an `Err` value: " + rt.fmtDebug(inner));
                return inner;
            case "expect":
                if (!isOk) R.panic(strVal(args[0]) + ": " + rt.fmtDebug(inner));
                return inner;
            case "unwrap_err":
                if (isOk) R.panic("called `Result::unwrap_err()` on an `Ok` value: " + rt.fmtDebug(inner));
                return inner;
            case "expect_err":
                if (isOk) R.panic(strVal(args[0]) + ": " + rt.fmtDebug(inner));
                return inner;
            case "unwrap_or": return isOk ? inner : args[0];
            case "unwrap_or_else": return isOk ? inner : args[0](inner);
            case "unwrap_or_default": return isOk ? inner : rt.defaultOf(typeArgs && typeArgs[0] ? typeArgs[0] : "");
            case "map": return isOk ? Ok(args[0](inner)) : res;
            case "map_err": return isOk ? res : Err(args[0](inner));
            case "map_or": return isOk ? args[1](inner) : args[0];
            case "map_or_else": return isOk ? args[1](inner) : args[0](inner);
            case "and_then": return isOk ? args[0](inner) : res;
            case "or": return isOk ? res : args[0];
            case "or_else": return isOk ? res : args[0](inner);
            case "ok": return isOk ? Some(inner) : None;
            case "err": return isOk ? None : Some(inner);
            case "transpose": {
                if (!isOk) return Some(Err(inner));
                const o = deref(inner);
                if (o && o.__rs === 2 && o.__enum === "Option") {
                    return o.__var === "Some" ? Some(Ok(o.__data[0])) : None;
                }
                return Some(Ok(inner));
            }
            case "as_ref": return res;
            case "as_mut": return isOk ? Ok(optionSlot(res)) : Err(optionSlot(res));
            case "iter": case "into_iter": return arrayIter(isOk ? [inner] : []);
            case "and": return isOk ? args[0] : res;
            case "eq": return eq(res, args[0]);
            case "ne": return !eq(res, args[0]);
            case "flatten": return isOk ? inner : res;
            case "copied":
            case "cloned": return cloneVal(res);
            case "inspect": { if (isOk) args[0](inner); return res; }
            case "inspect_err": { if (!isOk) args[0](inner); return res; }
            case "clone": return cloneVal(res);
        }
        return userBuiltin(res, "Result", name, args);
    }
    function sliceOf(items) {
        return { __rs: 7, items: items };
    }
    // Bounds of `lo..hi` on a slice that long, checked.
    function spanOf(range, len) {
        const r = deref(range);
        return r && r.__rs === 9 ? rt.rangeBounds(r, len) : [0, len];
    }

    // ---- Vec / Slice methods ----
    function callVecMethod(v, name, args, typeArgs) {
        const items = v.items;
        switch (name) {
            case "len": return items.length;
            case "is_empty": return items.length === 0;
            case "capacity": return items.length;
            case "push": items.push(args[0]); return undefined;
            case "pop": return items.length === 0 ? None : Some(items.pop());
            case "insert": {
                const idx = Number(deref(args[0]));
                if (idx > items.length) R.panic("insertion index (is " + idx + ") should be <= len (is " + items.length + ")");
                items.splice(idx, 0, args[1]);
                return undefined;
            }
            case "remove": {
                const idx = Number(deref(args[0]));
                if (!(idx < items.length)) R.panic("removal index (is " + idx + ") should be < len (is " + items.length + ")");
                return items.splice(idx, 1)[0];
            }
            case "swap_remove": {
                const idx = Number(deref(args[0]));
                if (!(idx < items.length)) R.panic("swap_remove index (is " + idx + ") should be < len (is " + items.length + ")");
                const val = items[idx];
                const last = items.pop();
                if (idx < items.length) items[idx] = last;
                return val;
            }
            case "clear": items.length = 0; return undefined;
            case "truncate": {
                const n = Number(deref(args[0]));
                if (n < items.length) items.length = n;
                return undefined;
            }
            case "resize": {
                const n = Number(deref(args[0]));
                const fill = args[1];
                if (n < items.length) items.length = n;
                else while (items.length < n) items.push(cloneVal(fill));
                return undefined;
            }
            case "resize_with": {
                const n = Number(deref(args[0]));
                if (n < items.length) items.length = n;
                else while (items.length < n) items.push(args[1]());
                return undefined;
            }
            case "fill_with":
                for (let i = 0; i < items.length; i++) items[i] = args[0]();
                return undefined;
            case "copy_from_slice": case "clone_from_slice": {
                const from = deref(args[0]).items;
                if (from.length !== items.length) R.panic(name + ": source slice length (" + from.length + ") does not match destination slice length (" + items.length + ")");
                const copy = from.map(cloneVal);
                for (let i = 0; i < copy.length; i++) items[i] = copy[i];
                return undefined;
            }
            case "copy_within": {
                const b = spanOf(args[0], items.length), copy = items.slice(b[0], b[1]), to = Number(deref(args[1]));
                if (to + copy.length > items.length) R.panic("dest is out of bounds");
                for (let i = 0; i < copy.length; i++) items[to + i] = copy[i];
                return undefined;
            }
            case "swap_with_slice": {
                const other = deref(args[0]).items;
                for (let i = 0; i < items.length; i++) { const x = items[i]; items[i] = other[i]; other[i] = x; }
                return undefined;
            }
            case "rotate_left": case "rotate_right": {
                const k = Number(deref(args[0])), n = items.length;
                if (k > n) R.panic("assertion failed: " + (name === "rotate_left" ? "mid" : "k") + " <= self.len()");
                const mid = name === "rotate_left" ? k : n - k;
                const out = items.slice(mid).concat(items.slice(0, mid));
                for (let i = 0; i < n; i++) items[i] = out[i];
                return undefined;
            }
            case "map": return sliceOf(Array.from(items, function (x) { return args[0](x); }));
            case "is_sorted": return callIterMethod(arrayIter(items), "is_sorted", args);
            case "partition_point": {
                let lo = 0, hi = items.length;
                while (lo < hi) {
                    const mid = (lo + hi) >>> 1;
                    if (deref(args[0](items[mid]))) lo = mid + 1; else hi = mid;
                }
                return lo;
            }
            case "split_first": return items.length ? Some(R.mkTuple([items[0], sliceOf(items.slice(1))])) : None;
            case "split_last": return items.length ? Some(R.mkTuple([items[items.length - 1], sliceOf(items.slice(0, -1))])) : None;
            case "split_first_mut": return items.length ? Some(R.mkTuple([rt.itemRef(items, 0), rt.subView(v, 1, items.length)])) : None;
            case "split_last_mut": return items.length ? Some(R.mkTuple([rt.itemRef(items, items.length - 1), rt.subView(v, 0, items.length - 1)])) : None;
            case "split_at_mut": {
                const mid = Number(deref(args[0]));
                if (mid > items.length) R.panic("mid > len");
                return R.mkTuple([mid === items.length ? v : rt.subView(v, 0, mid), mid === 0 ? v : rt.subView(v, mid, items.length)]);
            }
            case "split": case "splitn": {
                const f = args[args.length - 1], out = [];
                let limit = name === "splitn" ? Number(deref(args[0])) : Infinity, from = 0;
                for (let i = 0; i < items.length && out.length + 1 < limit; i++) {
                    if (deref(f(items[i]))) { out.push(sliceOf(items.slice(from, i))); from = i + 1; }
                }
                out.push(sliceOf(items.slice(from)));
                return arrayIter(out);
            }
            case "chunk_by": {
                const out = [];
                for (let i = 0, from = 0; i < items.length; i++) {
                    if (i + 1 === items.length || !deref(args[0](items[i], items[i + 1]))) { out.push(sliceOf(items.slice(from, i + 1))); from = i + 1; }
                }
                return arrayIter(out);
            }
            case "splice": {
                const b = spanOf(args[0], items.length);
                const old = items.slice(b[0], b[1]), more = drainIter(intoIter(args[1])), tail = items.slice(b[1]);
                items.length = b[0];
                for (let i = 0; i < more.length; i++) items.push(more[i]);
                for (let i = 0; i < tail.length; i++) items.push(tail[i]);
                return arrayIter(old);
            }
            case "select_nth_unstable": items.sort(cmpVal); return undefined;
            case "eq": return eq(v, args[0]);
            case "ne": return !eq(v, args[0]);
            case "cmp": return rt.mkOrdering(cmpVal(v, args[0]));
            case "partial_cmp": {
                const c = rt.partialCmp(v, args[0]);
                return c === null ? None : Some(rt.mkOrdering(c));
            }
            case "into_vec": return v;
            case "make_ascii_lowercase": case "make_ascii_uppercase":
                for (let i = 0; i < items.length; i++) items[i] = callIntMethod(items[i], "to" + name.slice(4), undefined, undefined, "u8", rt.INTS.u8);
                return undefined;
            case "to_ascii_lowercase": case "to_ascii_uppercase": return sliceOf(items.map(function (b) { return callIntMethod(b, name, undefined, undefined, "u8", rt.INTS.u8); }));
            case "is_ascii": return items.every(function (b) { return b < 128; });
            case "extend": {
                const it = intoIter(args[0]);
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    items.push(x);
                }
                return undefined;
            }
            // `io::Write` for `Vec<u8>`.
            case "write": case "write_all": {
                const from = deref(args[0]).items;
                for (let i = 0; i < from.length; i++) items.push(from[i]);
                return rt.Ok(name === "write" ? from.length : undefined);
            }
            case "flush": return rt.Ok(undefined);
            case "extend_from_slice": {
                const other = deref(args[0]);
                if (other && other.__rs === 7) {
                    for (let i = 0; i < other.items.length; i++) items.push(cloneVal(other.items[i]));
                }
                return undefined;
            }
            case "append": {
                const other = deref(args[0]);
                if (other && other.__rs === 7) {
                    for (let i = 0; i < other.items.length; i++) items.push(other.items[i]);
                    other.items.length = 0;
                }
                return undefined;
            }
            case "retain": case "retain_mut": {
                const f = args[0], byRef = name === "retain_mut";
                let w = 0;
                for (let i = 0; i < items.length; i++) {
                    const x = items[i];
                    if (deref(f(byRef ? rt.itemRef(items, i) : x))) items[w++] = byRef ? items[i] : x;
                }
                items.length = w;
                return undefined;
            }
            case "extract_if": {
                const out = [], keep = [];
                for (let i = 0; i < items.length; i++) (deref(args[args.length - 1](items[i])) ? out : keep).push(items[i]);
                items.length = 0;
                for (let i = 0; i < keep.length; i++) items.push(keep[i]);
                return arrayIter(out);
            }
            case "dedup_by": {
                let w = Math.min(1, items.length);
                for (let i = 1; i < items.length; i++) if (!deref(args[0](items[i], items[w - 1]))) items[w++] = items[i];
                items.length = w;
                return undefined;
            }
            case "dedup": {
                if (items.length <= 1) return undefined;
                let w = 1;
                for (let i = 1; i < items.length; i++) {
                    if (!eq(items[i], items[w - 1])) items[w++] = items[i];
                }
                items.length = w;
                return undefined;
            }
            case "reverse": items.reverse(); return undefined;
            case "sort":
            case "sort_unstable":
                items.sort(cmpVal);
                return undefined;
            case "sort_by":
            case "sort_unstable_by": {
                const f = args[0];
                items.sort(function (a, b) {
                    const ord = deref(f(a, b));
                    if (ord && ord.__rs === 2) return ord.__var === "Less" ? -1 : ord.__var === "Greater" ? 1 : 0;
                    return Number(ord);
                });
                return undefined;
            }
            case "sort_by_key":
            case "sort_by_cached_key":
            case "sort_unstable_by_key": {
                const f = args[0];
                items.sort(function (a, b) { return cmpVal(f(a), f(b)); });
                return undefined;
            }
            case "dedup_by_key": {
                if (items.length <= 1) return undefined;
                const f = args[0];
                let w = 1, prevK = f(items[0]);
                for (let i = 1; i < items.length; i++) {
                    const k = f(items[i]);
                    if (!eq(k, prevK)) { items[w++] = items[i]; prevK = k; }
                }
                items.length = w;
                return undefined;
            }
            case "chunks": case "chunks_exact": case "chunks_mut": case "chunks_exact_mut": case "windows": case "rchunks": {
                const sz = Number(deref(args[0])), step = name === "windows" ? 1 : sz;
                if (sz <= 0) R.panic(name === "windows" ? "window size must be non-zero" : "chunk size must be non-zero");
                const whole = name === "windows" || name.indexOf("exact") >= 0, mut = name.slice(-3) === "mut", n = items.length;
                let pos = 0;
                return mkIter(function () {
                    if (whole ? pos + sz > n : pos >= n) return ITER_DONE;
                    const end = Math.min(pos + sz, n), from = pos;
                    pos += step;
                    if (name === "rchunks") return sliceOf(items.slice(n - end, n - from));
                    return mut ? rt.subView(v, from, end) : sliceOf(items.slice(from, end));
                });
            }
            // The steps `core::slice` takes, which decide what is found among
            // equal elements.
            case "binary_search": case "binary_search_by": case "binary_search_by_key": {
                const target = args[0], f = args[1];
                const at = name === "binary_search" ? function (x) { return cmpVal(x, target); }
                    : name === "binary_search_by" ? function (x) { return rt.orderNum(target(x)); }
                    : function (x) { return cmpVal(f(x), target); };
                let size = items.length, base = 0;
                if (size === 0) return Err(0);
                while (size > 1) {
                    const half = size >>> 1, mid = base + half;
                    if (at(items[mid]) <= 0) base = mid;
                    size -= half;
                }
                const c = at(items[base]);
                return c === 0 ? Ok(base) : Err(base + (c < 0 ? 1 : 0));
            }
            case "contains": {
                const target = args[0];
                for (let i = 0; i < items.length; i++) if (eq(items[i], target)) return true;
                return false;
            }
            case "first": return items.length === 0 ? None : Some(items[0]);
            case "last": return items.length === 0 ? None : Some(items[items.length - 1]);
            case "first_mut": return items.length === 0 ? None : Some(R.mkIdxRef(v, 0));
            case "last_mut": return items.length === 0 ? None : Some(R.mkIdxRef(v, items.length - 1));
            case "get": case "get_mut": {
                const k = deref(args[0]);
                if (k && k.__rs === 9) {
                    const st = k.start === null ? 0 : Number(k.start);
                    const en = k.end === null ? items.length : k.inclusive ? Number(k.end) + 1 : Number(k.end);
                    if (st > en || en > items.length) return None;
                    return Some(name === "get" ? sliceOf(items.slice(st, en)) : rt.subView(v, st, en));
                }
                const i = Number(k);
                if (!(i >= 0 && i < items.length)) return None;
                return Some(name === "get" ? items[i] : rt.itemRef(items, i));
            }
            case "swap": return R.vecSwap(v, Number(deref(args[0])), Number(deref(args[1])));
            case "split_at": {
                const mid = Number(deref(args[0]));
                if (mid > items.length) R.panic("mid > len");
                return R.mkTuple([sliceOf(items.slice(0, mid)), sliceOf(items.slice(mid))]);
            }
            case "split_off": {
                const at = Number(deref(args[0]));
                if (at > items.length) R.panic("`at` split index (is " + at + ") should be <= len (is " + items.length + ")");
                return sliceOf(items.splice(at));
            }
            // Pieces are strings or slices; the first one tells.
            case "join": case "concat": {
                const first = items.length ? deref(items[0]) : null;
                if (first && first.__rs === 7) {
                    const out = [], sep = name === "join" ? deref(args[0]) : null;
                    for (let i = 0; i < items.length; i++) {
                        if (i && sep !== null) (sep.__rs === 7 ? sep.items : [sep]).forEach(function (x) { out.push(cloneVal(x)); });
                        const part = deref(items[i]).items;
                        for (let k = 0; k < part.length; k++) out.push(cloneVal(part[k]));
                    }
                    return sliceOf(out);
                }
                if (!first && typeArgs && typeArgs[0] && typeArgs[0].indexOf("Vec") === 0) return sliceOf([]);
                return R.mkString(items.map(strVal).join(name === "join" ? strVal(args[0]) : ""));
            }
            case "starts_with": {
                const needle = deref(args[0]);
                if (!needle || needle.__rs !== 7 || needle.items.length > items.length) return false;
                for (let i = 0; i < needle.items.length; i++) if (!eq(items[i], needle.items[i])) return false;
                return true;
            }
            case "ends_with": {
                const needle = deref(args[0]);
                if (!needle || needle.__rs !== 7 || needle.items.length > items.length) return false;
                const off = items.length - needle.items.length;
                for (let i = 0; i < needle.items.length; i++) if (!eq(items[off + i], needle.items[i])) return false;
                return true;
            }
            case "iter":
            case "into_iter":
                return intoIter(v);
            case "iter_mut": {
                let i = 0;
                return mkIter(function () {
                    return i >= items.length ? ITER_DONE : rt.itemRef(items, i++);
                });
            }
            case "drain": {
                const b = spanOf(args[0], items.length);
                return arrayIter(items.splice(b[0], b[1] - b[0]));
            }
            case "as_slice":
            case "as_mut_slice":
            case "as_mut":
            case "as_ref":
            case "borrow":
            case "leak":
            case "as_ptr":
            case "as_mut_ptr":
            case "into_boxed_slice":
                return v;
            case "to_vec":
            case "to_owned":
            case "clone": return cloneVal(v);
            case "reserve":
            case "reserve_exact":
            case "shrink_to":
            case "shrink_to_fit":
                return undefined;
            case "fill": {
                const val = args[0];
                for (let i = 0; i < items.length; i++) items[i] = cloneVal(val);
                return undefined;
            }
            case "repeat": {
                const n = Number(deref(args[0]));
                const out = [];
                for (let k = 0; k < n; k++) for (let i = 0; i < items.length; i++) out.push(cloneVal(items[i]));
                return { __rs: 7, items: out };
            }
        }
        return userBuiltin(v, "Vec,[]", name, args);
    }

    // ---- HashMap / BTreeMap methods (including Entry API) ----
    function callMapMethod(m, name, args) {
        switch (name) {
            case "len": return m.map.size;
            case "is_empty": return m.map.size === 0;
            case "clear": m.map.clear(); return undefined;
            case "insert": return mapSetRaw(m, args[0], args[1]);
            case "get": return mapGetOpt(m, args[0]);
            case "get_mut": {
                const mk = mapKeyOf(args[0], m.map);
                if (!m.map.has(mk)) return typedNone(m.valType);
                return Some(mapRef(m, mk));
            }
            case "remove": {
                const mk = mapKeyOf(args[0], m.map);
                const prev = m.map.get(mk);
                if (!prev) return typedNone(m.valType);
                m.map.delete(mk);
                return Some(prev[1]);
            }
            case "remove_entry": case "get_key_value": {
                const mk = mapKeyOf(args[0], m.map), e = m.map.get(mk);
                if (!e) return None;
                if (name === "remove_entry") m.map.delete(mk);
                return Some(R.mkTuple([e[0], e[1]]));
            }
            case "values_mut": {
                let i = 0;
                const entries = mapEntries(m);
                return mkIter(function () { return i >= entries.length ? ITER_DONE : mapRef(m, mapKeyOf(entries[i++][0], m.map)); });
            }
            case "range": case "range_mut": {
                const r = deref(args[0]);
                const entries = mapEntries(m).filter(function (e) {
                    return (r.start === null || cmpVal(e[0], r.start) >= 0)
                        && (r.end === null || (r.inclusive ? cmpVal(e[0], r.end) <= 0 : cmpVal(e[0], r.end) < 0));
                });
                return arrayIter(entries.map(function (e) {
                    return R.mkTuple([e[0], name === "range" ? e[1] : mapRef(m, mapKeyOf(e[0], m.map))]);
                }));
            }
            case "drain": {
                const it = intoIter(m);
                m.map.clear();
                return it;
            }
            case "append": {
                const other = deref(args[0]);
                for (const [mk, e] of other.map) m.map.set(rt.mapKeyIn(mk, e[0], m.map), e);
                other.map.clear();
                return undefined;
            }
            case "split_off": {
                const out = mkMap(m.ordered);
                for (const [mk, e] of Array.from(m.map)) if (cmpVal(e[0], args[0]) >= 0) { out.map.set(mk, e); m.map.delete(mk); }
                return out;
            }
            case "reserve": case "shrink_to_fit": return undefined;
            case "capacity": return m.map.size;
            case "eq": return eq(m, args[0]);
            case "contains_key": return m.map.has(mapKeyOf(args[0], m.map));
            case "keys":
            case "into_keys": {
                const entries = mapEntries(m);
                let i = 0;
                return mkIter(function () { return i >= entries.length ? ITER_DONE : entries[i++][0]; });
            }
            case "values":
            case "into_values": {
                const entries = mapEntries(m);
                let i = 0;
                return mkIter(function () { return i >= entries.length ? ITER_DONE : entries[i++][1]; });
            }
            case "first_key_value": {
                let best = null;
                for (const e of m.map.values()) {
                    if (best === null || cmpVal(e[0], best[0]) < 0) best = e;
                }
                return best === null ? None : Some(R.mkTuple([best[0], best[1]]));
            }
            case "last_key_value": {
                let best = null;
                for (const e of m.map.values()) {
                    if (best === null || cmpVal(e[0], best[0]) > 0) best = e;
                }
                return best === null ? None : Some(R.mkTuple([best[0], best[1]]));
            }
            case "first_entry": case "last_entry": {
                const sign = name === "first_entry" ? 1 : -1;
                let best = null;
                for (const e of m.map.values()) {
                    if (best === null || sign * cmpVal(e[0], best[0]) < 0) best = e;
                }
                return best === null ? None : Some(R.entry(m, best[0]));
            }
            case "pop_first": {
                let bestMk = null, best = null;
                for (const [mk, e] of m.map) {
                    if (best === null || cmpVal(e[0], best[0]) < 0) { bestMk = mk; best = e; }
                }
                if (best === null) return None;
                m.map.delete(bestMk);
                return Some(R.mkTuple([best[0], best[1]]));
            }
            case "pop_last": {
                let bestMk = null, best = null;
                for (const [mk, e] of m.map) {
                    if (best === null || cmpVal(e[0], best[0]) > 0) { bestMk = mk; best = e; }
                }
                if (best === null) return None;
                m.map.delete(bestMk);
                return Some(R.mkTuple([best[0], best[1]]));
            }
            case "iter":
            case "into_iter":
                return intoIter(m);
            case "iter_mut": {
                const entries = mapEntries(m);
                let i = 0;
                return mkIter(function () {
                    if (i >= entries.length) return ITER_DONE;
                    const e = entries[i++];
                    return R.mkTuple([e[0], mapRef(m, mapKeyOf(e[0], m.map))]);
                });
            }
            case "extend": {
                const it = intoIter(args[0]);
                for (;;) {
                    const x = it.next();
                    if (x === ITER_DONE) break;
                    const t = deref(x);
                    if (t && t.__rs === 3) mapSetRaw(m, t.__items[0], t.__items[1]);
                }
                return undefined;
            }
            case "retain": {
                const f = args[0];
                for (const [mk, e] of Array.from(m.map.entries())) {
                    if (!deref(f(e[0], mapRef(m, mk)))) m.map.delete(mk);
                }
                return undefined;
            }
            case "entry": return R.entry(m, args[0]);
            case "clone": return cloneVal(m);
        }
        return userBuiltin(m, m.ordered ? "BTreeMap" : "HashMap", name, args);
    }

    // ---- HashSet / BTreeSet methods ----
    function callSetMethod(s, name, args) {
        switch (name) {
            case "len": return s.set.size;
            case "is_empty": return s.set.size === 0;
            case "clear": s.set.clear(); return undefined;
            case "insert": {
                const mk = mapKeyOf(args[0], s.set);
                if (s.set.has(mk)) return false;
                s.set.set(mk, args[0]);
                return true;
            }
            case "remove": return s.set.delete(mapKeyOf(args[0], s.set));
            case "contains": return s.set.has(mapKeyOf(args[0], s.set));
            case "iter":
            case "into_iter": return intoIter(s);
            case "union": case "intersection": case "difference": case "symmetric_difference": {
                const other = deref(args[0]), out = [];
                for (const [mk, v] of s.set) {
                    if (name === "union" || other.set.has(rt.mapKeyIn(mk, v, other.set)) === (name === "intersection")) out.push(v);
                }
                if (name === "union" || name === "symmetric_difference") {
                    for (const [mk, v] of other.set) if (!s.set.has(rt.mapKeyIn(mk, v, s.set))) out.push(v);
                }
                if (s.ordered) out.sort(cmpVal);
                return arrayIter(out);
            }
            case "get": case "take": {
                const mk = mapKeyOf(args[0], s.set);
                if (!s.set.has(mk)) return None;
                const v = s.set.get(mk);
                if (name === "take") s.set.delete(mk);
                return Some(v);
            }
            case "replace": {
                const mk = mapKeyOf(args[0], s.set), old = s.set.has(mk) ? Some(s.set.get(mk)) : None;
                s.set.set(mk, args[0]);
                return old;
            }
            case "extend":
                for (let it = intoIter(args[0]), x = it.next(); x !== ITER_DONE; x = it.next()) setAddRaw(s, x);
                return undefined;
            case "append": {
                const other = deref(args[0]);
                for (const v of other.set.values()) setAddRaw(s, v);
                other.set.clear();
                return undefined;
            }
            case "retain":
                for (const [mk, v] of Array.from(s.set)) if (!deref(args[0](v))) s.set.delete(mk);
                return undefined;
            case "drain": {
                const it = intoIter(s);
                s.set.clear();
                return it;
            }
            case "first": case "last": case "pop_first": case "pop_last": {
                let best = ITER_DONE;
                const sign = name.indexOf("first") >= 0 ? -1 : 1;
                for (const v of s.set.values()) if (best === ITER_DONE || cmpVal(v, best) * sign > 0) best = v;
                if (best === ITER_DONE) return None;
                if (name.indexOf("pop") === 0) s.set.delete(mapKeyOf(best, s.set));
                return Some(best);
            }
            case "range": {
                const r = deref(args[0]);
                return arrayIter(setItems(s).filter(function (v) {
                    return (r.start === null || cmpVal(v, r.start) >= 0)
                        && (r.end === null || (r.inclusive ? cmpVal(v, r.end) <= 0 : cmpVal(v, r.end) < 0));
                }));
            }
            case "reserve": case "shrink_to_fit": return undefined;
            case "eq": return eq(s, args[0]);
            case "is_subset": {
                const other = deref(args[0]);
                for (const [mk, v] of s.set) if (!other.set.has(rt.mapKeyIn(mk, v, other.set))) return false;
                return true;
            }
            case "is_superset": {
                const other = deref(args[0]);
                for (const [mk, v] of other.set) if (!s.set.has(rt.mapKeyIn(mk, v, s.set))) return false;
                return true;
            }
            case "is_disjoint": {
                const other = deref(args[0]);
                for (const [mk, v] of s.set) if (other.set.has(rt.mapKeyIn(mk, v, other.set))) return false;
                return true;
            }
            case "clone": return cloneVal(s);
        }
        return userBuiltin(s, s.ordered ? "BTreeSet" : "HashSet", name, args);
    }

    // ---- VecDeque & BinaryHeap methods ----
    function dequeGrow(d) {
        const old = d.buf, cap = old.length, n = d.len, m = cap - 1, h = d.head;
        const nb = new Array(cap << 1);
        for (let i = 0; i < n; i++) nb[i] = old[(h + i) & m];
        d.buf = nb;
        d.head = 0;
    }
    function callDequeMethod(d, name, args) {
        switch (name) {
            case "len": return d.len;
            case "is_empty": return d.len === 0;
            case "clear": d.buf = new Array(8); d.head = 0; d.len = 0; return undefined;
            case "push_back": return R.push_back(d, args[0]);
            case "push_front":
                if (d.len === d.buf.length) dequeGrow(d);
                d.head = (d.head - 1) & (d.buf.length - 1);
                d.buf[d.head] = args[0];
                d.len++;
                return undefined;
            case "pop_back": {
                if (d.len === 0) return None;
                d.len--;
                const idx = (d.head + d.len) & (d.buf.length - 1);
                const v = d.buf[idx];
                d.buf[idx] = undefined;
                return Some(v);
            }
            case "pop_front": return R.pop_front(d);
            case "front": return d.len === 0 ? None : Some(d.buf[d.head]);
            case "back": return d.len === 0 ? None : Some(d.buf[(d.head + d.len - 1) & (d.buf.length - 1)]);
            case "get": {
                const i = Number(deref(args[0]));
                return (i >= 0 && i < d.len) ? Some(d.buf[(d.head + i) & (d.buf.length - 1)]) : None;
            }
            case "iter":
            case "into_iter": return intoIter(d);
            case "clone": return cloneVal(d);
            case "front_mut": return d.len === 0 ? None : Some(rt.itemRef(d.buf, d.head));
            case "back_mut": return d.len === 0 ? None : Some(rt.itemRef(d.buf, (d.head + d.len - 1) & (d.buf.length - 1)));
            case "get_mut": {
                const i = Number(deref(args[0]));
                return i < d.len ? Some(rt.itemRef(d.buf, (d.head + i) & (d.buf.length - 1))) : None;
            }
            case "iter_mut": {
                let i = 0;
                return mkIter(function () {
                    return i >= d.len ? ITER_DONE : rt.itemRef(d.buf, (d.head + i++) & (d.buf.length - 1));
                });
            }
            case "extend":
                for (let it = intoIter(args[0]), x = it.next(); x !== ITER_DONE; x = it.next()) R.push_back(d, x);
                return undefined;
            case "append": {
                const other = deref(args[0]);
                while (other.len) R.push_back(d, R.pop_front(other, true));
                return undefined;
            }
            case "make_contiguous": return rt.contiguous(d);
            case "as_slices": return R.mkTuple([sliceOf(rt.dequeToArray(d)), sliceOf([])]);
            case "remove": {
                const i = Number(deref(args[0])), items = rt.dequeToArray(d);
                if (!(i < items.length)) return None;
                const old = items.splice(i, 1)[0];
                refill(d, items);
                return Some(old);
            }
            case "swap_remove_back": case "swap_remove_front": {
                const i = Number(deref(args[0])), items = rt.dequeToArray(d);
                if (!(i < items.length)) return None;
                const old = items[i], end = name === "swap_remove_back" ? items.length - 1 : 0;
                items[i] = items[end];
                items.splice(end, 1);
                refill(d, items);
                return Some(old);
            }
        }
        // Everything else works on the elements in order.
        const flat = sliceOf(rt.dequeToArray(d));
        const out = callVecMethod(flat, name, args);
        refill(d, flat.items);
        return out;
    }
    function refill(d, items) {
        const fresh = rt.mkDeque(items);
        d.buf = fresh.buf;
        d.head = 0;
        d.len = fresh.len;
    }
    // The elements as one slice, after moving them to the start of the buffer.
    rt.contiguous = function (d) {
        if (d.head !== 0) refill(d, rt.dequeToArray(d));
        return d.len === d.buf.length ? sliceOf(d.buf) : rt.subView(sliceOf(d.buf), 0, d.len);
    };

    function callHeapMethod(h, name, args) {
        switch (name) {
            case "len": return h.items.length;
            case "is_empty": return h.items.length === 0;
            case "clear": h.items.length = 0; return undefined;
            case "push": {
                h.items.push(args[0]);
                let i = h.items.length - 1;
                while (i > 0) {
                    const p = (i - 1) >> 1;
                    if (cmpVal(h.items[i], h.items[p]) > 0) {
                        const tmp = h.items[i]; h.items[i] = h.items[p]; h.items[p] = tmp;
                        i = p;
                    } else break;
                }
                return undefined;
            }
            case "pop": {
                if (h.items.length === 0) return None;
                const top = h.items[0];
                const last = h.items.pop();
                if (h.items.length > 0) {
                    h.items[0] = last;
                    let i = 0;
                    const n = h.items.length;
                    for (;;) {
                        let largest = i;
                        const l = 2 * i + 1, r = 2 * i + 2;
                        if (l < n && cmpVal(h.items[l], h.items[largest]) > 0) largest = l;
                        if (r < n && cmpVal(h.items[r], h.items[largest]) > 0) largest = r;
                        if (largest === i) break;
                        const tmp = h.items[i]; h.items[i] = h.items[largest]; h.items[largest] = tmp;
                        i = largest;
                    }
                }
                return Some(top);
            }
            case "peek": return h.items.length === 0 ? None : Some(h.items[0]);
            case "into_sorted_vec": {
                const out = h.items.slice().sort(cmpVal);
                h.items.length = 0;
                return { __rs: 7, items: out };
            }
            case "clone": return cloneVal(h);
            case "into_vec": case "as_slice": return sliceOf(h.items);
            case "iter": case "into_iter": return arrayIter(h.items);
            case "drain": return arrayIter(h.items.splice(0));
            case "extend":
                for (let it = intoIter(args[0]), x = it.next(); x !== ITER_DONE; x = it.next()) callHeapMethod(h, "push", [x]);
                return undefined;
            case "append": {
                const other = deref(args[0]);
                other.items.splice(0).forEach(function (x) { callHeapMethod(h, "push", [x]); });
                return undefined;
            }
            case "retain":
                h.items.splice(0).forEach(function (x) { if (deref(args[0](x))) callHeapMethod(h, "push", [x]); });
                return undefined;
        }
        return userBuiltin(h, "BinaryHeap", name, args);
    }

    // ---- Smart pointers, Mutex, RwLock, Cell, RefCell, Atomic ----
    // `used` counts the shared borrows, or is -1 during an exclusive one.
    // Only programs that ask for it have their guards released on time.
    function guardOf(sp, mut) {
        const g = { __rs: 14, kind: "guard", get: function () { return sp.v; }, set: function (x) { sp.v = x; } };
        if (rt.guards) {
            sp.used = mut ? -1 : (sp.used || 0) + 1;
            g.cell = sp;
            g.mut = mut;
        }
        return g;
    }
    function inUse(sp, mut) {
        return rt.guards && (mut ? sp.used : sp.used < 0);
    }
    function borrowError(mut) {
        const type = mut ? "BorrowMutError" : "BorrowError";
        return Err({ __rs: 15, kind: "std_error", type: type, msg: mut ? "already borrowed" : "already mutably borrowed", dbg: type });
    }
    function lockError() {
        return Err({ __rs: 15, kind: "std_error", type: "TryLockError", msg: "try_lock failed because the operation would block", dbg: "WouldBlock" });
    }
    function callSmartMethod(sp, name, args, typeArgs, recvTy) {
        const kind = sp.kind;
        switch (kind) {
            case "box": case "rc": case "arc":
                if (name === "clone") return cloneVal(sp);
                if (name === "as_ref" || name === "deref" || name === "borrow" && rt.typeTagOf(sp.v) !== "smart:refcell") return sp.v;
                if (name === "as_mut" || name === "deref_mut") return rt.itemRef(sp, "v");
                // Auto-deref method call to inner value!
                return R.callMethod(sp.v, name, args, typeArgs, recvTy);
            case "weak":
                if (name === "upgrade") return sp.p && sp.p.strong > 0 ? Some(rt.shareRc(sp.p)) : None;
                if (name === "clone") return rt.shareRc(sp);
                if (name === "strong_count") return sp.p ? sp.p.strong : 0;
                if (name === "weak_count") return sp.p && sp.p.strong ? sp.p.weak : 0;
                break;
            case "cell": case "refcell":
                if (name === "get" || name === "into_inner") return cloneVal(sp.v);
                if (name === "set") { sp.v = args[0]; return undefined; }
                if (name === "replace") { const old = sp.v; sp.v = args[0]; return old; }
                if (name === "take") { const old = sp.v; sp.v = rt.defaultOf(typeArgs && typeArgs[0] || rt.typeTagOf(old)); return old; }
                if (name === "swap") { const o = deref(args[0]), x = sp.v; sp.v = o.v; o.v = x; return undefined; }
                if (name === "update") { sp.v = args[0](sp.v); return undefined; }
                if (name === "replace_with") { const old = sp.v; sp.v = args[0](rt.itemRef(sp, "v")); return old; }
                if (name === "borrow" || name === "borrow_mut") {
                    const mut = name === "borrow_mut";
                    if (inUse(sp, mut)) R.panic(mut ? "RefCell already borrowed" : "RefCell already mutably borrowed");
                    return guardOf(sp, mut);
                }
                if (name === "try_borrow" || name === "try_borrow_mut") {
                    const mut = name === "try_borrow_mut";
                    return inUse(sp, mut) ? borrowError(mut) : Ok(guardOf(sp, mut));
                }
                if (name === "get_mut" || name === "as_ptr") return rt.itemRef(sp, "v");
                if (name === "clone") return cloneVal(sp);
                break;
            case "mutex": case "rwlock":
                if (name === "lock" || name === "write" || name === "read") return Ok(guardOf(sp, name !== "read"));
                if (name === "try_lock" || name === "try_write" || name === "try_read") {
                    const mut = name !== "try_read";
                    return inUse(sp, mut) ? lockError() : Ok(guardOf(sp, mut));
                }
                if (name === "into_inner") return Ok(sp.v);
                if (name === "get_mut") return Ok(rt.itemRef(sp, "v"));
                if (name === "is_poisoned") return false;
                break;
            case "tokio_mutex": case "tokio_rwlock":
                if (name === "lock" || name === "read" || name === "write") return Promise.resolve(guardOf(sp, name !== "read"));
                if (name === "try_lock" || name === "try_write" || name === "try_read") {
                    const mut = name !== "try_read";
                    return inUse(sp, mut) ? lockError() : Ok(guardOf(sp, mut));
                }
                if (name === "into_inner") return sp.v;
                break;
            case "guard":
                if (name === "clone") return cloneVal(sp.get());
                if (name === "deref" || name === "deref_mut") return sp.get();
                return R.callMethod(sp.get(), name, args, typeArgs, recvTy);
            case "oncelock":
                if (name === "get") return sp.has ? Some(sp.v) : None;
                if (name === "set") {
                    if (sp.has) return Err(args[0]);
                    sp.v = args[0]; sp.has = true; return Ok(undefined);
                }
                if (name === "get_or_init") {
                    if (!sp.has) { sp.v = args[0](); sp.has = true; }
                    return sp.v;
                }
                break;
            case "lazylock":
                if (!sp.has) { sp.v = sp.init(); sp.has = true; }
                return R.callMethod(sp.v, name, args, typeArgs, recvTy);
            case "atomic": {
                const old = sp.v, op = /^fetch_(add|sub|and|or|xor|nand|max|min)$/.exec(name);
                if (name === "load" || name === "into_inner") return old;
                if (name === "store") { sp.v = args[0]; return undefined; }
                if (name === "swap") { sp.v = args[0]; return old; }
                if (op) {
                    if (op[1] === "max" || op[1] === "min") sp.v = (args[0] > old) === (op[1] === "max") ? args[0] : old;
                    else if (typeof old === "boolean") sp.v = op[1] === "and" ? old && args[0] : op[1] === "or" ? old || args[0] : op[1] === "xor" ? old !== args[0] : !(old && args[0]);
                    else if (op[1] === "nand") sp.v = R.inot(rt.intMode("wrapping", "and", old, args[0], sp.ty), sp.ty);
                    else sp.v = rt.intMode("wrapping", op[1], old, args[0], sp.ty);
                    return old;
                }
                if (name === "compare_exchange" || name === "compare_exchange_weak") {
                    if (!eq(old, args[0])) return Err(old);
                    sp.v = args[1];
                    return Ok(old);
                }
                if (name === "fetch_update") {
                    const r = args[2](old);
                    if (r.__var === "None") return Err(old);
                    sp.v = r.__data[0];
                    return Ok(old);
                }
                break;
            }
        }
        R.panic("unknown " + sp.kind + " method `" + name + "`");
    }

    // Scalar call sites emitted by emit_method_call. Only direct receivers
    // with the matching tag can bypass the general method and trait lookup.
    R.len = function (v) {
        if (v) {
            switch (v.__rs) {
                case 7: case 13: return v.items.length;
                case 10: return v.map.size;
                case 11: return v.set.size;
                case 12: return v.len;
            }
        }
        return R.callMethod(v, "len", []);
    };
    R.vecSwap = function (v, a, b) {
        const items = v.items, n = items.length;
        if (!(a < n)) R.boundsPanic(n, a);
        if (!(b < n)) R.boundsPanic(n, b);
        const x = items[a];
        items[a] = items[b];
        items[b] = x;
    };
    // Sort integers. Without BigInts among them the engine can do it alone.
    R.sortInts = function (v) {
        const items = v.items, n = items.length;
        let i = 0;
        while (i < n && typeof items[i] === "number") i++;
        if (i < n || n < 8) {
            items.sort(function (a, b) { return a < b ? -1 : a > b ? 1 : 0; });
            return;
        }
        const sorted = Float64Array.from(items).sort();
        for (i = 0; i < n; i++) items[i] = sorted[i];
    };
    R.strStarts = function (s, x) { return s.startsWith(x); };
    R.strEnds = function (s, x) { return s.endsWith(x); };
    R.strHas = function (s, x) { return s.indexOf(x) >= 0; };
    R.push = function (v, item) {
        if (!v || v.__rs !== 7) return R.callMethod(v, "push", [item]);
        v.items.push(item);
    };
    R.get = function (v, k) {
        if (v && v.__rs === 10) return mapGetOpt(v, k);
        if (v && v.__rs === 7 && typeof k === "number") {
            return k >= 0 && k < v.items.length ? Some(v.items[k]) : None;
        }
        return R.callMethod(v, "get", [k]);
    };
    R.insert = function (m, key, value) {
        if (m && m.__rs === 10) return mapSetRaw(m, key, value);
        return R.callMethod(m, "insert", [key, value]);
    };
    R.entry = function (m, key) {
        if (!m || m.__rs !== 10) return R.callMethod(m, "entry", [key]);
        return { __rs: 15, kind: "entry", map: m, key: key, mk: mapKeyOf(key, m.map) };
    };
    R.or_insert = function (e, value) {
        if (!e || e.__rs !== 15 || e.kind !== "entry") return R.callMethod(e, "or_insert", [value]);
        if (!e.map.map.has(e.mk)) e.map.map.set(e.mk, [e.key, value]);
        return mapRef(e.map, e.mk);
    };
    R.entryOrInsert = function (m, key, value) {
        if (!m || m.__rs !== 10) return R.or_insert(R.entry(m, key), value);
        const mk = mapKeyOf(key, m.map);
        if (!m.map.has(mk)) m.map.set(mk, [key, value]);
        return mapRef(m, mk);
    };
    // The temporary &mut returned by or_insert cannot escape this expression.
    // Numeric counters need a single lookup, no Entry or reference objects.
    // `max` is the largest sum that needs no overflow check.
    R.addEntryOrInsert = function (m, key, value, rhs, max, ty) {
        if (!m || m.__rs !== 10) return R.addAssignRef(R.entryOrInsert(m, key, value), rhs, max, ty);
        // These keys already have mapKeyOf's canonical representation.
        // Keep wider numbers, escaped strings and references on that path.
        const mk = (typeof key === "number" && (key | 0) === key)
            || (typeof key === "string" && key.charCodeAt(0) !== 0) ? key : mapKeyOf(key, m.map);
        const pair = m.map.get(mk);
        const current = pair ? pair[1] : value;
        let sum = typeof current === "number" && typeof rhs === "number" ? current + rhs : NaN;
        if (!(sum <= max && sum >= 0)) {
            if (rt.isPlace(current)) {
                if (!pair) m.map.set(mk, [key, current]);
                return R.addAssignRef(current, rhs, max, ty);
            }
            sum = addTyped(current, rhs, ty);
        }
        if (pair) pair[1] = sum;
        else m.map.set(mk, [key, sum]);
    };
    R.push_back = function (d, value) {
        if (!d || d.__rs !== 12) return R.callMethod(d, "push_back", [value]);
        if (d.len === d.buf.length) dequeGrow(d);
        d.buf[(d.head + d.len) & (d.buf.length - 1)] = value;
        d.len++;
    };
    R.pop_front = function (d, unwrap) {
        if (!d || d.__rs !== 12) {
            const result = R.callMethod(d, "pop_front", []);
            return unwrap ? R.unwrap(result) : result;
        }
        if (d.len === 0) return unwrap ? R.unwrap(None) : None;
        const v = d.buf[d.head];
        d.buf[d.head] = undefined;
        d.head = (d.head + 1) & (d.buf.length - 1);
        d.len--;
        return unwrap ? v : Some(v);
    };
    R.unwrap = function (v) {
        if (v && v.__rs === 2 && ((v.__enum === "Option" && v.__var === "Some")
            || (v.__enum === "Result" && v.__var === "Ok"))) return v.__data[0];
        return R.callMethod(v, "unwrap", []);
    };

    // A range is its own iterator: stepping it moves its bounds.
    function rangeIter(r) {
        const it = mkIter(function () {
            const x = intoIter(r).next();
            if (x !== ITER_DONE) r.start = x && x.__rs === 5 ? R.mkChar(x.cp + 1) : typeof x === "bigint" ? rt.canon(x + 1n) : x + 1;
            return x;
        });
        return it;
    }
    function downFrom(r) {
        const lo = r.start;
        let cur = r.inclusive ? r.end : r.end - 1;
        return mkIter(function () { return cur >= lo ? cur-- : ITER_DONE; });
    }

    rt.iterItems = function (it) {
        const out = [];
        for (let x = it.next(); x !== ITER_DONE; x = it.next()) out.push(x);
        return out;
    };

    // ---- Unified Method Dispatch ----
    const noTypeArgs = [];
    // `typeArgs[0]` is the result type where it decides what happens, and
    // `recvTy` the type of a number receiver.
    // `dyn Any`. Values carry no number type, so those cannot be told apart.
    function downcast(recv, v, name, type) {
        const t = rt.parseTy(type || ""), num = rt.INTS[t.n] || t.n === "f64" || t.n === "f32";
        if (num && (typeof v === "number" || typeof v === "bigint")) {
            R.panic("ZIPP cannot tell which number type a `dyn Any` holds");
        }
        // An `anyhow::Error` answers for the errors it holds.
        while (v && v.kind === "anyhow_error" && v.__rs === 15 && v.inner !== null) recv = v = v.inner;
        let tag = v === undefined || v === null ? "()" : rt.typeTagOf(v);
        if (tag === "std:std_error") tag = v.type;
        if (tag === "std:io_error") tag = "io::Error";
        // The message of a panic is a `&str` or a `String`.
        if (v && v.payload) tag = v.payload === "any" ? (t.n === "str" ? "str" : "String") : v.payload;
        const same = tag === t.n;
        if (name === "is") return same;
        if (name === "downcast") return same ? Ok(recv) : Err(recv);
        return same ? Some(name === "downcast_ref" ? v : R.refOf(v)) : None;
    }
    // The pointer to `v` that a method with `self: Box<Self>` takes.
    function pointerTo(recv, v, kind) {
        while (recv && recv.__rs === 6) recv = rt.derefOne(recv);
        return recv && recv.__rs === 14 ? recv : rt.mkSmart(kind, v);
    }
    // `Into::into` and `From::from` as function values.
    R.intoFn = function (to, from) {
        return function (x) { return R.callMethod(x, "into", [], [to], from); };
    };
    // The method of a struct or enum of the program. A comparison that it
    // implements for other operands only leaves the derived one.
    function userMethod(v, tag, name, args) {
        const m = rt.lookupUserMethod(tag, name);
        if (!m) return null;
        if (args.length === 1 && (name === "eq" || name === "partial_cmp")) return rt.ownCompare(name, v, args[0], m);
        return rt.pickMethod(m, args);
    }
    R.callMethod = function (rawRecv, name, args, typeArgs, recvTy) {
        args = args || [];
        typeArgs = typeArgs || noTypeArgs;
        // Keep `rawRecv` before full deref when smart pointers or mut refs own the method directly
        let tag = rawRecv && typeof rawRecv === "object" ? rawRecv.__rs : 0;
        // A reference to a pointer answers the pointer's own methods.
        while (tag === 6) {
            const inner = rt.derefOne(rawRecv);
            if (!inner || typeof inner !== "object" || (inner.__rs !== 6 && inner.__rs !== 14)) break;
            rawRecv = inner;
            tag = inner.__rs;
        }
        if (tag === 14) {
            if (rawRecv.kind !== "box" && rawRecv.kind !== "rc" && rawRecv.kind !== "arc" && rawRecv.kind !== "guard") {
                return callSmartMethod(rawRecv, name, args, typeArgs, recvTy);
            }
            if (name === "clone" || name === "as_ref" || name === "as_mut" || name === "deref" || name === "deref_mut") {
                return callSmartMethod(rawRecv, name, args, typeArgs, recvTy);
            }
        }
        // Check `Option::take` / `Option::replace` which mutate the binding through `rawRecv`
        const v = tag === 6 || tag === 14 ? deref(rawRecv) : rawRecv;
        if (name === "hash" && args.length === 1) {
            const state = deref(args[0]), own = v && (v.__rs === 1 ? v.__type : v.__rs === 2 ? v.__enum : null);
            if (state && state.kind === "hasher" && !(own && rt.lookupUserMethod(own, "hash"))) {
                return rt.callStdMethod(state, "write_value", [v]);
            }
        }
        if (v === undefined || v === null) {
            if (name === "clone") return undefined;
            if (rt.lookupUserMethod("()", name)) return userBuiltin(v, "()", name, args);
            R.panic("method `" + name + "` called on unit `()`");
        }
        const t = typeof v;
        if (typeArgs.length === 1 && args.length === 0 && (name === "is" || name.indexOf("downcast") === 0)) {
            return downcast(rawRecv, v, name, typeArgs[0]);
        }
        if (t === "string") return callStrMethod(v, name, args, typeArgs);
        if (t === "number" || t === "bigint") {
            if (name === "into_response") return rt.mkResponse(Number(v) | 0, "", null);
            if (name === "as_u16") return Number(v) & 0xFFFF;
            if (name === "into" || name === "try_into") return convertNumber(v, name, typeArgs[0], recvTy);
            return callNumMethod(v, name, args, recvTy);
        }
        if (t === "boolean") {
            if (name === "then") return v ? Some(args[0]()) : None;
            if (name === "then_some") return v ? Some(args[0]) : None;
            if (name === "to_string") return R.mkString(v ? "true" : "false");
            if (name === "clone") return v;
            if (name === "cmp") return rt.mkOrdering(Number(v) - Number(deref(args[0])));
            if (name === "not") return !v;
            if (name === "eq") return v === deref(args[0]);
            if (name !== "into") return userBuiltin(v, "bool", name, args);
        }
        if (t === "function") {
            const m = rt.lookupUserMethod("fn", name);
            if (m) return m.apply(null, [v].concat(args));
        }
        if (t === "object") {
            if (name === "into" && v.__rs >= 5 && typeArgs[0]) return R.convertInto(v, typeArgs[0]);
            switch (v.__rs) {
                case 1: {
                    const m = userMethod(v, v.__type, name, args);
                    if (m) return m.apply(null, [m.__rs_ptr_self ? pointerTo(rawRecv, v, m.__rs_ptr_self) : v].concat(args));
                    if (name === "clone") return cloneVal(v);
                    if (name === "to_string") return R.mkString(rt.fmtDisplay(v));
                    if (name === "into") return R.convertInto(v, typeArgs && typeArgs[0]);
                    if (name === "as_ref") return v;
                    if (name === "into_response" && rt.intoResponse) return rt.intoResponse(v);
                    const own = derivedMethod(v, name, args);
                    if (own !== NO_METHOD) return own;
                    // Inherit ALL Iterator adapters/consumers when struct implements `next(&mut self)`!
                    if (rt.lookupUserMethod(v.__type, "next")) {
                        return callIterMethod(intoIter(rawRecv), name, args, typeArgs);
                    }
                    // Also allow calling a closure field `(obj.cb)(args)` if field is a function
                    if (name === "into") return R.convertInto(v, typeArgs && typeArgs[0]);
                    if (name === "as_ref") return v;
                    if (typeof v[name] === "function") return v[name].apply(null, args);
                    R.panic("no method `" + name + "` found for struct `" + v.__type + "`");
                }
                case 2: {
                    if (v.__enum === "Option") return callOptionMethod(v, name, args, rawRecv, typeArgs);
                    if (v.__enum === "Result") return callResultMethod(v, name, args, typeArgs);
                    if (v.__sqlx) {
                        if (name === "as_database_error") return v.dbErr ? Some(v.dbErr) : None;
                        if (name === "to_string") return R.mkString(v.msg || "database error");
                    }
                    if (v.__enum === "Method") {
                        if (name === "as_str") return v.__var;
                        if (name === "to_string") return R.mkString(v.__var);
                        if (name === "clone") return v;
                    }
                    const m = userMethod(v, v.__enum, name, args);
                    if (m) {
                        const selfArg = m.__rs_mut_self ? rawRecv : m.__rs_ptr_self ? pointerTo(rawRecv, v, m.__rs_ptr_self) : v;
                        return m.apply(null, [selfArg].concat(args));
                    }
                    if (name === "clone") return cloneVal(v);
                    if (name === "to_string") return R.mkString(rt.fmtDisplay(v));
                    if (name === "into") return R.convertInto(v, typeArgs && typeArgs[0]);
                    if (name === "as_ref") return v;
                    if (name === "into_response" && rt.intoResponse) return rt.intoResponse(v);
                    const own = derivedMethod(v, name, args);
                    if (own !== NO_METHOD) return own;
                    if (v.__enum === "Ordering") {
                        const o = callOrderingMethod(v, name, args);
                        if (o !== NO_METHOD) return o;
                    }
                    if (rt.lookupUserMethod(v.__enum, "next")) {
                        return callIterMethod(intoIter(rawRecv), name, args, typeArgs);
                    }
                    R.panic("no method `" + name + "` found for enum `" + v.__enum + "`");
                }
                case 3:
                    if (name === "clone") return cloneVal(v);
                    if (name === "into") return R.convertInto(v, typeArgs && typeArgs[0]);
                    if (name === "as_ref") return v;
                    if (name === "into_response" && rt.intoResponse) return rt.intoResponse(v);
                    const own = derivedMethod(v, name, args);
                    return own !== NO_METHOD ? own : userBuiltin(v, "tuple", name, args);
                case 4: return callStrMethod(v, name, args, typeArgs);
                case 5: return callCharMethod(v, name, args);
                case 7: return callVecMethod(v, name, args, typeArgs);
                case 8: return callIterMethod(v, name, args, typeArgs);
                case 9:
                    if (name === "contains") {
                        const x = deref(args[0]);
                        return R.patRangeMatch(x, v.start === null ? undefined : v.start, v.end === null ? undefined : v.end, v.inclusive);
                    }
                    if (name === "into_iter" || name === "iter") return intoIter(v);
                    if (name === "is_empty") return v.start !== null && v.end !== null && (v.inclusive ? cmpVal(v.start, v.end) > 0 : cmpVal(v.start, v.end) >= 0);
                    if (name === "start" || name === "end") return v[name];
                    if (name === "eq") return eq(v, args[0]);
                    if (name === "clone") return cloneVal(v);
                    if (name === "len" && typeof v.start === "number" && typeof v.end === "number") return Math.max(0, v.end - v.start + (v.inclusive ? 1 : 0));
                    if (name === "rev" && Number.isSafeInteger(v.start) && Number.isSafeInteger(v.end)) return downFrom(v);
                    if (RANGE_STEPS.has(name)) return callIterMethod(rangeIter(v), name, args, typeArgs);
                    return callIterMethod(intoIter(v), name, args, typeArgs);
                case 10: return callMapMethod(v, name, args);
                case 11: return callSetMethod(v, name, args);
                case 12: return callDequeMethod(v, name, args);
                case 13: return callHeapMethod(v, name, args);
                case 14: return callSmartMethod(v, name, args, typeArgs, recvTy);
                case 15: return rt.callStdMethod(v, name, args, typeArgs);
            }
        }
        // Fallback for universal traits: `.into()`, `.try_into()`, `.to_string()`, `.clone()`
        if (name === "into") {
            const dst = typeArgs && typeArgs[0] ? typeArgs[0] : "";
            return dst ? R.convertInto(rawRecv, dst) : v;
        }
        if (name === "try_into") {
            const dst = typeArgs && typeArgs[0] ? typeArgs[0] : "";
            if (dst) {
                const c = rt.tryConvertTryFrom(dst, rawRecv);
                if (c !== rt.CONVERT_MISS) return c;
            }
            return Ok(v);
        }
        if (name === "to_string") return R.mkString(rt.fmtDisplay(v));
        if (name === "clone") return cloneVal(v);
        if (name === "as_ref") return v;
        return userBuiltin(v, rt.typeTagOf(v), name, args);
    };
    // Methods of the comparison traits, derived or built on the user's own.
    function derivedMethod(v, name, args) {
        switch (name) {
            case "eq": return eq(v, args[0]);
            case "ne": return !eq(v, args[0]);
            // The method that `impl Error for T {}` leaves out.
            case "source": return None;
            case "cmp": return rt.mkOrdering(cmpVal(v, args[0]));
            case "partial_cmp": {
                const c = rt.partialCmp(v, args[0]);
                return c === null ? None : Some(rt.mkOrdering(c));
            }
            case "lt": return R.lt(v, args[0]);
            case "le": return R.le(v, args[0]);
            case "gt": return R.gt(v, args[0]);
            case "ge": return R.ge(v, args[0]);
            case "max": return cmpVal(v, args[0]) > 0 ? v : args[0];
            case "min": return cmpVal(v, args[0]) <= 0 ? v : args[0];
            case "clamp": return cmpVal(v, args[0]) < 0 ? args[0] : cmpVal(v, args[1]) > 0 ? args[1] : v;
            case "to_owned": case "borrow": case "borrow_mut": case "as_mut": return name === "to_owned" ? cloneVal(v) : v;
            case "hash": rt.callStdMethod(deref(args[0]), "write_value", [v]); return undefined;
        }
        return NO_METHOD;
    }
    function callOrderingMethod(o, name, args) {
        const n = rt.orderNum(o);
        switch (name) {
            case "reverse": return rt.mkOrdering(-n);
            case "then": return n === 0 ? deref(args[0]) : o;
            case "then_with": return n === 0 ? deref(args[0]()) : o;
            case "is_eq": return n === 0;
            case "is_ne": return n !== 0;
            case "is_lt": return n < 0;
            case "is_le": return n <= 0;
            case "is_gt": return n > 0;
            case "is_ge": return n >= 0;
        }
        return NO_METHOD;
    }
    // `into` and `try_into` between number types.
    function convertNumber(v, name, target, from) {
        const inner = name === "into" ? target : target && /^Result</.test(target) ? rt.parseTy(target).a[0].n : target;
        const t = rt.INTS[inner];
        if (name === "into") {
            if (t || inner === "f64" || inner === "f32") return v;
            const c = inner ? rt.tryConvertFrom(inner, v) : rt.CONVERT_MISS;
            return c === rt.CONVERT_MISS ? v : c;
        }
        if (t) {
            return v >= t.min && v <= t.max ? Ok(v)
                : Err({ __rs: 15, kind: "std_error", type: "TryFromIntError", msg: "out of range integral type conversion attempted", dbg: "TryFromIntError(())" });
        }
        const c = inner ? rt.tryConvertTryFrom(inner, v) : rt.CONVERT_MISS;
        if (c !== rt.CONVERT_MISS) return c;
        R.panic("ZIPP could not determine the target type of `try_into` at compile time; add a type annotation");
    }
    rt.convertNumber = convertNumber;
})(__zipp_rs);
