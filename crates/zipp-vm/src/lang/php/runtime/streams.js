/* ZIPP PHP runtime - files, streams (`php://`, `data:`), directories and CSV over the native `__zipp_php_fs`.
 * A stream holds the file's bytes. What was written goes to the file when something else looks at the file
 * system, on fflush() and fclose(), and when the program ends. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    const reg = rt.regFn;
    const defC = function (k, v) { rt.consts.set(k, v); };

    // 1 to 3 are the standard streams; PHP's own script handle takes 4.
    let nextId = 5;
    rt.newResource = function (kind) { return { __php: 4, id: nextId++, kind: kind, closed: false }; };

    // Streams with text that is not in their file yet.
    const dirty = new Set();
    function flush(s) {
        if (!dirty.delete(s)) return true;
        // Text after the part that is already in the file is added to it.
        const ok = s.changed >= s.saved
            ? nativeFs("append", s.file, s.data.slice(s.saved), "")
            : nativeFs("write", s.file, s.data, "");
        s.saved = s.changed = s.data.length;
        return !!ok;
    }
    rt.flushStreams = function () { for (const s of dirty) flush(s); };

    function nativeFs(op, a, b, c) {
        return typeof __zipp_php_fs === "function" ? __zipp_php_fs(op, a, b, c) : null;
    }
    function fsCall(op, a, b, c) {
        if (dirty.size > 0) rt.flushStreams();
        return nativeFs(op, a, b, c);
    }
    rt.fsCall = fsCall;
    const filePath = function (p) { return p.startsWith("file://") ? p.slice(7) : p; };

    // The bytes of a `data:` URL, else null.
    function dataUrl(url) {
        const m = /^data:(?:\/\/)?([^,]*),([^]*)$/i.exec(url);
        if (m === null) return null;
        const text = rt.funcs.get("rawurldecode").builtin(m[2]);
        return /;base64$/i.test(m[1]) ? rt.funcs.get("base64_decode").builtin(text) : text;
    }

    // `out` sends what is written elsewhere; `file` is null for a stream without one.
    function makeStream(path, mode, data) {
        const s = rt.newResource("stream");
        s.path = path;
        s.mode = mode;
        s.data = data;
        s.pos = 0;
        s.eof = false;
        s.canRead = true;
        s.canWrite = true;
        s.atEnd = false;
        s.out = null;
        s.input = false;
        s.file = null;
        s.saved = data.length;
        s.changed = data.length;
        return s;
    }
    function open(path, mode) {
        const lo = path.toLowerCase();
        const plus = mode.includes("+"), how = mode[0];
        if (lo.startsWith("php://")) {
            const what = lo.slice(6);
            if (what === "memory" || what === "temp" || what.startsWith("temp/")) {
                const s = makeStream(path, mode, "");
                s.canWrite = how !== "r" || plus;
                return s;
            }
            const s = makeStream(path, mode, "");
            if (what === "input") { s.data = rt.rawInput || ""; s.canWrite = false; }
            else if (what === "stdin") { s.input = true; s.canWrite = false; }
            else if (what === "output" || what === "stdout" || what === "stderr") { s.out = what; s.canRead = false; }
            else return false;
            return s;
        }
        if (lo.startsWith("data:")) {
            const data = dataUrl(path);
            if (data === null || data === false) return false;
            const s = makeStream(path, mode, data);
            s.canWrite = false;
            return s;
        }
        const file = filePath(path);
        let data = "";
        if (how === "w") {
            if (!fsCall("write", file, "", "")) return false;
        } else {
            const old = fsCall("read", file, "", "");
            if (typeof old === "string") {
                if (how === "x") return false;
                data = old;
            } else {
                if (how === "r" || !"acx".includes(how)) return false;
                if (!fsCall("write", file, "", "")) return false;
            }
        }
        const s = makeStream(path, mode, data);
        s.file = file;
        s.canRead = how === "r" || plus;
        s.canWrite = how !== "r" || plus;
        s.atEnd = how === "a";
        return s;
    }
    function standard(id, path, mode) {
        const s = open(path, mode);
        nextId--;
        s.id = id;
        return s;
    }
    defC("STDIN", standard(1, "php://stdin", "r"));
    defC("STDOUT", standard(2, "php://stdout", "w"));
    defC("STDERR", standard(3, "php://stderr", "w"));

    // The open stream that argument `n` of `fn` names.
    function streamArg(v, fn, n) {
        const s = rt.deref(v);
        if (s === null || typeof s !== "object" || s.__php !== 4) {
            rt.throwError("TypeError", fn + "(): Argument #" + (n || 1) + " ($stream) must be of type resource, " + rt.valueName(s) + " given");
        }
        if (s.closed || s.kind !== "stream") rt.throwError("TypeError", fn + "(): supplied resource is not a valid stream resource");
        return s;
    }
    // Gets more bytes of the standard input; false at its end.
    function more(s) {
        if (!s.input) return false;
        const got = nativeFs("stdin", "", "", "");
        if (typeof got !== "string" || got === "") { s.input = false; return false; }
        s.data = s.data.slice(s.pos) + got;
        s.pos = 0;
        return true;
    }
    function read(s, n) {
        if (s.pos >= s.data.length) more(s);
        const part = s.data.slice(s.pos, s.pos + n);
        if (part.length < n && !s.input) s.eof = true;
        s.pos += part.length;
        return part;
    }
    function readAll(s) {
        while (more(s)) { }
        return read(s, Infinity);
    }
    function readLine(s, max) {
        let nl = s.data.indexOf("\n", s.pos);
        while (nl < 0 && s.data.length - s.pos < max && more(s)) nl = s.data.indexOf("\n", s.pos);
        const end = Math.min(nl < 0 ? s.data.length : nl + 1, s.pos + max);
        if (nl < 0 && s.data.length - s.pos < max) s.eof = true;
        if (end <= s.pos) return false;
        const line = s.data.slice(s.pos, end);
        s.pos = end;
        return line;
    }
    function write(s, text) {
        if (s.out !== null) {
            if (s.out === "output") rt.echoStr(text);
            else if (s.out === "stdout") rt.writeRaw(text);
            else nativeFs("stderr", text, "", "");
            s.pos += text.length;
            return;
        }
        const at = s.atEnd ? s.data.length : s.pos;
        const size = s.data.length;
        if (at < s.changed) s.changed = at;
        if (at === size) s.data += text;
        else if (at > size) { s.data += "\0".repeat(at - size) + text; s.changed = Math.min(s.changed, size); }
        else s.data = s.data.slice(0, at) + text + s.data.slice(at + text.length);
        s.pos += text.length;
        if (s.file !== null) dirty.add(s);
    }

    reg("fopen", function (path, mode) {
        path = rt.toStr(path);
        if (path === "") rt.throwError("ValueError", "Path must not be empty");
        return open(path, rt.toStr(mode));
    });
    reg("tmpfile", function () {
        return makeStream("", "r+b", "");
    });
    reg("fread", function (res, len) {
        const s = streamArg(res, "fread"), n = Number(rt.toInt(len));
        if (n < 1) rt.throwError("ValueError", "fread(): Argument #2 ($length) must be greater than 0");
        return s.canRead ? read(s, n) : false;
    });
    reg("fgets", function (res, len) {
        const s = streamArg(res, "fgets");
        let max = Infinity;
        if (len !== undefined && rt.deref(len) !== null) {
            max = Number(rt.toInt(len)) - 1;
            if (max < 0) rt.throwError("ValueError", "fgets(): Argument #2 ($length) must be greater than 0");
        }
        return s.canRead ? readLine(s, max) : false;
    });
    reg("fgetc", function (res) {
        const s = streamArg(res, "fgetc");
        const c = s.canRead ? read(s, 1) : "";
        return c === "" ? false : c;
    });
    reg("fwrite", function (res, str, len) {
        const s = streamArg(res, "fwrite");
        let text = rt.toStr(str);
        if (len !== undefined && rt.deref(len) !== null) text = text.slice(0, Math.max(0, Number(rt.toInt(len))));
        if (!s.canWrite) return false;
        write(s, text);
        return BigInt(text.length);
    });
    reg("fputs", rt.funcs.get("fwrite").builtin);
    reg("feof", function (res) { return streamArg(res, "feof").eof; });
    reg("ftell", function (res) { return BigInt(streamArg(res, "ftell").pos); });
    reg("rewind", function (res) { const s = streamArg(res, "rewind"); s.pos = 0; s.eof = false; return s.out === null; });
    reg("fseek", function (res, off, whence) {
        const s = streamArg(res, "fseek");
        const o = Number(rt.toInt(off)), w = whence === undefined ? 0 : Number(rt.toInt(whence));
        const to = w === 1 ? s.pos + o : w === 2 ? s.data.length + o : o;
        if (to < 0 || s.out !== null) return -1n;
        s.pos = to;
        s.eof = false;
        return 0n;
    });
    reg("ftruncate", function (res, size) {
        const s = streamArg(res, "ftruncate"), n = Number(rt.toInt(size));
        if (n < 0) rt.throwError("ValueError", "ftruncate(): Argument #2 ($size) must be greater than or equal to 0");
        if (!s.canWrite || s.out !== null) return false;
        s.changed = -1;
        s.data = n <= s.data.length ? s.data.slice(0, n) : s.data + "\0".repeat(n - s.data.length);
        if (s.file !== null) dirty.add(s);
        return true;
    });
    reg("fflush", function (res) { flush(streamArg(res, "fflush")); return true; });
    reg("fsync", function (res) { return flush(streamArg(res, "fsync")); });
    reg("fdatasync", function (res) { return flush(streamArg(res, "fdatasync")); });
    reg("flock", function (res) { streamArg(res, "flock"); return true; });
    reg("fclose", function (res) {
        const s = streamArg(res, "fclose");
        flush(s);
        s.closed = true;
        s.data = "";
        return true;
    });
    reg("pclose", function (res) {
        const s = streamArg(res, "pclose");
        s.closed = true;
        return 0n;
    });
    reg("fpassthru", function (res) {
        const s = streamArg(res, "fpassthru");
        const rest = s.canRead ? readAll(s) : "";
        rt.echoStr(rest);
        return BigInt(rest.length);
    });
    reg("fstat", function (res) {
        const s = streamArg(res, "fstat");
        if (s.file !== null) return rt.funcs.get("stat").builtin(s.file);
        const now = BigInt(Math.floor(Date.now() / 1000));
        const a = rt.makeArr();
        const vals = [0n, 0n, 0o100644n, 1n, 0n, 0n, 0n, BigInt(s.data.length), now, now, now, -1n, -1n];
        const keys = ["dev", "ino", "mode", "nlink", "uid", "gid", "rdev", "size", "atime", "mtime", "ctime", "blksize", "blocks"];
        for (let i = 0; i < vals.length; i++) rt.arrSetInPlace(a, BigInt(i), vals[i]);
        for (let i = 0; i < keys.length; i++) rt.arrSetInPlace(a, keys[i], vals[i]);
        return a;
    });
    reg("fprintf", function (res) {
        const s = streamArg(res, "fprintf");
        const text = rt.funcs.get("sprintf").builtin.apply(null, Array.prototype.slice.call(arguments, 1));
        if (s.canWrite) write(s, text);
        return BigInt(text.length);
    });
    reg("vfprintf", function (res, fmt, args) {
        const s = streamArg(res, "vfprintf");
        const text = rt.funcs.get("vsprintf").builtin(fmt, args);
        if (s.canWrite) write(s, text);
        return BigInt(text.length);
    });
    reg("get_resource_type", function (res) {
        res = rt.deref(res);
        if (!res || res.__php !== 4) rt.throwError("TypeError", "get_resource_type(): Argument #1 ($resource) must be of type resource, " + rt.valueName(res) + " given");
        return res.closed ? "Unknown" : res.kind || "stream";
    });
    reg("get_resource_id", function (res) {
        res = rt.deref(res);
        if (!res || res.__php !== 4) rt.throwError("TypeError", "get_resource_id(): Argument #1 ($resource) must be of type resource, " + rt.valueName(res) + " given");
        return BigInt(res.id || 0);
    });
    reg("stream_get_contents", function (res, len, off) {
        const s = streamArg(res, "stream_get_contents");
        const max = len === undefined || rt.deref(len) === null ? -1 : Number(rt.toInt(len));
        const at = off === undefined ? -1 : Number(rt.toInt(off));
        if (at >= 0) { s.pos = at; s.eof = false; }
        if (!s.canRead) return "";
        return max < 0 ? readAll(s) : read(s, max);
    });
    reg("stream_get_line", function (res, len, end) {
        const s = streamArg(res, "stream_get_line");
        const stop = end === undefined ? "" : rt.toStr(end);
        let max = Number(rt.toInt(len));
        if (max <= 0) max = Infinity;
        while (stop !== "" && s.data.indexOf(stop, s.pos) < 0 && more(s)) { }
        const at = stop === "" ? -1 : s.data.indexOf(stop, s.pos);
        if (at >= 0 && at - s.pos <= max) {
            const line = s.data.slice(s.pos, at);
            s.pos = at + stop.length;
            return line;
        }
        const rest = read(s, max);
        return rest === "" ? false : rest;
    });
    reg("stream_copy_to_stream", function (from, to, len, off) {
        const a = streamArg(from, "stream_copy_to_stream"), b = streamArg(to, "stream_copy_to_stream", 2);
        if (off !== undefined && Number(rt.toInt(off)) > 0) a.pos += Number(rt.toInt(off));
        const max = len === undefined || rt.deref(len) === null ? -1 : Number(rt.toInt(len));
        if (!a.canRead || !b.canWrite) return false;
        const text = max < 0 ? readAll(a) : read(a, max);
        write(b, text);
        return BigInt(text.length);
    });
    reg("stream_get_meta_data", function (res) {
        const s = streamArg(res, "stream_get_meta_data");
        const memory = /^php:\/\/(memory|temp)/i.test(s.path);
        const out = rt.makeArr();
        rt.arrSetInPlace(out, "timed_out", false);
        rt.arrSetInPlace(out, "blocked", true);
        rt.arrSetInPlace(out, "eof", s.eof);
        rt.arrSetInPlace(out, "wrapper_type", s.file !== null ? "plainfile" : "PHP");
        rt.arrSetInPlace(out, "stream_type", memory ? s.path.slice(6, 10).toUpperCase() === "TEMP" ? "TEMP" : "MEMORY" : "STDIO");
        rt.arrSetInPlace(out, "mode", memory ? s.canWrite ? "w+b" : "rb" : s.mode);
        rt.arrSetInPlace(out, "unread_bytes", 0n);
        rt.arrSetInPlace(out, "seekable", s.out === null && !s.input);
        rt.arrSetInPlace(out, "uri", s.path);
        return out;
    });
    reg("stream_set_blocking", function () { return true; });
    reg("stream_set_timeout", function () { return true; });
    reg("stream_isatty", function () { return false; });
    reg("stream_context_create", function (options) {
        const res = rt.newResource("stream-context");
        res.options = options === undefined || rt.deref(options) === null ? rt.makeArr() : rt.share(rt.deref(options));
        return res;
    });
    reg("stream_context_get_options", function (res) { return rt.deref(res).options || rt.makeArr(); });

    // ---- Whole files ----
    reg("file_get_contents", function (path, include, context, offset, length) {
        const p = rt.toStr(path);
        if (p === "") rt.throwError("ValueError", "Path must not be empty");
        let data;
        if (/^(php:|data:)/i.test(p)) {
            const s = open(p, "r");
            data = s === false || !s.canRead ? false : readAll(s);
        } else {
            data = fsCall("read", filePath(p), "", "");
        }
        if (typeof data !== "string") return false;
        const from = offset === undefined ? 0 : Number(rt.toInt(offset));
        if (length !== undefined && rt.deref(length) !== null) {
            const n = Number(rt.toInt(length));
            if (n < 0) rt.throwError("ValueError", "file_get_contents(): Argument #5 ($length) must be greater than or equal to 0");
            data = data.slice(from);
            return data.slice(0, n);
        }
        return from === 0 ? data : data.slice(from);
    });
    reg("file_put_contents", function (path, data, flags) {
        const p = rt.toStr(path);
        if (p === "") rt.throwError("ValueError", "Path must not be empty");
        const v = rt.deref(data);
        let text = "";
        if (v !== null && typeof v === "object" && v.__php === 1) for (const e of v.m.values()) text += rt.toStr(e);
        else if (v !== null && typeof v === "object" && v.__php === 4) text = readAll(streamArg(v, "file_put_contents", 2));
        else text = rt.toStr(v);
        if (/^php:/i.test(p)) {
            const s = open(p, "w");
            if (s === false || !s.canWrite) return false;
            write(s, text);
            return BigInt(text.length);
        }
        const append = flags !== undefined && (Number(rt.toInt(flags)) & 8) !== 0;
        return fsCall(append ? "append" : "write", filePath(p), text, "") ? BigInt(text.length) : false;
    });
    reg("md5_file", function (path, bin) {
        const data = rt.funcs.get("file_get_contents").builtin(path);
        return data === false ? false : rt.funcs.get("md5").builtin(data, bin);
    });
    reg("sha1_file", function (path, bin) {
        const data = rt.funcs.get("file_get_contents").builtin(path);
        return data === false ? false : rt.funcs.get("sha1").builtin(data, bin);
    });
    reg("hash_file", function (algo, path, bin) {
        const data = rt.funcs.get("file_get_contents").builtin(path);
        return data === false ? false : rt.funcs.get("hash").builtin(algo, data, bin);
    });
    reg("touch", function (path, mtime) {
        const p = filePath(rt.toStr(path));
        if (!fsCall("exists", p, "", "") && !fsCall("write", p, "", "")) return false;
        const at = mtime === undefined || rt.deref(mtime) === null ? "" : String(rt.toInt(mtime));
        fsCall("touch", p, at, "");
        return true;
    });
    reg("is_writeable", function (p) { return rt.funcs.get("is_writable").builtin(p); });

    // ---- Directories ----
    defC("SCANDIR_SORT_ASCENDING", 0n);
    defC("SCANDIR_SORT_DESCENDING", 1n);
    defC("SCANDIR_SORT_NONE", 2n);
    reg("scandir", function (path, order) {
        const list = fsCall("scandir", rt.toStr(path), "", "");
        if (!Array.isArray(list)) return false;
        const down = order !== undefined && Number(rt.toInt(order)) === 1;
        const names = Array.from(list).sort();
        if (down) names.reverse();
        const out = rt.makeArr();
        for (const name of names) rt.arrPushInPlace(out, name);
        return out;
    });
    let lastDir = null;
    function dirArg(v, fn) {
        const d = v === undefined || rt.deref(v) === null ? lastDir : rt.deref(v);
        if (d === null || d.__php !== 4 || !d.names) rt.throwError("TypeError", fn + "(): Argument #1 ($dir_handle) must be a valid Directory resource");
        if (d.closed) rt.throwError("TypeError", fn + "(): supplied resource is not a valid Directory resource");
        return d;
    }
    reg("opendir", function (path) {
        const list = fsCall("scandir", rt.toStr(path), "", "");
        if (!Array.isArray(list)) return false;
        const d = rt.newResource("stream");
        d.names = list;
        d.at = 0;
        lastDir = d;
        return d;
    });
    reg("readdir", function (dir) {
        const d = dirArg(dir, "readdir");
        return d.at < d.names.length ? d.names[d.at++] : false;
    });
    reg("rewinddir", function (dir) { dirArg(dir, "rewinddir").at = 0; return null; });
    reg("closedir", function (dir) { dirArg(dir, "closedir").closed = true; return null; });

    // ---- CSV ----
    const blank = function (c) { return c === " " || (c >= "\t" && c <= "\r"); };
    const lineEnd = /(?:\r\n|\n|\r)$/;
    // The fields of one record; `next` gives the next line of a record with a line end inside quotes.
    function csvFields(text, next, sep, quote, escape) {
        const out = rt.makeArr();
        if (text.replace(lineEnd, "") === "") { rt.arrPushInPlace(out, null); return out; }
        let i = 0;
        for (;;) {
            let j = i;
            while (j < text.length && blank(text[j]) && text[j] !== sep) j++;
            let value = "";
            if (quote !== "" && text[j] === quote) {
                j++;
                for (;;) {
                    if (j >= text.length) {
                        const line = next === null ? false : next();
                        if (line === false) break;
                        text += line;
                        continue;
                    }
                    const c = text[j];
                    if (c === escape && escape !== quote && j + 1 < text.length) {
                        value += c + text[j + 1];
                        j += 2;
                    } else if (c !== quote) {
                        value += c;
                        j++;
                    } else if (text[j + 1] === quote) {
                        value += quote;
                        j += 2;
                    } else {
                        j++;
                        break;
                    }
                }
                i = j;
            }
            const end = text.indexOf(sep, i);
            if (end < 0) {
                rt.arrPushInPlace(out, value + text.slice(i).replace(lineEnd, ""));
                return out;
            }
            rt.arrPushInPlace(out, value + text.slice(i, end));
            i = end + 1;
        }
    }
    // The separator, quote and escape arguments, which start at argument `n`.
    function csvOptions(fn, n, sep, quote, escape) {
        const one = function (v, standard, i, name) {
            if (v === undefined) return standard;
            v = rt.toStr(v);
            if (v.length !== 1) rt.throwError("ValueError", fn + "(): Argument #" + i + " ($" + name + ") must be a single character");
            return v;
        };
        const e = escape === undefined ? "\\" : rt.toStr(escape);
        if (e.length > 1) rt.throwError("ValueError", fn + "(): Argument #" + (n + 2) + " ($escape) must be empty or a single character");
        return [one(sep, ",", n, "separator"), one(quote, '"', n + 1, "enclosure"), e];
    }
    reg("str_getcsv", function (str, sep, quote, escape) {
        const o = csvOptions("str_getcsv", 2, sep, quote, escape);
        return csvFields(rt.toStr(str), null, o[0], o[1], o[2]);
    });
    reg("fgetcsv", function (res, len, sep, quote, escape) {
        const s = streamArg(res, "fgetcsv");
        const o = csvOptions("fgetcsv", 3, sep, quote, escape);
        const next = function () { return readLine(s, Infinity); };
        const line = s.canRead ? next() : false;
        return line === false ? false : csvFields(line, next, o[0], o[1], o[2]);
    });
    reg("fputcsv", function (res, fields, sep, quote, escape, eol) {
        const s = streamArg(res, "fputcsv");
        const o = csvOptions("fputcsv", 3, sep, quote, escape), q = o[1], e = o[2];
        let line = "";
        for (const f of rt.toArray(fields).m.values()) {
            let text = rt.toStr(f);
            let plain = true;
            for (let i = 0; i < text.length && plain; i++) {
                const c = text[i];
                plain = c !== o[0] && c !== q && c !== e && c !== "\n" && c !== "\r" && c !== "\t" && c !== " ";
            }
            if (!plain) {
                let quoted = q, escaped = false;
                for (const c of text) {
                    if (e !== "" && c === e && e !== q) escaped = true;
                    else if (!escaped && c === q) quoted += q;
                    else escaped = false;
                    quoted += c;
                }
                text = quoted + q;
            }
            line += text + o[0];
        }
        line = line.slice(0, -1) + (eol === undefined ? "\n" : rt.toStr(eol));
        if (!s.canWrite) return false;
        write(s, line);
        return BigInt(line.length);
    });
})(__zipp_php);
