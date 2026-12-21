# Reusing selectors during Defuddle extraction

This experiment changes the private selector adapter in a **copy** of the
pinned LinkeDOM ESM package. It works on both ZIPP and Node.js. The normal
`bench/apps` runner, installed packages and ZIPP runtime stay unchanged.
Keep these results separate from stock application scores.

## Results on the benchmark article

On Windows x64, ZIPP `f0faf7ea` and Node.js 24.19.0 produced these warm
times in two runs of 12 blocks with 48 warm conversions per process.
Each cell is the median of 24 process medians in milliseconds.

| Runtime | Stock | Parsed | Compiled |
|---|---:|---:|---:|
| ZIPP | 26.59 | 27.23 | 20.73 |
| Node.js | 24.00 | 22.28 | 20.48 |

The compiled cache hit 3,829 times in 4,031 preparations per article.
ZIPP took 20.5% less time than its stock configuration and 1.8% more time
than Node with the same cache, using median paired changes. Reusing parsed
tokens still required copying and compiling them. It gave no clear
end-to-end improvement on ZIPP. This page has 48 similar sections, so
shorter or more varied pages can see fewer hits and smaller savings.

## Run the comparison

Use Python 3.9+, Node.js and a release build of ZIPP. Run `npm ci` in
`bench/apps` if the pinned dependencies are missing. From the repository root
on Windows, run

```sh
python bench/apps/selector-reuse/compare.py --zipp target/release/zipp.exe --check
python bench/apps/selector-reuse/compare.py --zipp target/release/zipp.exe --reps 12 --iters 48 --json target/selector-reuse.json
```

Use `--node` to select another Node executable. Each command creates fresh
temporary projects and compares DOM observations and complete Defuddle
Markdown against stock Node. The check command also instruments the caches,
checks predicate identity, document and mode isolation, fallback and
eviction, and prints the actual hit counts for one article.

Timing runs omit instrumentation. Each block launches six fresh processes,
one for each mode on each runtime. The order rotates and reverses over 12
blocks. The original harness rebuilds the document for every conversion and
checks every warm answer against the first. The table gives the median of
process medians in milliseconds and the median paired time change against
the same runtime's stock result. Negative changes mean less time. JSON also
includes first calls, individual warm times and executable and output hashes.

## Try it on other HTML

Give the preparer a new output directory outside `node_modules`. It copies
the project dependencies and checks the reviewed LinkeDOM adapter hash,
dependency versions and resolution layout. It refuses to overwrite a project.

```sh
python bench/apps/selector-reuse/prepare.py target/defuddle-reuse --mode compiled
target/release/zipp.exe run target/defuddle-reuse/run.mjs defuddle 48
```

From an ESM file in the generated directory, use

```js
import { toMarkdown } from './extract.mjs';
const html = '<article><h1>Lab notes</h1><p>We ran the experiment twice.</p></article>';
console.log(await toMarkdown(html, 'https://example.com/notes'));
```

## What the three modes do

* **stock** uses the unmodified packages.
* **parsed** saves private token trees. The compiler sorts rules and writes
  normalized attribute names into tokens. Each compilation therefore gets
  fresh groups and token copies, even on a hit.
* **compiled** saves a successful private predicate. The predicate runs
  against the current DOM for each query. Traversal, attribute reads and
  result allocation still happen every time. No DOM results are cached.

Each document has independent caches for `matches` and for the non-strict
queries (`closest`, `querySelector`, `querySelectorAll`). Weak keys let
documents be collected. Each partition holds at most 32 exact strings,
clears on overflow and skips strings longer than 256 UTF-16 code units.
Failures never create entries.

Only context-free HTML selectors made entirely of unnamespaced tag,
universal and attribute tokens qualify. That includes IDs, classes,
compounds and comma lists. All other forms use normal compilation.
In particular, LinkeDOM passes context even for `[title=":scope"]`.
Descendant and pseudo rules such as `:has()` can retain stale answers
after mutation. The adapter excludes these even inside a selector list.
Caller-provided functions and token arrays retain their original behavior.

Use this only in a trusted environment with the pinned libraries, standard
built-ins and option prototypes, and normal LinkeDOM receivers. The extra
`ownerDocument` read can be observable through a getter or proxy. Skipping
parser calls can change legacy RegExp statics such as `RegExp.lastMatch`,
or be visible through patched intrinsics. Keep the adapter private to the
prepared project. General JavaScript calls and public `css-select.compile`
can expose those effects and function identity to callers.
