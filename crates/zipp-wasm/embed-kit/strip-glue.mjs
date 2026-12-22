// The wasm-bindgen glue as package.mjs embeds it: the same program without its
// comments and indentation. Three quarters of the generated text is
// documentation, which every engine download carried.
//
// Only comments and whitespace go. Every token stays as generated, so no name
// a loader or an embedder uses can change, and the same glue always gives the
// same bytes on every machine. No dependencies beyond Node: a full minifier
// would save another 1 KB of Brotli and add a package to the release build.

const isSpace = c => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\ufeff";
const isWord = c => c !== undefined && (/[\w$\\#]/.test(c) || c > "\x7f");
// The words an expression can follow, after which `/` starts a regular expression.
const BEFORE_EXPRESSION = new Set(["return", "typeof", "case", "in", "of", "delete", "void", "throw", "new", "else", "do", "instanceof", "await", "yield"]);
const OPERATOR = new Set("+-*/%&|^<>=!~?");

function fail(source, at, what) {
  throw new Error(`glue line ${source.slice(0, at).split("\n").length}: ${what}`);
}

// The end of the token at `at`, whose predecessor is `previous`, and its kind.
function tokenEnd(source, at, previous) {
  const c = source[at];
  if (isWord(c)) {
    let end = at + 1;
    if (/[0-9]/.test(c)) {
      while (isWord(source[end]) || source[end] === "." || (/[+-]/.test(source[end]) && /^[0-9.]+e$/i.test(source.slice(at, end)))) end++;
      return [end, "number"];
    }
    while (isWord(source[end])) end++;
    return [end, "word"];
  }
  if (c === '"' || c === "'") {
    for (let end = at + 1; end < source.length; end++) {
      if (source[end] === "\\") end++;
      else if (source[end] === c) return [end + 1, "string"];
      else if (source[end] === "\n") break;
    }
    fail(source, at, "unterminated string");
  }
  if (c === "`") {
    for (let end = at + 1; end < source.length; end++) {
      if (source[end] === "\\") end++;
      else if (source[end] === "`") return [end + 1, "template"];
      else if (source[end] === "$" && source[end + 1] === "{") {
        end += 2;
        // The substitution, token by token, to the brace that closes it.
        let depth = 0, last = null;
        for (;;) {
          const next = skipGap(source, end)[0];
          if (next >= source.length) fail(source, at, "unterminated template");
          if (source[next] === "}" && depth-- === 0) {
            end = next;
            break;
          }
          if (source[next] === "{") depth++;
          const [stop, kind] = tokenEnd(source, next, last);
          last = { kind, text: source.slice(next, stop) };
          end = stop;
        }
      }
    }
    fail(source, at, "unterminated template");
  }
  if (c === "/") {
    if (previous?.text === "}") fail(source, at, "a `/` after `}` could be a division or a regular expression");
    const divides = previous && (previous.kind === "word" ? !BEFORE_EXPRESSION.has(previous.text) : previous.kind !== "sign" || /[)\]]/.test(previous.text));
    if (!divides) {
      let set = false;
      for (let end = at + 1; end < source.length && source[end] !== "\n"; end++) {
        if (source[end] === "\\") end++;
        else if (source[end] === "[") set = true;
        else if (source[end] === "]") set = false;
        else if (source[end] === "/" && !set) {
          while (isWord(source[++end]));
          return [end, "regexp"];
        }
      }
      fail(source, at, "unterminated regular expression");
    }
  }
  return [at + 1, "sign"];
}

// Past the whitespace and comments at `at`: where they end, and whether they
// hold a line break.
function skipGap(source, at) {
  let line = false;
  for (;;) {
    if (at < source.length && isSpace(source[at])) {
      line ||= source[at] === "\n";
      at++;
    } else if (source.startsWith("//", at)) {
      const end = source.indexOf("\n", at);
      at = end < 0 ? source.length : end;
    } else if (source.startsWith("/*", at)) {
      const end = source.indexOf("*/", at + 2);
      if (end < 0) fail(source, at, "unterminated comment");
      line ||= source.slice(at, end).includes("\n");
      at = end + 2;
    } else {
      return [at, line];
    }
  }
}

// What stands between two tokens that a gap separates in the source.
function separator(before, after, line) {
  const last = before.text.at(-1), first = after.text[0];
  // A line break can end a statement. It cannot where the code before it asks
  // for more or the code after it closes something.
  if (line && !(before.kind === "sign" && /[{([,;:.=<>&|?!~*%^]/.test(last)) && !/[)\]},;]/.test(first)) return "\n";
  if (isWord(last) && isWord(first)) return " ";
  // `a + ++b`, `a / /b/`, `1 .toString()`.
  if (OPERATOR.has(last) && OPERATOR.has(first)) return " ";
  if (before.kind === "number" && first === ".") return " ";
  return "";
}

function* tokens(source) {
  let previous = null;
  for (let at = 0; ;) {
    const [start, line] = skipGap(source, at);
    if (start >= source.length) return;
    const [end, kind] = tokenEnd(source, start, previous);
    previous = { kind, text: source.slice(start, end), gap: start > at, line };
    yield previous;
    at = end;
  }
}

/** `source`, a wasm-bindgen glue module, without comments and unneeded whitespace. */
export function stripGlue(source) {
  let out = "", before = null;
  for (const token of tokens(source)) {
    if (before && token.gap) out += separator(before, token, token.line);
    out += token.text;
    before = token;
  }
  out += "\n";
  // The result reads back as exactly the tokens of the source: nothing was
  // lost, joined or turned into a comment.
  const kept = tokens(out);
  for (const { kind, text } of tokens(source)) {
    const { value } = kept.next();
    if (value?.kind !== kind || value.text !== text) throw new Error(`stripping the glue changed ${JSON.stringify(text.slice(0, 60))}`);
  }
  if (!kept.next().done) throw new Error("stripping the glue added code");
  return out;
}

/** What a glue module's namespace offers, by name, with each class's members. */
export function surfaceOf(bindings) {
  const out = [];
  const members = (path, object) => {
    for (const key of Reflect.ownKeys(object)) {
      const own = Object.getOwnPropertyDescriptor(object, key);
      const kinds = ["value", "get", "set"].filter(kind => own[kind] !== undefined);
      out.push(`${path}.${String(key)} ${kinds.map(kind => `${kind}:${typeof own[kind]}:${own[kind]?.length ?? ""}`)}`);
    }
  };
  for (const name of Object.keys(bindings)) {
    const value = bindings[name];
    out.push(`${name} ${typeof value} ${value?.name ?? ""} ${value?.length ?? ""}`);
    if (typeof value === "function") {
      members(name, value);
      if (value.prototype) members(`${name}.prototype`, value.prototype);
    }
  }
  return out.sort();
}
