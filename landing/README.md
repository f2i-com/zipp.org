# ZIPP landing page

React + TypeScript, with Vite and a Cloudflare Worker. The landing page introduces
ZIPP, the Zippy Interpreter for Polyglot Programming: a portable polyglot runtime
that runs JavaScript, TypeScript, Python 3.13, PHP 8.x, Rust and Lua 5.4. It embeds the full folder playground and
provides a dedicated `/playground/` route and a `/sandbox/playground/` route.
Existing SoftN/FormLogic container showcases, repository activity, dated native benchmarks
and the optional JavaScript story scratchpad remain available.

## Documentation pages, sitemap and journal feed

`/javascript-engine/`, `/python/`, `/wasm/`, `/webgpu/`, `/test262/`, `/benchmarks/`,
`/architecture/`, `/embedding/`, `/sandbox/`, `/comparisons/`, `/releases/`,
`/journey/`, `/articles/…` and `/journal/…` are static HTML pages rendered at build
time from **one file, `site/content.json`**, by `site/render.mjs` through the
`staticSite()` Vite plugin. The same build writes `sitemap.xml`, `robots.txt`,
`404.html`, the journal RSS feed at `/journal/feed.xml` and the journal search
index. `npm run dev` serves the pages live from the JSON; `npm test` validates the
content (unique titles, description lengths, dates, internal links, feed shape).
See `site/README.md` for the block types and editing rules. The canonical origin
is `https://www.zipp.org`; the apex domain should redirect to it at the edge.

## Project playground

`/playground` opens the same folder-based UI as `crates/zipp-wasm/playground`:
local folder/file loading, samples, source editor, entry selection, arguments,
canvas, console, autosave, run/stop, and WebGL2/WebGPU selection for Python graphs.
Files are read into a browser virtual filesystem, not sent to a server to execute.
The picker includes 24 projects and supports search and keyboard navigation. JavaScript and Python share one engine. PHP and Rust load their own modules on demand. Eager `torch` runs on the CPU;
experimental `torch.compile` runs GPU inference and dense training steps (SGD with
momentum, Adam or AdamW; relu, gelu, sigmoid, tanh, softmax and cross-entropy), and
browser GPU graphs use `zipp_gpu`. JavaScript guest GPU requests are not yet wired
into the stock playground, as described in the main README.

`scripts/sync-playground.mjs` copies the maintained browser sources, GPU kernels
and selected examples into `public/` before dev/build. The paired engine files
under `public/playground-runtime/` are committed and SHA-256 checked against their
manifest, so a clean checkout can build without Rust or downloading WASM.
Use the [published release files](https://github.com/f2i-com/zipp.org/releases/tag/v0.0.52)
and verify each download with `SHA256SUMS`. Extract the embed kit ZIP in
the same directory. Set `zippEngineRelease` in `package.json` and
`EMBED_RELEASE` in `src/embed-data.mjs` to the same version. Run these
commands from `landing/` to refresh the playground, editor and sandbox.

```sh
release=../target/release-files
version=$(node -p "require('./package.json').zippEngineRelease")
modules="$release/zipp-$version"
engines=public/container-demo/runtime/engines
for variant in javascript javascript-lite javascript-php javascript-python javascript-rust; do
  node ../crates/zipp-wasm/embed-kit/package.mjs extract "$modules-$variant.wasm" "../target/pair-$variant"
done
cp ../target/pair-javascript/zipp_wasm* public/wasm/
cp ../target/pair-javascript-rust/zipp_wasm* public/playground-runtime/rust/
cp ../target/pair-javascript/zipp_wasm.js "$engines/zipp-javascript.glue.js"
cp ../target/pair-javascript-lite/zipp_wasm.js "$engines/zipp-javascript-lite.glue.js"
cp ../target/pair-javascript-php/zipp_wasm.js "$engines/zipp-php.glue.js"
cp "$modules-javascript-lite.wasm" "$engines/zipp-javascript-lite.wasm"
cp "$modules-javascript-php.wasm" "$engines/zipp-php.wasm"
node scripts/sync-playground.mjs --refresh-engine --engine-dir ../target/pair-javascript-python --require-release
node scripts/sync-sandbox.mjs "$release"
```

The sync script validates the Python module’s recorded version and source
commit. Without `--engine-dir` it reads `crates/zipp-wasm/dist/all/`.
The container demo uses the **complete** Lite and PHP modules alongside
their extracted glue. The playground shares that PHP pair. Refresh the
demo URLs in `public/container-demo/{index.html,demo.js,runtime/softn.js}`,
the release examples in `crates/zipp-wasm/playground/playground.js`,
the byte counts in `src/embed-data.mjs` and the release table in
`site/content.json`. Use the published byte counts for the downloads
and the extracted JavaScript module's size and SHA-256 for the scratchpad
description below. Finish with `npm run compress:engines`,
`node scripts/build-embed-starter.mjs` and `npm run build`.

The landing's iframe and dedicated route load the same public files. The old
JavaScript-only story scratchpad loads only when expanded. The native NCA research
project is maintained separately at https://github.com/f2i-com/neuralautomata.com.

### BrewDesk

The v0.0.52 PHP module cannot parse FastRoute’s extended, recursive
placeholder pattern. All routes in the BrewDesk demo are literal paths.
Inside `public/container-demo/bundles/brewdesk.softn`, FastRoute’s
`server/vendor/nikic/fast-route/src/RouteParser/Std.php` returns
`[[$route]]` directly for paths without braces or square brackets.
This keeps the published PHP module and its sandbox limits unchanged.

When updating PHP, try the original marketplace bundle with
`node --test tests/brewdesk.test.mjs` from `landing/`. The test starts
a fresh session, sets up a café, orders two coffees and checks the
barista queue. A running worker alone does not verify routing.

## Sandbox playground

`/sandbox/playground/` (`public/sandbox/playground/`, static files like
`/playground/`) edits JavaScript and runs it in a sandbox made by the embed kit's
loader, `zipp.mjs`, with a switch for each permission (storage, files, network,
host functions) and each limit (steps, time), and shows the output and any
refusal or timeout. The checked-in sandbox uses the v0.0.52 single-file
JavaScript engine. To refresh it, point the sync script at the release files.

```sh
node scripts/sync-sandbox.mjs <dir>   # zipp-<v>-javascript.wasm and zipp.mjs or the unpacked embed kit
node scripts/sync-sandbox.mjs --check # the files match public/sandbox/manifest.json
```

The script checks the module's own `zipp.meta` record and the kit's
`modules.json` and `SHA256SUMS`, copies `zipp.mjs` and the module into
`public/sandbox/`, and writes `manifest.json` (`version`, `file`, `sha256`, the
commit and the loader's hash). The page reads the manifest to find the module.
The landing tests check that `public/sandbox/` holds a complete engine or none.

## Embed section and starter project

The home page's "Embed ZIPP on your site" section (`src/EmbedSection.tsx`, at
`/#embed`) shows the public way to embed ZIPP: an engine `.wasm` and `zipp.mjs`
from the release's embed kit. Its release, file names, sizes, example programs
and expected output live in `src/embed-data.mjs`, which the page, the starter
generator and the tests share. The starter project it offers,
`public/embed/zipp-starter-<v>.zip` (`index.html`, `main.mjs` and a README with
the download and serve commands; no engine or loader inside), is generated:

```sh
node scripts/build-embed-starter.mjs           # write the ZIP
node scripts/build-embed-starter.mjs --check   # fail if it differs from what the script makes
```

`tests/embed.test.mjs` checks the section, the ZIP's files and pinned URLs, and
runs the displayed example through `public/sandbox/zipp.mjs` and its engine.

## Recorded examples

`public/demos/` contains the actual local browser captures, still posters, an SVG
explaining Python on Zipp WASM, and `provenance.json`. The `/python/` and
`/webgpu/` documentation pages use them; the landing page does not, since its
embedded playground runs the real thing. Regenerate from the repository root:

```sh
python crates/zipp-wasm/playground/capture-demos.py
```

This needs Chrome, Python Playwright, ffmpeg on PATH, the Python-enabled WASM
build and working browser WebGL2 hardware. Python Life executes in Zipp WASM. They are not
performance measurements or claims that full PyTorch runs in browser WASM.

## Develop and check

Use Node 22.19 or later. CI uses Node 24.

```sh
npm ci
npm run dev
npm run test
npm run build
```

For browser integration checks, start `npm run preview` and run
`python scripts/smoke-browser.py http://127.0.0.1:4173` with Chrome and Python
Playwright installed. This checks the embedded and dedicated playground, real
JavaScript, Python, PHP and Rust execution, nested folder loading, runtime
charts, raw downloads, media controls and mobile layout. By default the test
checks the portable Wasm compute backend. Set `REQUIRE_GPU=1` to also require
hardware WebGL2 and WebGPU.

The tests use Node's TypeScript stripping. They cover GitHub response
validation, caching, concurrent refreshes, stale/offline behavior, and
execution of the actual story sample in the checked-in WASM engine.

The Cloudflare Vite plugin v2 reads `cloudflare.config.ts`, which shares the
Worker entry point and routes with `wrangler.json`. Both the standalone
Wrangler CLI and the plugin use the same Miniflare and workerd versions.
The build writes the Worker bundle and client assets to
`.cloudflare/output/v1/workers/default/`. Check the standalone Worker with
`npx wrangler deploy --config wrangler.json --dry-run`. Specifying the config
avoids stale Wrangler redirects from a previous v1 build. For a PHP host, run
`node scripts/package-site.mjs <out.zip>` after the build to package just
the client assets, including `.htaccess` and `api/stats.php`.

## Automatic repository updates

The browser requests `/api/stats.php` (then `/api/stats`) on mount, every 15 minutes while visible, and
when returning to a tab whose data is due for refresh. Readers can also use
“Check for updates.” Both `/api/stats` and `/api/stats.php` are routed to the
Cloudflare Worker before static assets. Existing PHP hosting is supported by
`public/api/stats.php` as a fallback.

The server fetches the fixed public repository `f2i-com/zipp.org`: stable
releases, stars, forks, open issues plus PRs, license, the default branch's
latest commit, workspace version, and README-reported test262 coverage. Source
files are fetched at the same immutable commit. Prereleases and drafts are
excluded. Live stats do not alter benchmark numbers or the bundled WASM engine.

Worker responses are cached for 15 minutes with a 24-hour stale limit. An
in-flight refresh is shared within an isolate, and failures back off for one
minute. An upstream failure returns the previous snapshot with its original
fetch timestamp and a stale flag, or HTTP 503 if no usable cache remains.
The client keeps its last good data and explicitly labels saved/offline states.
The PHP endpoint similarly serves a coherent cached snapshot on partial failure.

No token is required. For higher GitHub API limits, optionally set
`ZIPP_GITHUB_TOKEN` only in the hosting server environment (or an ignored local
`.dev.vars` file). It is never exposed to the browser or sent to raw-file URLs.
The HTTP response is not browser-cached, so stale labels cannot be hidden by a
browser cache. The upstream server cache still protects GitHub's rate limit.

`src/repo-snapshot.json` supplies an offline fallback. It is visibly identified
as a saved snapshot until the endpoint succeeds. Refresh it when desired:

```sh
npm run refresh:repo
```

A purely static host without the Worker or PHP can display this snapshot, but
cannot fetch live repository facts. Normal builds work without network access.

## Evidence and engine provenance

The [Windows comparisons](../bench/homepage/README.md) use v0.0.52 by default.
Choose v0.0.51 to compare the previous published CLI and matching plugins on
the same inputs. The URL saves the suite, release, measurement, reference and
workload. For example, `/?bench=python&build=release&measure=wall#benchmarks`
opens the whole-process Python chart. PHP and Python also show timed work
and the startup cost of printing a single line in a fresh process.

JavaScript measures full process time. The [Rust chart](../bench/rust/README.md)
compares both releases with optimized `rustc` executables and shows native
build time separately. The [Web apps chart](../bench/comparison/0.0.52.md)
shows first calls, warm calls and whole processes for LinkeDOM, Defuddle
and WebforAI against Node.js. Each chart links to its raw capture.

Run `python landing/scripts/import-benchmarks.py` from the repository root to
regenerate `src/benchmark-data.json`. Add `--check` to verify the checked-in data
without modifying it. See [the benchmark guide](../bench/README.md) for the
underlying evidence and reproduction steps.

The JavaScript editor at the top of the page and the story scratchpad share
the same Worker implementation. The browser engine is v0.0.52, 4,327,501 raw bytes, SHA-256
`7c081c4912bc58441b4aa32237310497fe0985713c2ed3c99e7981b61bfdab27`.
Its file pair is fingerprinted together in Vite configuration to avoid loading
mismatched glue and WASM files. Each run uses a disposable Worker, a 6-second
host deadline, and the module's instruction and heap limits.

The full Python project playground uses its separately checked
`public/playground-runtime/manifest.json` pair and a five-second per-request
deadline. Its actual profile appears in the playground status bar.

The adventure demonstrates classes, getters, closures, Math.imul and a seeded
PRNG, Map, Set, object/array operations, branching, and JSON serialization.
Each adventure run receives one uint32 seed from the browser's Web Crypto API;
the Worker injects that numeric value as `STORY_SEED`, without exposing host
APIs to guest code. ZIPP's own Math.random starts deterministically in a fresh
VM, so host-provided entropy is intentional. A literal seed replays a story;
outside the playground the example defaults to seed 42.
It is an original standalone demonstration built to exercise the ZIPP JavaScript engine.

The local development HTML permits Vite's inline setup and CSS, and does not
upgrade HTTP localhost requests to HTTPS. The production CSP remains strict.
