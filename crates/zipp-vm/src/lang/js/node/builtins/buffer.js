// node:buffer — Buffer, a Uint8Array with Node's encodings and methods.
(function (host) {
  "use strict";
  const {
    ArrayBuffer, ArrayBufferIsView, ArrayFrom, ArrayIsArray, DataView, MathAbs, MathFloor, MathMin,
    MathTrunc, Number, NumberIsInteger, ObjectDefineProperty, ObjectIs, ObjectKeys,
    ObjectSetPrototypeOf, RangeError, ReflectOwnKeys, SharedArrayBuffer, String, Symbol, SymbolFor,
    TextDecoder, TypeError, Uint8Array, Uint8ArrayPrototypeFill, Uint8ArrayPrototypeIndexOf,
    Uint8ArrayPrototypeLastIndexOf, Uint8ArrayPrototypeSet,
  } = host.primordials;
  const kMaxLength = Number.MAX_SAFE_INTEGER;

  // ---- errors: Node's codes and messages ----------------------------------
  function nodeError(Base, code, message) {
    const err = new Base(message);
    ObjectDefineProperty(err, "toString", {
      value() { return this.name + " [" + code + "]: " + this.message; },
      writable: true,
      configurable: true,
    });
    err.code = code;
    return err;
  }
  function received(v) {
    if (v == null) return " Received " + v;
    if (typeof v === "function") return " Received function " + v.name;
    if (typeof v === "object") {
      return v.constructor && v.constructor.name ? " Received an instance of " + v.constructor.name : " Received [Object: null prototype] {}";
    }
    const shown = typeof v === "bigint" ? v + "n" : typeof v === "string" ? "'" + (v.length > 28 ? v.slice(0, 25) + "..." : v) + "'" : ObjectIs(v, -0) ? "-0" : String(v);
    return " Received type " + typeof v + " (" + shown + ")";
  }
  const errInvalidArgType = (name, expected, actual) =>
    nodeError(TypeError, "ERR_INVALID_ARG_TYPE", 'The "' + name + '" argument must be ' + expected + "." + received(actual));
  function separated(digits) {
    const sign = digits[0] === "-" ? "-" : "";
    let out = "";
    for (digits = digits.slice(sign.length); digits.length > 3; digits = digits.slice(0, -3)) out = "_" + digits.slice(-3) + out;
    return sign + digits + out;
  }
  function errOutOfRange(name, range, v) {
    const shown = typeof v === "bigint" ? (v > 2n ** 32n || v < -(2n ** 32n) ? separated(String(v)) : v) + "n"
      : NumberIsInteger(v) && MathAbs(v) > 2 ** 32 ? separated(String(v)) : ObjectIs(v, -0) ? "-0" : String(v);
    return nodeError(RangeError, "ERR_OUT_OF_RANGE", 'The value of "' + name + '" is out of range. It must be ' + range + ". Received " + shown);
  }
  const errOutOfBounds = (name) =>
    nodeError(RangeError, "ERR_BUFFER_OUT_OF_BOUNDS", name ? '"' + name + '" is outside of buffer bounds' : "Attempt to access memory outside buffer bounds");
  const errUnknownEncoding = (enc) => nodeError(TypeError, "ERR_UNKNOWN_ENCODING", "Unknown encoding: " + enc);
  const kBytes = "an instance of Buffer or Uint8Array";
  function validateNumber(v, name, min, max) {
    if (typeof v !== "number") throw errInvalidArgType(name, "of type number", v);
    if (v < min || v > max || v !== v) throw errOutOfRange(name, max === undefined ? ">= " + min : ">= " + min + " && <= " + max, v);
  }
  function validateOffset(v, name, min = 0, max = Number.MAX_SAFE_INTEGER) {
    if (typeof v !== "number") throw errInvalidArgType(name, "of type number", v);
    if (!NumberIsInteger(v)) throw errOutOfRange(name, "an integer", v);
    if (v < min || v > max) throw errOutOfRange(name, ">= " + min + " && <= " + max, v);
  }

  // ---- encodings ----------------------------------------------------------
  /// The encoding `enc` names, undefined when it names none.
  function encodingNamed(enc) {
    switch (enc) {
      case "utf8": case "utf-8": return "utf8";
      case "hex": case "base64": case "base64url": case "latin1": case "ascii": case "utf16le": return enc;
      case "binary": return "latin1";
      case "ucs2": case "ucs-2": case "utf-16le": return "utf16le";
    }
    const lower = String(enc).toLowerCase();
    return lower === enc ? undefined : encodingNamed(lower);
  }
  /// The encoding of an argument that may be left out but not be wrong.
  function encodingOf(enc) {
    if (enc === undefined) return "utf8";
    const name = encodingNamed(enc);
    if (name === undefined) throw errUnknownEncoding(enc);
    return name;
  }
  const isBytes = (v) => ArrayBufferIsView(v) && v instanceof Uint8Array;
  const isArrayBuffer = (v) => v instanceof ArrayBuffer || (SharedArrayBuffer !== undefined && v instanceof SharedArrayBuffer);
  /// `b`'s bytes from `start` up to `end`, which are within it.
  const part = (b, start, end) => new Uint8Array(b.buffer, b.byteOffset + start, end - start);

  class FastBuffer extends Uint8Array {}
  function Buffer(arg, encodingOrOffset, length) {
    if (typeof arg !== "number") return Buffer.from(arg, encodingOrOffset, length);
    if (typeof encodingOrOffset === "string") throw errInvalidArgType("string", "of type string", arg);
    return Buffer.alloc(arg);
  }
  ObjectSetPrototypeOf(Buffer, Uint8Array);
  Buffer.prototype = FastBuffer.prototype;
  const toBuffer = (u8) => new FastBuffer(u8.buffer, u8.byteOffset, u8.length);

  function sized(size) {
    validateNumber(size, "size", 0, kMaxLength);
    return new FastBuffer(size);
  }
  function fromArrayLike(value) {
    const n = value.length;
    if (!(n > 0)) return new FastBuffer(0);
    const b = new FastBuffer(n);
    Uint8ArrayPrototypeSet.call(b, value);
    return b;
  }
  function fromArrayBuffer(value, offset, length) {
    offset = +offset || 0;
    const most = value.byteLength - offset;
    if (most < 0) throw errOutOfBounds("offset");
    if (length === undefined) return new FastBuffer(value, offset, most);
    length = +length;
    if (!(length > 0)) length = 0;
    if (length > most) throw errOutOfBounds("length");
    return new FastBuffer(value, offset, length);
  }
  function fromString(string, enc) {
    return toBuffer(host.bytes(string, typeof enc === "string" && enc !== "" ? encodingOf(enc) : "utf8"));
  }
  const statics = {
    from(value, encodingOrOffset, length) {
      if (typeof value === "string") return fromString(value, encodingOrOffset);
      if (typeof value === "object" && value !== null) {
        if (isArrayBuffer(value)) return fromArrayBuffer(value, encodingOrOffset, length);
        const plain = value.valueOf && value.valueOf();
        if (plain != null && plain !== value && (typeof plain === "string" || typeof plain === "object")) {
          return Buffer.from(plain, encodingOrOffset, length);
        }
        if (value.length !== undefined || isArrayBuffer(value.buffer)) {
          return typeof value.length === "number" ? fromArrayLike(value) : new FastBuffer(0);
        }
        if (value.type === "Buffer" && ArrayIsArray(value.data)) return fromArrayLike(value.data);
        const convert = value[Symbol.toPrimitive];
        if (typeof convert === "function") {
          const primitive = convert.call(value, "string");
          if (typeof primitive === "string") return fromString(primitive, encodingOrOffset);
        }
      }
      throw nodeError(TypeError, "ERR_INVALID_ARG_TYPE", "The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object." + received(value));
    },
    of(...items) {
      return fromArrayLike(items);
    },
    alloc(size, fill, encoding) {
      const b = sized(size);
      if (fill === undefined || fill === 0 || size <= 0) return b;
      return fillWith(b, fill, 0, b.length, encoding);
    },
    allocUnsafe: (size) => sized(size),
    allocUnsafeSlow: (size) => sized(size),
    isBuffer: (b) => b instanceof Buffer,
    isEncoding: (enc) => typeof enc === "string" && enc.length !== 0 && encodingNamed(enc) !== undefined,
    byteLength(value, encoding) {
      if (typeof value !== "string") {
        if (ArrayBufferIsView(value) || isArrayBuffer(value)) return value.byteLength;
        throw errInvalidArgType("string", "of type string or an instance of Buffer or ArrayBuffer", value);
      }
      const n = value.length;
      switch (encoding ? encodingNamed(encoding) : "utf8") {
        case "latin1": case "ascii": return n;
        case "utf16le": return n * 2;
        case "hex": return n >>> 1;
        // From the length and the padding alone, as Node counts it.
        case "base64": case "base64url": {
          const pad = n > 0 && value[n - 1] === "=" ? (n > 1 && value[n - 2] === "=" ? 2 : 1) : 0;
          return ((n - pad) * 3) >>> 2;
        }
        default: return host.bytes(value, "utf8").length;
      }
    },
    concat(list, totalLength) {
      if (!ArrayIsArray(list)) throw errInvalidArgType("list", "an instance of Array", list);
      if (list.length === 0) return new FastBuffer(0);
      let n = 0;
      for (let i = 0; i < list.length; i++) {
        if (!isBytes(list[i])) throw errInvalidArgType("list[" + i + "]", kBytes, list[i]);
        n += list[i].length;
      }
      if (totalLength === undefined) totalLength = n;
      else validateOffset(totalLength, "length");
      const out = new FastBuffer(totalLength);
      let at = 0;
      for (let i = 0; i < list.length && at < totalLength; i++) {
        const b = list[i];
        Uint8ArrayPrototypeSet.call(out, b.length > totalLength - at ? part(b, 0, totalLength - at) : b, at);
        at += b.length;
      }
      return out;
    },
    compare(a, b) {
      if (!isBytes(a)) throw errInvalidArgType("buf1", kBytes, a);
      if (!isBytes(b)) throw errInvalidArgType("buf2", kBytes, b);
      return compareBytes(a, b);
    },
    copyBytesFrom(view, offset, length) {
      if (!ArrayBufferIsView(view) || view instanceof DataView) throw errInvalidArgType("view", "an instance of TypedArray", view);
      if (offset === undefined) offset = 0;
      else validateOffset(offset, "offset");
      if (length !== undefined) validateOffset(length, "length");
      const end = length === undefined ? view.length : MathMin(view.length, offset + length);
      if (end <= offset) return new FastBuffer(0);
      const size = view.BYTES_PER_ELEMENT;
      return fromArrayLike(part(view, offset * size, end * size));
    },
  };

  function compareBytes(a, b) {
    const n = MathMin(a.length, b.length);
    for (let i = 0; i < n; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  }
  /// `b` filled with `value` again and again.
  function fillWith(b, value, offset, end, encoding) {
    if (typeof value === "string") {
      if (offset === undefined || typeof offset === "string") [offset, end, encoding] = [undefined, undefined, offset];
      else if (typeof end === "string") [end, encoding] = [undefined, end];
      if (encoding !== undefined && typeof encoding !== "string") throw errInvalidArgType("encoding", "of type string", encoding);
      encoding = encodingOf(encoding);
    }
    if (offset === undefined) {
      offset = 0;
      end = b.length;
    } else {
      validateNumber(offset, "offset", 0);
      if (end === undefined) end = b.length;
      else validateNumber(end, "end", 0, b.length);
      if (offset >= end) return b;
    }
    if (value === "") value = 0;
    if (typeof value === "string" || ArrayBufferIsView(value)) {
      const bytes = typeof value === "string" ? host.bytes(value, encoding) : new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
      if (bytes.length === 0) {
        throw nodeError(TypeError, "ERR_INVALID_ARG_VALUE", "The argument 'value' is invalid. Received " + (typeof value === "string" ? "'" + value + "'" : "<Buffer >"));
      }
      if (bytes.length > 1) {
        const out = part(b, offset, end), n = out.length;
        Uint8ArrayPrototypeSet.call(out, bytes.length > n ? part(bytes, 0, n) : bytes);
        // What is filled so far, copied after itself, is twice as much.
        for (let at = bytes.length; at < n; at *= 2) Uint8ArrayPrototypeSet.call(out, part(out, 0, MathMin(at, n - at)), at);
        return b;
      }
      value = bytes[0];
    }
    return Uint8ArrayPrototypeFill.call(b, value & 255, offset, end);
  }
  /// Where `value` is in `b`: its first place from `at` on, or its last one
  /// up to there.
  function find(b, value, at, encoding, forward) {
    if (typeof at === "string") [at, encoding] = [undefined, at];
    at = +at;
    if (at !== at) at = forward ? 0 : b.length;
    at = MathTrunc(at);
    if (typeof value === "number") [value, encoding] = [[value & 255], "utf8"];
    else if (typeof value === "string") value = host.bytes(value, encoding = encodingOf(encoding));
    else if (isBytes(value)) encoding = encoding === undefined ? "utf8" : encodingNamed(encoding);
    else throw errInvalidArgType("value", "one of type number or string or " + kBytes, value);
    const n = value.length, last = b.length - n;
    if (at < 0) {
      at += b.length;
      if (at < 0) {
        if (!forward && n > 0) return -1;
        at = 0;
      }
    } else if (at > last) {
      if (n === 0) return b.length;
      if (forward) return -1;
      at = last;
    }
    if (n === 0) return at;
    if (at > last) {
      if (forward || last < 0) return -1;
      at = last;
    }
    const first = value[0], wide = encoding === "utf16le";
    if (wide) {
      // Characters are at even places.
      if (n < 2) return -1;
      if (forward) at &= ~1;
    }
    for (;;) {
      at = forward ? Uint8ArrayPrototypeIndexOf.call(b, first, at)
        : at < 0 ? -1 : Uint8ArrayPrototypeLastIndexOf.call(b, first, at);
      if (at < 0 || at > last) return -1;
      let j = wide && (at & 1) !== 0 ? n + 1 : 1;
      while (j < n && b[at + j] === value[j]) j++;
      if (j === n) return at;
      at += forward ? 1 : -1;
    }
  }
  /// `string`'s bytes into `b` at `offset`, `length` of them at most and no
  /// part of a character. How many.
  function writeText(b, string, offset, length, encoding) {
    const bytes = host.bytes(string, encoding);
    let n = MathMin(bytes.length, length);
    if (n < bytes.length) {
      if (encoding === "utf16le") n &= ~1;
      else if (encoding === "utf8") while (n > 0 && (bytes[n] & 0xc0) === 0x80) n--;
    }
    Uint8ArrayPrototypeSet.call(b, n < bytes.length ? part(bytes, 0, n) : bytes, offset);
    return n;
  }
  /// The error for `size` bytes at `offset` of `b`, which has not that many
  /// there.
  function outside(b, offset, size) {
    if (typeof offset !== "number") return errInvalidArgType("offset", "of type number", offset);
    if (MathFloor(offset) !== offset) return errOutOfRange("offset", "an integer", offset);
    if (b.length < size) return errOutOfBounds();
    return errOutOfRange("offset", ">= 0 and <= " + (b.length - size), offset);
  }
  /// `offset`, once `size` bytes are there.
  function within(b, offset, size) {
    if (typeof offset !== "number" || b[offset] === undefined || b[offset + size - 1] === undefined) throw outside(b, offset, size);
    return offset;
  }
  /// `value` for an integer of `size` bytes from `min` to `max` at `offset`.
  function fitting(b, value, offset, size, min, max) {
    value = +value;
    if (value > max || value < min) {
      const range = size <= 4 ? ">= " + min + " and <= " + max
        : min === 0 ? ">= 0 and < 2 ** " + size * 8
        : ">= -(2 ** " + (size * 8 - 1) + ") and < 2 ** " + (size * 8 - 1);
      throw errOutOfRange("value", range, value);
    }
    within(b, offset, size);
    return value;
  }
  function byteCount(n) {
    if (typeof n !== "number") throw errInvalidArgType("byteLength", "of type number", n);
    if (!NumberIsInteger(n)) throw errOutOfRange("byteLength", "an integer", n);
    if (n < 1 || n > 6) throw errOutOfRange("byteLength", ">= 1 and <= 6", n);
    return n;
  }
  function toInteger(v, other) {
    v = MathFloor(+v);
    return NumberIsInteger(v) ? v : other;
  }
  /// The slice argument `at` as a place in `n` bytes.
  function placeIn(at, n) {
    at = MathTrunc(at) || 0;
    return at < 0 ? (at + n > 0 ? at + n : 0) : at < n ? at : n;
  }
  function slice(start, end) {
    const n = this.length;
    start = placeIn(start, n);
    end = end === undefined ? n : placeIn(end, n);
    return new FastBuffer(this.buffer, this.byteOffset + start, end > start ? end - start : 0);
  }

  const methods = {
    toString(encoding, start, end) {
      const n = this.length;
      if (arguments.length === 0) return n === 0 ? "" : host.text(this, "utf8", 0, n);
      if (start === undefined || start <= 0) start = 0;
      else if (start >= n) return "";
      else start = MathTrunc(start) || 0;
      if (end === undefined || end > n) end = n;
      else end = MathTrunc(end) || 0;
      if (end <= start) return "";
      return host.text(this, encodingOf(encoding), start, end);
    },
    toJSON() {
      return { type: "Buffer", data: ArrayFrom(this) };
    },
    equals(other) {
      if (!isBytes(other)) throw errInvalidArgType("otherBuffer", kBytes, other);
      return this === other || (this.length === other.length && compareBytes(this, other) === 0);
    },
    compare(target, tStart, tEnd, sStart, sEnd) {
      if (!isBytes(target)) throw errInvalidArgType("target", kBytes, target);
      if (arguments.length === 1) return compareBytes(this, target);
      if (tStart === undefined) tStart = 0;
      else validateOffset(tStart, "targetStart");
      if (tEnd === undefined) tEnd = target.length;
      else validateOffset(tEnd, "targetEnd", 0, target.length);
      if (sStart === undefined) sStart = 0;
      else validateOffset(sStart, "sourceStart");
      if (sEnd === undefined) sEnd = this.length;
      else validateOffset(sEnd, "sourceEnd", 0, this.length);
      if (sStart >= sEnd) return tStart >= tEnd ? 0 : -1;
      if (tStart >= tEnd) return 1;
      return compareBytes(part(this, sStart, sEnd), part(target, tStart, tEnd));
    },
    write(string, offset, length, encoding) {
      if (typeof string !== "string") {
        const err = new TypeError("argument must be a string");
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (offset === undefined) return writeText(this, string, 0, this.length, "utf8");
      if (length === undefined && typeof offset === "string") [offset, length, encoding] = [0, this.length, offset];
      else {
        validateOffset(offset, "offset", 0, this.length);
        const rest = this.length - offset;
        if (length === undefined) length = rest;
        else if (typeof length === "string") [length, encoding] = [rest, length];
        else {
          validateOffset(length, "length", 0, this.length);
          length = MathMin(length, rest);
        }
      }
      return writeText(this, string, offset, length, encoding ? encodingOf(encoding) : "utf8");
    },
    fill(value, offset, end, encoding) {
      return fillWith(this, value, offset, end, encoding);
    },
    slice,
    subarray: slice,
    indexOf(value, byteOffset, encoding) {
      return find(this, value, byteOffset, encoding, true);
    },
    lastIndexOf(value, byteOffset, encoding) {
      return find(this, value, byteOffset, encoding, false);
    },
    includes(value, byteOffset, encoding) {
      return find(this, value, byteOffset, encoding, true) !== -1;
    },
    copy(target, targetStart, sourceStart, sourceEnd) {
      if (!ArrayBufferIsView(target)) throw errInvalidArgType("target", kBytes, target);
      targetStart = toInteger(targetStart, 0);
      if (targetStart < 0) throw errOutOfRange("targetStart", ">= 0", targetStart);
      sourceStart = toInteger(sourceStart, 0);
      if (sourceStart < 0 || sourceStart > this.length) throw errOutOfRange("sourceStart", ">= 0 && <= " + this.length, sourceStart);
      sourceEnd = toInteger(sourceEnd, this.length);
      if (sourceEnd < 0) throw errOutOfRange("sourceEnd", ">= 0", sourceEnd);
      const n = MathMin(sourceEnd - sourceStart, target.byteLength - targetStart, this.length - sourceStart);
      if (n <= 0) return 0;
      const into = isBytes(target) ? target : new Uint8Array(target.buffer, target.byteOffset, target.byteLength);
      Uint8ArrayPrototypeSet.call(into, n === this.length ? this : part(this, sourceStart, sourceStart + n), targetStart);
      return n;
    },
    [SymbolFor("nodejs.util.inspect.custom")]() {
      const more = this.length - 50;
      let shown = "";
      for (let i = 0; i < this.length && i < 50; i++) shown += " " + (this[i] < 16 ? "0" : "") + this[i].toString(16);
      if (more > 0) shown += " ... " + more + " more byte" + (more > 1 ? "s" : "");
      return "<" + this.constructor.name + (shown || " ") + ">";
    },
    readUInt8(o = 0) {
      const a = this[o];
      if (a === undefined || typeof o !== "number") throw outside(this, o, 1);
      return a;
    },
    readUInt16LE(o = 0) {
      const a = this[o], b = this[o + 1];
      if (a === undefined || b === undefined || typeof o !== "number") throw outside(this, o, 2);
      return a | (b << 8);
    },
    readUInt16BE(o = 0) {
      const a = this[o], b = this[o + 1];
      if (a === undefined || b === undefined || typeof o !== "number") throw outside(this, o, 2);
      return (a << 8) | b;
    },
    readInt32LE(o = 0) {
      const a = this[o], d = this[o + 3];
      if (a === undefined || d === undefined || typeof o !== "number") throw outside(this, o, 4);
      return a | (this[o + 1] << 8) | (this[o + 2] << 16) | (d << 24);
    },
    readInt32BE(o = 0) {
      const a = this[o], d = this[o + 3];
      if (a === undefined || d === undefined || typeof o !== "number") throw outside(this, o, 4);
      return (a << 24) | (this[o + 1] << 16) | (this[o + 2] << 8) | d;
    },
    readUInt32LE(o = 0) {
      const a = this[o], d = this[o + 3];
      if (a === undefined || d === undefined || typeof o !== "number") throw outside(this, o, 4);
      return (a | (this[o + 1] << 8) | (this[o + 2] << 16)) + d * 0x1000000;
    },
    readUInt32BE(o = 0) {
      const a = this[o], d = this[o + 3];
      if (a === undefined || d === undefined || typeof o !== "number") throw outside(this, o, 4);
      return a * 0x1000000 + ((this[o + 1] << 16) | (this[o + 2] << 8) | d);
    },
    readInt8(o = 0) {
      const a = this[o];
      if (a === undefined || typeof o !== "number") throw outside(this, o, 1);
      return (a << 24) >> 24;
    },
    readInt16LE(o = 0) {
      const a = this[o], b = this[o + 1];
      if (a === undefined || b === undefined || typeof o !== "number") throw outside(this, o, 2);
      return ((a | (b << 8)) << 16) >> 16;
    },
    readInt16BE(o = 0) {
      const a = this[o], b = this[o + 1];
      if (a === undefined || b === undefined || typeof o !== "number") throw outside(this, o, 2);
      return (((a << 8) | b) << 16) >> 16;
    },
    readUIntLE(o, size) {
      if (o === undefined) throw errInvalidArgType("offset", "of type number", o);
      within(this, o, byteCount(size));
      let v = 0;
      for (let i = size; --i >= 0;) v = v * 256 + this[o + i];
      return v;
    },
    readUIntBE(o, size) {
      if (o === undefined) throw errInvalidArgType("offset", "of type number", o);
      within(this, o, byteCount(size));
      let v = 0;
      for (let i = 0; i < size; i++) v = v * 256 + this[o + i];
      return v;
    },
    readIntLE(o, size) {
      const v = this.readUIntLE(o, size);
      return v >= 2 ** (size * 8 - 1) ? v - 2 ** (size * 8) : v;
    },
    readIntBE(o, size) {
      const v = this.readUIntBE(o, size);
      return v >= 2 ** (size * 8 - 1) ? v - 2 ** (size * 8) : v;
    },
    writeUInt8(v, o = 0) { this[o] = fitting(this, v, o, 1, 0, 0xff); return o + 1; },
    writeInt8(v, o = 0) { this[o] = fitting(this, v, o, 1, -0x80, 0x7f); return o + 1; },
    writeUInt16LE(v, o = 0) {
      v = fitting(this, v, o, 2, 0, 0xffff);
      this[o] = v; this[o + 1] = v >>> 8;
      return o + 2;
    },
    writeUInt16BE(v, o = 0) {
      v = fitting(this, v, o, 2, 0, 0xffff);
      this[o] = v >>> 8; this[o + 1] = v;
      return o + 2;
    },
    writeInt16LE(v, o = 0) {
      v = fitting(this, v, o, 2, -0x8000, 0x7fff);
      this[o] = v; this[o + 1] = v >>> 8;
      return o + 2;
    },
    writeInt16BE(v, o = 0) {
      v = fitting(this, v, o, 2, -0x8000, 0x7fff);
      this[o] = v >>> 8; this[o + 1] = v;
      return o + 2;
    },
    writeUInt32LE(v, o = 0) {
      v = fitting(this, v, o, 4, 0, 0xffffffff);
      this[o] = v; this[o + 1] = v >>> 8; this[o + 2] = v >>> 16; this[o + 3] = v >>> 24;
      return o + 4;
    },
    writeUInt32BE(v, o = 0) {
      v = fitting(this, v, o, 4, 0, 0xffffffff);
      this[o] = v >>> 24; this[o + 1] = v >>> 16; this[o + 2] = v >>> 8; this[o + 3] = v;
      return o + 4;
    },
    writeInt32LE(v, o = 0) {
      v = fitting(this, v, o, 4, -0x80000000, 0x7fffffff);
      this[o] = v; this[o + 1] = v >>> 8; this[o + 2] = v >>> 16; this[o + 3] = v >>> 24;
      return o + 4;
    },
    writeInt32BE(v, o = 0) {
      v = fitting(this, v, o, 4, -0x80000000, 0x7fffffff);
      this[o] = v >>> 24; this[o + 1] = v >>> 16; this[o + 2] = v >>> 8; this[o + 3] = v;
      return o + 4;
    },
    writeUIntLE(v, o, size) { return putInt(this, v, o, size, 0, 2 ** (byteCount(size) * 8) - 1, true); },
    writeUIntBE(v, o, size) { return putInt(this, v, o, size, 0, 2 ** (byteCount(size) * 8) - 1, false); },
    writeIntLE(v, o, size) { return putInt(this, v, o, size, -(2 ** (byteCount(size) * 8 - 1)), 2 ** (size * 8 - 1) - 1, true); },
    writeIntBE(v, o, size) { return putInt(this, v, o, size, -(2 ** (byteCount(size) * 8 - 1)), 2 ** (size * 8 - 1) - 1, false); },
  };
  function putInt(b, v, o, size, min, max, little) {
    if (o === undefined) throw errInvalidArgType("offset", "of type number", o);
    v = MathTrunc(fitting(b, v, o, size, min, max)) || 0;
    if (v < 0) v += 2 ** (size * 8);
    for (let i = 0; i < size; i++) {
      b[little ? o + i : o + size - 1 - i] = v % 256;
      v = MathFloor(v / 256);
    }
    return o + size;
  }
  // The kinds a DataView has a method for.
  for (const [name, kind, size] of [["Double", "Float64", 8], ["Float", "Float32", 4], ["BigInt64", "BigInt64", 8], ["BigUInt64", "BigUint64", 8]]) {
    const read = host.primordials["DataViewPrototypeGet" + kind], write = host.primordials["DataViewPrototypeSet" + kind];
    const viewOf = (b, o) => new DataView(b.buffer, b.byteOffset + within(b, o, size), size);
    const max = name === "BigInt64" ? 2n ** 63n - 1n : 2n ** 64n - 1n, min = name === "BigInt64" ? -(2n ** 63n) : 0n;
    for (const little of [true, false]) {
      const end = little ? "LE" : "BE";
      methods["read" + name + end] = function (o = 0) { return read.call(viewOf(this, o), 0, little); };
      methods["write" + name + end] = function (v, o = 0) {
        if (typeof max === typeof v && (v > max || v < min)) {
          throw errOutOfRange("value", min === 0n ? ">= 0n and < 2n ** 64n" : ">= -(2n ** 63n) and < 2n ** 63n", v);
        }
        write.call(viewOf(this, o), 0, v, little);
        return o + size;
      };
    }
  }
  for (const size of [2, 4, 8]) {
    methods["swap" + size * 8] = function () {
      const n = this.length;
      if (n % size !== 0) throw nodeError(RangeError, "ERR_INVALID_BUFFER_SIZE", "Buffer size must be a multiple of " + size * 8 + "-bits");
      for (let at = 0; at < n; at += size) {
        for (let i = at, j = at + size - 1; i < j; i++, j--) [this[i], this[j]] = [this[j], this[i]];
      }
      return this;
    };
  }
  for (const [name, enc] of [["ascii", "ascii"], ["base64", "base64"], ["base64url", "base64url"], ["hex", "hex"], ["latin1", "latin1"], ["ucs2", "utf16le"], ["utf8", "utf8"]]) {
    methods[name + "Slice"] = function (start, end) { return this.toString(enc, start, end); };
    methods[name + "Write"] = function (string, offset, length) { return this.write(string, offset === undefined ? 0 : offset, length, enc); };
  }
  for (const name of ObjectKeys(methods)) {
    if (name.includes("UInt")) methods[name.replace("UInt", "Uint")] = methods[name];
  }
  methods.toLocaleString = methods.toString;
  function define(target, from) {
    for (const key of ReflectOwnKeys(from)) {
      ObjectDefineProperty(target, key, { value: from[key], writable: true, enumerable: true, configurable: true });
    }
  }
  ObjectDefineProperty(Buffer.prototype, "constructor", { value: Buffer, writable: true, enumerable: false, configurable: true });
  define(Buffer.prototype, methods);
  define(Buffer, statics);
  for (const [name, of] of [["parent", (b) => b.buffer], ["offset", (b) => b.byteOffset]]) {
    ObjectDefineProperty(Buffer.prototype, name, {
      get() { return this instanceof Buffer ? of(this) : undefined; },
      enumerable: true,
      configurable: true,
    });
  }
  ObjectDefineProperty(Buffer, Symbol.species, { get() { return FastBuffer; }, configurable: true });
  Buffer.poolSize = 8192;
  function bytesIn(input) {
    if (isArrayBuffer(input)) return new Uint8Array(input);
    if (ArrayBufferIsView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    throw errInvalidArgType("input", "an instance of ArrayBuffer, Buffer, or TypedArray", input);
  }
  function webArgument(input, given) {
    if (given === 0) {
      throw nodeError(TypeError, "ERR_MISSING_ARGS", 'The "input" argument must be specified');
    }
    return `${input}`;
  }
  function invalidCharacter(message) {
    const { DOMException } = host.part("web_events");
    return new DOMException(message, "InvalidCharacterError");
  }
  function atob(input) {
    const s = host.atob(typeof input === "string" ? input : webArgument(input, arguments.length));
    if (typeof s === "string") return s;
    throw invalidCharacter(s === null ? "The string to be decoded is not correctly encoded." : "Invalid character");
  }
  function btoa(input) {
    const s = host.btoa(typeof input === "string" ? input : webArgument(input, arguments.length));
    if (typeof s === "string") return s;
    throw invalidCharacter("Invalid character");
  }
  return {
    Buffer,
    kMaxLength,
    constants: { MAX_LENGTH: kMaxLength, MAX_STRING_LENGTH: 2 ** 29 - 24 },
    atob,
    btoa,
    isUtf8(input) {
      const bytes = bytesIn(input);
      try {
        new TextDecoder("utf-8", { fatal: true }).decode(bytes);
        return true;
      } catch {
        return false;
      }
    },
    isAscii(input) {
      const bytes = bytesIn(input);
      for (let i = 0; i < bytes.length; i++) if (bytes[i] > 127) return false;
      return true;
    },
    _toBuffer: toBuffer,
  };
})
