// Publish the existing folder-based playground without maintaining a second app.
// Sources are copied on dev/build. Refresh the checked-in engine pair explicitly
// after building crates/zipp-wasm/dist/all: node scripts/sync-playground.mjs --refresh-engine
import { readFile, writeFile, mkdir, readdir, copyFile } from 'node:fs/promises'
import { createHash } from 'node:crypto'
import { fileURLToPath, pathToFileURL } from 'node:url'
import path from 'node:path'

const root = fileURLToPath(new URL('../../', import.meta.url))
const output = fileURLToPath(new URL('../public/', import.meta.url))
const hash = bytes => createHash('sha256').update(bytes).digest('hex')
async function copyTree(source, destination, filter = () => true) {
  await mkdir(destination, { recursive: true })
  for (const entry of await readdir(source, { withFileTypes: true })) {
    const from = path.join(source, entry.name), to = path.join(destination, entry.name)
    if (entry.isDirectory() && entry.name !== '__pycache__') await copyTree(from, to, filter)
    else if (entry.isFile() && filter(entry.name)) await copyFile(from, to)
  }
}
await mkdir(path.join(output, 'playground'), { recursive: true })
for (const name of ['index.html', 'playground.css', 'playground.js', 'engine.worker.js']) {
  let text = await readFile(path.join(root, 'crates/zipp-wasm/playground', name), 'utf8')
  if (name === 'engine.worker.js') text = text.replace('../dist/all/zipp_wasm.js', '../playground-runtime/zipp_wasm.js')
  if (name === 'index.html') {
    text = text.replace('<title>Zipp Playground</title>', '<title>Zipp Playground · Python, PHP, Rust, JavaScript &amp; GPU</title>')
      .replace('<strong>Zipp playground</strong>', '<a href="/" target="_top" class="playground-home">Zipp playground ↗</a>')
      .replace('Open a folder of .py, .php, .rs or .js files (top level only)', 'Load a local project folder, including subfolders and data; files stay in your browser')
      .replace('</head>', '<meta http-equiv="Content-Security-Policy" content="default-src \'self\'; script-src \'self\' \'wasm-unsafe-eval\' https://static.cloudflareinsights.com; style-src \'self\'; img-src \'self\' data:; worker-src \'self\'; connect-src \'self\' https://cloudflareinsights.com; object-src \'none\'; base-uri \'none\'">\n</head>')
  }
  if (name === 'playground.css') text += '\n.playground-home{font-weight:700;color:inherit;text-decoration:none}\n'
  await writeFile(path.join(output, 'playground', name), text)
}
await copyTree(path.join(root, 'crates/zipp-wasm/gpu-lab/src'), path.join(output, 'gpu-lab/src'))
await mkdir(path.join(output, 'gpu-lab/wasm'), { recursive: true })
await copyFile(path.join(root, 'crates/zipp-wasm/gpu-lab/wasm/kernels.wasm'), path.join(output, 'gpu-lab/wasm/kernels.wasm'))
for (const folder of ['python/project', 'python/langtons_ant', 'python/gpu', 'python/torch_gpu', 'python/torch_training', 'js/project']) {
  await copyTree(path.join(root, 'examples', folder), path.join(output, 'examples', folder), name => /\.(py|js)$/.test(name))
}

const runtime = path.join(output, 'playground-runtime')
const names = ['zipp_wasm.js', 'zipp_wasm_bg.wasm']
if (process.argv.includes('--refresh-engine')) {
  await mkdir(runtime, { recursive: true })
  const dir = process.argv.indexOf('--engine-dir')
  if (dir !== -1 && !process.argv[dir + 1]) throw Error('--engine-dir requires a directory')
  const input = dir === -1 ? path.join(root, 'crates/zipp-wasm/dist/all') : path.resolve(process.argv[dir + 1])
  for (const name of names) await copyFile(path.join(input, name), path.join(runtime, name))
  const wasm = await import(pathToFileURL(path.join(runtime, names[0])))
  await wasm.default({ module_or_path: await readFile(path.join(runtime, names[1])) })
  const files = Object.fromEntries(await Promise.all(names.map(async name => [name, hash(await readFile(path.join(runtime, name)))])))
  await writeFile(path.join(runtime, 'manifest.json'), JSON.stringify({ profile: JSON.parse(wasm.zippProfile()), files }, null, 2) + '\n')
}
const manifest = JSON.parse(await readFile(path.join(runtime, 'manifest.json'), 'utf8'))
for (const name of names) {
  if (hash(await readFile(path.join(runtime, name))) !== manifest.files[name]) throw Error(`Playground engine pair mismatch: ${name}`)
}
// The pair must be a labelled build of a PUBLISHED release: an unlabelled
// (`source.sha: null`) or older pair can carry bugs that release already
// fixed. `zippEngineRelease` names the release it is built from, which is NOT
// the version the site announces — during a release window the site names a
// version whose assets do not exist yet, and comparing against it deadlocked
// the release on its own gate. Publishing a release therefore ends with one
// commit that moves the pin and refreshes both pairs from the new assets
// (`--refresh-engine`, see docs/releases/). A warning by default;
// `--require-release` (the landing CI job) makes it an error.
const site = JSON.parse(await readFile(path.join(root, 'landing/package.json'), 'utf8'))
const pinned = site.zippEngineRelease ?? site.version
const stale = []
if (manifest.profile?.version !== pinned) stale.push(`engine ${manifest.profile?.version}, pinned ${pinned}`)
if (!/^[0-9a-f]{40}$/.test(manifest.profile?.source?.sha ?? '')) stale.push('no source commit (an unlabelled local build)')
if (stale.length) {
  const message = `Playground engine pair is not a labelled ${pinned} release build: ${stale.join('; ')}.`
  if (process.argv.includes('--require-release')) throw Error(message)
  console.warn(`warning: ${message}`)
}
// Move glue and WASM URLs together when either half changes, including CDN caches.
const build = hash(names.map(name => manifest.files[name]).join(':')).slice(0, 16)
const phpGluePath = path.join(output, 'container-demo/runtime/engines/zipp-php.glue.js')
const phpWasmPath = path.join(output, 'container-demo/runtime/engines/zipp-php.wasm')
const rustGluePath = path.join(output, 'playground-runtime/rust/zipp_wasm.js')
const rustWasmPath = path.join(output, 'playground-runtime/rust/zipp_wasm_bg.wasm')
const phpBuild = hash(`${hash(await readFile(phpGluePath))}:${hash(await readFile(phpWasmPath))}`).slice(0, 16)
const rustBuild = hash(`${hash(await readFile(rustGluePath))}:${hash(await readFile(rustWasmPath))}`).slice(0, 16)
const workerPath = path.join(output, 'playground/engine.worker.js')
const worker = (await readFile(workerPath, 'utf8'))
  .replace('../playground-runtime/zipp_wasm.js', `../playground-runtime/zipp_wasm.js?v=${build}`)
  .replace('const ready = init()', `const ready = init({ module_or_path: new URL("../playground-runtime/zipp_wasm_bg.wasm?v=${build}", import.meta.url) })`)
  .replace('../dist/php/zipp_wasm.js', `../container-demo/runtime/engines/zipp-php.glue.js?v=${phpBuild}`)
  .replace('../dist/php/zipp_wasm_bg.wasm', `../container-demo/runtime/engines/zipp-php.wasm?v=${phpBuild}`)
  .replace('../dist/rust/zipp_wasm.js', `../playground-runtime/rust/zipp_wasm.js?v=${rustBuild}`)
  .replace('../dist/rust/zipp_wasm_bg.wasm', `../playground-runtime/rust/zipp_wasm_bg.wasm?v=${rustBuild}`)
await writeFile(workerPath, worker)
// The page, its script and its worker keep their names from one release to
// the next, so a cache holding an old copy of one would load it beside new
// ones (an old worker beside a new engine fails to link). Tag the script and
// the worker with a hash of everything below the page.
const pageDir = path.join(output, 'playground')
const script = await readFile(path.join(pageDir, 'playground.js'), 'utf8')
const css = await readFile(path.join(pageDir, 'playground.css'), 'utf8')
// Line endings do not change what runs, and a CRLF checkout must stamp the
// same tag as the committed LF one.
const tag = hash([worker, script, css].join('\0').replace(/\r\n/g, '\n')).slice(0, 16)
const tagged = (text, from, to, file) => {
  if (!text.includes(from)) throw Error(`${file} no longer contains ${from}`)
  return text.replace(from, to)
}
await writeFile(path.join(pageDir, 'playground.js'), tagged(script, 'new URL("./engine.worker.js"', `new URL("./engine.worker.js?v=${tag}"`, 'playground.js'))
let page = await readFile(path.join(pageDir, 'index.html'), 'utf8')
page = tagged(page, 'src="playground.js"', `src="playground.js?v=${tag}"`, 'index.html')
page = tagged(page, 'href="playground.css"', `href="playground.css?v=${tag}"`, 'index.html')
await writeFile(path.join(pageDir, 'index.html'), page)
console.log('Folder playground synchronized; checked-in Python WASM pair verified.')
