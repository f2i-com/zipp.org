// Node's globals (see mod.rs). One function of the host object, run once
// before the program. Each global is an accessor until it is first read: the
// read loads the part that defines it (`host.load`, compiled then) and
// leaves the global as an ordinary writable data property, enumerable as
// Node's are except `process`.
//
// Its bindings are `let`, never `const`: a `const` a closure captures is
// a const cell, and the first one in a run turns off compiled code's inline
// writes to EVERY captured variable (the sticky `const_cells_nonempty`),
// which a program that never touches these globals would pay for (18% of
// calls-closures with the JIT on).
(function (host, script, vars, lexicals) {
  "use strict";
  let G = globalThis;
  let defineProperty = Object.defineProperty;
  let nativeSetTimeout = G.setTimeout;
  // The built-ins the parts use, taken before the program can replace them
  // (primordials.js): a part is made at the first use of what it defines,
  // long after a program may have patched `Array.from` or `Map`.
  let primordials = host.primordials, bind = Function.prototype.bind;
  primordials.uncurryThis = bind.bind(Function.prototype.call);
  primordials.PromiseReject = Promise.reject.bind(Promise);
  primordials.PromiseResolve = Promise.resolve.bind(Promise);
  let parts = Object.create(null);
  function part(name) {
    return (parts[name] ||= host.load(name)(host, nativeSetTimeout));
  }
  // The parts as the globals have them, for the parts and builtins that
  // share one (node:events and node:stream use web_events's classes).
  host.part = part;
  // Node's non-enumerable globals among these.
  let hiddenNames = new Set([
    "process", "Buffer", "URL", "URLSearchParams",
    "Event", "EventTarget", "CustomEvent", "AbortController", "AbortSignal", "DOMException",
  ]);
  let hidden = (name) => hiddenNames.has(name);
  // Names of globals that the main script declares for itself (strings of
  // words): with `var` or `function`, which leaves no global of the name to
  // define, and with `let`, `const` or `class`. `host.outer` gives what the
  // files it loads are to have by the name.
  let outer = { __proto__: null };
  vars = vars ? vars.split(" ") : [];
  lexicals = lexicals ? lexicals.split(" ") : [];
  host.outer = (name) => outer[name]();
  function ownVar(name, make) {
    if (vars.includes(name)) {
      G[name] = undefined;
      outer[name] = make;
      return true;
    }
    if (lexicals.includes(name)) outer[name] = () => G[name];
    return false;
  }
  function settle(name, value) {
    defineProperty(G, name, { value, writable: true, configurable: true, enumerable: !hidden(name) });
    return value;
  }
  function lazy(name, from, make = () => part(from)[name]) {
    if (ownVar(name, make)) return;
    defineProperty(G, name, {
      configurable: true,
      enumerable: !hidden(name),
      get() { return settle(name, make()); },
      set(v) { settle(name, v); },
    });
  }
  for (let name of ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "setImmediate", "clearImmediate", "queueMicrotask"]) {
    lazy(name, "timers");
  }
  lazy("structuredClone", "clone");
  lazy("URL", "url_whatwg");
  lazy("URLSearchParams", "url_whatwg");
  for (let name of ["Event", "EventTarget", "CustomEvent", "AbortController", "AbortSignal", "DOMException"]) {
    lazy(name, "web_events");
  }
  lazy("process", "process");
  for (let name of ["Buffer", "atob", "btoa"]) {
    lazy(name, null, () => host.cjs().builtin("buffer")[name]);
  }
  if (!ownVar("global", () => G)) settle("global", G);
  // A script is a CommonJS module of its own: `require` and the rest are
  // its, made on first use (a module has none, as in Node).
  if (script) {
    let main;
    let cjs = () => (main ||= host.cjs().main(host.argv()[1] || "[stdin]"));
    let bindings = {
      require: () => cjs().require,
      module: () => cjs().module,
      exports: () => cjs().module.exports,
      __filename: () => cjs().filename,
      __dirname: () => cjs().dirname,
    };
    for (let name of Object.keys(bindings)) {
      // A `var` of a parameter's name starts out as the parameter.
      if (vars.includes(name)) G[name] = bindings[name]();
      // Whether it is the script's alone, and not a global that the program
      // made of the name (`globalThis.require = ...`).
      outer[name] = () => true;
      if (vars.includes(name) || lexicals.includes(name)) continue;
      // `require` stays an accessor: a program may well make a global of it
      // for the modules it loads, which a data property would not tell.
      let get = name === "require" ? bindings.require : () => settleHidden(name, bindings[name]());
      outer[name] = () => {
        let now = primordials.ObjectGetOwnPropertyDescriptor(G, name);
        if (now === undefined) return true;
        return now.get ? now.get === get : name !== "require" && now.value === bindings[name]();
      };
      defineProperty(G, name, { configurable: true, enumerable: false, get, set(v) { settleHidden(name, v); } });
    }
  }
  function settleHidden(name, value) {
    defineProperty(G, name, { value, writable: true, configurable: true, enumerable: false });
    return value;
  }
})
