import { LiveExamples } from './LiveExamples'
import { useScratchpad } from './useScratchpad'
import { introSamples } from './introSamples'
import { EMBED_RELEASE, ENGINES, RELEASE_TAG_URL, formatMegabytes } from './embed-data.mjs'
import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { formatCount, useRepoStats, type RepoStats } from './repoStats'
import { ProjectShowcase } from './Experience'
import { RepositoryActivity } from './RepositoryActivity'
import { ProjectPlayground } from './ProjectPlayground'
import { EmbedSection } from './EmbedSection'
import { BenchmarkSection } from './BenchmarkSection'
import { jsScripts, jsVersion, jsWins } from './RuntimeChart'
import { test262Summary } from './repoData'

const GITHUB_URL = 'https://github.com/f2i-com/zipp.org'
const F2I_URL = 'https://f2i.com'
const DOCS_URL = '/javascript-engine/'
const EMBEDDING_URL = '/embedding/'
const SANDBOX_PLAYGROUND_URL = '/sandbox/playground/'
const LANGUAGES_URL = `${GITHUB_URL}/blob/main/docs/LANGUAGES.md`
const RELEASE_URL = `${GITHUB_URL}/releases/latest`
const RELEASES_URL = `${GITHUB_URL}/releases`
/** The static documentation pages (rendered from site/content.json), with anchor text that names the destination. */
const DOC_LINKS = [
  { href: '/javascript-engine/', title: 'JavaScript engine', text: 'What Zipp is, the language it implements, and how to run it.' },
  { href: '/architecture/', title: 'JavaScript engine architecture', text: 'Modular C-ABI v2 plugin VM, NaN-boxed values, Tier O optimizing JIT and nursery GC.' },
  { href: '/test262/', title: 'Test262 conformance', text: '96,564 executions of the pinned corpus, the one expected failure, and the CI gate.' },
  { href: '/benchmarks/', title: 'Zipp benchmarks', text: 'Compare ZIPP with Node.js, Bun, Deno, QuickJS, PHP and CPython on Windows.' },
  { href: '/python/', title: 'Python frontend', text: 'Python 3.13 compiled to the same register bytecode, natively or in the browser.' },
  { href: '/php/', title: 'PHP 8.x frontend', text: 'Run PHP scripts and Composer projects or handle web requests with PhpApp in WebAssembly.' },
  { href: '/rust/', title: 'Rust frontend', text: 'Rust scripts, multi-file Cargo projects, #[test], Axum/SQLx backends and browser WASM.' },
  { href: '/wasm/', title: 'WebAssembly runtime', text: 'The persistent, interpreter-only browser sandbox and every one of its limits.' },
  { href: '/webgpu/', title: 'GPU compute', text: 'Float32 graphs on WebGPU, WebGL2, WASM kernels, or native wgpu via zipp_plugin_gpu.' },
  { href: '/embedding/', title: 'Embedding guide', text: 'The Rust embed API, the browser Engine class, and the CLI as a host.' },
  { href: '/sandbox/', title: 'Sandboxing untrusted code', text: 'Three execution profiles, their guarantees, and their non-guarantees.' },
  { href: SANDBOX_PLAYGROUND_URL, title: 'Sandbox playground', text: 'Run JavaScript in a default-deny sandbox, with a switch for every permission and limit.' },
  { href: '/container-demo/', title: 'Live FormLogic container', text: 'Run real FormLogic SoftN PHP 8 + SQLite apps inside isolated ZIPP WASM Workers.' },
  { href: '/comparisons/', title: 'Compared with QuickJS, Boa and V8', text: 'Where each engine is the better choice, stated fairly.' },
  { href: '/articles/', title: 'Technical articles', text: 'Read about the implementation of the VM, the JIT and the language frontends.' },
  // A dated snapshot: the figures the /journey/ page itself states (tests/site.test.mjs checks they agree).
  { href: '/journey/', title: 'The Zipp story', text: '3,346 commits in 180 days, to 24 November 2026, told in ten acts with the mistakes left in.' },
  { href: '/journal/', title: 'Engineering journal', text: 'Dated entries with commit links, searchable, with an RSS feed.' },
]

/** Selectors whose matches fade and rise into view as the reader scrolls. */
const REVEAL_SELECTORS = [
  '.playground-heading > *',
  '.section-heading > *',
  '.use-case-card',
  '.container-pillars > article',
  '.controls-copy > *',
  '.code-window',
  '.benchmark-heading > *',
  '.benchmark-summary > article',
  '.reading-guide > article',
  '.methodology-note',
  '.release-strip',
  '.pipeline li',
  '.runtime-grid > article',
  '.quickstart-copy',
  '.terminal-block',
  '.closing-cta > *',
].join(', ')

/**
 * Reveal-on-scroll: every element matched by REVEAL_SELECTORS starts hidden
 * (`.reveal`) and gets `.is-in` when it approaches the viewport, staggered by
 * its position among its siblings. Readers who prefer reduced motion, and
 * browsers without IntersectionObserver, see everything immediately.
 */
function useReveal() {
  useEffect(() => {
    const reduce = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    if (reduce || typeof IntersectionObserver === 'undefined') return
    const nodes = Array.from(document.querySelectorAll<HTMLElement>(REVEAL_SELECTORS))
    const viewH = window.innerHeight || 900
    for (const node of nodes) {
      const siblings = node.parentElement ? Array.from(node.parentElement.children) : [node]
      const index = Math.max(0, siblings.indexOf(node))
      node.style.setProperty('--reveal-delay', `${Math.min(index, 7) * 55}ms`)
      node.classList.add('reveal')
      if (node.getBoundingClientRect().top < viewH + 60) {
        node.classList.add('is-in')
      }
    }
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            entry.target.classList.add('is-in')
            observer.unobserve(entry.target)
          }
        }
      },
      { rootMargin: '80px 0px 80px 0px', threshold: 0.01 },
    )
    for (const node of nodes) {
      if (!node.classList.contains('is-in')) observer.observe(node)
    }
    return () => observer.disconnect()
  }, [])
}

/**
 * Browsers resolve an initial URL fragment before React has mounted the target.
 * Re-run that one fragment alignment after the committed layout exists so a
 * direct `https://zipp.org/#playground` visit lands on the playground reliably.
 * Later in-page links keep the browser's native hash and smooth-scroll behavior.
 */
function useInitialHashNavigation() {
  useEffect(() => {
    const hash = window.location.hash
    if (hash.length < 2) return

    let targetId: string
    try {
      targetId = decodeURIComponent(hash.slice(1))
    } catch {
      return
    }

    let firstFrame = 0
    let secondFrame = 0
    firstFrame = window.requestAnimationFrame(() => {
      secondFrame = window.requestAnimationFrame(() => {
        if (window.location.hash !== hash) return
        document.getElementById(targetId)?.scrollIntoView({ block: 'start', behavior: 'instant' })
      })
    })

    return () => {
      window.cancelAnimationFrame(firstFrame)
      window.cancelAnimationFrame(secondFrame)
    }
  }, [])
}

/**
 * Cursor spotlight: cards expose `--mx`/`--my` so a radial highlight follows
 * the pointer across their surface (see `.spot` in styles.css). Touch and
 * reduced-motion readers get the plain card.
 */
function useSpotlight() {
  useEffect(() => {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return
    if (window.matchMedia?.('(hover: none)').matches) return
    const selector = '.use-case-card, .container-pillars > article, .runtime-grid > article, .reading-guide article, .sandbox-card, .code-window, .benchmark-summary > article, .control-list article'
    const cards = Array.from(document.querySelectorAll<HTMLElement>(selector))
    for (const card of cards) card.classList.add('spot')
    const onMove = (event: PointerEvent) => {
      const card = (event.target as HTMLElement | null)?.closest<HTMLElement>('.spot')
      if (!card) return
      const rect = card.getBoundingClientRect()
      card.style.setProperty('--mx', `${event.clientX - rect.left}px`)
      card.style.setProperty('--my', `${event.clientY - rect.top}px`)
    }
    document.addEventListener('pointermove', onMove, { passive: true })
    return () => document.removeEventListener('pointermove', onMove)
  }, [])
}

function StarIcon() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true" className="star-icon">
      <path d="M8 1.5l1.9 4.1 4.4.5-3.3 3 .9 4.4L8 11.3l-3.9 2.2.9-4.4-3.3-3 4.4-.5z" />
    </svg>
  )
}

// The Test262 figure is read from the README at `sourceCommit`; docs/CORRECTNESS.md
// at the same commit is where the repository explains it (the README's own
// correctness section moved there).
function ConformanceLink({ stats }: { stats: RepoStats }) {
  const result = test262Summary(stats)
  return <a href={`${GITHUB_URL}/blob/${stats.sourceCommit ?? 'main'}/docs/CORRECTNESS.md`} target="_blank" rel="noreferrer" title={result?.detail}>{result?.label.split(' ')[0] ?? 'Test262'}</a>
}

const playgroundExample = `const orders = [
  { id: "A-104", total: 48 },
  { id: "B-208", total: 73 },
  { id: "C-512", total: 29 },
];

const summary = orders
  .filter((order) => order.total >= 40)
  .map((order) => order.id + ": $" + order.total)
  .join(" | ");

console.log("priority orders", summary);
console.log("total", orders.reduce((sum, order) => sum + order.total, 0));`

type PlaygroundExample = { id: string; title: string; blurb: string; source: string }

// Samples for the browser playground. The heavier ones are sized so the
// interpreter-only WASM build finishes each well inside the 2.5 s deadline and
// the sandbox's instruction budget: the point is to show a real amount of work
// completing quickly, not to hit the limits.
const playgroundExamples: PlaygroundExample[] = [
  { id: 'adventure', title: 'A story in a sandbox', blurb: 'Random heroes, branching encounters, and a seed to replay.', source: `// A standalone ZIPP JavaScript sandbox demo.
// The playground passes a fresh STORY_SEED from browser crypto on each run.
// Replace STORY_SEED below with a printed number to replay that adventure.
const SEED = typeof STORY_SEED === "number" ? STORY_SEED : 42;
const CHAPTERS = 5; // Try a longer journey!
let state = SEED >>> 0;
const roll = (sides) => {
  state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
  return 1 + Math.floor((state / 4294967296) * sides);
};
const pick = (items) => items[roll(items.length) - 1];

class Adventurer {
  constructor(name, calling) {
    this.name = name;
    this.calling = calling;
    this.spirit = 10;
    this.bag = new Map([["biscuits", 2]]);
    this.places = new Set();
  }
  collect(item) { this.bag.set(item, (this.bag.get(item) || 0) + 1); }
  get title() { return this.name + " the " + this.calling; }
}

const hero = new Adventurer(
  pick(["Moss", "Pip", "Clover", "Wren", "Juniper"]),
  pick(["mapmaker", "cloud collector", "reluctant wizard", "mushroom knight"])
);
const quest = pick(["find the missing moon", "deliver a letter to tomorrow", "wake the sleeping sea"]);
const places = ["Whispering Woods", "Clockwork Marsh", "Lantern Library", "Upside-Down Orchard", "Glass Mountain"];
const weather = ["under a violet sky", "as warm snow falls", "beneath two tiny suns", "in a rain of golden leaves"];
const encounters = [
  { who: "a fox selling borrowed dreams", gift: "bottled dream", good: "trades a dream for a terrible joke", bad: "insists on a riddle with no answer" },
  { who: "a bridge that has forgotten its name", gift: "silver compass", good: "remembers its name when you sing", bad: "sends you on a very long detour" },
  { who: "a dragon the size of a teacup", gift: "dragon ember", good: "shares a spark and a secret", bad: "sneezes sparks into your boots" },
  { who: "a librarian made of autumn leaves", gift: "tomorrow's map", good: "lends you a page from the future", bad: "assigns you three hours of shelving" },
  { who: "an extremely dramatic moon", gift: "moon fragment", good: "applauds your courage and offers a fragment", bad: "demands an encore of your worst memory" },
];

const journal = [];
console.log("THE LITTLE CHRONICLES / seed " + SEED);
console.log(hero.title + " sets out to " + quest + ".\\n");

for (let chapter = 1; chapter <= CHAPTERS && hero.spirit > 0; chapter++) {
  const place = pick(places);
  const encounter = pick(encounters);
  const luck = roll(20);
  hero.places.add(place);
  const success = luck >= 8;
  const twist = success ? encounter.good : encounter.bad;
  if (success) hero.collect(encounter.gift);
  else hero.spirit = Math.max(0, hero.spirit - roll(4));
  const line = "Chapter " + chapter + ": " + place + "\\n"
    + "Arriving " + pick(weather) + ", " + hero.name + " meets " + encounter.who + ".\\n"
    + "The stranger " + twist + ". "
    + (success ? "A keepsake joins the collection." : "Spirit remaining: " + hero.spirit + "/10.");
  journal.push({ chapter, place, luck, success });
  console.log(line + "\\n");
}

const treasures = [...hero.bag.keys()].filter(item => item !== "biscuits");
const ending = hero.spirit === 0
  ? "The quest can wait. A warm hearth and a new friend are adventure enough."
  : treasures.length >= 3
    ? "The keepsakes glow together. The impossible quest suddenly seems possible."
    : "The road bends toward home. Some stories need a second journey.";
console.log("EPILOGUE\\n" + ending);
console.log("Satchel: " + [...hero.bag].map(([item, n]) => n + " " + item).join(", "));
console.log("\\nSAVE GAME " + JSON.stringify({
  seed: SEED, hero: hero.title, spirit: hero.spirit,
  uniquePlaces: hero.places.size,
  luckyEncounters: journal.filter(entry => entry.success).length,
  chapters: journal.length
}));` },
  ...introSamples,
  { id: 'orders', title: 'Orders summary', blurb: 'Array pipeline over a few records', source: playgroundExample },
  { id: 'sieve', title: 'Prime sieve', blurb: '1,000,000 numbers, a Uint8Array and two nested loops', source: `// Sieve of Eratosthenes: count the primes below one million.
const limit = 1_000_000;
const composite = new Uint8Array(limit + 1);
let count = 0;
for (let n = 2; n <= limit; n++) {
  if (composite[n]) continue;
  count++;
  for (let m = n * n; m <= limit; m += n) composite[m] = 1;
}
console.log("primes below", limit, "=", count);` },
  { id: 'mandel', title: 'Mandelbrot', blurb: '22,000 cells of complex arithmetic, drawn as a 44 x 20 picture', source: `// Mandelbrot set: 22,000 cells of complex arithmetic (up to 200 iterations
// each), then a 44 x 20 picture of the result.
const cols = 220, rows = 100, maxIter = 200;
const shades = " .:-=+*#%@";
let inside = 0;
const picture = [];
for (let y = 0; y < rows; y++) {
  let line = "";
  for (let x = 0; x < cols; x++) {
    const cr = -2.05 + (x / cols) * 2.8, ci = -1.15 + (y / rows) * 2.3;
    let zr = 0, zi = 0, i = 0;
    while (i < maxIter && zr * zr + zi * zi < 4) {
      const t = zr * zr - zi * zi + cr;
      zi = 2 * zr * zi + ci;
      zr = t;
      i++;
    }
    if (i === maxIter) inside++;
    if (y % 5 === 2 && x % 5 === 2) {
      line += i === maxIter ? "@" : shades[Math.min(shades.length - 2, Math.floor(Math.log2(i + 1) * 1.3))];
    }
  }
  if (line) picture.push(line);
}
console.log(picture.join("\\n"));
console.log("cells inside the set:", inside, "of", cols * rows);` },
  { id: 'sort', title: 'Sort 100k numbers', blurb: 'three sorts of the same data, checked against each other', source: `// Sort 100,000 pseudo-random numbers three ways and check the results agree.
let seed = 12345;
const next = () => (seed = (seed * 1664525 + 1013904223) >>> 0);
const size = 100_000;
const data = Array.from({ length: size }, () => next() % 1_000_000);
const builtin = data.slice().sort((a, b) => a - b);
function quicksort(a, lo, hi) {
  while (lo < hi) {
    const p = a[(lo + hi) >> 1]; let i = lo, j = hi;
    while (i <= j) { while (a[i] < p) i++; while (a[j] > p) j--; if (i <= j) { const t = a[i]; a[i] = a[j]; a[j] = t; i++; j--; } }
    if (j - lo < hi - i) { quicksort(a, lo, j); lo = i; } else { quicksort(a, i, hi); hi = j; }
  }
}
const quick = data.slice(); quicksort(quick, 0, quick.length - 1);
const typed = Float64Array.from(data).sort();
let agree = true;
for (let i = 0; i < size; i += 997) if (builtin[i] !== quick[i] || quick[i] !== typed[i]) agree = false;
console.log("sorted", size, "numbers · min", builtin[0], "· max", builtin[size - 1], "· all three agree:", agree);` },
  { id: 'json', title: 'JSON round trip', blurb: '40,000 records stringified, parsed back and aggregated', source: `// Build 40,000 records, round-trip them through JSON, and aggregate by region.
const regions = ["north", "south", "east", "west"];
const records = [];
for (let i = 0; i < 40_000; i++) {
  records.push({ id: i, region: regions[i & 3], amount: (i * 7919) % 1000 / 10, tags: ["t" + (i % 13), "k" + (i % 7)], active: i % 3 === 0 });
}
const text = JSON.stringify(records);
const parsed = JSON.parse(text);
const totals = new Map();
for (const r of parsed) totals.set(r.region, (totals.get(r.region) ?? 0) + (r.active ? r.amount : 0));
console.log("payload", (text.length / 1024).toFixed(0), "KiB ·", parsed.length, "records");
for (const [region, total] of totals) console.log(region.padEnd(6), total.toFixed(1));` },
  { id: 'fib', title: 'Recursion & closures', blurb: '630,000 recursive calls, memoisation, 200,000 closure calls', source: `// Recursion and closures: naive fibonacci(27), then the same with memoisation.
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
const memo = new Map();
const fastFib = (n) => { if (n < 2) return n; if (memo.has(n)) return memo.get(n); const v = fastFib(n - 1) + fastFib(n - 2); memo.set(n, v); return v; };
console.log("fib(27) by brute force  =", fib(27), "(≈ 630k calls)");
console.log("fib(90) with memoisation =", fastFib(90));
const counter = (() => { let n = 0; return () => ++n; })();
for (let i = 0; i < 200_000; i++) counter();
console.log("closure called 200,000 times, counter =", counter());` },
  { id: 'text', title: 'Text processing', blurb: 'a 260 KB document tokenised with a global regex and ranked', source: `// Text processing: generate a 260 KB document, tokenise it with a global
// regex, rank the words, and build a frequency table.
const words = ["zipp", "engine", "rust", "sandbox", "script", "fast", "host", "plugin", "rule", "workflow", "browser", "wasm"];
const parts = [];
for (let i = 0; i < 40_000; i++) parts.push(words[(i * 31 + (i >> 3)) % words.length] + (i % 11 === 10 ? ".\\n" : " "));
const doc = parts.join("");
const tokens = doc.toLowerCase().match(/[a-z]+/g);
const counts = new Map();
for (const token of tokens) counts.set(token, (counts.get(token) ?? 0) + 1);
const top = [...counts.entries()].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
console.log("characters", doc.length, "· tokens", tokens.length, "· distinct", counts.size, "· lines", doc.split("\\n").length);
for (const [w, n] of top) console.log(w.padEnd(10), String(n).padStart(6), "#".repeat(Math.round(n / 250)));` },
]

const installCommands = `git clone https://github.com/f2i-com/zipp.org.git zipp
cd zipp
cargo build --locked --release
./target/release/zipp js examples/hello.js`

const sandboxCode = `let mut script = compile_script(user_code)?;

// Build zipp-vm with features = ["instrument"]
script.set_limits(5_000_000, Some(abort));
script.set_heap_limit(32 * 1024 * 1024);
script.set_host_call(Box::new(allowed_calls));

script.run_init()?;
script.call_slot(on_event, &[event])?;`

const useCases = [
  {
    number: '01',
    eyebrow: 'User-authored code',
    title: 'Sandbox-oriented scripts',
    copy: 'Run customer rules inside a VM built for bounded execution. Add instruction budgets, a host-driven abort flag, and an approximate heap ceiling when you enable instrumentation.',
    tags: ['Step budgets', 'Abort signal', 'Heap indicator'],
  },
  {
    number: '02',
    eyebrow: 'Extensibility',
    title: 'Plugin runtimes',
    copy: 'Keep one VM alive, discover stable global slots, and call plugin functions without recompiling. Scripts only reach the host capabilities you deliberately install.',
    tags: ['Persistent state', 'Slot calls', 'Host bridge'],
  },
  {
    number: '03',
    eyebrow: 'Product logic',
    title: 'Rules and workflows',
    copy: 'Move scoring, transforms, policy, and workflow steps out of release cycles. JavaScript stays familiar while your Rust host owns data, side effects, and lifecycle.',
    tags: ['Rules', 'Transforms', 'Automation'],
  },
  {
    number: '04',
    eyebrow: 'Everywhere else',
    title: 'CLI and browser hosts',
    copy: 'Use the fast-starting native binary for trusted jobs, or bring a persistent interpreter to browser hosts through the wasm-bindgen package.',
    tags: ['Native CLI', 'WASM', 'Browser events'],
  },
]

const controls = [
  {
    number: '01',
    title: 'Capabilities start closed',
    copy: 'The host-call bridge is inert until your embedder installs it. Embedded scripts get no ambient Node, Bun, Deno, filesystem, or network API.',
  },
  {
    number: '02',
    title: 'Meter and interrupt',
    copy: 'Optional instrumentation charges matching bytecode units, polls a host abort flag, and reports work used. On x86-64 it stays consistent across interpreter and JIT execution.',
  },
  {
    number: '03',
    title: 'Keep state, not recompiles',
    copy: 'Compile once, run initialization, exchange structured data, call stable function slots, and pump microtasks for the life of the host.',
  },
]

const pipeline = [
  ['01', 'Source', 'JS, TS, Python, PHP, Rust, Lua'],
  ['02', 'Front end', 'Modular C-ABI v2 plugins'],
  ['03', 'Bytecode', 'Shared ZBC register VM'],
  ['04', 'Hot code', 'x86-64 and Linux ARM64 JIT'],
]

function ArrowIcon() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true">
      <path d="M4 12 12 4M6 4h6v6" />
    </svg>
  )
}

function Brand() {
  const gradientId = `zipp-bolt-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`

  return (
    <span className="brand-lockup">
      <svg className="brand-symbol" viewBox="0 0 142 208" aria-hidden="true">
        <defs>
          <linearGradient id={gradientId} x1="0" y1="0" x2="1" y2="1">
            <stop offset="0" stopColor="#c4b5fd" />
            <stop offset="0.5" stopColor="#7c3aed" />
            <stop offset="1" stopColor="#22d3ee" />
          </linearGradient>
        </defs>
        <path d="M92 0 0 122h58l-25 86L142 69h-62z" fill={`url(#${gradientId})`} />
      </svg>
      <span>ZIPP</span>
    </span>
  )
}

function ExternalLink({ className, href, children }: { className?: string; href: string; children: ReactNode }) {
  return (
    <a className={className} href={href} target="_blank" rel="noreferrer">
      {children}
      <ArrowIcon />
    </a>
  )
}

function Playground() {
  const [exampleId, setExampleId] = useState(playgroundExamples[0].id)
  const [source, setSource] = useState(playgroundExamples[0].source)
  const { output, status, statusLabel, runSource, reset, warmOnIntent } = useScratchpad(source, exampleId)

  const selectExample = (id: string) => {
    const example = playgroundExamples.find(candidate => candidate.id === id)
    if (!example) return
    reset()
    setExampleId(id)
    setSource(example.source)
  }
  const resetSource = () => selectExample(exampleId)

  return (
    <section className="playground-section" id="javascript-scratchpad" onPointerEnter={warmOnIntent} onTouchStart={warmOnIntent} onFocus={warmOnIntent}>
      <div className="playground-heading">
        <div>
          <p className="section-kicker">JavaScript scratchpad</p>
          <h2>Your code.<br />ZIPP’s sandbox.</h2>
        </div>
        <p>
          Generate a little adventure, find a million primes, or bring your own idea. Pick a sample,
          change the code, and hit Run. This is the real ZIPP WASM engine executing
          JavaScript inside your browser — with a sandbox of its own.
        </p>
      </div>

      <div className="example-picker" role="group" aria-label="Choose an example">
        {playgroundExamples.map((example) => (
          <button
            key={example.id}
            type="button"
            aria-pressed={example.id === exampleId}
            className={example.id === exampleId ? 'active' : ''}
            onClick={() => selectExample(example.id)}
          >
            <strong>{example.title}</strong>
            <span>{example.blurb}</span>
          </button>
        ))}
      </div>

      <div className="playground-shell">
        <div className="playground-pane playground-editor-pane">
          <div className="playground-toolbar">
            <div>
              <span className="terminal-dots" aria-hidden="true"><i /><i /><i /></span>
              <span>{exampleId}.js</span>
            </div>
            <span className={`playground-status status-${status}`}><i />{statusLabel}</span>
          </div>
          <label className="sr-only" htmlFor="playground-source">JavaScript source</label>
          <textarea
            id="playground-source"
            value={source}
            spellCheck={false}
            onChange={(event) => setSource(event.target.value)}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
                event.preventDefault()
                runSource()
              }
            }}
          />
          <div className="playground-actions">
            <button className="button playground-run" type="button" onClick={runSource} disabled={status === 'loading' || status === 'running'}>
              {status === 'loading' ? 'Loading…' : status === 'running' ? 'Running…' : '▶ Run with ZIPP'}
              <span aria-hidden="true">Ctrl/⌘ + Enter</span>
            </button>
            <button className="playground-reset" type="button" onClick={resetSource}>Reset example</button>
          </div>
        </div>

        <div className="playground-pane playground-output-pane">
          <div className="playground-toolbar">
            <div><span className="output-mark" aria-hidden="true">›_</span><span>Console output</span></div>
            <span>WASM · safe-sandbox</span>
          </div>
          <pre tabIndex={0} aria-live="polite" aria-label="Zipp console output"><code>{output}</code></pre>
          <div className="playground-boundary">
            <span><i />50m instruction lifetime cap</span>
            <span><i />512 MiB VM heap ceiling</span>
            <span><i />6 s host deadline</span>
          </div>
        </div>
      </div>
      <p className="playground-build-note">Bundled engine: <a href={RELEASE_TAG_URL} target="_blank" rel="noreferrer">ZIPP WASM v{EMBED_RELEASE}</a>. Each run uses a disposable Worker with a host-enforced deadline. Repository updates do not swap the engine underneath your code.</p>
      <p className="playground-build-note">This scratchpad loads the engine’s internal two-file packaging. To put ZIPP in your own page, use <code>zipp.mjs</code> and one <code>.wasm</code>: see <a href="#embed">Embed ZIPP on your site</a>.</p>
    </section>
  )
}

function App() {
  const [classicOpen, setClassicOpen] = useState(false)
  const [copyState, setCopyState] = useState<'idle' | 'copied' | 'error'>('idle')
  const [menuOpen, setMenuOpen] = useState(false)
  const [scrolled, setScrolled] = useState(false)
  const resetTimer = useRef<number | undefined>(undefined)
  const { stats, status: repoStatus, refreshing, refresh } = useRepoStats()
  useReveal()
  useSpotlight()
  useInitialHashNavigation()

  useEffect(() => {
    const onScroll = () => setScrolled(window.scrollY > 12)
    onScroll()
    window.addEventListener('scroll', onScroll, { passive: true })
    return () => window.removeEventListener('scroll', onScroll)
  }, [])

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setMenuOpen(false)
    }

    window.addEventListener('keydown', handleKeyDown)
    return () => {
      window.removeEventListener('keydown', handleKeyDown)
      window.clearTimeout(resetTimer.current)
    }
  }, [])

  const copyInstall = async () => {
    try {
      await navigator.clipboard.writeText(installCommands)
      setCopyState('copied')
    } catch {
      setCopyState('error')
    }
    window.clearTimeout(resetTimer.current)
    resetTimer.current = window.setTimeout(() => setCopyState('idle'), 2200)
  }

  const closeMenu = () => setMenuOpen(false)

  return (
    <div className="site-shell">
      <a className="skip-link" href="#main-content">Skip to content</a>

      <header className={`site-header ${scrolled ? 'scrolled' : ''}`}>
        <a className="brand" href="#top" aria-label="Zipp home" onClick={closeMenu}>
          <Brand />
        </a>

        <button
          className="menu-button"
          type="button"
          aria-label="Toggle navigation"
          aria-expanded={menuOpen}
          aria-controls="primary-navigation"
          onClick={() => setMenuOpen((open) => !open)}
        >
          <span />
          <span />
        </button>

        <nav className={`nav-links ${menuOpen ? 'nav-open' : ''}`} id="primary-navigation" aria-label="Primary navigation">
          <a href="#playground" onClick={closeMenu}>Playground</a>
          <a href="#embed" onClick={closeMenu}>Embed</a>
          <a href="#benchmarks" onClick={closeMenu}>Benchmarks</a>
          <a href="#docs" onClick={closeMenu}>Docs</a>
          <a href="/journal/">Journal</a>
          <a className="nav-star" href={GITHUB_URL} target="_blank" rel="noreferrer" onClick={closeMenu}>
            <StarIcon /> Star on GitHub{stats?.stars ? ` · ${formatCount(stats.stars)}` : ''}
          </a>
        </nav>

        <a className="header-cta star-cta" href={GITHUB_URL} target="_blank" rel="noreferrer" aria-label="Star Zipp on GitHub">
          <StarIcon />
          <span>Star</span>
          {stats?.stars ? <b>{formatCount(stats.stars)}</b> : null}
        </a>
      </header>

      <main id="main-content">
        <section className="hero section-wrap" id="top">
          <svg className="wave-grid" aria-hidden="true" viewBox="0 0 1000 520" preserveAspectRatio="none">
            {Array.from({ length: 30 }, (_, i) => (
              <path key={i} d={`M0 ${345 + i * 5} C330 ${550 - i * 12}, 390 ${-40 + i * 17}, 640 ${207 + i * 6} S930 ${420 - i * 14}, 1050 ${100 + i * 5}`} />
            ))}
          </svg>
          <div className="hero-copy">
            <a className="version-link" href="/releases/"><span>v{EMBED_RELEASE}</span> Loop and class fixes, faster async code <ArrowIcon /></a>
            <h1>Six languages.<br /><em>One runtime.</em></h1>
            <p className="hero-intro">
              Run JavaScript, TypeScript, Python, PHP, Rust and Lua on a single virtual machine.
              Use the native CLI or embed a sandbox in your app with WebAssembly.
            </p>
            <div className="hero-actions">
              <a className="button button-primary" href="#playground">Try the playground <span aria-hidden="true">↓</span></a>
              <ExternalLink className="button button-secondary" href={RELEASE_TAG_URL}>Download ZIPP</ExternalLink>
            </div>
            <div className="hero-trust">
              <a href={LANGUAGES_URL}>Language support</a>
              <a href="#embed">Embed guide</a>
              <a href={`${GITHUB_URL}/blob/main/LICENSE-APACHE`}>{stats.license ?? 'Apache-2.0'}</a>
            </div>
          </div>
          <LiveExamples />
        </section>

        <section className="release-strip" aria-label="Release highlights">
          <div className="section-wrap">
            <a href="/?bench=javascript&build=release#benchmarks"><strong>{jsWins} of {jsScripts}</strong><span>JS scripts faster than Node.js · v{jsVersion}</span></a>
            <a href="#embed"><strong>{formatMegabytes(ENGINES[0].bytes)}</strong><span>JavaScript Wasm</span></a>
            <a href="#embed"><strong>{formatMegabytes(ENGINES[1].bytes)}</strong><span>JavaScript Lite Wasm</span></a>
            <div><ConformanceLink stats={stats} /><span>Test262 conformance</span></div>
          </div>
        </section>

        <BenchmarkSection />

        <ProjectPlayground />

        <EmbedSection />

        <ProjectShowcase />

        <RepositoryActivity stats={stats} status={repoStatus} refreshing={refreshing} refresh={refresh} />

        <details className="classic-examples section-wrap" onToggle={event => setClassicOpen(event.currentTarget.open)}><summary>More JavaScript examples · stories, charts and algorithms</summary>{classicOpen && <Playground />}</details>

        <section className="use-case-section section-wrap" id="possibilities">
          <div className="section-heading split-heading">
            <div>
              <p className="section-kicker">Built for the edge of trust</p>
              <h2>Put JavaScript where your users already think.</h2>
            </div>
            <p>
              Give product teams a familiar language without handing scripts your whole
              application. Zipp keeps the engine small, the host boundary explicit, and the
              hot path fast.
            </p>
          </div>

          <div className="use-case-grid">
            {useCases.map((useCase) => (
              <article className="use-case-card" key={useCase.number}>
                <div className="card-number">{useCase.number}</div>
                <p className="card-eyebrow">{useCase.eyebrow}</p>
                <h3>{useCase.title}</h3>
                <p>{useCase.copy}</p>
                <div className="tag-row">
                  {useCase.tags.map((tag) => <span key={tag}>{tag}</span>)}
                </div>
              </article>
            ))}
          </div>
        </section>

        <section className="controls-section" id="controls">
          <div className="section-wrap controls-layout">
            <div className="controls-copy">
              <p className="section-kicker">Capability-controlled embedding</p>
              <h2>A script boundary you can reason about.</h2>
              <p className="controls-intro">
                Embedded code cannot wander into your host by accident. Install the calls it
                may make, define the data that crosses, and choose how much work one session gets.
              </p>

              <div className="control-list">
                {controls.map((control) => (
                  <article key={control.number}>
                    <span>{control.number}</span>
                    <div>
                      <h3>{control.title}</h3>
                      <p>{control.copy}</p>
                    </div>
                  </article>
                ))}
              </div>

              <div className="security-note">
                <span aria-hidden="true">!</span>
                <p><strong>One layer, honestly described.</strong> Use the separately resolved, no-JIT <code>zipp-sandbox</code> runner for hostile native code, then add OS/process isolation when the threat model requires it.</p>
              </div>

              <a className="text-link controls-try" href={SANDBOX_PLAYGROUND_URL}>Switch each permission on and off in the sandbox playground<ArrowIcon /></a>
            </div>

            <div className="code-window" aria-label="Rust embedding example">
              <div className="code-window-header">
                <span className="terminal-dots" aria-hidden="true"><i /><i /><i /></span>
                <span>src / sandbox.rs</span>
                <span>Rust</span>
              </div>
              <pre><code>{sandboxCode}</code></pre>
              <div className="code-window-status">
                <span><i /> host surface</span><strong>explicit</strong>
                <span><i /> VM state</span><strong>persistent</strong>
                <span><i /> execution meter</span><strong>enabled</strong>
              </div>
              <a className="text-link" href={EMBEDDING_URL}>Read the embedding guide<ArrowIcon /></a>
            </div>
          </div>
        </section>


        <section className="architecture-section" id="architecture">
          <div className="section-wrap">
            <div className="section-heading split-heading">
              <div>
                <p className="section-kicker">Clean-sheet core</p>
                <h2>Own the path from source to native code.</h2>
              </div>
              <p>
                ZIPP’s parsers, bytecode compilers, register VM, collector, inline caches and native JIT
                live in this repository, shared by every language it runs. No parser or runtime is hiding in the middle.
              </p>
            </div>

            <ol className="pipeline" aria-label="Zipp execution pipeline">
              {pipeline.map(([number, title, detail], index) => (
                <li key={number}>
                  <span>{number}</span>
                  <div><strong>{title}</strong><small>{detail}</small></div>
                  {index < pipeline.length - 1 && <i aria-hidden="true">→</i>}
                </li>
              ))}
            </ol>

            <div className="runtime-grid">
              <article>
                <span className="runtime-platform">Native / x86-64</span>
                <h3>OSR JIT when code gets hot.</h3>
                <p>Start in the interpreter, compile hot loops into native code, and keep optional execution metering consistent across both tiers.</p>
                <div><span>Persistent VM</span><span>Native JIT</span><span>Host controls</span></div>
              </article>
              <article>
                <span className="runtime-platform">Native / Linux ARM64</span>
                <h3>JavaScript JIT on Arm.</h3>
                <p>The Linux ARM64 CLI compiles hot JavaScript functions to machine code. Set <code>ZIPP_A64_JIT=0</code> to compare your workload with the interpreter.</p>
                <div><span>JavaScript</span><span>Native JIT</span><span>Register VM</span></div>
              </article>
              <article>
                <span className="runtime-platform">Browser / wasm32</span>
                <h3>Persistent scripts in the browser.</h3>
                <p>The wasm-bindgen Engine keeps state, calls functions, delivers events, and crosses structured data through a browser host.</p>
                <div><span>Interpreter</span><span>Structured values</span><span>Event bridge</span></div>
              </article>
            </div>
          </div>
        </section>

        <section className="quickstart-section section-wrap" id="quickstart">
          <div className="quickstart-copy">
            <p className="section-kicker">Run it locally</p>
            <h2>Four lines from source to JavaScript.</h2>
            <p>Build the native CLI with stable Rust, run trusted scripts and modules, then move to the embedding API when your host needs a live VM.</p>
            <div className="quickstart-links">
              <a className="text-link" href={EMBEDDING_URL}>Embedding docs<ArrowIcon /></a>
              <ExternalLink className="text-link" href={RELEASE_URL}>Or download the latest CLI</ExternalLink>
              <ExternalLink className="text-link" href={GITHUB_URL}>Browse the source</ExternalLink>
            </div>
          </div>

          <div className="terminal-block">
            <div className="terminal-header">
              <span className="terminal-dots" aria-hidden="true"><i /><i /><i /></span>
              <span>Terminal</span>
              <button type="button" onClick={copyInstall}>{copyState === 'copied' ? 'Copied' : copyState === 'error' ? 'Copy failed' : 'Copy'}</button>
            </div>
            <pre><code>{installCommands}</code></pre>
            <div className="terminal-output"><span>↳</span> hello, world</div>
            <div className="sr-only" role="status" aria-live="polite">
              {copyState === 'copied' ? 'Install commands copied to clipboard.' : copyState === 'error' ? 'Could not copy install commands.' : ''}
            </div>
          </div>
        </section>

        <section className="docs-section section-wrap" id="docs" aria-labelledby="docs-heading">
          <div className="section-heading">
            <p className="section-kicker">Documentation</p>
            <h2 id="docs-heading">Read how it works.</h2>
            <p>Static, linkable pages for every part of the runtime, and a sandbox to try it in.</p>
          </div>
          <div className="docs-grid">
            {DOC_LINKS.map((doc) => (
              <a className="docs-card" key={doc.href} href={doc.href}>
                <strong>{doc.title}</strong>
                <span>{doc.text}</span>
              </a>
            ))}
          </div>
        </section>

        <section className="closing-cta section-wrap">
          <div>
            <p className="section-kicker">Fast. Explicit. Yours to embed.</p>
            <h2>Write JS, Python, PHP or Rust.<br />Explore how it runs.</h2>
            <p className="closing-star-note">
              Zipp is open source and built in the open. If it is useful to you, a star on GitHub is the
              simplest way to help other engineers find it{stats?.stars ? ` — ${formatCount(stats.stars)} already have.` : '.'}
            </p>
          </div>
          <div className="closing-actions">
            <a className="button button-dark star-button" href={GITHUB_URL} target="_blank" rel="noreferrer">
              <StarIcon /> Star Zipp on GitHub
            </a>
            <a className="closing-doc-link" href={DOCS_URL}>Read the docs<ArrowIcon /></a>
            <ExternalLink className="closing-doc-link" href={RELEASES_URL}>All releases</ExternalLink>
          </div>
        </section>
      </main>

      <footer className="site-footer section-wrap">
        <a className="brand" href="#top" aria-label="Back to top"><Brand /></a>
        <p>
          Portable polyglot runtime · JS, TS, Python, PHP, Rust &amp; Lua · one modular VM · part of{' '}
          <a href={F2I_URL} target="_blank" rel="noreferrer">f2i.com</a>
        </p>
        <div>
          <a href={DOCS_URL}>Docs<ArrowIcon /></a>
          <a href="/benchmarks/">Benchmarks<ArrowIcon /></a>
          <a href="/journal/">Journal<ArrowIcon /></a>
          <ExternalLink href={GITHUB_URL}>GitHub</ExternalLink>
          <ExternalLink href={F2I_URL}>f2i.com</ExternalLink>
        </div>
      </footer>
    </div>
  )
}

export default App
