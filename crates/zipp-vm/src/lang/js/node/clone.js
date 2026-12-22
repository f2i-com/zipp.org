// `structuredClone` (see mod.rs): the HTML structured clone, with cycles and
// the transfer of ArrayBuffers, as Node's.
(function (host) {
  "use strict";
  const G = globalThis;
  const {
    Array: ArrayCtor, ArrayBuffer: BufferCtor, ArrayBufferPrototypeTransfer: bufferTransfer, ArrayIsArray,
    BigInt64Array, BigUint64Array, DataView: DataViewCtor, Date: DateCtor, DatePrototypeGetTime: dateGetTime,
    Error, EvalError, Float16Array, Float32Array, Float64Array, FunctionPrototypeCall,
    FunctionPrototypeToString: functionToString, Int16Array, Int32Array, Int8Array, Map: MapCtor,
    MapPrototypeForEach: mapForEach, MapPrototypeGet: mapGet, MapPrototypeHas: mapHas, MapPrototypeSet: mapSet,
    Object: ObjectCtor, ObjectDefineProperty: defineProperty,
    ObjectGetOwnPropertyDescriptor: getOwnPropertyDescriptor, ObjectGetPrototypeOf: getPrototypeOf, ObjectKeys,
    ObjectPrototypeHasOwnProperty, ObjectPrototypeToString: objToString, RangeError, ReferenceError,
    RegExp: RegExpCtor, Set: SetCtor, SetPrototypeAdd: setAdd, SetPrototypeForEach: setForEach, String, Symbol,
    SyntaxError, TypeError, URIError, Uint16Array, Uint32Array, Uint8Array, Uint8ArrayPrototypeSet: bytesSet,
    Uint8ClampedArray, uncurryThis,
  } = host.primordials;
  const call = uncurryThis(FunctionPrototypeCall);
  const hasOwn = uncurryThis(ObjectPrototypeHasOwnProperty);
  const ObjectPrototype = ObjectCtor.prototype, ErrorPrototype = Error.prototype;
  const SymbolIterator = Symbol.iterator, SymbolToStringTag = Symbol.toStringTag;
  // (The accessors are as this part's first use finds them.)
  const getter = (proto, name) => getOwnPropertyDescriptor(proto, name).get;
  const bytesProto = getPrototypeOf(Uint8Array.prototype);
  const viewBuffer = getter(bytesProto, "buffer"), viewOffset = getter(bytesProto, "byteOffset");
  const viewLength = getter(bytesProto, "length");
  const dvBuffer = getter(DataViewCtor.prototype, "buffer"), dvOffset = getter(DataViewCtor.prototype, "byteOffset");
  const dvLength = getter(DataViewCtor.prototype, "byteLength");
  const bufferLength = getter(BufferCtor.prototype, "byteLength");
  const bufferMax = getter(BufferCtor.prototype, "maxByteLength");
  const bufferResizable = getter(BufferCtor.prototype, "resizable");
  const bufferDetached = getter(BufferCtor.prototype, "detached");
  const regexpSource = getter(RegExpCtor.prototype, "source");
  const regexpFlags = [
    ["d", "hasIndices"], ["g", "global"], ["i", "ignoreCase"], ["m", "multiline"],
    ["s", "dotAll"], ["u", "unicode"], ["v", "unicodeSets"], ["y", "sticky"],
  ];
  for (let i = 0; i < regexpFlags.length; i++) regexpFlags[i][1] = getter(RegExpCtor.prototype, regexpFlags[i][1]);
  const errorCtors = { __proto__: null, Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
  const views = {
    __proto__: null, Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array,
    Uint32Array, Float16Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array,
  };
  const { cloneFast, cloneOp } = host;
  const CLONE_FALLBACK = {};
  const isObject = (v) => (typeof v === "object" && v !== null) || typeof v === "function";
  // DOMException, the web_events part's (the global's own).
  const webEvents = () => host.part("web_events");
  const isException = (v) => {
    const proto = getPrototypeOf(v);
    return proto !== ObjectPrototype && proto !== null && proto !== ErrorPrototype
      && v[SymbolToStringTag] === "DOMException" && webEvents().isDOMException(v);
  };
  const cloneError = (message) => new (webEvents().DOMException)(message, "DataCloneError");
  const notCloneable = (what) => cloneError(what + " could not be cloned.");
  const badArgument = (what) => new TypeError("Failed to execute 'structuredClone': " + what);

  // The buffers of `options.transfer`, each mapped to its clone once it has
  // one; undefined for none.
  function transferList(options) {
    if (options === undefined || options === null) return undefined;
    if (!isObject(options)) throw badArgument("Options cannot be converted to a dictionary");
    const transfer = options.transfer;
    if (transfer === undefined) return undefined;
    const iterate = isObject(transfer) ? transfer[SymbolIterator] : undefined;
    if (typeof iterate !== "function") throw badArgument("transfer in Options cannot be converted to sequence.");
    const iterator = call(iterate, transfer);
    if (!isObject(iterator)) throw badArgument("transfer in Options cannot be converted to sequence.");
    const next = iterator.next;
    const items = [];
    for (let n = 0; ; n++) {
      const step = call(next, iterator);
      if (!isObject(step)) throw badArgument("transfer in Options cannot be converted to sequence.");
      if (step.done) break;
      const item = step.value;
      if (!isObject(item)) throw badArgument("transfer in Options[" + n + "] is not an object.");
      put(items, n, item);
    }
    if (items.length === 0) return undefined;
    const moved = new MapCtor();
    for (let i = 0; i < items.length; i++) {
      const buffer = items[i];
      if (cloneOp("kind", buffer) !== "ArrayBuffer") throw cloneError("Found invalid value in transferList.");
      if (call(mapHas, moved, buffer)) throw cloneError("Transfer list contains duplicate ArrayBuffer");
      if (!cloneOp("transferable", buffer)) throw cloneError("Cannot transfer object of unsupported type.");
      call(mapSet, moved, buffer, undefined);
    }
    return moved;
  }

  // CreateDataProperty, by assignment when nothing inherited can intervene.
  function put(object, key, value) {
    if (key in object) {
      defineProperty(object, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    } else {
      object[key] = value;
    }
  }
  function hidden(object, key, value) {
    defineProperty(object, key, { __proto__: null, value, writable: true, enumerable: false, configurable: true });
  }

  function emptyBufferLike(buffer) {
    return call(bufferResizable, buffer)
      ? new BufferCtor(call(bufferLength, buffer), { maxByteLength: call(bufferMax, buffer) })
      : new BufferCtor(call(bufferLength, buffer));
  }
  function copyBytes(to, from) {
    const length = call(bufferLength, from);
    if (length !== 0 && length <= call(bufferLength, to)) {
      call(bytesSet, new views.Uint8Array(to), new views.Uint8Array(from));
    }
  }

  // What V8 calls an object it cannot clone.
  function describe(v, kind) {
    if (kind === "Proxy") {
      try {
        if (ArrayIsArray(v)) return "[object Array]";
      } catch { /* revoked */ }
      return "#<Object>";
    }
    if (kind === "Arguments") return "#<Object>";
    const tag = call(objToString, v).slice(8, -1);
    const name = tag.slice(tag.lastIndexOf(".") + 1);
    return name !== tag || typeof G[name] === "function" ? "#<" + name + ">" : "[object " + tag + "]";
  }

  function structuredClone(value, options) {
    if (arguments.length === 0) {
      throw new TypeError('The "value" argument must be specified');
    }
    const moved = transferList(options);
    if (moved === undefined) {
      const fast = cloneFast(value, CLONE_FALLBACK);
      if (fast !== CLONE_FALLBACK) return fast;
    }
    const memory = new MapCtor();

    // The enumerable own string-keyed properties, less any that a getter of an
    // earlier one deleted.
    function properties(v, out) {
      const keys = ObjectKeys(v);
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        if (i !== 0 && !hasOwn(v, key)) continue;
        put(out, key, clone(v[key]));
      }
      return out;
    }

    function clone(v) {
      const t = typeof v;
      if (t === "symbol") throw notCloneable(String(v));
      if (t === "function") throw notCloneable(call(functionToString, v));
      if (t !== "object" || v === null) return v;
      const seen = call(mapGet, memory, v);
      if (seen !== undefined) return seen;
      const kind = cloneOp("kind", v);
      let out;
      if ((kind === "Object" || kind === "Error") && isException(v)) {
        out = new (webEvents().DOMException)(v.message, v.name);
        hidden(out, "stack", v.stack);
        call(mapSet, memory, v, out);
        return out;
      }
      switch (kind) {
        case "Object":
          out = {};
          call(mapSet, memory, v, out);
          return properties(v, out);
        case "Array":
          out = new ArrayCtor(v.length);
          call(mapSet, memory, v, out);
          return properties(v, out);
        case "Boxed": {
          const inner = cloneOp("unbox", v);
          if (typeof inner === "symbol") throw notCloneable("[object Symbol]");
          out = ObjectCtor(inner);
          break;
        }
        case "Date": out = new DateCtor(call(dateGetTime, v)); break;
        case "RegExp": {
          let flags = "";
          for (let i = 0; i < regexpFlags.length; i++) if (call(regexpFlags[i][1], v)) flags += regexpFlags[i][0];
          out = new RegExpCtor(call(regexpSource, v), flags);
          break;
        }
        case "Map": {
          const entries = [];
          let n = 0;
          call(mapForEach, v, (value, key) => { put(entries, n++, key); put(entries, n++, value); });
          out = new MapCtor();
          call(mapSet, memory, v, out);
          for (let i = 0; i < n; i += 2) {
            const key = clone(entries[i]);
            call(mapSet, out, key, clone(entries[i + 1]));
          }
          return out;
        }
        case "Set": {
          const items = [];
          let n = 0;
          call(setForEach, v, (item) => put(items, n++, item));
          out = new SetCtor();
          call(mapSet, memory, v, out);
          for (let i = 0; i < n; i++) call(setAdd, out, clone(items[i]));
          return out;
        }
        case "ArrayBuffer":
          if (moved !== undefined && call(mapHas, moved, v)) {
            // Its bytes follow when everything has been read.
            out = emptyBufferLike(v);
            call(mapSet, moved, v, out);
          } else {
            if (call(bufferDetached, v)) throw notCloneable("An ArrayBuffer is detached and");
            out = emptyBufferLike(v);
            copyBytes(out, v);
          }
          break;
        case "SharedArrayBuffer": out = cloneOp("share", v); break;
        case "DataView": {
          const buffer = clone(call(dvBuffer, v));
          const extent = cloneOp("extent", v);
          if (extent === "out") throw notCloneable("[object Object]");
          out = extent === "tracking"
            ? new DataViewCtor(buffer, call(dvOffset, v))
            : new DataViewCtor(buffer, call(dvOffset, v), call(dvLength, v));
          break;
        }
        case "Error": {
          const name = v.name;
          const message = getOwnPropertyDescriptor(v, "message");
          const cause = getOwnPropertyDescriptor(v, "cause");
          out = new (errorCtors[isObject(name) ? String(name) : name] || Error)();
          call(mapSet, memory, v, out);
          if (message !== undefined && hasOwn(message, "value")) hidden(out, "message", String(message.value));
          if (cause !== undefined && hasOwn(cause, "value")) hidden(out, "cause", clone(cause.value));
          const stack = v.stack;
          hidden(out, "stack", typeof stack === "string" ? stack : undefined);
          return out;
        }
        default: {
          const View = views[kind];
          if (View === undefined) throw notCloneable(describe(v, kind));
          const buffer = clone(call(viewBuffer, v));
          const extent = cloneOp("extent", v);
          if (extent === "out") throw notCloneable("[object Object]");
          out = extent === "tracking"
            ? new View(buffer, call(viewOffset, v))
            : new View(buffer, call(viewOffset, v), call(viewLength, v));
        }
      }
      call(mapSet, memory, v, out);
      return out;
    }

    const result = clone(value);
    if (moved !== undefined) {
      call(mapForEach, moved, (out, buffer) => {
        if (call(bufferDetached, buffer)) return;
        if (out !== undefined) copyBytes(out, buffer);
        call(bufferTransfer, buffer, 0);
      });
    }
    return result;
  }
  return { structuredClone };
})
