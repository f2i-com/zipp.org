/* ZIPP PHP runtime — OOP (classes, interfaces, traits, enums, visibility, LSB, magic,
 * type checking, exceptions, closures, generators, reflection, autoloading). Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;

    const classes = new Map();     // canonical lowercase fqn -> ClassMeta
    const lazyClasses = new Map(); // canonical lowercase fqn -> init fn () => void
    const autoloaders = [];
    const destructQueue = [];      // tracked objects with __destruct for shutdown
    let nextObjId = 1;
    rt.classes = classes;
    R.__clsMap = classes;
    rt.autoloaders = autoloaders;
    rt.registerLazyClass = function (names, initFn) {
        let ran = false;
        const runOnce = function () {
            if (ran) return;
            ran = true;
            for (let i = 0; i < names.length; i++) lazyClasses.delete(names[i]);
            initFn();
        };
        for (let i = 0; i < names.length; i++) lazyClasses.set(names[i], runOnce);
    };
    rt.materializeAllLazyClasses = function () {
        while (lazyClasses.size > 0) {
            const fn = lazyClasses.values().next().value;
            fn();
        }
    };

    function canon(name) {
        if (name.startsWith("\\")) name = name.slice(1);
        return name.toLowerCase();
    }
    function stripLeading(name) {
        return name.startsWith("\\") ? name.slice(1) : name;
    }
    rt.canon = canon;

    function resolveClass(name, callerScopeCls, calledCls, autoload) {
        if (name && typeof name === "object") {
            if (name.__php === 2) return name.cls;
            if (name.isClassMeta) return name;
        }
        const s = stripLeading(rt.toStr(name));
        const lo = s.toLowerCase();
        if (lo === "self") {
            if (!callerScopeCls) rt.throwError("Error", 'Cannot access "self" when no class scope is active');
            return callerScopeCls;
        }
        if (lo === "static") {
            if (!calledCls) rt.throwError("Error", 'Cannot access "static" when no class scope is active');
            return calledCls;
        }
        if (lo === "parent") {
            if (!callerScopeCls || !callerScopeCls.parent) {
                rt.throwError("Error", 'Cannot access "parent" when current class scope has no parent');
            }
            return callerScopeCls.parent;
        }
        let cls = classes.get(lo);
        if (cls) return cls;
        const lazyInit = lazyClasses.get(lo);
        if (lazyInit) {
            lazyInit();
            cls = classes.get(lo);
            if (cls) return cls;
        }
        if (autoload !== false && autoloaders.length > 0) {
            for (let i = 0; i < autoloaders.length; i++) {
                rt.call(autoloaders[i], [s], null, null, false);
                cls = classes.get(lo);
                if (cls) return cls;
            }
        }
        return null;
    }
    rt.resolveClass = resolveClass;

    function requireClass(name, callerScopeCls, calledCls) {
        const cls = resolveClass(name, callerScopeCls, calledCls, true);
        if (!cls) rt.throwError("Error", 'Class "' + stripLeading(rt.toStr(name)) + '" not found');
        return cls;
    }
    rt.requireClass = requireClass;

    function isSubtype(cls, target) {
        if (!cls || !target) return false;
        let cur = cls;
        while (cur) {
            if (cur === target) return true;
            if (cur.allIfaces && cur.allIfaces.has(target.canon)) return true;
            cur = cur.parent;
        }
        return false;
    }
    rt.isSubtype = isSubtype;

    // ---- Declared types ----
    // A type is parsed once: `mask` has a bit per built-in type, `names` holds the class types
    // (`all` lists the parts of an intersection).
    const TY_NULL = 1, TY_FALSE = 2, TY_TRUE = 4, TY_BOOL = 6, TY_INT = 8, TY_FLOAT = 16, TY_STRING = 32,
        TY_ARRAY = 64, TY_OBJECT = 128, TY_CALLABLE = 256, TY_MIXED = 512, TY_VOID = 1024, TY_NEVER = 2048;
    const TY_BITS = {
        null: TY_NULL, false: TY_FALSE, true: TY_TRUE, bool: TY_BOOL, int: TY_INT, float: TY_FLOAT, string: TY_STRING,
        array: TY_ARRAY, object: TY_OBJECT, callable: TY_CALLABLE, mixed: TY_MIXED, void: TY_VOID, never: TY_NEVER,
        iterable: TY_ARRAY
    };
    // PHP's order in messages.
    const TY_LABELS = [[TY_CALLABLE, "callable"], [TY_OBJECT, "object"], [TY_ARRAY, "array"], [TY_STRING, "string"],
        [TY_INT, "int"], [TY_FLOAT, "float"]];
    const typeInfos = new Map();
    function typeInfo(ty) {
        let t = typeInfos.get(ty);
        if (t !== undefined) return t;
        let mask = 0, src = ty;
        if (src.charCodeAt(0) === 63) { mask = TY_NULL; src = src.slice(1); }
        const className = function (name) { return { name: name, lo: canon(name), all: null }; };
        const names = [];
        for (let part of src.split("|")) {
            if (part.charCodeAt(0) === 40) part = part.slice(1, -1);
            if (part.includes("&")) {
                names.push({ name: part, lo: "", all: part.split("&").map(className) });
                continue;
            }
            const lo = part.toLowerCase();
            if (lo === "iterable") names.push(className("Traversable"));
            if (Object.prototype.hasOwnProperty.call(TY_BITS, lo)) mask |= TY_BITS[lo];
            else names.push(className(part));
        }
        t = { mask: mask, names: names.length > 0 ? names : null, hasStatic: names.some(n => n.lo === "static") };
        typeInfos.set(ty, t);
        return t;
    }
    // The class a class type names: undefined when it is not loaded (no value can match it then).
    function namedClass(lo, scopeCls, calledCls) {
        if (lo === "self") return scopeCls;
        if (lo === "static") return calledCls || scopeCls;
        if (lo === "parent") return scopeCls ? scopeCls.parent : null;
        return classes.get(lo);
    }
    function typeLabel(t, scopeCls, calledCls) {
        if (t.mask & TY_MIXED) return "mixed";
        const parts = [];
        for (const n of t.names || []) {
            if (n.all) {
                parts.push(t.names.length > 1 || t.mask !== 0 ? "(" + n.name + ")" : n.name);
            } else {
                const special = n.lo === "self" || n.lo === "static" || n.lo === "parent";
                const cls = special ? namedClass(n.lo, scopeCls, calledCls) : null;
                parts.push(cls ? cls.name : n.name);
            }
        }
        for (const l of TY_LABELS) if (t.mask & l[0]) parts.push(l[1]);
        if ((t.mask & TY_BOOL) === TY_BOOL) parts.push("bool");
        else if (t.mask & TY_FALSE) parts.push("false");
        else if (t.mask & TY_TRUE) parts.push("true");
        if (t.mask & TY_VOID) parts.push("void");
        if (t.mask & TY_NEVER) parts.push("never");
        if ((t.mask & TY_NULL) === 0) return parts.join("|");
        if (parts.length === 0) return "null";
        return parts.length === 1 && !parts[0].includes("&") ? "?" + parts[0] : parts.join("|") + "|null";
    }

    rt.typeText = function (ty) { return typeLabel(typeInfo(ty), null, null); };

    // ---- Values computed at first use ----
    // A constant expression default: an int literal for a float declaration is a float.
    function typedDefault(val, ty) {
        if (typeof val === "bigint" && ty) {
            const mask = typeInfo(ty).mask;
            if ((mask & TY_FLOAT) !== 0 && (mask & (TY_INT | TY_MIXED)) === 0) return Number(val);
        }
        return val;
    }
    function constVal(c, name) {
        if (c.resolved === false) {
            if (c.busy) rt.throwError("Error", "Cannot declare self-referencing constant self::" + name);
            c.busy = true;
            try {
                const v = typedDefault(rt.share(rt.deref(c.valFn.call(null, [], null, c.owner, null))), c.ty);
                if (c.ty && !matchesType(v, typeInfo(c.ty), c.owner, c.owner)) {
                    rt.throwError("TypeError", "Cannot assign " + rt.valueName(v) + " to class constant " + c.owner.name + "::" + name + " of type " + rt.typeText(c.ty));
                }
                c.val = v;
            } finally {
                c.busy = false;
            }
            c.resolved = true;
        }
        return c.val;
    }
    rt.constVal = constVal;
    // The cell of a static property; a typed one without a default holds undefined until it is set.
    function staticCell(sp) {
        if (sp.ref === null) {
            let v = sp.initFn ? rt.share(rt.deref(sp.initFn.call(null, [], null, sp.owner, null))) : sp.initVal;
            if (!sp.init) v = sp.ty ? undefined : null;
            sp.ref = rt.mkRef(typedDefault(v, sp.ty));
        }
        return sp.ref;
    }
    rt.staticCell = staticCell;
    function propDefault(pm) {
        if (pm.defaultFn) {
            pm.defaultVal = typedDefault(rt.share(rt.deref(pm.defaultFn.call(null, [], null, pm.owner, null))), pm.ty);
            pm.defaultFn = null;
        }
        return pm.defaultVal;
    }
    rt.propDefault = propDefault;

    // ---- Class / Interface / Trait / Enum definition ----
    const EMPTY_ARR = [];
    function makeClassMeta(spec) {
        const name = stripLeading(spec.name);
        const c = canon(name);
        const meta = {
            isClassMeta: true,
            kind: spec.kind || "class", // "class" | "interface" | "trait" | "enum"
            name: name,
            canon: c,
            isAbstract: !!spec.isAbstract,
            isFinal: !!spec.isFinal,
            isReadonly: !!spec.isReadonly,
            file: spec.file || null,
            view: spec.view, // see `rt.shown`
            extendsBuiltin: undefined,
            backingType: spec.backingType || null,
            parent: null,
            interfaces: [],
            allIfaces: new Set(),
            traits: [],
            methods: new Map(),      // lowercase -> MethodMeta
            mObj: Object.create(null),
            props: new Map(),        // name -> PropMeta (non-static)
            pObj: Object.create(null),
            propInits: [],
            lateInit: false,         // some declared property is not in `props` of a new object
            hasNonPublic: false,
            isThrowable: false,
            hasPrivateProps: false,
            hasReadonly: !!spec.isReadonly,
            hasHooks: false,
            hasMagicProps: false,
            hasDestruct: false,
            ownRead: false,
            ownWrite: false,
            anyRead: false,
            anyWrite: false,
            staticProps: new Map(),  // name -> { vis, owner, ty, readonly, ref } (read through `staticCell`)
            consts: new Map(),       // name -> { vis, owner, val, isEnumCase } (read through `constVal`)
            attrs: spec.attrs || [],
        };
        if (spec.extends) {
            if (Array.isArray(spec.extends)) {
                for (const ex of spec.extends) {
                    const p = requireClass(ex, null, null);
                    meta.interfaces.push(p);
                    meta.allIfaces.add(p.canon);
                    for (const sub of p.allIfaces) meta.allIfaces.add(sub);
                    for (const [k, v] of p.consts) if (!meta.consts.has(k)) meta.consts.set(k, v);
                }
            } else {
                const p = requireClass(spec.extends, null, null);
                if (p.isFinal) rt.throwError("Error", "Class " + name + " cannot extend final class " + p.name);
                meta.parent = p;
                // Inherit parent constants, non-private methods, properties
                for (const k of p.allIfaces) meta.allIfaces.add(k);
                for (const [k, v] of p.consts) if (v.vis !== 2) meta.consts.set(k, v);
                for (const [k, v] of p.methods) {
                    if (v.vis !== 2 || p.kind === "trait") meta.methods.set(k, v);
                }
                for (const [k, v] of p.props) meta.props.set(k, v);
                if (p.hasPrivateProps) meta.hasPrivateProps = true;
                for (const [k, v] of p.staticProps) meta.staticProps.set(k, v);
            }
        }
        if (spec.implements) {
            for (const im of spec.implements) {
                const iface = requireClass(im, null, null);
                meta.interfaces.push(iface);
                meta.allIfaces.add(iface.canon);
                for (const sub of iface.allIfaces) meta.allIfaces.add(sub);
                for (const [k, v] of iface.consts) if (!meta.consts.has(k)) meta.consts.set(k, v);
            }
        }
        // Traits flattening (including insteadof / alias adaptations)
        if (spec.traits && spec.traits.length > 0) {
            for (const tu of spec.traits) {
                const tList = tu.names.map(tn => requireClass(tn, null, null));
                for (const t of tList) {
                    meta.traits.push(t);
                    for (const [k, pm] of t.props) {
                        const newKey = pm.vis === 2 ? ("\0" + meta.name + "\0" + pm.name) : k;
                        if (!meta.props.has(newKey)) {
                            meta.props.set(newKey, Object.assign({}, pm, { key: newKey, owner: meta }));
                        }
                    }
                    if (t.hasPrivateProps) meta.hasPrivateProps = true;
                    for (const [k, sp] of t.staticProps) {
                        if (!meta.staticProps.has(k)) {
                            meta.staticProps.set(k, {
                                vis: sp.vis, owner: meta, ty: sp.ty, readonly: sp.readonly,
                                ref: null, initVal: sp.initVal, initFn: sp.initFn, init: sp.init
                            });
                        }
                    }
                    for (const [k, cm] of t.consts) {
                        if (!meta.consts.has(k)) meta.consts.set(k, Object.assign({}, cm, { owner: meta }));
                    }
                }
                // Apply methods respecting insteadof
                const excluded = new Set();
                if (tu.adaptations) {
                    for (const ad of tu.adaptations) {
                        if (ad.kind === "precedence") {
                            for (const ex of ad.insteadOf) excluded.add(canon(ex) + "::" + ad.method.toLowerCase());
                        }
                    }
                }
                for (const t of tList) {
                    for (const [mk, mm] of t.methods) {
                        if (excluded.has(t.canon + "::" + mk)) continue;
                        meta.methods.set(mk, Object.assign({}, mm, { owner: meta }));
                    }
                }
                if (tu.adaptations) {
                    for (const ad of tu.adaptations) {
                        if (ad.kind === "alias") {
                            const mk = ad.method.toLowerCase();
                            const srcTrait = ad.trait ? requireClass(ad.trait, null, null) : tList.find(t => t.methods.has(mk));
                            if (srcTrait && srcTrait.methods.has(mk)) {
                                const orig = srcTrait.methods.get(mk);
                                const targetName = (ad.alias || ad.method).toLowerCase();
                                meta.methods.set(targetName, Object.assign({}, orig, {
                                    name: ad.alias || orig.name,
                                    vis: ad.vis !== null && ad.vis !== undefined ? ad.vis : orig.vis,
                                    owner: meta
                                }));
                            }
                        }
                    }
                }
            }
        }
        // Register class early so `self::` / `ClassName::` inside own const/prop initializers resolve!
        classes.set(c, meta);

        // Own constants. An expression is evaluated at its first use (`constVal`), when the
        // classes and constants it names exist.
        if (spec.consts) {
            for (const item of spec.consts) {
                if (typeof item.valFn === "function") {
                    meta.consts.set(item.name, { vis: item.vis || 0, owner: meta, valFn: item.valFn, resolved: false, val: null, ty: item.ty || null });
                } else {
                    const v = typedDefault(rt.share(rt.deref(item.val)), item.ty);
                    if (item.ty && !matchesType(v, typeInfo(item.ty), meta, meta)) {
                        rt.throwError("Error", "Cannot use " + rt.valueName(v) + " as value for class constant " + name + "::" + item.name + " of type " + rt.typeText(item.ty));
                    }
                    meta.consts.set(item.name, { vis: item.vis || 0, owner: meta, resolved: true, val: v });
                }
            }
        }
        // Own properties. Default expressions are evaluated at first use too (`staticCell`, `propDefault`).
        if (spec.props) {
            for (const p of spec.props) {
                if (p.isStatic) {
                    meta.staticProps.set(p.name, {
                        vis: p.vis || 0, owner: meta, ty: p.ty || null, readonly: !!p.readonly,
                        ref: null,
                        initVal: p.hasDefault ? p.defaultVal : undefined,
                        initFn: typeof p.defaultFn === "function" ? p.defaultFn : null,
                        init: !!p.hasDefault
                    });
                } else {
                    const key = p.vis === 2 ? ("\0" + meta.name + "\0" + p.name) : p.name;
                    if (p.vis === 2) meta.hasPrivateProps = true;
                    meta.props.set(key, {
                        name: p.name, key: key, vis: p.vis || 0, owner: meta,
                        setVis: p.setVis !== undefined ? p.setVis : (p.vis || 0),
                        ty: p.ty || null, readonly: !!(p.readonly || meta.isReadonly),
                        promoted: !!p.promoted,
                        hasDefault: !!p.hasDefault,
                        defaultVal: p.hasDefault && typeof p.defaultFn !== "function" ? typedDefault(p.defaultVal, p.ty) : undefined,
                        defaultFn: typeof p.defaultFn === "function" ? p.defaultFn : null,
                        getHook: p.getHook || null, getHookDirect: !!p.getHookDirect,
                        setHook: p.setHook || null, setHookDirect: !!p.setHookDirect,
                        setHookIsArrow: !!p.setHookIsArrow,
                        attrs: p.attrs || EMPTY_ARR
                    });
                }
            }
        }
        // Own methods
        if (spec.methods) {
            const isClassLike = meta.kind !== "interface";
            for (const m of spec.methods) {
                const mk = m.name.toLowerCase();
                const ps = m.params || EMPTY_ARR;
                const mObj = {
                    name: m.name,
                    vis: m.vis || 0,
                    isStatic: !!m.isStatic,
                    isAbstract: !!m.isAbstract,
                    isFinal: !!m.isFinal,
                    byRef: !!m.byRef,
                    params: ps,
                    retType: m.retType || null,
                    strict: !!m.strict,
                    isGen: !!m.isGen,
                    hasFuncArgs: !!m.hasFuncArgs,
                    direct: !!m.direct,
                    code: m.code || null,
                    builtin: m.builtin || null,
                    refMask: m.refMask || 0,
                    fnum: m.fnum || null,
                    fnumArity: m.fnumArity !== undefined ? m.fnumArity : -1,
                    fnumRetInt: !!m.fnumRetInt,
                    owner: meta,
                    line: m.line || 0,
                    attrs: m.attrs || EMPTY_ARR,
                    statics: null,
                    fastN: -1,
                };
                if (isClassLike && mObj.code && !mObj.builtin && !mObj.isGen && !mObj.hasFuncArgs && ps.length <= 2) {
                    prepFastMeta(mObj);
                }
                noteRefParams(mk, ps);
                meta.methods.set(mk, mObj);
            }
        }
        // Enum cases + built-in enum methods (cases, from, tryFrom)
        if (meta.kind === "enum") {
            meta.allIfaces.add("unitenum");
            if (meta.backingType) meta.allIfaces.add("backedenum");
            const caseList = [];
            // Case values may name constants and other classes, so the instances are made at first use.
            const initCases = function () {
                if (caseList.length !== 0 || !spec.cases) return;
                const made = [];
                for (const ec of spec.cases) {
                    const ep = Object.create(null);
                    ep["name"] = ec.name;
                    const inst = {
                        __php: 2, cls: meta, id: nextObjId++,
                        props: ep,
                        fp: null, rp: ep, xp: ep, wp: null,
                        readonlyInit: new Set(["name"]),
                        enumCase: ec.name,
                    };
                    if (meta.backingType) {
                        const cv = typeof ec.valFn === "function" ? rt.deref(ec.valFn.call(null, [], null, meta, null)) : ec.val;
                        const bv = meta.backingType === "int" ? rt.toInt(cv) : rt.toStr(cv);
                        ep["value"] = bv;
                        inst.readonlyInit.add("value");
                        inst.enumVal = bv;
                    }
                    made.push(inst);
                }
                for (const inst of made) caseList.push(inst);
            };
            if (spec.cases) {
                for (let i = 0; i < spec.cases.length; i++) {
                    meta.consts.set(spec.cases[i].name, {
                        vis: 0, owner: meta, isEnumCase: true, resolved: false, val: null,
                        valFn: function () { initCases(); return caseList[i]; }
                    });
                }
            }
            meta.methods.set("cases", {
                name: "cases", vis: 0, isStatic: true, owner: meta,
                builtin: function () {
                    initCases();
                    const out = rt.makeArr();
                    for (const c of caseList) rt.arrPushInPlace(out, c);
                    return out;
                }
            });
            if (meta.backingType) {
                const findVal = function (val, method) {
                    initCases();
                    val = checkTypeFast(rt.deref(val), meta.backingType, false, meta, { name: meta.name + "::" + method, params: [{ name: "value" }] }, 1);
                    for (const c of caseList) if (c.enumVal === val) return c;
                    return null;
                };
                meta.methods.set("tryfrom", {
                    name: "tryFrom", vis: 0, isStatic: true, owner: meta,
                    builtin: function (val) { return findVal(val, "tryFrom"); }
                });
                meta.methods.set("from", {
                    name: "from", vis: 0, isStatic: true, owner: meta,
                    builtin: function (val) {
                        const found = findVal(val, "from");
                        if (!found) {
                            const shown = meta.backingType === "int" ? rt.toStr(val) : '"' + rt.toStr(val) + '"';
                            rt.throwError("ValueError", shown + " is not a valid backing value for enum " + meta.name);
                        }
                        return found;
                    }
                });
            }
        }
        if (meta.kind === "class" || meta.kind === "enum") {
            for (const [mk, mv] of meta.methods) meta.mObj[mk] = mv;
            const propInits = [];
            for (const [pk, pm] of meta.props) {
                meta.pObj[pk] = pm;
                if (pm.readonly) meta.hasReadonly = true;
                if (pm.getHook || pm.setHook) meta.hasHooks = true;
                if (pm.hasDefault || (!pm.ty && !pm.getHook)) {
                    propInits.push(pm);
                }
            }
            meta.propInits = propInits;
            meta.lateInit = propInits.length !== meta.props.size;
            let hasProtected = false, readsMore = false, twice = false;
            for (const [key, pm] of meta.props) {
                if (pm.vis !== 0) meta.hasNonPublic = true;
                if (pm.vis === 1) hasProtected = true;
                if (pm.setVis !== pm.vis) readsMore = true;
                if (key !== pm.name && meta.props.has(pm.name)) twice = true;
            }
            meta.isThrowable = meta.allIfaces.has("throwable");
            meta.hasMagicProps = meta.methods.has("__get") || meta.methods.has("__set")
                || meta.methods.has("__isset") || meta.methods.has("__unset");
            meta.hasDestruct = meta.methods.has("__destruct");
            // Which views of `props` its objects have (see `restoreViews`). A private property is no
            // obstacle: its key is not its name, so code that may not use it finds nothing. If another
            // property has the name too (`twice`), what the name means depends on the scope.
            meta.ownWrite = meta.kind === "class" && !meta.hasHooks && !meta.hasReadonly && !meta.hasMagicProps && !readsMore && !twice;
            meta.ownRead = !meta.hasHooks && !twice;
            meta.anyRead = meta.ownRead && !hasProtected;
            meta.anyWrite = meta.ownWrite && !hasProtected;
        } else {
            meta.propInits = EMPTY_ARR;
            meta.hasMagicProps = false;
            meta.hasDestruct = false;
        }
        meta.fastNumCtor = null;
        meta.fastNumMinArgs = 0;
        meta.fastNumMaxArgs = 0;
        meta.fastNumProps = null;
        if (spec.fastNumSpec && meta.ownWrite && !meta.hasPrivateProps && !meta.parent && !meta.hasDestruct
            && !meta.isAbstract && !meta.methods.has("__call") && meta.traits.length === 0) {
            const fns = spec.fastNumSpec;
            const ps = fns.props;
            const cp = fns.params;
            const pset = Object.create(null);
            for (let i = 0; i < ps.length; i++) pset[ps[i][0]] = true;
            meta.fastNumProps = pset;
            meta.fastNumMaxArgs = cp.length;
            let minA = 0;
            for (let i = 0; i < cp.length; i++) if (!cp[i][1]) minA = i + 1;
            meta.fastNumMinArgs = minA;
            const fnumEntries = [];
            for (const [mk, mv] of meta.methods) {
                if (mv.fnum && mv.vis === 0 && !mv.isStatic) {
                    fnumEntries.push(["\x01" + mk, mv.fnum]);
                }
            }
            if (ps.length === 1 && cp.length === 1 && ps[0][0] === cp[0][0] && fnumEntries.length === 1) {
                const pn = ps[0][0], dv = cp[0][2], mk0 = fnumEntries[0][0], mf0 = fnumEntries[0][1];
                meta.fastNumCtor = function (a0) {
                    const o = {};
                    o[pn] = a0 !== undefined ? a0 : dv;
                    o[mk0] = mf0;
                    return o;
                };
            } else {
                meta.fastNumCtor = function (a0, a1) {
                    const o = {};
                    for (let i = 0; i < ps.length; i++) o[ps[i][0]] = ps[i][1];
                    if (cp.length >= 1) o[cp[0][0]] = a0 !== undefined ? a0 : cp[0][2];
                    if (cp.length >= 2) o[cp[1][0]] = a1 !== undefined ? a1 : cp[1][2];
                    for (let i = 0; i < fnumEntries.length; i++) o[fnumEntries[i][0]] = fnumEntries[i][1];
                    return o;
                };
            }
        }
        classes.set(c, meta);
        return meta;
    }

    R.defClass = makeClassMeta;
    // The class of a `new class` expression that has run before, else null.
    R.anonClass = function (name) { return classes.get(canon(name)) || null; };
    R.defInterface = makeClassMeta;
    R.defTrait = makeClassMeta;
    R.defEnum = makeClassMeta;
    R.resolveCls = function (name) { return resolveClass(name, null, null, false); };
    R.spreadCallArgs = function (posArr, namedObj, src) {
        src = rt.deref(src);
        if (src && src.__php === 1) {
            for (const [k, v] of src.m) {
                if (typeof k === "string") namedObj[k] = rt.deref(v);
                else posArr.push(rt.deref(v));
            }
            return;
        }
        const it = R.iterStart(src, false);
        while (R.iterNext(it)) {
            if (typeof it.key === "string") namedObj[it.key] = it.val;
            else posArr.push(it.val);
        }
    };
    R.calledClassName = function (calledCls) {
        if (!calledCls) rt.throwError("Error", "get_called_class() called from outside a class");
        return calledCls.name;
    };

    // ---- Built-in core classes & Exception hierarchy ----
    const stdClass = makeClassMeta({ name: "stdClass", kind: "class" });
    makeClassMeta({ name: "Attribute", kind: "class" });
    const ClosureClass = makeClassMeta({ name: "Closure", kind: "class", isFinal: true });
    const GeneratorClass = makeClassMeta({ name: "Generator", kind: "class", isFinal: true });
    makeClassMeta({ name: "Traversable", kind: "interface" });
    makeClassMeta({ name: "Iterator", kind: "interface", extends: ["Traversable"] });
    makeClassMeta({ name: "IteratorAggregate", kind: "interface", extends: ["Traversable"] });
    makeClassMeta({ name: "ArrayAccess", kind: "interface" });
    makeClassMeta({ name: "Countable", kind: "interface" });
    makeClassMeta({ name: "Stringable", kind: "interface" });
    makeClassMeta({ name: "JsonSerializable", kind: "interface" });
    makeClassMeta({ name: "UnitEnum", kind: "interface" });
    makeClassMeta({ name: "BackedEnum", kind: "interface", extends: ["UnitEnum"] });
    makeClassMeta({ name: "Throwable", kind: "interface", extends: ["Stringable"] });
    makeClassMeta({
        name: "RoundingMode", kind: "enum",
        cases: ["HalfAwayFromZero", "HalfTowardsZero", "HalfEven", "HalfOdd", "TowardsZero", "AwayFromZero", "NegativeInfinity", "PositiveInfinity"]
            .map(name => ({ name: name }))
    });

    // ---- Positions ----
    // PHP code records the source line of its calls and, in place of a column, the id of its file
    // (`R.unit`), which tells its frames in an Error's stack from the runtime's own.
    const UNIT_BASE = 0x40000000;
    const units = new Map();
    R.unit = function (id, path) { units.set(id, path); };
    // The PHP frames of `err`, innermost first: the line each one is at.
    function phpFrames(err) {
        const out = [];
        const re = /^ +at (?:(.*?) \()?.*:(\d+):(\d+)\)?$/gm;
        const text = String(err.stack);
        for (let m = re.exec(text); m !== null; m = re.exec(text)) {
            const id = Number(m[3]);
            if (id < UNIT_BASE) continue;
            const file = units.get(id - UNIT_BASE) || "";
            // `{closure@7}` is PHP's `{closure:FILE:7}`; a path in the frame could not be told apart.
            const name = m[1] && m[1] !== "__zipp_php_entry" ? m[1].replace("{closure@", "{closure:" + file + ":") : "{main}";
            out.push({ name: name, file: file, line: Number(m[2]) });
        }
        return out;
    }
    function callerFrame() {
        return phpFrames(new Error())[0] || null;
    }
    rt.callerFrame = callerFrame;
    // The calls a Throwable was created in, from the stack of `obj.__err`.
    function traceOf(obj) {
        return obj.__err ? callsOf(obj.__err) : [];
    }
    function callsOf(err) {
        const frames = phpFrames(err);
        const out = [];
        for (let i = 0; i < frames.length; i++) {
            const name = frames[i].name;
            const from = frames[i + 1];
            if (from === undefined) {
                if (name !== "{main}") out.push({ file: null, line: 0, cls: null, type: "", name: name });
                break;
            }
            const at = /^([^{].*?)(->|::)(\{closure:.*\}|[^:]+)$/.exec(name);
            out.push({
                file: from.file, line: from.line,
                cls: at ? at[1] : null, type: at ? at[2] : "", name: at ? at[3] : name === "{main}" ? "include" : name
            });
        }
        return out;
    }
    // PHP prints the name of an anonymous class (`class@anonymous\0FILE:LINE$ID`) up to its null byte.
    function shownClass(name) {
        const end = name.indexOf("\0");
        return end < 0 ? name : name.slice(0, end);
    }
    rt.shownClass = shownClass;
    function traceString(obj) { return callsText(traceOf(obj)); }
    function callsText(list) {
        let out = "";
        for (let i = 0; i < list.length; i++) {
            const f = list[i];
            out += "#" + i + " " + (f.file === null ? "[internal function]" : f.file + "(" + f.line + ")") + ": " + (f.cls === null ? "" : shownClass(f.cls) + f.type) + f.name + "()\n";
        }
        return out + "#" + list.length + " {main}";
    }
    function callsArr(list) {
        const out = rt.makeArr();
        for (const f of list) {
            const entry = rt.makeArr();
            if (f.file !== null) {
                rt.arrSetInPlace(entry, "file", f.file);
                rt.arrSetInPlace(entry, "line", BigInt(f.line));
            }
            rt.arrSetInPlace(entry, "function", f.name);
            if (f.cls !== null) {
                rt.arrSetInPlace(entry, "class", f.cls);
                rt.arrSetInPlace(entry, "type", f.type);
            }
            rt.arrPushInPlace(out, entry);
        }
        return out;
    }
    // The running calls, at most `limit` of them if it is not 0.
    rt.traceArr = function (err, limit) { return callsArr(callsOf(err).slice(0, limit || Infinity)); };
    rt.traceText = function (err, limit) { return callsText(callsOf(err).slice(0, limit || Infinity)); };
    function throwableProp(obj, key) {
        return rt.deref(obj.props[key]);
    }
    // PHP's text for a Throwable: the innermost previous one first.
    rt.throwableText = function (e) {
        let text = "";
        for (let cur = e; cur && cur.__php === 2; cur = throwableProp(cur, "\0" + (isSubtype(cur.cls, classes.get("error")) ? "Error" : "Exception") + "\0previous")) {
            const msg = rt.toStr(throwableProp(cur, "message") || "");
            text = shownClass(cur.cls.name) + (msg === ""? "" : ": " + msg)
                + " in " + rt.toStr(throwableProp(cur, "file") || "") + ":" + rt.toStr(throwableProp(cur, "line") || 0n)
                + "\nStack trace:\n" + traceString(cur) + (text === "" ? "" : "\n\nNext " + text);
        }
        return text;
    };
    // Set where a new Throwable was created: at the given position, or where the PHP code that runs is.
    function locate(obj, file, line) {
        obj.__err = new Error();
        if (file === undefined) {
            const top = phpFrames(obj.__err)[0];
            if (top === undefined) return;
            file = top.file;
            line = top.line;
        }
        obj.props["file"] = file;
        obj.props["line"] = BigInt(line);
    }

    function makeExcClass(name, parentName) {
        const ctor = { name: name + "::__construct", params: [{ name: "message" }, { name: "code" }, { name: "previous" }] };
        return makeClassMeta({
            name: name,
            kind: "class",
            extends: parentName || null,
            implements: parentName ? [] : ["Throwable"],
            props: parentName ? [] : [
                { name: "message", vis: 1, hasDefault: true, defaultVal: "" },
                { name: "code", vis: 1, hasDefault: true, defaultVal: 0n },
                { name: "file", vis: 1, hasDefault: true, defaultVal: "" },
                { name: "line", vis: 1, hasDefault: true, defaultVal: 0n },
                { name: "previous", vis: 2, hasDefault: true, defaultVal: null },
            ],
            methods: parentName ? [] : [
                {
                    name: "__construct", vis: 0, params: ctor.params,
                    builtin: function (msg, code, prev) {
                        if (msg !== undefined && msg !== null) this.props["message"] = checkTypeFast(msg, "string", false, null, ctor, 1);
                        if (code !== undefined && code !== null) this.props["code"] = checkTypeFast(code, "int", false, null, ctor, 2);
                        if (prev !== undefined) this.props["\0" + name + "\0previous"] = checkTypeFast(prev, "?Throwable", false, null, ctor, 3);
                    }
                },
                { name: "getMessage", vis: 0, builtin: function () { return throwableProp(this, "message") || ""; } },
                { name: "getCode", vis: 0, builtin: function () { return throwableProp(this, "code") || 0n; } },
                { name: "getFile", vis: 0, builtin: function () { return throwableProp(this, "file") || ""; } },
                { name: "getLine", vis: 0, builtin: function () { return throwableProp(this, "line") || 0n; } },
                { name: "getPrevious", vis: 0, builtin: function () { return throwableProp(this, "\0" + name + "\0previous") || null; } },
                { name: "getTrace", vis: 0, builtin: function () { return callsArr(traceOf(this)); } },
                { name: "getTraceAsString", vis: 0, builtin: function () { return traceString(this); } },
                { name: "__toString", vis: 0, builtin: function () { return rt.throwableText(this); } }
            ]
        });
    }
    makeExcClass("Exception", null);
    makeExcClass("RuntimeException", "Exception");
    makeExcClass("LogicException", "Exception");
    makeExcClass("InvalidArgumentException", "LogicException");
    makeExcClass("DomainException", "LogicException");
    makeExcClass("OutOfBoundsException", "RuntimeException");
    makeExcClass("OutOfRangeException", "LogicException");
    makeExcClass("UnexpectedValueException", "RuntimeException");
    makeExcClass("JsonException", "Exception");
    makeClassMeta({
        name: "ErrorException", kind: "class", extends: "Exception",
        props: [{ name: "severity", vis: 1, hasDefault: true, defaultVal: 1n }],
        methods: [
            {
                name: "__construct", vis: 0,
                params: [{ name: "message" }, { name: "code" }, { name: "severity" }, { name: "filename" }, { name: "line" }, { name: "previous" }],
                builtin: function (msg, code, severity, filename, line, prev) {
                    findMethod(classes.get("exception"), "__construct").builtin.call(this, msg, code, prev);
                    if (severity !== undefined) this.props["severity"] = rt.toInt(severity);
                    if (filename !== undefined && filename !== null) {
                        this.props["file"] = rt.toStr(filename);
                        this.props["line"] = line === undefined || line === null ? 0n : rt.toInt(line);
                    } else if (line !== undefined && line !== null) {
                        this.props["line"] = rt.toInt(line);
                    }
                }
            },
            { name: "getSeverity", vis: 0, builtin: function () { return throwableProp(this, "severity"); } }
        ]
    });
    makeExcClass("Error", null);
    makeExcClass("TypeError", "Error");
    makeExcClass("ArgumentCountError", "TypeError");
    makeExcClass("ValueError", "Error");
    makeExcClass("ArithmeticError", "Error");
    makeExcClass("DivisionByZeroError", "ArithmeticError");
    makeExcClass("UnhandledMatchError", "Error");
    makeExcClass("AssertionError", "Error");
    makeExcClass("ParseError", "Error");

    function newBuiltinError(clsName, msg) {
        const cls = resolveClass(clsName, null, null, false) || classes.get("error");
        const obj = allocInstance(cls);
        msg = String(msg);
        obj.props["message"] = msg.includes("@anonymous\0") ? msg.replace(/@anonymous\0[^]*?:\d+\$[0-9a-f]+/g, "@anonymous") : msg;
        locate(obj);
        return obj;
    }
    rt.newError = newBuiltinError;
    rt.throwError = function (clsName, msg) {
        throw newBuiltinError(clsName, msg);
    };
    // An error the engine or a native raised (`Name: message`) as the PHP object a catch clause expects.
    rt.toThrowable = function (e) {
        if (!(e instanceof Error)) return null;
        const at = /^([A-Z]\w*(?:Error|Exception)): ([^]*)$/.exec(e.message);
        const cls = at ? classes.get(at[1].toLowerCase()) : undefined;
        const obj = allocInstance(cls !== undefined && cls.isThrowable ? cls : classes.get("error"));
        obj.props["message"] = cls !== undefined && cls.isThrowable ? at[2]
            : e instanceof RangeError ? "Maximum call stack size reached. Infinite recursion?" : e.message;
        obj.__err = e;
        const top = phpFrames(e)[0];
        if (top !== undefined) { obj.props["file"] = top.file; obj.props["line"] = BigInt(top.line); }
        return obj;
    };

    // ---- Object instantiation, cloning, casting ----
    function allocInstance(cls) {
        const p = Object.create(null);
        const inits = cls.propInits;
        for (let i = 0; i < inits.length; i++) {
            const pm = inits[i];
            if (pm.hasDefault) {
                const dv = pm.defaultFn ? propDefault(pm) : pm.defaultVal;
                p[pm.key] = (dv !== null && typeof dv === "object") ? rt.share(rt.deref(dv)) : dv;
            } else {
                p[pm.key] = null;
            }
        }
        const obj = {
            __php: 2,
            cls: cls,
            id: nextObjId++,
            props: p,
            fp: cls.ownWrite ? p : null,
            rp: cls.ownRead ? p : null,
            xp: cls.anyRead ? p : null,
            wp: cls.anyWrite ? p : null,
            readonlyInit: cls.hasReadonly ? new Set() : null,
        };
        if (cls.hasDestruct) {
            destructQueue.push(obj);
        }
        return obj;
    }
    rt.allocInstance = allocInstance;
    // Compiled code uses these views of an object's `props` without a call. Each is `props` itself, or
    // null where the runtime has to decide: `rp` is for reads in the methods of the property's class,
    // `xp` for reads anywhere, `fp` for writes in those methods and `wp` for writes anywhere. While a
    // property holds a reference, none is there: a view's values are plain.
    function dropViews(obj) { obj.fp = obj.rp = obj.xp = obj.wp = null; }
    rt.dropViews = dropViews;
    function restoreViews(obj) {
        const p = obj.props, cls = obj.cls;
        dropViews(obj);
        for (const k in p) if (rt.isRef(p[k]) || (cls.hasPrivateProps && !cls.props.has(k) && isPrivateName(cls, k))) return;
        obj.fp = cls.ownWrite ? p : null;
        obj.rp = cls.ownRead ? p : null;
        obj.xp = cls.anyRead ? p : null;
        obj.wp = cls.anyWrite ? p : null;
    }
    // Whether a parent of `cls` has a private property of this name.
    function isPrivateName(cls, name) {
        for (const pm of cls.props.values()) if (pm.vis === 2 && pm.name === name) return true;
        return false;
    }
    // Before a dynamic property is added. A parent's private property of the same name stays apart from it.
    function addsDynamic(obj, propName) {
        checkDynamic(obj, propName);
        if (obj.cls.hasPrivateProps && isPrivateName(obj.cls, propName)) dropViews(obj);
    }
    // The keys of `obj.props` in PHP's order: declared properties, then dynamic ones. With
    // `uninit`, typed properties that have no value yet are listed too.
    rt.propKeys = function (obj, uninit) {
        const props = obj.props, cls = obj.cls;
        if (!cls.lateInit) return Object.keys(props);
        const out = [];
        for (const k of cls.props.keys()) if (uninit || props[k] !== undefined) out.push(k);
        for (const k in props) if (!cls.props.has(k)) out.push(k);
        return out;
    };
    // The keys of the properties code in `scopeCls` can read, hooked ones included.
    rt.visibleProps = function (obj, scopeCls) {
        const cls = obj.cls;
        if (!cls.hasNonPublic && !cls.hasHooks) return rt.propKeys(obj);
        const own = scopeCls ? "\0" + scopeCls.name + "\0" : null;
        return rt.propKeys(obj, true).filter(function (k) {
            const pm = cls.pObj[k];
            if (obj.props[k] === undefined && !(pm !== undefined && pm.getHook)) return false;
            if (k.charCodeAt(0) === 0) return own !== null && k.startsWith(own);
            return pm === undefined || pm.vis === 0 || canAccess(pm.vis, pm.owner, scopeCls);
        });
    };
    rt.readProp = function (obj, key) {
        const pm = obj.cls.hasHooks ? obj.cls.pObj[key] : undefined;
        return pm !== undefined && pm.getHook ? R.propGet(obj, pm.name, false, pm.owner) : rt.deref(obj.props[key]);
    };
    rt.propName = function (key) {
        // The name of an anonymous class has a null byte too.
        return key.charCodeAt(0) === 0 ? key.slice(key.lastIndexOf("\0") + 1) : key;
    };
    rt.runDestructors = function () {
        while (destructQueue.length > 0) {
            const obj = destructQueue.pop();
            const m = findMethod(obj.cls, "__destruct");
            if (m) {
                try { invokeMethod(obj, m, [], null, obj.cls, obj.cls, false); } catch (_) {}
            }
        }
    };

    rt.toObject = function (v) {
        v = rt.deref(v);
        if (v && (v.__php === 2 || v.__php === 3)) return v;
        const obj = allocInstance(stdClass);
        if (v === null || v === undefined) return obj;
        if (v && v.__php === 1) {
            for (const [k, val] of v.m) obj.props[String(k)] = rt.share(rt.deref(val));
            return obj;
        }
        obj.props["scalar"] = v;
        return obj;
    };

    R.newObj = function (classRef, args, named, callerScopeCls, calledCls, callerStrict, file, line) {
        const cls = requireClass(classRef, callerScopeCls, calledCls);
        if (cls.isAbstract || cls.kind !== "class") {
            rt.throwError("Error", "Cannot instantiate " + (cls.kind === "class" ? "abstract class" : cls.kind) + " " + cls.name);
        }
        if (cls === ClosureClass) rt.throwError("Error", "Instantiation of class Closure is not allowed");
        if (cls === GeneratorClass) rt.throwError("Error", 'The "Generator" class is reserved for internal use and cannot be manually instantiated');
        const obj = allocInstance(cls);
        if (cls.isThrowable) locate(obj, file, line);
        const ctor = findMethod(cls, "__construct");
        if (ctor) {
            if (ctor.vis !== 0 && !canAccess(ctor.vis, ctor.owner, callerScopeCls)) {
                rt.throwError("Error", "Call to " + VIS_NAMES[ctor.vis] + " " + cls.name + "::__construct() from " + scopeLabel(callerScopeCls));
            }
            invokeFnObj(ctor, args || [], named || null, obj, cls, callerStrict);
        }
        return obj;
    };

    // Objects of built-in classes keep their state in `__` fields beside the properties.
    function extendsBuiltin(cls) {
        if (cls.extendsBuiltin === undefined) cls.extendsBuiltin = cls.file === null || (cls.parent !== null && extendsBuiltin(cls.parent));
        return cls.extendsBuiltin;
    }
    function copySlots(from, to) {
        for (const k in from) {
            if (k in to || k === "__inHook" || k === "__magic") continue;
            const s = from[k];
            to[k] = s === null || typeof s !== "object" ? s
                : s.__php === 1 ? rt.cloneArr(s)
                : s instanceof Map ? new Map(s)
                : Array.isArray(s) ? s.slice() : s;
        }
    }
    // What PHP lists as the properties of an object: for a built-in class that may be its state
    // (`view` in its definition), as an object of properties or as a PHP array. `dump` asks for
    // the form var_dump() and print_r() show.
    rt.shown = function (obj, dump) {
        const cls = obj.cls;
        if (cls.view === undefined) {
            let c = cls.parent;
            while (c !== null && c.view === undefined) c = c.parent;
            cls.view = c === null ? null : c.view;
        }
        return cls.view === null ? obj.props : cls.view(obj, dump);
    };
    R.cloneObj = function (v, callerScopeCls) {
        v = rt.deref(v);
        if (v && v.__php === 3) return copyClosure(v, null);
        if (!v || v.__php !== 2) rt.throwError("Error", "__clone method called on non-object");
        if (v.__gen || v.cls.kind === "enum") rt.throwError("Error", "Trying to clone an uncloneable object of class " + v.cls.name);
        const cm = findMethod(v.cls, "__clone");
        if (cm && cm.vis !== 0 && !canAccess(cm.vis, cm.owner, callerScopeCls)) {
            rt.throwError("Error", "Call to " + VIS_NAMES[cm.vis] + " " + v.cls.name + "::__clone() from " + scopeLabel(callerScopeCls));
        }
        const p = Object.create(null);
        let hasRefs = false;
        for (const k in v.props) {
            const pv = v.props[k];
            if (pv === null || typeof pv !== "object") { p[k] = pv; continue; }
            // A property that shares a variable's cell shares it in the copy too.
            if (pv.__php === 5 && pv.n > 1) { p[k] = rt.hold(pv); hasRefs = true; }
            else p[k] = rt.share(rt.deref(pv));
        }
        const copy = {
            __php: 2, cls: v.cls, id: nextObjId++,
            props: p,
            fp: v.cls.ownWrite ? p : null,
            rp: v.cls.ownRead ? p : null,
            xp: v.cls.anyRead ? p : null,
            wp: v.cls.anyWrite ? p : null,
            readonlyInit: v.cls.hasReadonly ? new Set() : null,
        };
        if (hasRefs || (v.fp === null && v.cls.ownWrite)) restoreViews(copy);
        if (extendsBuiltin(v.cls)) copySlots(v, copy);
        if (v.cls.hasDestruct) destructQueue.push(copy);
        if (cm) invokeFnObj(cm, [], null, copy, v.cls, false);
        // __clone() may set readonly properties once more; after it they are as final as in `v`.
        if (copy.readonlyInit !== null) for (const k of v.readonlyInit) copy.readonlyInit.add(k);
        return copy;
    };

    R.instanceOf = function (val, classRef, callerScopeCls, calledCls) {
        val = rt.deref(val);
        if (!val || (val.__php !== 2 && val.__php !== 3)) return false;
        const target = resolveClass(classRef, callerScopeCls, calledCls, false);
        if (!target) return false;
        const cls = val.__php === 3 ? ClosureClass : val.cls;
        return isSubtype(cls, target);
    };

    // ---- Property access (with visibility, readonly, magic __get/__set/__isset/__unset) ----
    function findPropDef(cls, name, callerScopeCls) {
        if (!cls.hasPrivateProps) {
            return cls.pObj[name] || null;
        }
        // Check private property on callerScopeCls first
        if (callerScopeCls && callerScopeCls.hasPrivateProps) {
            const pd = cls.pObj["\0" + callerScopeCls.name + "\0" + name];
            if (pd !== undefined) return pd;
        }
        const pub = cls.pObj[name];
        if (pub !== undefined) return pub;
        // Check private property of cls itself (for visibility error message)
        return cls.pObj["\0" + cls.name + "\0" + name] || null;
    }
    function canAccess(vis, owner, callerScopeCls) {
        if (vis === 0) return true;
        if (!callerScopeCls) return false;
        if (vis === 2) return callerScopeCls === owner;
        // protected: same hierarchy
        return isSubtype(callerScopeCls, owner) || isSubtype(owner, callerScopeCls);
    }
    const VIS_NAMES = ["public", "protected", "private"];
    function scopeLabel(scopeCls) {
        return scopeCls ? "scope " + scopeCls.name : "global scope";
    }
    function noAccess(what, vis, name) {
        rt.throwError("Error", "Cannot access " + VIS_NAMES[vis] + " " + what + " " + name);
    }

    // PHP does not call __get, __set, __isset or __unset for a property while that method already
    // runs for it; the access inside then reaches the property itself.
    function magicFor(obj, method, name) {
        const m = findMethod(obj.cls, method);
        return m !== null && !(obj.__magic !== undefined && obj.__magic.has(method + name)) ? m : null;
    }
    function callMagic(obj, m, method, name, args) {
        const running = obj.__magic || (obj.__magic = new Set());
        const key = method + name;
        running.add(key);
        try {
            return invokeMethod(obj, m, args, null, obj.cls, obj.cls, false);
        } finally {
            running.delete(key);
        }
    }

    // What `__get` gives for a property that cannot be read directly, undefined without the method.
    // `??`, `isset` and `empty` (`quiet`) ask `__isset` first; `empty` needs it to be there.
    function readMagic(obj, propName, quiet) {
        if (quiet) {
            const im = magicFor(obj, "__isset", propName);
            if (!im && quiet === "empty") return null;
            if (im && !rt.truthy(rt.deref(callMagic(obj, im, "__isset", propName, [propName])))) return null;
        }
        const gm = magicFor(obj, "__get", propName);
        return gm ? rt.deref(callMagic(obj, gm, "__get", propName, [propName])) : undefined;
    }

    R.propGet = function (obj, name, nullsafe, callerScopeCls, quiet) {
        if (obj === null || obj === undefined) return null;
        if (obj.__php === 5) { obj = obj.v; if (obj === null || obj === undefined) return null; }
        if (obj.__php !== 2) return null;
        if (typeof name === "string") {
            const view = callerScopeCls === obj.cls && !obj.cls.hasPrivateProps ? obj.rp : obj.xp;
            if (view) {
                const raw = view[name];
                if (raw !== undefined) return raw;
            }
        }
        const propName = typeof name === "string" ? name : rt.toStr(name);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        if (def !== null) {
            if (def.vis !== 0 && !canAccess(def.vis, def.owner, callerScopeCls)) {
                const got = readMagic(obj, propName, quiet);
                if (got !== undefined) return got;
                if (quiet) return null;
                noAccess("property", def.vis, obj.cls.name + "::$" + propName);
            }
            // In its own hooks a property is the plain value.
            if (def.getHook && obj.__inHook !== propName) {
                const outer = obj.__inHook;
                obj.__inHook = propName;
                try {
                    return def.getHookDirect
                        ? def.getHook.call(def, null, obj, obj.cls, null)
                        : def.getHook.call(def, [], obj, obj.cls, null);
                } finally {
                    obj.__inHook = outer;
                }
            }
            const raw = obj.props[def.key];
            if (raw !== undefined) return (raw !== null && typeof raw === "object" && raw.__php === 5) ? raw.v : raw;
            const got = readMagic(obj, propName, quiet);
            if (got !== undefined) return got;
            if (quiet || !def.ty) return null;
            rt.throwError("Error", "Typed property " + obj.cls.name + "::$" + propName + " must not be accessed before initialization");
        }
        const dyn = obj.props[propName];
        if (dyn !== undefined) return (dyn !== null && typeof dyn === "object" && dyn.__php === 5) ? dyn.v : dyn;
        if (obj.cls.hasMagicProps) {
            const got = readMagic(obj, propName, quiet);
            if (got !== undefined) return got;
        }
        return null;
    };

    // `$this` in code that may run without an object.
    R.thisObj = function (obj) {
        if (obj === null || obj === undefined) rt.throwError("Error", "Using $this when not in object context");
        return obj;
    };

    // `strict` is set for code in a strict_types file.
    R.propSet = function (obj, name, val, callerScopeCls, strict) {
        if (obj !== null && typeof obj === "object" && obj.__php === 5) obj = obj.v;
        if (val !== null && typeof val === "object") val = rt.share(rt.deref(val));
        if (!obj || obj.__php !== 2) {
            rt.throwError("Error", 'Attempt to assign property "' + rt.toStr(name) + '" on ' + rt.valueName(obj));
        }
        const propName = typeof name === "string" ? name : rt.toStr(name);
        if (obj.fp && !obj.cls.hasPrivateProps) {
            const def = obj.cls.pObj[propName];
            if (def !== undefined) {
                const writeVis = def.setVis !== undefined ? def.setVis : def.vis;
                if (writeVis === 0 || canAccess(writeVis, def.owner, callerScopeCls)) {
                    const ty = def.ty;
                    if (ty === null
                        || (ty === "int" && typeof val === "bigint")
                        || (ty === "string" && typeof val === "string")
                        || (ty === "float" && typeof val === "number")
                        || (ty === "bool" && typeof val === "boolean")
                        || (ty === "array" && val !== null && typeof val === "object" && val.__php === 1)) {
                        obj.fp[propName] = val;
                        return val;
                    }
                    val = checkTypeFast(val, ty, strict, def.owner, def.owner, propName);
                    obj.fp[propName] = val;
                    return val;
                }
            }
        }
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        if (def !== null) {
            const writeVis = def.setVis !== undefined ? def.setVis : def.vis;
            if (writeVis !== 0 && !canAccess(writeVis, def.owner, callerScopeCls)) {
                const readable = canAccess(def.vis, def.owner, callerScopeCls);
                const sm = readable ? null : magicFor(obj, "__set", propName);
                if (sm) { callMagic(obj, sm, "__set", propName, [propName, val]); return val; }
                if (!readable) noAccess("property", def.vis, obj.cls.name + "::$" + propName);
                checkReadonly(obj, def);
                rt.throwError("Error", "Cannot modify " + VIS_NAMES[writeVis] + "(set) property " + obj.cls.name + "::$" + propName + " from " + scopeLabel(callerScopeCls));
            }
            if (def.readonly) {
                checkReadonly(obj, def);
                if (writeVis === 0 && !canAccess(1, def.owner, callerScopeCls)) {
                    rt.throwError("Error", "Cannot modify protected(set) readonly property " + obj.cls.name + "::$" + propName + " from " + scopeLabel(callerScopeCls));
                }
            }
            if (def.ty) val = checkTypeFast(val, def.ty, strict, def.owner, def.owner, propName);
            if (def.setHook && obj.__inHook !== propName) {
                const outer = obj.__inHook;
                obj.__inHook = propName;
                try {
                    const res = def.setHookDirect
                        ? def.setHook.call(def, val, obj, obj.cls, null)
                        : def.setHook.call(def, [val], obj, obj.cls, null);
                    if (def.setHookIsArrow) obj.props[def.key] = res;
                } finally {
                    obj.__inHook = outer;
                }
                if (def.readonly && obj.readonlyInit) obj.readonlyInit.add(def.key);
                return val;
            }
            const cur = obj.props[def.key];
            if (cur !== null && cur !== undefined && typeof cur === "object" && cur.__php === 5) cur.v = val;
            else obj.props[def.key] = val;
            if (def.readonly && obj.readonlyInit) obj.readonlyInit.add(def.key);
            return val;
        }
        if (obj.props[propName] === undefined) {
            const sm = obj.cls.hasMagicProps ? magicFor(obj, "__set", propName) : null;
            if (sm) { callMagic(obj, sm, "__set", propName, [propName, val]); return val; }
            addsDynamic(obj, propName);
        } else if (obj.cls.kind === "enum") {
            rt.throwError("Error", "Cannot modify readonly property " + obj.cls.name + "::$" + propName);
        }
        const cur = obj.props[propName];
        if (cur !== null && cur !== undefined && typeof cur === "object" && cur.__php === 5) cur.v = val;
        else obj.props[propName] = val;
        return val;
    };

    R.propIsset = function (obj, name, callerScopeCls) {
        obj = rt.deref(obj);
        if (!obj || obj.__php !== 2) return false;
        const propName = rt.toStr(name);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        if (def && canAccess(def.vis, def.owner, callerScopeCls)) {
            if (def.getHook && obj.__inHook !== propName) {
                return rt.deref(R.propGet(obj, propName, false, callerScopeCls)) !== null;
            }
            if (obj.props[def.key] !== undefined) return rt.deref(obj.props[def.key]) !== null;
        }
        if (!def && obj.props[propName] !== undefined) return rt.deref(obj.props[propName]) !== null;
        const im = obj.cls.hasMagicProps ? magicFor(obj, "__isset", propName) : null;
        if (im) return rt.truthy(rt.deref(callMagic(obj, im, "__isset", propName, [propName])));
        return false;
    };

    R.propUnset = function (obj, name, callerScopeCls) {
        obj = rt.deref(obj);
        if (!obj || obj.__php !== 2) return;
        const propName = rt.toStr(name);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        const open = def !== null && canAccess(def.vis, def.owner, callerScopeCls);
        if ((def !== null && open && def.readonly && obj.readonlyInit.has(def.key)) || obj.cls.kind === "enum") {
            rt.throwError("Error", "Cannot unset readonly property " + obj.cls.name + "::$" + propName);
        }
        if (open && obj.props[def.key] !== undefined) {
            delete obj.props[def.key];
            // Set again, the property is last in `props` but keeps its place in PHP.
            obj.cls.lateInit = true;
            return;
        }
        if (def === null && obj.props[propName] !== undefined) {
            delete obj.props[propName];
            return;
        }
        const um = obj.cls.hasMagicProps ? magicFor(obj, "__unset", propName) : null;
        if (um) callMagic(obj, um, "__unset", propName, [propName]);
        else if (def !== null && !open) noAccess("property", def.vis, obj.cls.name + "::$" + propName);
    };

    function checkReadonly(obj, def) {
        if (def.readonly && obj.readonlyInit !== null && obj.readonlyInit.has(def.key)) {
            rt.throwError("Error", "Cannot modify readonly property " + obj.cls.name + "::$" + def.name);
        }
    }
    function checkDynamic(obj, propName) {
        if (obj.cls.kind === "enum" || obj.cls.isReadonly) {
            rt.throwError("Error", "Cannot create dynamic property " + obj.cls.name + "::$" + propName);
        }
    }

    R.propRef = function (obj, name, callerScopeCls) {
        obj = rt.deref(obj);
        const propName = rt.toStr(name);
        if (!obj || obj.__php !== 2) rt.throwError("Error", 'Attempt to modify property "' + propName + '" on ' + rt.valueName(obj));
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        const open = def === null || canAccess(def.vis, def.owner, callerScopeCls);
        const key = def !== null && open ? def.key : propName;
        let cur = open ? obj.props[key] : undefined;
        if (cur === undefined) {
            // Through __get, a write reaches the property only if the method returns a reference.
            const gm = obj.cls.hasMagicProps ? magicFor(obj, "__get", propName) : null;
            if (gm) {
                R.dropRef();
                return R.takeRef(callMagic(obj, gm, "__get", propName, [propName]));
            }
            if (!open) noAccess("property", def.vis, obj.cls.name + "::$" + propName);
            if (def === null) checkDynamic(obj, propName);
        }
        if (def !== null) {
            if (def.getHook && obj.__inHook !== propName) return rt.mkRef(R.propGet(obj, propName, false, callerScopeCls));
            const writeVis = def.readonly && def.setVis === 0 ? 1 : def.setVis;
            const locked = def.readonly && obj.readonlyInit.has(def.key);
            if (locked || (writeVis !== 0 && !canAccess(writeVis, def.owner, callerScopeCls))) {
                // An object it holds may still be changed.
                const held = rt.deref(cur);
                if (held !== null && typeof held === "object" && held.__php === 2) return rt.mkRef(held);
                rt.throwError("Error", "Cannot indirectly modify " + (locked ? "readonly" : VIS_NAMES[writeVis] + "(set)") + " property " + obj.cls.name + "::$" + propName);
            }
        } else if (obj.cls.kind === "enum") {
            rt.throwError("Error", "Cannot modify readonly property " + obj.cls.name + "::$" + propName);
        }
        if (!rt.isRef(cur)) {
            dropViews(obj);
            cur = rt.mkRef(cur === undefined ? null : cur);
            obj.props[key] = cur;
            if (def !== null && def.readonly) obj.readonlyInit.add(def.key);
        }
        return cur;
    };
    // `$o->p = &$x`: the property shares the variable's cell.
    R.propBind = function (obj, name, ref, callerScopeCls, strict) {
        obj = rt.deref(obj);
        const propName = rt.toStr(name);
        const old = R.propRef(obj, propName, callerScopeCls);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        const key = def !== null ? def.key : propName;
        if (obj.props[key] !== old) return;
        ref = rt.hold(ref);
        if (def !== null && def.ty) ref.v = checkTypeFast(ref.v, def.ty, strict, def.owner, def.owner, propName);
        obj.props[key] = ref;
        old.n--;
    };
    // The cell of a property for a by-reference argument or loop, until `R.propSettle` is called.
    R.propHold = function (obj, name, callerScopeCls) {
        return rt.hold(R.propRef(obj, name, callerScopeCls));
    };
    // A cell that only the property still holds is a plain value again, so that reading the
    // object's properties stays fast.
    R.propSettle = function (obj, name, cell, callerScopeCls) {
        cell.n--;
        obj = rt.deref(obj);
        if (cell.n !== 1 || !obj || obj.__php !== 2) return;
        const propName = rt.toStr(name);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        const key = def !== null ? def.key : propName;
        if (obj.props[key] !== cell) return;
        obj.props[key] = cell.v;
        restoreViews(obj);
    };

    // The cell of a property for a builtin that runs no PHP code. A plain property keeps its value,
    // and `R.propTake` then stores what the builtin left in the cell.
    R.propLend = function (obj, name, callerScopeCls) {
        const slot = plainSlot(obj, name, callerScopeCls);
        return slot !== null ? rt.mkRef(rt.deref(obj).props[slot]) : R.propRef(obj, name, callerScopeCls);
    };
    R.propTake = function (obj, name, cell, callerScopeCls) {
        const slot = plainSlot(obj, name, callerScopeCls);
        if (slot !== null) rt.deref(obj).props[slot] = cell.v;
    };
    // The key in `props` of a property that this scope may write and that holds a plain value.
    function plainSlot(obj, name, callerScopeCls) {
        obj = rt.deref(obj);
        if (!obj || obj.__php !== 2) return null;
        const propName = typeof name === "string" ? name : rt.toStr(name);
        const def = findPropDef(obj.cls, propName, callerScopeCls);
        if (def === null ? obj.cls.kind === "enum" : def.readonly || def.getHook || def.setHook || (def.setVis !== 0 && !canAccess(def.setVis, def.owner, callerScopeCls))) return null;
        const slot = def !== null ? def.key : propName;
        const cur = obj.props[slot];
        return cur === undefined || rt.isRef(cur) ? null : slot;
    }

    // What `$place[$key] = $val` (or a longer path) leaves in the place that held `cur`.
    const IN_SET = 0, IN_UNSET = 1, IN_BIND = 2;
    function changeIn(cur, key, path, val, mode) {
        if (mode === IN_SET) {
            if (path !== null) return R.idxSetPath(cur, path, val);
            return key === undefined ? R.idxPush(cur, val) : R.idxSet(cur, key, val);
        }
        return mode === IN_UNSET ? R.idxUnsetPath(cur, path) : R.idxBindPath(cur, path, val);
    }
    // Changes the array or ArrayAccess object that a property holds, in place if it is not shared.
    function changeInProp(obj, name, key, path, val, callerScopeCls, mode) {
        if (obj !== null && typeof obj === "object" && obj.__php === 5) obj = obj.v;
        const propName = typeof name === "string" ? name : rt.toStr(name);
        if (!obj || obj.__php !== 2) {
            if (mode === IN_UNSET) return;
            rt.throwError("Error", 'Attempt to modify property "' + propName + '" on ' + rt.valueName(obj));
        }
        const cls = obj.cls;
        const def = findPropDef(cls, propName, callerScopeCls);
        const slot = def !== null ? def.key : propName;
        if (def !== null ? !def.readonly && !def.getHook && !def.setHook && (def.setVis === 0 || canAccess(def.setVis, def.owner, callerScopeCls)) : cls.kind !== "enum") {
            let cur = obj.props[slot];
            if (cur !== undefined || !cls.hasMagicProps) {
                if (cur === undefined) {
                    if (mode === IN_UNSET) return;
                    if (def === null) addsDynamic(obj, propName);
                    cur = null;
                }
                const cell = rt.isRef(cur) ? cur : null;
                if (cell !== null) cur = cell.v;
                const next = changeIn(cur, key, path, val, mode);
                if (next === cur) return;
                if (def !== null && def.ty && (cur === null || cur === false) && !matchesType(next, typeInfo(def.ty), def.owner, null)) {
                    rt.throwError("TypeError", "Cannot auto-initialize an array inside property " + def.owner.name + "::$" + propName + " of type " + def.ty);
                }
                if (cell !== null) cell.v = next;
                else obj.props[slot] = next;
                return;
            }
        }
        // Through __get, a hook or a readonly property, which hold back what they do not allow.
        if (mode === IN_UNSET && !R.propIsset(obj, propName, callerScopeCls)) return;
        const cell = R.propRef(obj, propName, callerScopeCls);
        cell.v = changeIn(cell.v, key, path, val, mode);
    }
    // `$o->p[$key] = $val`, or `$o->p[] = $val` for an undefined key.
    R.propIdxSet = function (obj, name, key, val, callerScopeCls) {
        changeInProp(obj, name, key, null, val, callerScopeCls, IN_SET);
        return val;
    };
    R.propPathSet = function (obj, name, path, val, callerScopeCls) {
        changeInProp(obj, name, undefined, path, val, callerScopeCls, IN_SET);
        return val;
    };
    R.propPathUnset = function (obj, name, path, callerScopeCls) {
        changeInProp(obj, name, undefined, path, null, callerScopeCls, IN_UNSET);
    };
    R.propPathBind = function (obj, name, path, ref, callerScopeCls) {
        changeInProp(obj, name, undefined, path, ref, callerScopeCls, IN_BIND);
    };

    // ---- Static properties & constants ----
    function staticProp(classRef, prop, callerScopeCls, calledCls) {
        const cls = requireClass(classRef, callerScopeCls, calledCls);
        const sp = cls.staticProps.get(rt.toStr(prop));
        if (!sp) rt.throwError("Error", "Access to undeclared static property " + cls.name + "::$" + prop);
        if (sp.vis !== 0 && !canAccess(sp.vis, sp.owner, callerScopeCls)) noAccess("property", sp.vis, cls.name + "::$" + prop);
        return sp;
    }
    R.staticGet = function (classRef, prop, callerScopeCls, calledCls) {
        const sp = staticProp(classRef, prop, callerScopeCls, calledCls);
        const v = staticCell(sp).v;
        if (v === undefined) {
            rt.throwError("Error", "Typed static property " + sp.owner.name + "::$" + prop + " must not be accessed before initialization");
        }
        return v;
    };
    R.staticSet = function (classRef, prop, val, callerScopeCls, calledCls, strict) {
        const sp = staticProp(classRef, prop, callerScopeCls, calledCls);
        const cell = staticCell(sp);
        val = rt.share(rt.deref(val));
        if (sp.ty) val = checkTypeFast(val, sp.ty, strict, sp.owner, sp.owner, prop);
        cell.v = val;
        return val;
    };
    R.staticRef = function (classRef, prop, callerScopeCls, calledCls) {
        const cell = staticCell(staticProp(classRef, prop, callerScopeCls, calledCls));
        if (cell.v === undefined) cell.v = null;
        return cell;
    };
    // `C::$prop = &$x`: the class then shares the variable's cell.
    R.staticBind = function (classRef, prop, ref, callerScopeCls, calledCls) {
        const sp = staticProp(classRef, prop, callerScopeCls, calledCls);
        sp.ref = rt.hold(ref);
        return sp.ref.v;
    };
    function changeInStatic(classRef, prop, key, path, val, callerScopeCls, calledCls, mode) {
        const cell = staticCell(staticProp(classRef, prop, callerScopeCls, calledCls));
        if (cell.v === undefined) {
            if (mode === IN_UNSET) return;
            cell.v = null;
        }
        cell.v = changeIn(cell.v, key, path, val, mode);
    }
    // `C::$p[$key] = $val`, or `C::$p[] = $val` for an undefined key.
    R.staticIdxSet = function (classRef, prop, key, val, callerScopeCls, calledCls) {
        changeInStatic(classRef, prop, key, null, val, callerScopeCls, calledCls, IN_SET);
        return val;
    };
    R.staticPathSet = function (classRef, prop, path, val, callerScopeCls, calledCls) {
        changeInStatic(classRef, prop, undefined, path, val, callerScopeCls, calledCls, IN_SET);
        return val;
    };
    R.staticPathUnset = function (classRef, prop, path, callerScopeCls, calledCls) {
        changeInStatic(classRef, prop, undefined, path, null, callerScopeCls, calledCls, IN_UNSET);
    };
    R.staticPathBind = function (classRef, prop, path, ref, callerScopeCls, calledCls) {
        changeInStatic(classRef, prop, undefined, path, ref, callerScopeCls, calledCls, IN_BIND);
    };
    R.staticConst = function (classRef, name, callerScopeCls, calledCls) {
        if (typeof name !== "string") name = rt.toStr(name);
        if (name.length === 5 && name.toLowerCase() === "class") {
            if (classRef && typeof classRef === "object" && classRef.__php === 2) return classRef.cls.name;
            const resolved = resolveClass(classRef, callerScopeCls, calledCls, false);
            return resolved ? resolved.name : stripLeading(rt.toStr(classRef));
        }
        const cls = requireClass(classRef, callerScopeCls, calledCls);
        const c = cls.consts.get(name);
        if (!c) rt.throwError("Error", "Undefined constant " + cls.name + "::" + name);
        if (c.vis !== 0 && !canAccess(c.vis, c.owner, callerScopeCls)) noAccess("constant", c.vis, cls.name + "::" + name);
        return c.resolved === false ? constVal(c, name) : c.val;
    };

    // ---- Runtime type validation (fast path for common scalar types, lazy error formatting) ----
    // `owner` and `part` only name the value in an error: a class and one of its properties, or a
    // function and the number of the argument (0: its return value).
    function checkTypeFast(val, ty, strict, scopeCls, owner, part, calledCls) {
        if (!ty || ty === "mixed") return val;
        // Fast inline checks for the 6 most frequent scalar/array types.
        if (ty === "int") {
            if (typeof val === "bigint") return val;
        } else if (ty === "string") {
            if (typeof val === "string") return val;
        } else if (ty === "bool") {
            if (typeof val === "boolean") return val;
        } else if (ty === "array") {
            if (val !== null && typeof val === "object" && val.__php === 1) return val;
        } else if (ty === "float") {
            if (typeof val === "number") return val;
            if (typeof val === "bigint") return Number(val);
        } else if (ty === "?string") {
            if (val === null || typeof val === "string") return val;
        } else if (ty === "?int") {
            if (val === null || typeof val === "bigint") return val;
        } else if (ty === "?array") {
            if (val === null || (typeof val === "object" && val.__php === 1)) return val;
        } else if (ty === "object") {
            if (val !== null && typeof val === "object" && (val.__php === 2 || val.__php === 3)) return val;
        }
        val = rt.deref(val);
        const t = typeInfo(ty);
        if (matchesType(val, t, scopeCls, calledCls)) return val;
        const coerced = coerceType(val, t.mask, strict);
        if (coerced !== undefined) return coerced;
        typeError(val, t, owner, part, scopeCls, calledCls);
    }
    rt.checkType = checkTypeFast;

    function fnLabel(fn) {
        return fn.owner && fn.name.charCodeAt(0) !== 123 ? fn.owner.name + "::" + fn.name : fn.name;
    }
    // Throw for a call of `fn`: PHP reports where the function is, and names the caller's position.
    function throwCallError(clsName, msg, fn) {
        const err = newBuiltinError(clsName, msg);
        const file = fn.file || (fn.owner ? fn.owner.file : null);
        if (file && fn.line) {
            err.props["file"] = file;
            err.props["line"] = BigInt(fn.line);
        }
        throw err;
    }
    function typeError(val, t, owner, part, scopeCls, calledCls) {
        // The type of a property is shown as it is written.
        const want = owner.isClassMeta ? typeLabel(t, null, null) : typeLabel(t, scopeCls, calledCls);
        const given = val === undefined ? "none" : rt.valueName(val);
        if (owner.isClassMeta) {
            rt.throwError("TypeError", "Cannot assign " + given + " to property " + owner.name + "::$" + part + " of type " + want);
        }
        const name = fnLabel(owner);
        if (part === 0) {
            throwCallError("TypeError", (t.mask & TY_NEVER) !== 0 ? name + "(): never-returning function must not implicitly return"
                : name + "(): Return value must be of type " + want + ", " + given + " returned", owner);
        }
        const p = owner.params ? owner.params[part - 1] : undefined;
        const at = owner.code ? callerFrame() : null;
        throwCallError("TypeError", name + "(): Argument #" + part + (p && !p.variadic ? " ($" + p.name + ")" : "")
            + " must be of type " + want + ", " + given + " given" + (at === null ? "" : ", called in " + at.file + " on line " + at.line), owner);
    }

    function matchesType(val, t, scopeCls, calledCls) {
        const mask = t.mask;
        let bit = 0;
        switch (typeof val) {
            case "bigint": bit = TY_INT; break;
            case "string": bit = TY_STRING; break;
            case "number": bit = TY_FLOAT; break;
            case "boolean": bit = val ? TY_TRUE : TY_FALSE; break;
            case "undefined": return (mask & TY_VOID) !== 0;
            default:
                if (val === null) bit = TY_NULL | TY_VOID;
                else if (val.__php === 1) bit = TY_ARRAY;
                else if (val.__php === 2 || val.__php === 3) {
                    bit = TY_OBJECT;
                    if (t.names !== null) {
                        const cls = val.__php === 3 ? ClosureClass : val.cls;
                        for (let i = 0; i < t.names.length; i++) {
                            const n = t.names[i];
                            if (n.all === null ? isSubtype(cls, namedClass(n.lo, scopeCls, calledCls))
                                : n.all.every(function (a) { return isSubtype(cls, namedClass(a.lo, scopeCls, calledCls)); })) return true;
                        }
                    }
                }
        }
        if ((mask & (bit | TY_MIXED)) !== 0) return true;
        return (mask & TY_CALLABLE) !== 0 && isCallable(val);
    }

    // PHP's conversions of a scalar for a declared type: int, float, string and bool are tried in
    // that order. A strict_types caller gets only int to float. Returns undefined if none applies.
    function coerceType(val, mask, strict) {
        const kind = typeof val;
        if (kind === "bigint" && (mask & TY_FLOAT) !== 0) return Number(val);
        if (strict || val === null || val === undefined) return undefined;
        if (kind === "object") {
            return (mask & TY_STRING) !== 0 && val.__php === 2 && findMethod(val.cls, "__tostring") ? rt.toStr(val) : undefined;
        }
        const fits = function (f) { return f >= -9223372036854775808 && f < 9223372036854775808; };
        const num = kind === "string" && (mask & (TY_INT | TY_FLOAT)) !== 0 ? rt.parseNumericString(val) : null;
        if ((mask & TY_INT) !== 0) {
            if (kind === "boolean") return val ? 1n : 0n;
            if (kind === "number" && fits(val)) return BigInt(Math.trunc(val));
            if (num !== null) {
                if (num.isInt) return num.iv;
                if ((mask & TY_FLOAT) !== 0) return num.fv;
                if (fits(num.fv)) return BigInt(Math.trunc(num.fv));
            }
        }
        if ((mask & TY_FLOAT) !== 0) {
            if (kind === "boolean") return val ? 1 : 0;
            if (num !== null) return num.fv;
        }
        if ((mask & TY_STRING) !== 0) return rt.toStr(val);
        if ((mask & TY_BOOL) === TY_BOOL) return rt.truthy(val);
        return undefined;
    }

    function isCallable(v) {
        v = rt.deref(v);
        if (!v) return false;
        if (v.__php === 3) return true;
        if (typeof v === "string") {
            if (v.includes("::")) {
                const [c, m] = v.split("::");
                const cls = resolveClass(c, null, null, true);
                return !!(cls && findMethod(cls, m.toLowerCase()));
            }
            return rt.funcs.has(canon(v));
        }
        if (v.__php === 1 && v.m.size === 2) {
            const vals = Array.from(v.m.values()).map(rt.deref);
            if (typeof vals[1] !== "string") return false;
            if (vals[0] && vals[0].__php === 2) return !!(findMethod(vals[0].cls, vals[1].toLowerCase()) || findMethod(vals[0].cls, "__call"));
            if (typeof vals[0] === "string") {
                const cls = resolveClass(vals[0], null, null, true);
                return !!(cls && (findMethod(cls, vals[1].toLowerCase()) || findMethod(cls, "__callstatic")));
            }
        }
        if (v.__php === 2 && findMethod(v.cls, "__invoke")) return true;
        return false;
    }
    rt.isCallable = isCallable;
    // Why `v` cannot be called, as PHP puts it, or null if it can.
    rt.notCallable = function (v) {
        if (isCallable(v)) return null;
        v = rt.deref(v);
        let cls = null, method = "";
        if (typeof v === "string") {
            const at = v.indexOf("::");
            if (at < 0) return 'function "' + v + '" not found or invalid function name';
            cls = v.slice(0, at);
            method = v.slice(at + 2);
        } else if (v && v.__php === 1) {
            const pair = Array.from(v.m.values(), rt.deref);
            if (pair.length !== 2) return "array callback must have exactly two members";
            cls = pair[0];
            method = pair[1];
            if (typeof cls !== "string" && !(cls && cls.__php === 2)) return "first array member is not a valid class name or object";
            if (typeof method !== "string") return "second array member is not a valid method";
        } else {
            return "no array or string given";
        }
        const meta = typeof cls === "string" ? resolveClass(cls, null, null, true) : cls.cls;
        if (!meta) return 'class "' + cls + '" not found';
        return "class " + rt.shownClass(meta.name) + ' does not have a method "' + method + '"';
    };
    // Argument `pos` of the built-in function `fname`, which must be callable, or null if `orNull`.
    rt.needCallable = function (v, fname, pos, orNull) {
        if (orNull && (v === undefined || rt.deref(v) === null)) return;
        const why = rt.notCallable(v);
        if (why === null) return;
        rt.throwError("TypeError", fname + "(): Argument #" + pos + (pos < 3 ? " ($callback)" : "")
            + " must be a valid callback" + (orNull ? " or null" : "") + ", " + why);
    };

    // ---- Function / Method / Closure invocation ----
    function findMethod(cls, lowerName) {
        return cls ? (cls.methods.get(lowerName) || null) : null;
    }
    function findMethodForCall(targetCls, lowerName, callerScopeCls) {
        if (callerScopeCls && targetCls && isSubtype(targetCls, callerScopeCls)) {
            const pm = callerScopeCls.methods.get(lowerName);
            if (pm && pm.vis === 2 && pm.owner === callerScopeCls) return pm;
        }
        return targetCls ? (targetCls.methods.get(lowerName) || null) : null;
    }
    // Private methods are not in a subclass's table, but PHP names them when a call finds nothing else.
    function noSuchMethod(cls, name, callerScopeCls) {
        for (let c = cls.parent; c; c = c.parent) {
            const m = c.methods.get(name.toLowerCase());
            if (m !== undefined && m.vis === 2) noMethodAccess(m, name, callerScopeCls);
        }
        rt.throwError("Error", "Call to undefined method " + cls.name + "::" + name + "()");
    }
    rt.findMethod = findMethod;

    // The cell a by-reference parameter binds: a declared type applies to the variable's value.
    // The call holds it until `releaseRefs`.
    let refsBound = false;
    function bindRef(raw, p, num, callerStrict, scopeCls, fnMeta) {
        const ref = rt.hold(raw);
        refsBound = true;
        if (p.ty) ref.v = checkTypeFast(ref.v, p.ty, callerStrict, scopeCls, fnMeta, num);
        return ref;
    }
    function releaseRefs(params, bound) {
        for (let i = 0; i < params.length; i++) if (params[i].byRef && rt.isRef(bound[i])) bound[i].n--;
    }
    function argDefault(p, scopeCls) {
        const dv = typedDefault(typeof p.defaultFn === "function" ? p.defaultFn.call(null, [], null, scopeCls, null) : p.defaultVal, p.ty);
        return p.byRef ? rt.mkRef(dv) : rt.share(rt.deref(dv));
    }
    function tooFewArgs(fnMeta, passed, fixedCount) {
        let required = 0;
        for (let i = 0; i < fixedCount; i++) if (!fnMeta.params[i].hasDefault) required = i + 1;
        const at = callerFrame();
        throwCallError("ArgumentCountError", "Too few arguments to function " + fnLabel(fnMeta) + "(), " + passed + " passed"
            + (at === null ? "" : " in " + at.file + " on line " + at.line)
            + " and " + (required === fixedCount ? "exactly " : "at least ") + required + " expected", fnMeta);
    }

    function isEmpty(obj) {
        for (const _ in obj) return false;
        return true;
    }
    function bindUserArgs(fnMeta, posArgs, namedArgs, callerStrict) {
        const params = fnMeta.params;
        const pLen = params ? params.length : 0;
        const posLen = posArgs.length;
        // Ultra-fast path: no named args (`f(...$list)` finds none), no variadic, positional count <= params count
        if (namedArgs === null || isEmpty(namedArgs)) {
            if (pLen === 0) {
                if (fnMeta.hasFuncArgs) { const b = []; b._raw = posArgs; return b; }
                return [];
            }
            const hasVariadic = params[pLen - 1].variadic;
            const fixedCount = hasVariadic ? pLen - 1 : pLen;
            const bound = new Array(pLen);
            const scopeCls = fnMeta.owner || fnMeta.scopeCls;
            const passN = posLen < fixedCount ? posLen : fixedCount;
            for (let i = 0; i < passN; i++) {
                const p = params[i];
                const raw = posArgs[i];
                if (p.byRef) {
                    bound[i] = bindRef(raw, p, i + 1, callerStrict, scopeCls, fnMeta);
                } else {
                    let v = rt.deref(raw);
                    if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
                    if (p.ty) v = checkTypeFast(v, p.ty, callerStrict, scopeCls, fnMeta, i + 1);
                    bound[i] = v;
                }
            }
            for (let i = passN; i < fixedCount; i++) {
                const p = params[i];
                if (p.hasDefault) bound[i] = argDefault(p, scopeCls);
                else tooFewArgs(fnMeta, posLen, fixedCount);
            }
            if (hasVariadic) {
                const variadicArr = rt.makeArr();
                const vp = params[fixedCount];
                for (let i = fixedCount; i < posLen; i++) {
                    if (vp.byRef) {
                        rt.arrPushInPlace(variadicArr, bindRef(posArgs[i], vp, i + 1, callerStrict, scopeCls, fnMeta));
                        variadicArr.hasRefs = true;
                        continue;
                    }
                    let v = rt.deref(posArgs[i]);
                    if (vp.ty) v = checkTypeFast(v, vp.ty, callerStrict, scopeCls, fnMeta, i + 1);
                    rt.arrPushInPlace(variadicArr, v);
                }
                bound[fixedCount] = variadicArr;
            }
            if (fnMeta.hasFuncArgs) bound._raw = posArgs;
            return bound;
        }

        const bound = new Array(pLen);
        const filled = new Array(pLen).fill(false);
        const hasVariadic = pLen > 0 && params[pLen - 1].variadic;
        const fixedCount = hasVariadic ? pLen - 1 : pLen;
        const variadicArr = hasVariadic ? rt.makeArr() : null;
        const scopeCls = fnMeta.owner || fnMeta.scopeCls;

        for (let i = 0; i < posLen; i++) {
            const raw = posArgs[i];
            if (i < fixedCount) {
                const p = params[i];
                if (p.byRef) {
                    bound[i] = bindRef(raw, p, i + 1, callerStrict, scopeCls, fnMeta);
                } else {
                    let v = rt.share(rt.deref(raw));
                    if (p.ty) v = checkTypeFast(v, p.ty, callerStrict, scopeCls, fnMeta, i + 1);
                    bound[i] = v;
                }
                filled[i] = true;
            } else if (hasVariadic) {
                const vp = params[fixedCount];
                let v = rt.deref(raw);
                if (vp.ty) v = checkTypeFast(v, vp.ty, callerStrict, scopeCls, fnMeta, i + 1);
                rt.arrPushInPlace(variadicArr, v);
            }
        }
        for (const [k, raw] of Object.entries(namedArgs)) {
            const idx = params.findIndex(p => p.name === k);
            if (idx >= 0 && idx < fixedCount) {
                const p = params[idx];
                if (filled[idx]) rt.throwError("Error", "Named parameter $" + k + " overwrites previous argument");
                if (p.byRef) {
                    bound[idx] = bindRef(raw, p, idx + 1, callerStrict, scopeCls, fnMeta);
                } else {
                    let v = rt.share(rt.deref(raw));
                    if (p.ty) v = checkTypeFast(v, p.ty, callerStrict, scopeCls, fnMeta, idx + 1);
                    bound[idx] = v;
                }
                filled[idx] = true;
            } else if (hasVariadic) {
                let v = rt.deref(raw);
                if (params[fixedCount].ty) v = checkTypeFast(v, params[fixedCount].ty, callerStrict, scopeCls, fnMeta, fixedCount + 1);
                rt.arrSetInPlace(variadicArr, k, v);
            } else {
                rt.throwError("Error", "Unknown named parameter $" + k);
            }
        }
        for (let i = 0; i < fixedCount; i++) {
            if (!filled[i]) {
                const p = params[i];
                if (p.hasDefault) bound[i] = argDefault(p, scopeCls);
                else throwCallError("ArgumentCountError", fnLabel(fnMeta) + "(): Argument #" + (i + 1) + " ($" + p.name + ") not passed", fnMeta);
            }
        }
        if (hasVariadic) bound[fixedCount] = variadicArr;
        if (fnMeta.hasFuncArgs) bound._raw = posArgs;
        return bound;
    }

    // A function declared with `&` leaves the cell it returned here for a caller that binds it
    // (`R.dropRef()` before the call, `R.takeRef()` with its value after it).
    let lastRef = null;
    R.dropRef = function () { lastRef = null; };
    R.takeRef = function (val) {
        const ref = lastRef;
        lastRef = null;
        return ref !== null && ref.v === val ? ref : rt.mkRef(val);
    };

    // Named arguments of a built-in function in its parameter order.
    function bindBuiltinNames(fn, args, named) {
        const names = fn.params && fn.params.length > 0 ? fn.params.map(p => p.name) : rt.builtinParams(fn.name);
        if (names === null) rt.throwError("Error", "Named arguments are not supported for " + fnLabel(fn) + "()");
        const out = args.slice();
        for (const k of Object.keys(named)) {
            const i = names.indexOf(k);
            if (i < 0) rt.throwError("Error", "Unknown named parameter $" + k);
            if (i < args.length) rt.throwError("Error", "Named parameter $" + k + " overwrites previous argument");
            out[i] = named[k];
        }
        for (let i = 0; i < out.length; i++) if (!(i in out)) out[i] = undefined;
        return out;
    }

    function invokeFnObj(fn, args, named, phpThis, calledCls, callerStrict) {
        if (fn.builtin) {
            if (named) args = bindBuiltinNames(fn, args, named);
            const mask = fn.refMask || 0;
            if (mask === 0) {
                let needDeref = false;
                for (let i = 0; i < args.length; i++) {
                    const a = args[i];
                    if (a !== null && typeof a === "object" && a.__php === 5) { needDeref = true; break; }
                }
                const res = needDeref
                    ? fn.builtin.apply(phpThis, args.map(rt.deref))
                    : fn.builtin.apply(phpThis, args);
                return res === undefined ? null : res;
            }
            const finalArgs = new Array(args.length);
            for (let i = 0; i < args.length; i++) {
                const needRef = (mask & (1 << i)) !== 0;
                finalArgs[i] = needRef ? rt.hold(args[i]) : rt.deref(args[i]);
            }
            const res = fn.builtin.apply(phpThis, finalArgs);
            for (let i = 0; i < args.length; i++) if (rt.isRef(finalArgs[i])) finalArgs[i].n--;
            return res === undefined ? null : res;
        }
        refsBound = false;
        const bound = bindUserArgs(fn, args, named, callerStrict);
        const release = refsBound;
        let res = fn.direct
            ? fn.code(bound[0], phpThis, calledCls, bound[1])
            : fn.code(bound, phpThis, calledCls, null);
        if (fn.isGen) return makePhpGenerator(res);
        if (release) releaseRefs(fn.params, bound);
        let ref = null;
        if (fn.byRef && rt.isRef(res)) { ref = res; res = res.v; }
        const rtTy = fn.retType;
        if (rtTy && rtTy !== "void") {
            res = checkTypeFast(res, rtTy, fn.strict, fn.owner || fn.scopeCls, fn, 0, calledCls);
            if (ref !== null) ref.v = res;
        }
        if (fn.byRef) lastRef = ref;
        return res === undefined ? null : res;
    }

    function noMethodAccess(method, name, callerScopeCls) {
        if (method.name.toLowerCase() === "__construct") name = "__construct";
        rt.throwError("Error", "Call to " + VIS_NAMES[method.vis] + " method " + method.owner.name + "::" + name + "() from " + scopeLabel(callerScopeCls));
    }
    function invokeMethod(obj, method, args, named, callerScopeCls, calledCls, callerStrict) {
        if (!canAccess(method.vis, method.owner, callerScopeCls)) noMethodAccess(method, method.name, callerScopeCls);
        return invokeFnObj(method, args || [], named || null, method.isStatic ? null : obj, calledCls || (obj ? obj.cls : method.owner), callerStrict);
    }
    rt.invokeMethod = invokeMethod;

    rt.curScopeCls = null;

    function callAny(callee, args, named, callerScopeCls, callerStrict) {
        callee = rt.deref(callee);
        args = args || [];
        const scope = callerScopeCls || rt.curScopeCls || null;
        if (callee && callee.__php === 3) {
            return invokeFnObj(callee, args, named, callee.boundThis || null, callee.calledCls || callee.scopeCls || null, callerStrict);
        }
        if (typeof callee === "string") {
            if (callee.includes("::")) {
                const idx = callee.indexOf("::");
                return callStatic(callee.slice(0, idx), callee.slice(idx + 2), args, named, null, scope, scope, callerStrict, true);
            }
            const fn = rt.funcs.get(canon(callee));
            if (!fn) rt.throwError("Error", "Call to undefined function " + callee + "()");
            return invokeFnObj(fn, args, named, null, null, callerStrict);
        }
        if (callee && callee.__php === 1) {
            if (callee.m.size !== 2) rt.throwError("Error", "Array callback must have exactly two elements");
            const pair = Array.from(callee.m.values()).map(rt.deref);
            if (pair[0] && pair[0].__php === 2) {
                return R.methodCall(pair[0], pair[1], false, args, named, scope, callerStrict);
            }
            if (typeof pair[0] !== "string") rt.throwError("Error", "First array member is not a valid class name or object");
            if (typeof pair[1] !== "string") rt.throwError("Error", "Second array member is not a valid method");
            return callStatic(pair[0], pair[1], args, named, null, scope, scope, callerStrict, true);
        }
        if (callee && callee.__php === 2) {
            const inv = findMethod(callee.cls, "__invoke");
            if (inv) return invokeMethod(callee, inv, args, named, scope, callee.cls, callerStrict);
            rt.throwError("Error", "Object of type " + callee.cls.name + " is not callable");
        }
        rt.throwError("Error", "Value of type " + rt.getDebugType(callee) + " is not callable");
    }
    rt.call = callAny;
    R.call = callAny;

    R.callName = function (fqn, fallback, args, named, callerScopeCls, callerStrict) {
        let fn = rt.funcs.get(canon(fqn));
        if (!fn && fallback !== null) fn = rt.funcs.get(canon(fallback));
        if (!fn) rt.throwError("Error", "Call to undefined function " + fqn + "()");
        if (fn.builtin && callerScopeCls) {
            const prev = rt.curScopeCls;
            rt.curScopeCls = callerScopeCls;
            try { return invokeFnObj(fn, args || [], named || null, null, null, callerStrict); }
            finally { rt.curScopeCls = prev; }
        }
        return invokeFnObj(fn, args || [], named || null, null, null, callerStrict);
    };

    R.methodCall = function (obj, name, nullsafe, args, named, callerScopeCls, callerStrict) {
        obj = rt.deref(obj);
        if (obj === null || obj === undefined) {
            if (nullsafe) return null;
            rt.throwError("Error", "Call to a member function " + name + "() on null");
        }
        const mname = rt.toStr(name);
        if (obj.__php === 3) {
            // Closure methods: bindTo, call
            const lo = mname.toLowerCase();
            if (lo === "__invoke") return callAny(obj, args, named, callerScopeCls, callerStrict);
            if (lo === "call") {
                const newThis = rt.deref(args[0]);
                const rest = args.slice(1);
                const newScope = newThis && newThis.__php === 2 ? newThis.cls : obj.scopeCls;
                if (obj.isStatic) return null;
                const rebound = newScope !== obj.scopeCls ? Object.assign({}, obj, { scopeCls: newScope }) : obj;
                return invokeFnObj(rebound, rest, named, newThis, newScope, callerStrict);
            }
            if (lo === "bindto") return rt.bindClosure(obj, args[0], args[1]);
        }
        if (obj.__php !== 2) {
            rt.throwError("Error", "Call to a member function " + mname + "() on " + rt.getDebugType(obj));
        }
        const m = findMethodForCall(obj.cls, mname.toLowerCase(), callerScopeCls);
        const open = m !== null && (m.vis === 0 || canAccess(m.vis, m.owner, callerScopeCls));
        if (open) return invokeFnObj(m, args || [], named || null, m.isStatic ? null : obj, obj.cls, callerStrict);
        const magic = findMethod(obj.cls, "__call");
        if (magic) return invokeMethod(obj, magic, [mname, magicArgs(args, named)], null, obj.cls, obj.cls, false);
        if (m !== null) noMethodAccess(m, mname, callerScopeCls);
        noSuchMethod(obj.cls, mname, callerScopeCls);
    };
    // The argument array __call and __callStatic get.
    function magicArgs(args, named) {
        const arr = rt.makeArr();
        for (const a of (args || [])) rt.arrPushInPlace(arr, rt.deref(a));
        if (named) for (const k of Object.keys(named)) rt.arrSetInPlace(arr, k, rt.deref(named[k]));
        return arr;
    }

    R.staticCall = function (classRef, name, args, named, phpThis, callerScopeCls, calledCls, callerStrict) {
        return callStatic(classRef, name, args, named, phpThis, callerScopeCls, calledCls, callerStrict, false);
    };
    // `viaValue`: called through a callable value, where PHP takes `$this` from the running method
    // if it needs one; that is not known here, so the method is called without it.
    function callStatic(classRef, name, args, named, phpThis, callerScopeCls, calledCls, callerStrict, viaValue) {
        const cls = requireClass(classRef, callerScopeCls, calledCls);
        const mname = rt.toStr(name);
        const lsb = (typeof classRef === "string" && (classRef.toLowerCase() === "self" || classRef.toLowerCase() === "parent" || classRef.toLowerCase() === "static"))
            ? (calledCls || cls)
            : cls;
        const m = findMethodForCall(cls, mname.toLowerCase(), callerScopeCls);
        const ownThis = phpThis && isSubtype(phpThis.cls, cls) ? phpThis : null;
        const open = m !== null && (m.vis === 0 || canAccess(m.vis, m.owner, callerScopeCls));
        if (open) {
            if (m.isStatic) return invokeFnObj(m, args || [], named || null, null, lsb, callerStrict);
            if (m.isAbstract && !m.code && !m.builtin) rt.throwError("Error", "Cannot call abstract method " + m.owner.name + "::" + m.name + "()");
            if (ownThis === null && !viaValue) rt.throwError("Error", "Non-static method " + m.owner.name + "::" + m.name + "() cannot be called statically");
            return invokeFnObj(m, args || [], named || null, ownThis, ownThis !== null ? ownThis.cls : lsb, callerStrict);
        }
        // Inside an object of the class, `Parent::missing()` goes to __call.
        const inst = ownThis !== null ? findMethod(cls, "__call") : null;
        if (inst) return invokeMethod(ownThis, inst, [mname, magicArgs(args, named)], null, cls, ownThis.cls, false);
        const magic = findMethod(cls, "__callstatic");
        if (magic) return invokeMethod(null, magic, [mname, magicArgs(args, named)], null, cls, lsb, false);
        if (m !== null) noMethodAccess(m, mname, callerScopeCls);
        noSuchMethod(cls, mname, callerScopeCls);
    }

    function tyTag(ty) {
        if (ty === null || ty === undefined || ty === "void") return 0;
        if (ty === "int") return 1;
        if (ty === "string") return 2;
        if (ty === "bool") return 3;
        if (ty === "array") return 4;
        return -1;
    }

    function prepFastMeta(fn) {
        if (fn.builtin || fn.isGen || fn.hasFuncArgs || fn.byRef || !fn.code) {
            fn.fastN = -1;
            return;
        }
        const ps = fn.params;
        const n = ps ? ps.length : 0;
        if (n > 2) { fn.fastN = -1; return; }
        for (let i = 0; i < n; i++) {
            if (ps[i].byRef || ps[i].variadic) { fn.fastN = -1; return; }
        }
        fn.fastN = n;
        fn.p0Ty = n >= 1 ? (ps[0].ty || null) : null;
        fn.p1Ty = n >= 2 ? (ps[1].ty || null) : null;
        fn.p0Tag = tyTag(fn.p0Ty);
        fn.p1Tag = tyTag(fn.p1Ty);
        fn.retTag = tyTag(fn.retType);
        if (fn.fastInt) {
            if (n === 1) fn.fastInt1 = fn.fastInt;
            else if (n === 2) fn.fastInt2 = fn.fastInt;
        }
        if (fn.vis === 0 && !fn.isStatic && fn.direct) {
            if (n === 0 && fn.retTag === 0) fn.f0 = fn.code;
            else if (n === 1 && fn.p0Tag === 1 && fn.retTag === 1) fn.fi1 = fn.code;
        }
    }

    function fastArgVal(v, ty, strict, scopeCls, fn, idx) {
        if (v !== null && typeof v === "object") {
            if (v.__php === 5) v = v.v;
            if (v !== null && typeof v === "object" && v.__php === 1) v.shared = true;
        }
        if (ty !== null) {
            if (ty === "int") { if (typeof v === "bigint") return v; }
            else if (ty === "string") { if (typeof v === "string") return v; }
            else if (ty === "bool") { if (typeof v === "boolean") return v; }
            else if (ty === "array") { if (v !== null && typeof v === "object" && v.__php === 1) return v; }
            else if (ty === "float") { if (typeof v === "number") return v; }
            return checkTypeFast(v, ty, strict, scopeCls, fn, idx);
        }
        return v;
    }

    function fastRetVal(res, fn, calledCls) {
        const ty = fn.retType;
        if (ty === null || ty === "void") return res === undefined ? null : res;
        if (ty === "int") { if (typeof res === "bigint") return res; }
        else if (ty === "string") { if (typeof res === "string") return res; }
        else if (ty === "bool") { if (typeof res === "boolean") return res; }
        else if (ty === "array") { if (res !== null && typeof res === "object" && res.__php === 1) return res; }
        else if (ty === "float") { if (typeof res === "number") return res; }
        res = checkTypeFast(res, ty, fn.strict, fn.owner || fn.scopeCls, fn, 0, calledCls);
        return res === undefined ? null : res;
    }
    R.checkRet = fastRetVal;

    // Calls with lower-case names and up to three plain arguments. `shown` is the name as the
    // source spells it, passed when that differs.
    function noFunction(loFqn, shown) {
        rt.throwError("Error", "Call to undefined function " + (shown || loFqn) + "()");
    }
    R.callName0 = function (loFqn, loFb, callerScopeCls, callerStrict, shown) {
        let fn = rt.funcs.get(loFqn);
        if (fn === undefined && loFb !== null) fn = rt.funcs.get(loFb);
        if (fn === undefined) noFunction(loFqn, shown);
        if (fn.fastN === 0) {
            const r = fn.direct ? fn.code(null, null, null, null) : fn.code([], null, null, null);
            const rt0 = fn.retTag;
            if (rt0 === 0) return r === undefined ? null : r;
            if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
            return fastRetVal(r, fn, null);
        }
        if (fn.builtin) {
            const r = fn.builtin();
            return r === undefined ? null : r;
        }
        return invokeFnObj(fn, [], null, null, null, callerStrict);
    };

    R.callName1 = function (loFqn, loFb, a0, callerScopeCls, callerStrict, shown) {
        let fn = rt.funcs.get(loFqn);
        if (fn === undefined && loFb !== null) fn = rt.funcs.get(loFb);
        if (fn === undefined) noFunction(loFqn, shown);
        const fi = fn.fastInt1;
        if (fi !== undefined && typeof a0 === "bigint") {
            const b = fn.fiBound;
            if (a0 >= -b && a0 <= b) {
                const r = fi(Number(a0));
                if (r !== undefined) return BigInt(r);
            }
        }
        if (fn.fastN === 1) {
            let v0 = a0;
            const t0 = fn.p0Tag;
            if (t0 === 1 && typeof v0 === "bigint") {
                // fast int arg
            } else if (t0 === 2 && typeof v0 === "string") {
                // fast string arg
            } else if (t0 === 3 && typeof v0 === "boolean") {
                // fast bool arg
            } else if (t0 === 0 && (v0 === null || typeof v0 !== "object")) {
                // fast untyped primitive
            } else {
                v0 = fastArgVal(a0, fn.p0Ty, callerStrict, null, fn, 1);
            }
            const r = fn.direct ? fn.code(v0, null, null, null) : fn.code([v0], null, null, null);
            const rt0 = fn.retTag;
            if (rt0 === 0) return r === undefined ? null : r;
            if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
            return fastRetVal(r, fn, null);
        }
        if (fn.builtin && !fn.refMask) {
            if (a0 !== null && typeof a0 === "object" && a0.__php === 5) a0 = a0.v;
            if (callerScopeCls) {
                const prev = rt.curScopeCls;
                rt.curScopeCls = callerScopeCls;
                try { const r = fn.builtin(a0); return r === undefined ? null : r; }
                finally { rt.curScopeCls = prev; }
            }
            const r = fn.builtin(a0);
            return r === undefined ? null : r;
        }
        if (fn.builtin && callerScopeCls) {
            const prev = rt.curScopeCls;
            rt.curScopeCls = callerScopeCls;
            try { return invokeFnObj(fn, [a0], null, null, null, callerStrict); }
            finally { rt.curScopeCls = prev; }
        }
        return invokeFnObj(fn, [a0], null, null, null, callerStrict);
    };

    R.callName2 = function (loFqn, loFb, a0, a1, callerScopeCls, callerStrict, shown) {
        let fn = rt.funcs.get(loFqn);
        if (fn === undefined && loFb !== null) fn = rt.funcs.get(loFb);
        if (fn === undefined) noFunction(loFqn, shown);
        const fi = fn.fastInt2;
        if (fi !== undefined && typeof a0 === "bigint" && typeof a1 === "bigint") {
            const b = fn.fiBound;
            if (a0 >= -b && a0 <= b && a1 >= -b && a1 <= b) {
                const r = fi(Number(a0), Number(a1));
                if (r !== undefined) return BigInt(r);
            }
        }
        if (fn.fastN === 2) {
            const v0 = (fn.p0Tag === 1 && typeof a0 === "bigint") || (fn.p0Tag === 2 && typeof a0 === "string")
                ? a0 : fastArgVal(a0, fn.p0Ty, callerStrict, null, fn, 1);
            const v1 = (fn.p1Tag === 1 && typeof a1 === "bigint") || (fn.p1Tag === 2 && typeof a1 === "string")
                ? a1 : fastArgVal(a1, fn.p1Ty, callerStrict, null, fn, 2);
            const r = fn.direct ? fn.code(v0, null, null, v1) : fn.code([v0, v1], null, null, null);
            const rt0 = fn.retTag;
            if (rt0 === 0) return r === undefined ? null : r;
            if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
            return fastRetVal(r, fn, null);
        }
        if (fn.builtin) {
            const rm = fn.refMask || 0;
            if ((rm & 1) === 0 && a0 !== null && typeof a0 === "object" && a0.__php === 5) a0 = a0.v;
            if ((rm & 2) === 0 && a1 !== null && typeof a1 === "object" && a1.__php === 5) a1 = a1.v;
            if (callerScopeCls) {
                const prev = rt.curScopeCls;
                rt.curScopeCls = callerScopeCls;
                try { const r = fn.builtin(a0, a1); return r === undefined ? null : r; }
                finally { rt.curScopeCls = prev; }
            }
            const r = fn.builtin(a0, a1);
            return r === undefined ? null : r;
        }
        return invokeFnObj(fn, [a0, a1], null, null, null, callerStrict);
    };

    R.callName3 = function (loFqn, loFb, a0, a1, a2, callerScopeCls, callerStrict, shown) {
        let fn = rt.funcs.get(loFqn);
        if (fn === undefined && loFb !== null) fn = rt.funcs.get(loFb);
        if (fn === undefined) noFunction(loFqn, shown);
        if (fn.builtin) {
            const rm = fn.refMask || 0;
            if ((rm & 1) === 0 && a0 !== null && typeof a0 === "object" && a0.__php === 5) a0 = a0.v;
            if ((rm & 2) === 0 && a1 !== null && typeof a1 === "object" && a1.__php === 5) a1 = a1.v;
            if ((rm & 4) === 0 && a2 !== null && typeof a2 === "object" && a2.__php === 5) a2 = a2.v;
            if (callerScopeCls) {
                const prev = rt.curScopeCls;
                rt.curScopeCls = callerScopeCls;
                try { const r = fn.builtin(a0, a1, a2); return r === undefined ? null : r; }
                finally { rt.curScopeCls = prev; }
            }
            const r = fn.builtin(a0, a1, a2);
            return r === undefined ? null : r;
        }
        return invokeFnObj(fn, [a0, a1, a2], null, null, null, callerStrict);
    };

    R.mCall0 = function (obj, loName, callerScopeCls, callerStrict, shown) {
        if (obj !== null && typeof obj === "object" && obj.__php === 2) {
            const cls = obj.cls;
            let m = cls.mObj[loName];
            if (m === undefined) { m = cls.methods.get(loName); if (m !== undefined) cls.mObj[loName] = m; }
            if (callerScopeCls && callerScopeCls !== cls && isSubtype(cls, callerScopeCls)) {
                const pm = callerScopeCls.mObj[loName];
                if (pm !== undefined && pm.vis === 2 && pm.owner === callerScopeCls) m = pm;
            }
            if (m !== undefined && m.fastN === 0 && (m.vis === 0 || canAccess(m.vis, m.owner, callerScopeCls))) {
                const th = m.isStatic ? null : obj;
                const r = m.direct ? m.code(null, th, cls, null) : m.code([], th, cls, null);
                const rt0 = m.retTag;
                if (rt0 === 0) return r === undefined ? null : r;
                if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
                return fastRetVal(r, m, cls);
            }
        }
        return R.methodCall(obj, shown || loName, false, [], null, callerScopeCls, callerStrict);
    };

    R.mCall1 = function (obj, loName, a0, callerScopeCls, callerStrict, shown) {
        if (obj !== null && typeof obj === "object" && obj.__php === 2) {
            const cls = obj.cls;
            let m = cls.mObj[loName];
            if (m === undefined) { m = cls.methods.get(loName); if (m !== undefined) cls.mObj[loName] = m; }
            if (callerScopeCls && callerScopeCls !== cls && isSubtype(cls, callerScopeCls)) {
                const pm = callerScopeCls.mObj[loName];
                if (pm !== undefined && pm.vis === 2 && pm.owner === callerScopeCls) m = pm;
            }
            if (m !== undefined && m.fastN === 1 && (m.vis === 0 || canAccess(m.vis, m.owner, callerScopeCls))) {
                let v0 = a0;
                if (v0 !== null && typeof v0 === "object" && v0.__php === 5) v0 = v0.v;
                const t0 = m.p0Tag;
                if (t0 === 1 && typeof v0 === "bigint") {
                    // fast int arg
                } else if (t0 === 2 && typeof v0 === "string") {
                    // fast string arg
                } else if (t0 === 3 && typeof v0 === "boolean") {
                    // fast bool arg
                } else if (t0 === 0 && (v0 === null || typeof v0 !== "object")) {
                    // fast untyped primitive
                } else {
                    v0 = fastArgVal(v0, m.p0Ty, callerStrict, m.owner, m, 1);
                }
                const th = m.isStatic ? null : obj;
                const r = m.direct ? m.code(v0, th, cls, null) : m.code([v0], th, cls, null);
                const rt0 = m.retTag;
                if (rt0 === 0) return r === undefined ? null : r;
                if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
                return fastRetVal(r, m, cls);
            }
        }
        return R.methodCall(obj, shown || loName, false, [a0], null, callerScopeCls, callerStrict);
    };

    R.mCall2 = function (obj, loName, a0, a1, callerScopeCls, callerStrict, shown) {
        if (obj !== null && typeof obj === "object" && obj.__php === 2) {
            const cls = obj.cls;
            let m = cls.mObj[loName];
            if (m === undefined) { m = cls.methods.get(loName); if (m !== undefined) cls.mObj[loName] = m; }
            if (callerScopeCls && callerScopeCls !== cls && isSubtype(cls, callerScopeCls)) {
                const pm = callerScopeCls.mObj[loName];
                if (pm !== undefined && pm.vis === 2 && pm.owner === callerScopeCls) m = pm;
            }
            if (m !== undefined && m.fastN === 2 && (m.vis === 0 || canAccess(m.vis, m.owner, callerScopeCls))) {
                const v0 = (m.p0Tag === 1 && typeof a0 === "bigint") || (m.p0Tag === 2 && typeof a0 === "string")
                    ? a0 : fastArgVal(a0, m.p0Ty, callerStrict, m.owner, m, 1);
                const v1 = (m.p1Tag === 1 && typeof a1 === "bigint") || (m.p1Tag === 2 && typeof a1 === "string")
                    ? a1 : fastArgVal(a1, m.p1Ty, callerStrict, m.owner, m, 2);
                const th = m.isStatic ? null : obj;
                const r = m.direct ? m.code(v0, th, cls, v1) : m.code([v0, v1], th, cls, null);
                const rt0 = m.retTag;
                if (rt0 === 0) return r === undefined ? null : r;
                if ((rt0 === 1 && typeof r === "bigint") || (rt0 === 2 && typeof r === "string") || (rt0 === 3 && typeof r === "boolean")) return r;
                return fastRetVal(r, m, cls);
            }
        }
        return R.methodCall(obj, shown || loName, false, [a0, a1], null, callerScopeCls, callerStrict);
    };

    // An argument that is an element or a property is passed by reference if the function asks for
    // it. The frontend looks up the called name in `R.refNames` first, and `R.argByRef` looks at
    // the function itself for the names that are there.
    function noteRefParams(name, params) {
        for (let i = 0; i < params.length; i++) if (params[i].byRef) { rt.refNames[name] = true; return; }
    }
    const BY_NAME = 0, BY_METHOD = 1, BY_STATIC = 2, BY_NEW = 3;
    function calledFn(kind, a, b, callerScopeCls, calledCls) {
        if (kind === BY_NAME) return rt.funcs.get(a) || (b !== null ? rt.funcs.get(b) : undefined);
        if (kind === BY_METHOD) return a && a.__php === 2 ? findMethodForCall(a.cls, rt.toStr(b).toLowerCase(), callerScopeCls) : a && a.__php === 3 ? a : null;
        if (kind === BY_STATIC || kind === BY_NEW) {
            const cls = resolveClass(a, callerScopeCls, calledCls, true);
            return cls ? findMethodForCall(cls, kind === BY_NEW ? "__construct" : rt.toStr(b).toLowerCase(), callerScopeCls) : null;
        }
        a = rt.deref(a);
        if (typeof a === "string") {
            const at = a.indexOf("::");
            return at < 0 ? rt.funcs.get(canon(a)) : calledFn(BY_STATIC, a.slice(0, at), a.slice(at + 2), callerScopeCls, calledCls);
        }
        if (a && a.__php === 1 && a.m.size === 2) {
            const pair = Array.from(a.m.values()).map(rt.deref);
            return typeof pair[1] === "string" ? calledFn(typeof pair[0] === "string" ? BY_STATIC : BY_METHOD, pair[0], pair[1], callerScopeCls, calledCls) : null;
        }
        if (a && a.__php === 2) return findMethod(a.cls, "__invoke");
        return a && a.__php === 3 ? a : null;
    }
    // Whether argument `i` (an index, or the name of a named argument) is passed by reference.
    R.argByRef = function (i, kind, a, b, callerScopeCls, calledCls) {
        const fn = calledFn(kind, a, b, callerScopeCls, calledCls);
        if (!fn) return false;
        const ps = fn.params;
        if (typeof i === "string") {
            if (fn.builtin) return true;
            const p = ps ? ps.find(p => p.name === i) : undefined;
            return p !== undefined && p.byRef;
        }
        if (fn.builtin) return ((fn.refMask || 0) & (1 << i)) !== 0;
        if (!ps || ps.length === 0) return false;
        const p = i < ps.length ? ps[i] : ps[ps.length - 1];
        return p.byRef && (i < ps.length || p.variadic);
    };

    R.defFn = function (fqn, code, meta, file, line) {
        const fn = Object.assign({
            __php: 3,
            name: stripLeading(fqn),
            code: code,
            file: file || null,
            line: line || 0,
            params: [],
            byRef: false,
            retType: null,
            strict: false,
            isGen: false,
            statics: null,
        }, meta || {});
        prepFastMeta(fn);
        const name = canon(fqn);
        noteRefParams(name.slice(name.lastIndexOf("\\") + 1), fn.params);
        rt.funcs.set(name, fn);
    };

    R.mkClosure = function (code, meta, uses, phpThis, scopeCls, calledCls, name, file, line) {
        for (let i = 0; i < uses.length; i++) if (rt.isRef(uses[i])) uses[i].n++;
        if (meta.params.length > 0) noteRefParams("__invoke", meta.params);
        return Object.assign({
            __php: 3,
            name: name || "{closure}",
            code: code,
            file: file || null,
            line: line || 0,
            params: [],
            byRef: false,
            retType: null,
            strict: false,
            isGen: false,
            uses: uses,
            boundThis: meta && meta.isStatic ? null : (phpThis || null),
            scopeCls: scopeCls || null,
            calledCls: calledCls || scopeCls || null,
            statics: null,
        }, meta || {});
    };

    // A copy of a closure, which has its static variables for itself.
    function copyClosure(fn, changes) {
        const statics = fn.statics && new Map(Array.from(fn.statics, (e) => [e[0], rt.mkRef(rt.share(e[1].v))]));
        return Object.assign({}, fn, { statics: statics }, changes);
    }
    // Closure::bind() and bindTo(): the closure keeps its scope unless a new one is given.
    rt.bindClosure = function (fn, newThis, newScope) {
        const self = newThis === undefined ? null : rt.deref(newThis);
        if (self !== null && fn.isStatic) return null;
        let scope = fn.scopeCls;
        const given = newScope === undefined ? "static" : rt.deref(newScope);
        if (given === null) scope = null;
        else if (given.__php === 2) scope = given.cls;
        else if (typeof given !== "string" || given.toLowerCase() !== "static") {
            scope = resolveClass(rt.toStr(given), null, null, true);
            if (!scope) return null;
        }
        return copyClosure(fn, { boundThis: self, scopeCls: scope, calledCls: self !== null ? self.cls : scope });
    };

    function wrapResolvedCallable(fn, boundThis, scopeCls, calledCls) {
        if (fn && !fn.builtin) {
            return Object.assign({}, fn, {
                __php: 3,
                boundThis: boundThis || null,
                scopeCls: scopeCls || fn.owner || fn.scopeCls || null,
                calledCls: calledCls || scopeCls || fn.owner || null,
            });
        }
        return {
            __php: 3,
            name: fn ? fn.name : "{closure}",
            params: fn && fn.params ? fn.params : [],
            retType: fn ? fn.retType : null,
            builtin: fn && fn.builtin ? fn.builtin : null,
            refMask: fn ? (fn.refMask || 0) : 0,
            boundThis: boundThis || null,
            scopeCls: scopeCls || null,
            owner: fn ? fn.owner : null,
        };
    }

    R.firstClass = function (target, method, isStatic, calledCls, callerScopeCls) {
        target = rt.deref(target);
        if (method === null) {
            if (target && target.__php === 3) return target;
            if (target && target.__php === 1 && target.m.size === 2) {
                const pair = Array.from(target.m.values()).map(rt.deref);
                if (pair[0] && pair[0].__php === 2) {
                    return R.firstClass(pair[0], rt.toStr(pair[1]), false, pair[0].cls, callerScopeCls);
                }
                return R.firstClass(pair[0], rt.toStr(pair[1]), true, calledCls, callerScopeCls);
            }
            if (target && target.__php === 2) {
                const inv = findMethod(target.cls, "__invoke");
                if (inv) return wrapResolvedCallable(inv, target, target.cls, target.cls);
            }
            const name = rt.toStr(target);
            if (name.includes("::")) {
                const idx = name.indexOf("::");
                return R.firstClass(name.slice(0, idx), name.slice(idx + 2), true, calledCls, callerScopeCls);
            }
            const fn = rt.funcs.get(canon(name));
            if (fn) return wrapResolvedCallable(fn, null, null, null);
            return {
                __php: 3, name: name, params: [],
                builtin: function () { return callAny(name, Array.from(arguments), null, callerScopeCls, false); }
            };
        }
        const mname = rt.toStr(method);
        if (isStatic) {
            const cls = requireClass(target, callerScopeCls, calledCls);
            const m = findMethodForCall(cls, mname.toLowerCase(), callerScopeCls);
            if (m) {
                if (!canAccess(m.vis, m.owner, callerScopeCls)) noMethodAccess(m, mname, callerScopeCls);
                return wrapResolvedCallable(m, null, m.owner, cls);
            }
            return {
                __php: 3, name: cls.name + "::" + mname, params: [],
                builtin: function () { return R.staticCall(cls, mname, Array.from(arguments), null, null, callerScopeCls, cls, false); }
            };
        }
        const obj = target;
        if (obj && obj.__php === 2) {
            const m = findMethodForCall(obj.cls, mname.toLowerCase(), callerScopeCls);
            if (m) {
                if (!canAccess(m.vis, m.owner, callerScopeCls)) noMethodAccess(m, mname, callerScopeCls);
                return wrapResolvedCallable(m, m.isStatic ? null : obj, m.owner, obj.cls);
            }
        }
        return {
            __php: 3, name: mname, params: [],
            builtin: function () { return R.methodCall(obj, mname, false, Array.from(arguments), null, callerScopeCls, false); }
        };
    };

    // ---- PHP Generators backed by ZIPP's native JS generators ----
    function makePhpGenerator(jsGen) {
        const obj = allocInstance(GeneratorClass);
        obj.__gen = {
            gen: jsGen, started: false, running: false, done: false, returned: false, moved: false,
            key: null, val: null, ret: null, autoKey: 0n,
            from: null, // the generator a `yield from` delegates to
        };
        return obj;
    }
    function genEnsureStarted(g) {
        const st = g.__gen;
        if (!st.started) genStep(st, undefined, false);
    }
    function genAdvance(g, sendVal) {
        const st = g.__gen;
        if (st.done) return;
        if (st.started) st.moved = true;
        genStep(st, sendVal, false);
    }
    // Run the body to its next yield: with a sent value, or by throwing `val` at the current one.
    function genStep(st, val, isThrow) {
        if (st.running) rt.throwError("Error", "Cannot resume an already running generator");
        st.started = true;
        st.running = true;
        let r;
        try {
            r = isThrow ? st.gen.throw(val) : st.gen.next(val);
        } catch (e) {
            st.done = true;
            st.key = null;
            st.val = null;
            st.from = null;
            throw e;
        } finally {
            st.running = false;
        }
        if (r.done) {
            st.done = true;
            st.returned = true;
            st.key = null;
            st.val = null;
            st.from = null;
            st.ret = r.value === undefined ? null : r.value;
            return;
        }
        const y = r.value;
        st.val = y.val;
        st.from = y.from;
        if (!y.hasKey) {
            st.key = st.autoKey++;
        } else {
            st.key = y.key;
            // The keys `yield from` passes on do not change the generator's own numbering.
            if (!y.passed && typeof y.key === "bigint" && y.key >= st.autoKey) st.autoKey = y.key + 1n;
        }
    }
    function genThrow(g, e) {
        genEnsureStarted(g);
        const st = g.__gen;
        if (st.done) throw e;
        st.moved = true;
        const inner = st.from;
        if (inner !== null && !inner.__gen.done) {
            // The delegated generator gets it first; it may catch it and go on.
            try {
                genThrow(inner, e);
            } catch (e2) {
                st.from = null;
                genStep(st, e2, true);
                return st.val;
            }
            if (inner.__gen.done) {
                genStep(st, DELEGATE_MOVED, false);
            } else {
                st.key = inner.__gen.key;
                st.val = inner.__gen.val;
            }
            return st.val;
        }
        genStep(st, e, true);
        return st.val;
    }
    // rewind(), or the start of a foreach: PHP allows it only before the generator moved on.
    rt.genRewind = function (g, forEach) {
        const st = g.__gen;
        if (forEach && st.done) rt.throwError("Exception", "Cannot traverse an already closed generator");
        genEnsureStarted(g);
        if (st.moved) rt.throwError("Exception", "Cannot rewind a generator that was already run");
    };
    rt.genEnsureStarted = genEnsureStarted;
    rt.genAdvance = genAdvance;
    R.yieldVal = function (hasKey, key, val) {
        return { hasKey: !!hasKey, key: hasKey ? rt.deref(key) : null, val: rt.share(rt.deref(val)), passed: false, from: null };
    };
    // `yield` in a generator function declared with `&`: `val` is the variable's cell.
    R.yieldRef = function (hasKey, key, val) {
        return { hasKey: !!hasKey, key: hasKey ? rt.deref(key) : null, val: val, passed: false, from: null };
    };

    // `yield from`: the frontend yields what `yieldFromNext` gives, passing back what was sent,
    // until it gives undefined; the expression's value is then in `ret`.
    const DELEGATE_MOVED = { moved: true };
    R.yieldFromStart = function (src) {
        src = rt.deref(src);
        if (src !== null && typeof src === "object") {
            if (src.__php === 2 && src.__gen) return { gen: src, it: null, first: true, ret: null };
            if (src.__php === 1 || (src.__php === 2 && isSubtype(src.cls, classes.get("traversable")))) {
                const it = R.iterStart(src, false, null);
                if (it.kind === 2) return { gen: it.gen, it: null, first: true, ret: null };
                return { gen: null, it: it, first: true, ret: null };
            }
        }
        rt.throwError("Error", "Can use \"yield from\" only with arrays and Traversables");
    };
    R.yieldFromNext = function (d, sent) {
        if (d.gen === null) {
            if (!R.iterNext(d.it)) return undefined;
            return { hasKey: true, key: d.it.key, val: rt.share(rt.deref(d.it.val)), passed: true, from: null };
        }
        const st = d.gen.__gen;
        if (d.first) {
            d.first = false;
            if (st.done && !st.returned) rt.throwError("Error", "Generator passed to yield from was aborted without proper return, and is unable to continue");
            genEnsureStarted(d.gen);
        } else if (sent !== DELEGATE_MOVED) {
            genAdvance(d.gen, sent === undefined ? null : sent);
        }
        if (st.done) { d.ret = st.ret; return undefined; }
        return { hasKey: true, key: st.key, val: st.val, passed: true, from: d.gen };
    };

    const genMethod = function (name, fn) {
        GeneratorClass.methods.set(name.toLowerCase(), { name: name, vis: 0, owner: GeneratorClass, builtin: fn });
    };
    genMethod("valid", function () { genEnsureStarted(this); return !this.__gen.done; });
    genMethod("current", function () { genEnsureStarted(this); return rt.deref(this.__gen.val); });
    genMethod("key", function () { genEnsureStarted(this); return this.__gen.key; });
    genMethod("next", function () { genEnsureStarted(this); genAdvance(this, null); });
    genMethod("rewind", function () { rt.genRewind(this, false); });
    genMethod("send", function (v) { genEnsureStarted(this); genAdvance(this, rt.deref(v)); return rt.deref(this.__gen.val); });
    genMethod("throw", function (e) { return rt.deref(genThrow(this, rt.deref(e))); });
    genMethod("getReturn", function () {
        if (!this.__gen.returned) rt.throwError("Exception", "Cannot get return value of a generator that hasn't returned");
        return this.__gen.ret;
    });
    GeneratorClass.allIfaces.add("iterator");
    GeneratorClass.allIfaces.add("traversable");

    // ---- Exceptions & match ----
    R.throwVal = function (v) {
        v = rt.deref(v);
        if (!v || v.__php !== 2 || !isSubtype(v.cls, classes.get("throwable"))) {
            rt.throwError("Error", v && v.__php === 2 ? "Cannot throw objects that do not implement Throwable" : "Can only throw objects");
        }
        throw v;
    };
    // What a catch clause sees: the Throwable for an error of the engine or a native, else `err`.
    R.caught = function (err) {
        return err !== null && typeof err === "object" && err.__php === undefined ? rt.toThrowable(err) || err : err;
    };
    // Whether `err` is exit(), which runs no finally block.
    R.isExit = function (err) {
        return err !== null && typeof err === "object" && err.isPhpExit === true;
    };
    R.catchMatch = function (err, typeNames, callerScopeCls) {
        if (!err || err.__php !== 2) return false;
        for (let i = 0; i < typeNames.length; i++) {
            const target = resolveClass(typeNames[i], callerScopeCls, callerScopeCls, false);
            if (target && isSubtype(err.cls, target)) return true;
        }
        return false;
    };
    R.matchErr = function (val) {
        val = rt.deref(val);
        const shown = val === null || typeof val === "boolean" ? String(val).toUpperCase().replace(/^(TRUE|FALSE)$/, s => s.toLowerCase())
            : typeof val === "bigint" ? String(val)
            : typeof val === "number" ? rt.formatFloatRepr(val)
            : typeof val === "string" ? "'" + (val.length > 15 ? val.slice(0, 15) + "..." : val).replace(/[\\']/g, "\\$&") + "'"
            : "of type " + rt.getDebugType(val);
        rt.throwError("UnhandledMatchError", "Unhandled match case " + shown);
    };

    // ---- Basic Reflection (lazily materialized on first use via spl_reflection.js) ----
    rt._initBasicReflection = function () {
        if (classes.has("reflectionclass")) return;
        const RefAttrClass = makeClassMeta({
            name: "ReflectionAttribute", kind: "class",
            methods: [
                { name: "getName", vis: 0, builtin: function () { return this.__meta.name; } },
                { name: "getArguments", vis: 0, builtin: function () { return rt.cloneArr(this.__meta.args); } },
                { name: "newInstance", vis: 0, builtin: function () {
                    const args = [], named = {};
                    let hasNamed = false;
                    for (const [k, v] of this.__meta.args.m) {
                        if (typeof k === "string") { named[k] = v; hasNamed = true; } else args.push(v);
                    }
                    return R.newObj(this.__meta.name, args, hasNamed ? named : null, null, null, false);
                }},
            ]
        });
        function wrapAttrs(list, filterName) {
            const out = rt.makeArr();
            for (const a of (list || [])) {
                if (filterName && canon(a.name) !== canon(rt.toStr(filterName))) continue;
                const o = allocInstance(RefAttrClass);
                o.__meta = a;
                rt.arrPushInPlace(out, o);
            }
            return out;
        }
        const RefMethodClass = makeClassMeta({
            name: "ReflectionMethod", kind: "class",
            methods: [
                { name: "getName", vis: 0, builtin: function () { return this.__meta.name; } },
                { name: "isPublic", vis: 0, builtin: function () { return this.__meta.vis === 0; } },
                { name: "isProtected", vis: 0, builtin: function () { return this.__meta.vis === 1; } },
                { name: "isPrivate", vis: 0, builtin: function () { return this.__meta.vis === 2; } },
                { name: "isStatic", vis: 0, builtin: function () { return !!this.__meta.isStatic; } },
                { name: "getAttributes", vis: 0, builtin: function (n) { return wrapAttrs(this.__meta.attrs, n); } },
                { name: "invoke", vis: 0, builtin: function (obj) {
                    const rest = Array.from(arguments).slice(1);
                    return invokeMethod(rt.deref(obj), this.__meta, rest, null, this.__meta.owner, this.__meta.owner, false);
                }},
            ]
        });
        makeClassMeta({
            name: "ReflectionClass", kind: "class",
            methods: [
                { name: "__construct", vis: 0, builtin: function (target) { this.__meta = requireClass(target, null, null); } },
                { name: "getName", vis: 0, builtin: function () { return this.__meta.name; } },
                { name: "getShortName", vis: 0, builtin: function () { const p = this.__meta.name.split("\\"); return p[p.length - 1]; } },
                { name: "getNamespaceName", vis: 0, builtin: function () { const i = this.__meta.name.lastIndexOf("\\"); return i >= 0 ? this.__meta.name.slice(0, i) : ""; } },
                { name: "hasMethod", vis: 0, builtin: function (n) { return this.__meta.methods.has(rt.toStr(n).toLowerCase()); } },
                { name: "getMethod", vis: 0, builtin: function (n) {
                    const m = this.__meta.methods.get(rt.toStr(n).toLowerCase());
                    if (!m) rt.throwError("ReflectionException", "Method does not exist");
                    const o = allocInstance(RefMethodClass); o.__meta = m; return o;
                }},
                { name: "getMethods", vis: 0, builtin: function () {
                    const out = rt.makeArr();
                    for (const m of this.__meta.methods.values()) { const o = allocInstance(RefMethodClass); o.__meta = m; rt.arrPushInPlace(out, o); }
                    return out;
                }},
                { name: "getAttributes", vis: 0, builtin: function (n) { return wrapAttrs(this.__meta.attrs, n); } },
                { name: "newInstanceArgs", vis: 0, builtin: function (arr) {
                    const list = arr ? Array.from(rt.toArray(arr).m.values()).map(rt.deref) : [];
                    return R.newObj(this.__meta, list, null, null, null, false);
                }},
                { name: "implementsInterface", vis: 0, builtin: function (n) {
                    const t = resolveClass(n, null, null, true);
                    return !!(t && isSubtype(this.__meta, t));
                }},
            ]
        });
    };

    // ---- Reflection / SPL / OOP built-in functions ----
    const reg = rt.regFn;
    function autoloaderAt(cb) { return autoloaders.findIndex(function (x) { return rt.strictEq(x, cb); }); }
    reg("spl_autoload_register", function (cb, doThrow, prepend) {
        rt.needCallable(cb, "spl_autoload_register", 1, true);
        cb = rt.deref(cb);
        if (autoloaderAt(cb) >= 0) return true;
        if (prepend !== undefined && rt.truthy(prepend)) autoloaders.unshift(cb);
        else autoloaders.push(cb);
        return true;
    });
    reg("spl_autoload_unregister", function (cb) {
        const i = autoloaderAt(rt.deref(cb));
        if (i >= 0) { autoloaders.splice(i, 1); return true; }
        return false;
    });
    reg("spl_object_id", function (o) {
        o = rt.deref(o);
        if (!o || (o.__php !== 2 && o.__php !== 3)) rt.throwError("TypeError", "spl_object_id(): Argument #1 ($object) must be of type object");
        return BigInt(o.id || 0);
    });
    reg("class_exists", function (n, al) {
        const c = resolveClass(n, null, null, al === undefined ? true : rt.truthy(al));
        return !!(c && (c.kind === "class" || c.kind === "enum"));
    });
    reg("interface_exists", function (n, al) {
        const c = resolveClass(n, null, null, al === undefined ? true : rt.truthy(al));
        return !!(c && c.kind === "interface");
    });
    reg("trait_exists", function (n, al) {
        const c = resolveClass(n, null, null, al === undefined ? true : rt.truthy(al));
        return !!(c && c.kind === "trait");
    });
    reg("enum_exists", function (n, al) {
        const c = resolveClass(n, null, null, al === undefined ? true : rt.truthy(al));
        return !!(c && c.kind === "enum");
    });
    reg("function_exists", function (n) { return rt.funcs.has(canon(rt.toStr(n))); });
    reg("method_exists", function (objOrCls, m) {
        const c = resolveClass(objOrCls, null, null, true);
        return !!(c && c.methods.has(rt.toStr(m).toLowerCase()));
    });
    reg("property_exists", function (objOrCls, p) {
        const v = rt.deref(objOrCls);
        const pn = rt.toStr(p);
        if (v && v.__php === 2) {
            if (v.props[pn] !== undefined || v.cls.props.has(pn) || v.cls.props.has("\0" + v.cls.name + "\0" + pn)) return true;
            return v.cls.staticProps.has(pn);
        }
        const c = resolveClass(v, null, null, true);
        return !!(c && (c.props.has(pn) || c.props.has("\0" + c.name + "\0" + pn) || c.staticProps.has(pn)));
    });
    reg("get_class", function (o) {
        o = rt.deref(o);
        if (o && o.__php === 2) return o.cls.name;
        if (o && o.__php === 3) return "Closure";
        rt.throwError("TypeError", "get_class(): Argument #1 ($object) must be of type object");
    });
    reg("get_parent_class", function (o) {
        const c = resolveClass(o, null, null, true);
        return (c && c.parent) ? c.parent.name : false;
    });
    reg("is_a", function (objOrStr, clsName, allowStr) {
        const v = rt.deref(objOrStr);
        let c = null;
        if (v && v.__php === 2) c = v.cls;
        else if (v && v.__php === 3) c = ClosureClass;
        else if (allowStr && rt.truthy(allowStr) && typeof v === "string") c = resolveClass(v, null, null, true);
        const target = resolveClass(clsName, null, null, false);
        return !!(c && target && isSubtype(c, target));
    });
    reg("is_subclass_of", function (objOrStr, clsName, allowStr) {
        const v = rt.deref(objOrStr);
        let c = null;
        if (v && v.__php === 2) c = v.cls;
        else if (typeof v === "string" && (allowStr === undefined || rt.truthy(allowStr))) c = resolveClass(v, null, null, true);
        const target = resolveClass(clsName, null, null, false);
        return !!(c && target && c !== target && isSubtype(c, target));
    });
    reg("get_object_vars", function (o) {
        o = rt.deref(o);
        if (!o || o.__php !== 2) rt.throwError("TypeError", "get_object_vars(): Argument #1 ($object) must be of type object");
        const out = rt.makeArr();
        const keys = rt.visibleProps(o, rt.curScopeCls);
        for (let i = 0; i < keys.length; i++) rt.arrSetInPlace(out, rt.propName(keys[i]), rt.readProp(o, keys[i]));
        return out;
    });
    reg("call_user_func", function (cb) {
        rt.needCallable(cb, "call_user_func", 1);
        return callAny(cb, Array.from(arguments).slice(1), null, null, false);
    });
    reg("call_user_func_array", function (cb, argsArr) {
        rt.needCallable(cb, "call_user_func_array", 1);
        const a = rt.toArray(argsArr);
        const pos = [], named = {};
        let hasNamed = false;
        for (const [k, v] of a.m) {
            if (typeof k === "string") { named[k] = v; hasNamed = true; }
            else pos.push(v);
        }
        return callAny(cb, pos, hasNamed ? named : null, null, false);
    });
})(__zipp_php);
