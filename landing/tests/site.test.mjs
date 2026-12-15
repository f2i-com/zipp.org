import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { renderSite, validateContent, siteRoutes, inline, escapeHtml, sortedEntries } from '../site/render.mjs'

const content = JSON.parse(readFileSync(new URL('../site/content.json', import.meta.url), 'utf8'))
const assets = { docsJs: '/assets/docs.js', css: '/assets/site-test.css', journalJs: '/assets/journal-test.js' }
const files = renderSite(content, assets)
const routes = siteRoutes(content)
const html = path => files.get(path.endsWith('/') ? `${path.slice(1)}index.html` : path.slice(1))

test('content.json passes validation and every page has unique SEO metadata', () => {
  assert.deepEqual(validateContent(content), [])
  const titles = new Set(), descriptions = new Set()
  for (const route of routes) {
    const page = html(route)
    assert.ok(page, `${route} rendered`)
    const title = /<title>([^<]+)<\/title>/.exec(page)?.[1]
    const description = /<meta name="description" content="([^"]+)">/.exec(page)?.[1]
    assert.ok(title && description, `${route} has a title and a description`)
    assert.ok(!titles.has(title), `${route} title is unique`)
    assert.ok(!descriptions.has(description), `${route} description is unique`)
    titles.add(title); descriptions.add(description)
    assert.equal((page.match(/<h1[\s>]/g) || []).length, 1, `${route} has exactly one h1`)
    assert.ok(page.includes(`<link rel="canonical" href="${content.site.origin}${route}">`), `${route} canonical`)
    assert.ok(page.includes('application/ld+json'), `${route} structured data`)
    assert.ok(page.includes('"BreadcrumbList"'), `${route} breadcrumbs`)
    assert.ok(page.includes('Content-Security-Policy'), `${route} CSP`)
    assert.ok(!/<style[\s>]/.test(page) && !/<script(?![^>]*application\/ld\+json)(?![^>]*src=)/.test(page), `${route} has no inline style or script`)
  }
})

// Interactive pages served from public/ rather than rendered from content.json.
const publicPages = ['/playground/', '/sandbox/playground/', '/container-demo/']

test('internal links resolve to a route or public file and document fragments have targets', () => {
  const known = new Set([...routes, '/', ...publicPages, '/journal/feed.xml', '/journal/index.json', '/sitemap.xml', '/robots.txt', '/zipp-bolt.svg', '/zipp-og-card.png'])
  const publicFiles = ['/demos/python-wasm-flow.svg', '/demos/python-life.png', '/demos/python-life.gif']
  for (const file of publicFiles) known.add(file)
  const broken = []
  for (const route of routes) {
    for (const [, href] of html(route).matchAll(/<a [^>]*href="([/#][^"]*)"/g)) {
      const { pathname: target, hash } = new URL(href, content.site.origin + route)
      if (!known.has(target) && !known.has(`${target}/`)) broken.push(`${route} -> ${target}`)
      if (hash && routes.includes(target)) {
        // The journal interprets #tag-… as a filter instead of an element ID.
        const id = decodeURIComponent(hash.slice(1))
        const anchor = target === '/journal/' && id.startsWith('tag-') ? `data-tag="${id.slice(4)}"` : `id="${id}"`
        if (!html(target).includes(anchor)) broken.push(`${route} -> ${href}`)
      }
    }
  }
  assert.deepEqual(broken, [])
})

test('inline markup escapes HTML and renders bold, code and links', () => {
  assert.equal(escapeHtml('<a href="x">&'), '&lt;a href=&quot;x&quot;&gt;&amp;')
  assert.equal(inline('**bold** and `code` and [link](/x/) and <b>'), '<strong>bold</strong> and <code>code</code> and <a href="/x/">link</a> and &lt;b&gt;')
  assert.equal(inline('[out](https://example.com/)'), '<a href="https://example.com/" rel="noopener">out</a>')
  assert.equal(inline('[jump](#section)'), '<a href="#section">jump</a>')
  assert.equal(inline('[PHP & CLI](/?bench=php&build=release#benchmarks)'), '<a href="/?bench=php&amp;build=release#benchmarks">PHP &amp; CLI</a>')
  assert.equal(inline('[safe](/?q="&x=&quot;)'), '<a href="/?q=&quot;&amp;x=&amp;quot;">safe</a>')
  assert.equal(inline('[same](https://www.zipp.org/path)'), '<a href="https://www.zipp.org/path">same</a>')
  assert.equal(inline('[lookalike](https://www.zipp.org.evil/path)'), '<a href="https://www.zipp.org.evil/path" rel="noopener">lookalike</a>')
  for (const href of ['javascript:alert%281%29', 'data:text/html,hello', '//example.com/', '/\\example.com/']) {
    assert.equal(inline(`[blocked](${href})`), 'blocked')
  }
})

test('documentation navigation marks the current guide and keeps header shortcuts in the mobile menu', () => {
  for (const { href, shortcut } of content.site.nav) {
    const nav = html(href).match(/<nav class="site-nav"[^>]*>([\s\S]*?)<\/nav>/)[1]
    const [menu, header] = nav.split('</details>')
    const current = `href="${href}"${shortcut ? ' class="shortcut"' : ''} aria-current="page"`
    assert.ok(menu.includes(current), `${href} in the guides menu`)
    if (shortcut) assert.ok(header.includes(current), `${href} in the desktop header`)
  }
})

test('content links and images cannot use active URL schemes', () => {
  const altered = () => structuredClone(content)
  const cases = [
    copy => { copy.site.nav[0].href = 'javascript:alert%281%29' },
    copy => { copy.site.footer.links[0].href = '//example.com/' },
    copy => { copy.pages.find(page => page.related?.length).related[0].href = 'data:text/html,hello' },
    copy => { copy.pages.flatMap(page => page.sections.flatMap(section => section.blocks)).find(block => block.type === 'cards').items[0].href = 'javascript:1' },
    copy => { copy.pages.flatMap(page => page.sections.flatMap(section => section.blocks)).find(block => block.type === 'figure').src = 'data:image/svg+xml,hello' },
  ]
  for (const change of cases) {
    const copy = altered()
    change(copy)
    assert.throws(() => renderSite(copy, assets), /Unsafe site (link|image)/)
  }
  const copy = altered()
  copy.site.origin = 'javascript:alert'
  assert.ok(validateContent(copy).includes('site.origin must be an HTTPS origin'))

  const pageTraversal = altered()
  pageTraversal.pages[0].slug = '../outside'
  assert.ok(validateContent(pageTraversal).some(error => error.includes('invalid page slug')))
  const journalTraversal = altered()
  journalTraversal.journal.entries[0].slug = '../../outside'
  assert.ok(validateContent(journalTraversal).some(error => error.includes('invalid journal slug')))
})

test('sitemap lists every route once with a lastmod, and robots points at it', () => {
  const sitemap = files.get('sitemap.xml')
  for (const route of [...routes, '/', ...publicPages]) {
    const occurrences = sitemap.split(`<loc>${content.site.origin}${route}</loc>`).length - 1
    assert.equal(occurrences, 1, `${route} appears once in the sitemap`)
  }
  assert.equal((sitemap.match(/<url>/g) || []).length, routes.length + 1 + publicPages.length)
  assert.ok(/<lastmod>\d{4}-\d{2}-\d{2}<\/lastmod>/.test(sitemap))
  assert.ok(!sitemap.includes('404.html'))
  assert.equal(files.get('robots.txt'), `User-agent: *\nAllow: /\nDisallow: /api/\n\nSitemap: ${content.site.origin}/sitemap.xml\n`)
  assert.ok(files.get('404.html').includes('<meta name="robots" content="noindex">'))
})

test('the journal feed is well-formed RSS with one item per entry, newest first', () => {
  const feed = files.get('journal/feed.xml')
  const entries = sortedEntries(content.journal.entries)
  assert.ok(feed.startsWith('<?xml version="1.0" encoding="UTF-8"?>'))
  assert.equal((feed.match(/<item>/g) || []).length, entries.length)
  const links = [...feed.matchAll(/<guid isPermaLink="true">([^<]+)<\/guid>/g)].map(m => m[1])
  assert.deepEqual(links, entries.map(entry => `${content.site.origin}/journal/${entry.slug}/`))
  const dates = [...feed.matchAll(/<pubDate>([^<]+)<\/pubDate>/g)].map(m => Date.parse(m[1]))
  for (let i = 1; i < dates.length; i++) assert.ok(dates[i - 1] >= dates[i], 'feed is newest first')
  assert.ok(feed.includes('<content:encoded><![CDATA['))
  assert.ok(!feed.includes(']]>]]>'))
  const index = JSON.parse(files.get('journal/index.json'))
  assert.equal(index.length, entries.length)
  assert.ok(index.every(item => item.slug && item.url && item.date && item.title && item.text.length > 0))
  assert.ok(!index.some(item => /<[a-z]/.test(item.text)), 'search index text is plain')
})

test('journal pages carry the search form, tag filters and prev/next navigation', () => {
  const index = html('/journal/')
  assert.ok(index.includes('id="journal-query"'))
  assert.ok(index.includes(`<script src="${assets.journalJs}" defer></script>`))
  assert.ok(index.includes('<link rel="alternate" type="application/rss+xml"'))
  const entries = sortedEntries(content.journal.entries)
  assert.ok(index.includes(`href="/journal/${entries[0].slug}/"`))
  const middle = html(`/journal/${entries[1].slug}/`)
  assert.ok(middle.includes(`href="/journal/${entries[0].slug}/" rel="next"`))
  assert.ok(middle.includes(`href="/journal/${entries[2].slug}/" rel="prev"`))
  assert.ok(middle.includes('"@type":"BlogPosting"'))
})

test('every journal entry and page is dated within the repository history', () => {
  const first = '2026-05-29'
  const today = new Date().toISOString().slice(0, 10)
  for (const entry of content.journal.entries) assert.ok(entry.date >= first && entry.date <= today, `${entry.slug} dated ${entry.date}`)
  for (const page of content.pages) {
    assert.ok(page.datePublished >= first && page.datePublished <= today, `${page.slug} published ${page.datePublished}`)
    assert.ok(page.dateModified >= page.datePublished, `${page.slug} modified after publish`)
  }
})

test('release install snippets run the Linux CLI the way releases package it', () => {
  // From 0.0.26 a release publishes the Linux CLI as the binary itself,
  // zipp-<version>-linux-<arch> (tools/release/package-native.sh), so a
  // snippet that downloads it must make it executable before running it.
  // 0.0.25 and earlier shipped <bundle>.tar.gz holding <bundle>/zipp, so a
  // snippet that extracts one runs ./<bundle>/zipp, and no ./zipp exists.
  const packager = readFileSync(new URL('../../tools/release/package-native.sh', import.meta.url), 'utf8')
  assert.ok(packager.includes('asset="$out/zipp-$version-linux-$arch"'))
  assert.ok(packager.includes('install -m 0755 "$binary" "$asset"'))
  const snippets = []
  const walk = value => {
    if (typeof value === 'string') { if (/tar x\w*f zipp-|zipp-[\w.$-]*linux-/.test(value)) snippets.push(value) }
    else if (value && typeof value === 'object') Object.values(value).forEach(walk)
  }
  walk(content)
  assert.ok(snippets.length > 0)
  for (const code of snippets) {
    const archives = [...code.matchAll(/tar x\w*f (zipp-[\w.-]+?)\.tar\.gz/g)]
      .filter(([, bundle]) => !bundle.endsWith('-plugins'))
    for (const [, bundle] of archives) {
      assert.ok(code.includes(`./${bundle}/zipp `), `${bundle}: run the extracted ./${bundle}/zipp`)
      assert.ok(!/(^|\n)\.\/zipp /.test(code), `${bundle}: no ./zipp exists after extraction`)
    }
    if (archives.length === 0 && /(^|\n)\.\/zipp /.test(code)) {
      assert.ok(/chmod \+x zipp/.test(code), 'a downloaded Linux binary is made executable before it runs')
    }
  }
})

test('the home page\'s story blurb states the journey page\'s own figures', () => {
  // A dated snapshot on the home page, kept in step with the page it describes.
  const app = readFileSync(new URL('../src/App.tsx', import.meta.url), 'utf8')
  const blurb = /href: '\/journey\/'[^\n]*text: '([^']+)'/.exec(app)?.[1] ?? ''
  const [, commits, days] = /^([\d,]+) commits in (\d+) days, to (\d+ \w+ \d{4})/.exec(blurb) ?? []
  assert.ok(commits && days, `the blurb names a commit count, a day count and a date: ${blurb}`)
  const journey = content.pages.find(page => page.slug === 'journey')
  assert.ok(journey.lede.includes(`${commits} commits over ${days} days`), 'the journey page states the same numbers')
  assert.ok(journey.title.includes(`${days} Days`))
  const acts = /told in (\w+) acts/.exec(blurb)?.[1]
  assert.ok(journey.lede.includes(`in ${acts} acts`), `the journey page is told in ${acts} acts`)
})

test('every benchmark capture the page cites is in the repository, and the data names this release', () => {
  // src/benchmark-data.json is written by scripts/import-benchmarks.py from these
  // artifacts; BenchmarkSection.tsx links each of them on GitHub main.
  const data = JSON.parse(readFileSync(new URL('../src/benchmark-data.json', import.meta.url), 'utf8'))
  const artifacts = [data.jit.artifacts, data.interp.artifacts, data.python.artifacts, data.release.artifacts].flatMap(Object.values)
  assert.equal(artifacts.length, 8)
  for (const file of artifacts) assert.ok(existsSync(new URL(`../../${file}`, import.meta.url)), `${file} is missing`)
  // The captures measure one released engine, which may trail the release the
  // site serves (a fix release reuses its predecessor's measurements).
  const site = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
  const versions = [data.jit.zipp.version, data.python.zipp.version, data.release.zipp.version]
  assert.equal(new Set(versions).size, 1, `one engine version: ${versions}`)
  const parts = v => v.replace(/^zipp /, '').split('.').map(Number)
  const [measured, served] = [parts(versions[0]), parts(site.zippEngineRelease)]
  assert.ok(measured.every((n, i) => Number.isInteger(n)) && measured.length === 3, versions[0])
  assert.ok(measured[0] < served[0] || (measured[0] === served[0] && (measured[1] < served[1] || (measured[1] === served[1] && measured[2] <= served[2]))),
    `the measured engine ${versions[0]} is not newer than the served release ${site.zippEngineRelease}`)
  assert.equal(data.jit.nodeWins, [...data.jit.normal.rows, ...data.jit.hostile.rows].filter(row => row.ratio < 1).length)
})

test('the home page release tab is the latest measured release, and its figures are the release notes\' own', () => {
  // src/release-comparison.json is not a stamped capture: it restates the
  // comparison in docs/releases/<version>.md, so the two must agree. Like the
  // captures, it may trail the release the site serves: a fix release that was
  // not benchmarked keeps its predecessor's tab, which names that release.
  const rel = JSON.parse(readFileSync(new URL('../src/release-comparison.json', import.meta.url), 'utf8'))
  const site = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
  const parts = v => v.split('.').map(Number)
  const [measured, served] = [parts(rel.version), parts(site.zippEngineRelease)]
  assert.ok(measured.length === 3 && measured.every(Number.isInteger), rel.version)
  assert.ok(measured[0] < served[0] || (measured[0] === served[0] && (measured[1] < served[1] || (measured[1] === served[1] && measured[2] <= served[2]))),
    `the release tab's ${rel.version} is not newer than the served release ${site.zippEngineRelease}`)
  const notes = readFileSync(new URL(`../../${rel.notes}`, import.meta.url), 'utf8')
  assert.equal(rel.notes, `docs/releases/${rel.version}.md`)
  assert.ok(notes.includes(`Bellard's QuickJS ${rel.quickjs}`), 'the notes name the same QuickJS')
  // The notes' bundle table: seconds to two places from 400 ms, whole ms below.
  const cell = msValue => (msValue >= 400 ? `${(msValue / 1000).toFixed(2)} s` : `${Math.round(msValue)} ms`)
  for (const bundle of rel.bundles) {
    const { previous, current } = bundle.large
    assert.ok(notes.includes(`| ${cell(previous)} | ${cell(current)} |`), `${bundle.id}: ${cell(previous)} -> ${cell(current)} in the notes`)
  }
  const p = rel.programs
  for (const ratio of [p.interpVsPrevious, p.jitVsPrevious, p.interpVsQuickjs, p.previousInterpVsQuickjs]) {
    assert.ok(notes.includes(`${ratio.toFixed(3)}x`), `${ratio} in the notes`)
  }
  assert.ok(notes.includes(`faster on ${p.interpFasterThanQuickjs} of the ${p.count}`), 'the QuickJS win count')
})

test('repository links on the site point at files and headings that exist on main', () => {
  // Links to github.com/f2i-com/zipp.org/blob/main/<path>[#anchor] (and tree/main) in the
  // home page's source and the documentation pages; the README and docs moved on 17
  // October 2026, and links into them broke silently before this check.
  const root = new URL('../../', import.meta.url)
  const sources = ['src/App.tsx', 'src/ProjectPlayground.tsx', 'src/EmbedSection.tsx', 'src/RepositoryActivity.tsx', 'src/Experience.tsx', 'site/content.json', 'index.html']
    .map(file => readFileSync(new URL(`../${file}`, import.meta.url), 'utf8').replaceAll('${GITHUB_URL}', 'https://github.com/f2i-com/zipp.org'))
  const slug = heading => heading.trim().toLowerCase().replace(/[^\w\- ]+/g, '').replace(/ /g, '-')
  const broken = []
  for (const text of sources) {
    for (const [, kind, file, anchor] of text.matchAll(/https:\/\/github\.com\/f2i-com\/zipp\.org\/(blob|tree)\/main\/([^\s"'`)#?]+)(?:#([\w-]+))?/g)) {
      const target = new URL(file, root)
      if (!existsSync(target)) { broken.push(`${kind}/main/${file}`); continue }
      if (anchor && file.endsWith('.md')) {
        const headings = [...readFileSync(target, 'utf8').matchAll(/^#+\s+(.+)$/gm)].map(m => slug(m[1]))
        if (!headings.includes(anchor)) broken.push(`${file}#${anchor}`)
      }
    }
  }
  assert.deepEqual([...new Set(broken)], [])
})

test('the home page keeps the site identity and links to the documentation without JavaScript', () => {
  const home = readFileSync(new URL('../index.html', import.meta.url), 'utf8')
  const { zippEngineRelease } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
  assert.ok(home.includes(`<title>ZIPP v${zippEngineRelease} · Six languages on one portable runtime</title>`))
  assert.ok(home.includes(`"softwareVersion": "${zippEngineRelease}"`))
  assert.ok(home.includes('Zippy Interpreter for Polyglot Programming'), 'home spells out the name')
  assert.ok(new RegExp(`<link rel="canonical" href="${content.site.origin}/" ?/?>`).test(home))
  assert.ok(home.includes('"SoftwareApplication"') && home.includes('"WebSite"'))
  for (const item of content.site.nav) assert.ok(home.includes(`href="${item.href}"`), `home links to ${item.href}`)
  assert.ok(home.includes('<link rel="alternate" type="application/rss+xml"'))
  assert.ok(!/<style[\s>]/.test(home), 'home has no inline style')
})

test('the current app comparison matches the release, the static guide and the download sizes', () => {
  const { latest } = JSON.parse(readFileSync(new URL('../src/benchmark-data.json', import.meta.url), 'utf8'))
  const { zippEngineRelease } = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'))
  assert.equal(latest.version, zippEngineRelease)
  assert.deepEqual(latest.apps.map(row => row.id), ['linkedom', 'defuddle', 'webforai'])
  const guide = content.pages.find(page => page.slug === 'benchmarks')
  const rows = guide.sections.find(section => section.id === 'v0-0-49').blocks.find(block => block.type === 'table').rows
  assert.equal(rows.length, latest.apps.length * 3)
  for (const app of latest.apps) {
    for (const [metric, label] of [['first', 'First call'], ['warm', 'Warm call'], ['wall', 'Whole process']]) {
      const row = rows.find(([name, test]) => name === app.name && test === label)
      const timings = row.slice(2, 5).map(cell => Number(cell.replaceAll(',', '')))
      for (const [k, engine] of ['previous', 'current', 'node'].entries()) {
        assert.ok(Math.abs(timings[k] - app[metric][engine]) <= 0.00051, `${app.id} ${metric} ${engine}`)
      }
    }
  }
  const release = content.pages.find(page => page.slug === 'releases')
  const assets = release.sections[0].blocks.find(block => block.type === 'table').rows
  for (const wasm of latest.wasm) {
    const name = `zipp-${latest.version}-javascript${wasm.name === 'Lite' ? '-lite' : ''}.wasm`
    for (const [file, bytes] of [[name, wasm.current], [name + '.br', wasm.currentBr]]) {
      assert.equal(assets.find(([key]) => key.includes(file) && key.length === file.length + 2)?.[1], bytes.toLocaleString('en-US'))
    }
  }
})

const json = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'))
const { latest, preview } = json('../src/benchmark-data.json')
const previewPath = `../../bench/homepage/preview-${preview.measuredAt}`
const median = samples => {
  const sorted = [...samples].sort((a, b) => a - b)
  return (sorted[Math.floor((sorted.length - 1) / 2)] + sorted[Math.floor(sorted.length / 2)]) / 2
}
const guideTable = id => content.pages.find(page => page.slug === 'benchmarks')
  .sections.find(section => section.id === id).blocks.find(block => block.type === 'table')

for (const build of ['release', 'preview']) test(`homepage and guide match every verified ${build} median`, () => {
  const dev = build === 'preview'
  const pinned = json(dev ? `${previewPath}/apps.json` : `../../bench/comparison/${latest.version}-apps.json`).engine_sha256
  const table = guideTable(dev ? 'preview' : 'runtimes')
  assert.equal(table.rows.length, 8)
  for (const [key, names, groups] of [
    ['javascript', ['zipp', 'node', 'bun', 'deno', 'quickjs'], { main: 10, diagnostic: 3 }],
    ['php', ['zipp', 'php'], { php: 4 }],
    ['python', ['zipp', 'cpython'], { macro: 6, micro: 30 }],
  ]) {
    const published = json(`../../bench/homepage/${latest.version}-${key}.json`)
    const capture = dev ? json(`${previewPath}/${key}.json`) : published
    const sources = dev && key !== 'javascript' ? ['local', 'native'] : names
    const suite = (dev ? preview : latest).runtimes[key]
    assert.equal(capture.engines[sources[0]].sha256, dev ? pinned.local : pinned.current)
    if (dev) assert.notEqual(pinned.local, published.engines.zipp.sha256)
    assert.equal(suite.date, capture.started.slice(0, 10))
    assert.equal(suite.reps, capture.reps)
    if (key === 'javascript') {
      assert.equal(capture.engines.node.sha256, pinned.node)
      assert.match(capture.engines.quickjs.version, /^QuickJS version /)
    }
    if (key === 'php') assert.deepEqual(capture.engines[sources[1]].args, ['-n'])
    assert.deepEqual(suite.engines.map(e => e.id), names)
    assert.equal(suite.rows.length, capture.rows.length)
    for (const [group, count] of Object.entries(groups)) {
      assert.equal(suite.rows.filter(row => row.group === group).length, count)
    }
    const metrics = key === 'javascript' ? ['wall'] : ['wall', 'work']
    for (let i = 1; i < names.length; i++) for (const column of metrics) {
      const engine = suite.engines[i]
      const ratios = suite.rows.map(row => row[column][i] / row[column][0])
      const mean = Math.exp(ratios.reduce((sum, ratio) => sum + Math.log(ratio), 0) / ratios.length)
      const filter = key === 'javascript' ? 'vs=' + engine.id : 'measure=' + column
      const link = `/?bench=${key}&build=${build}&${filter}#benchmarks`
      const entry = table.rows.find(row => row[2].includes(link))
      assert.equal(entry[1], `${engine.name} ${engine.version}`)
      assert.equal(entry[3], `${mean.toFixed(2)}×`)
      assert.equal(entry[4], `${ratios.filter(ratio => ratio > 1).length} of ${ratios.length}`)
      assert.ok(html('/benchmarks/').includes(`href="${escapeHtml(link)}"`))
    }
    for (const [index, row] of suite.rows.entries()) {
      const script = capture.rows[index]
      assert.equal(row.id, script.path.split('/').pop().split('.')[0])
      assert.match(script.stdoutSha256, /^[a-f0-9]{64}$/)
      for (const field of ['path', 'sha256', 'stdoutSha256']) assert.equal(script[field], published.rows[index][field])
      assert.ok(existsSync(new URL(`../../${script.path}`, import.meta.url)))
      for (const metric of metrics) {
        for (const [n, id] of sources.entries()) {
          const samples = script[metric + 'Ms'][id]
          assert.equal(samples.length, suite.reps)
          assert.ok(samples.every(t => t > 0 && Number.isFinite(t)))
          assert.ok(Math.abs(row[metric][n] - median(samples)) < 0.000001)
        }
      }
    }
  }
})

test('Rust charts compare matching programs and keep startup and build times separate', () => {
  const { rust } = preview
  const capture = json(`../../bench/rust/${rust.date}-windows.json`)
  const { engines } = capture
  const keys = ['before', 'native', 'preview', 'prior', 'release']
  assert.deepEqual(Object.keys(engines).sort(), keys)
  assert.equal(engines.preview.sha256, json(`${previewPath}/apps.json`).engine_sha256.local)
  assert.equal(engines.before.sha256, engines.preview.sha256)
  assert.equal(engines.prior.sha256, engines.preview.sha256)
  assert.notEqual(engines.prior.pluginSha256, engines.preview.pluginSha256)
  assert.notEqual(engines.before.pluginSha256, engines.preview.pluginSha256)
  assert.equal(engines.release.sha256, json(`../../bench/comparison/${latest.version}-apps.json`).engine_sha256.current)
  assert.equal(rust.compiler, engines.native.version.split(' ').slice(0, 2).join(' '))
  assert.deepEqual(engines.native.flags, ['--edition=2021', '-C', 'opt-level=3'])
  assert.equal(rust.date, capture.started.slice(0, 10))
  assert.equal(rust.reps, capture.reps)
  assert.equal(rust.reps, 20)
  assert.equal(rust.rows.length, 8)
  assert.deepEqual(capture.rows.map(row => row.id), ['startup', ...rust.rows.map(row => row.id)])
  assert.ok(html('/benchmarks/').includes('id="rust-native"'))
  const guide = guideTable('rust-native')
  assert.equal(guide.rows.length, rust.rows.length)
  for (const script of capture.rows) {
    const file = readFileSync(new URL(`../../bench/rust/${script.id}.rs`, import.meta.url))
    assert.equal(createHash('sha256').update(file).digest('hex'), script.sha256)
    const isStartup = script.id === 'startup'
    const row = rust.rows.find(row => row.id === script.id)
    if (isStartup) {
      assert.equal(script.output, 'ok\n')
      assert.equal(script.workMs, null)
    } else {
      assert.match(script.output, /^\d+\n$/)
      assert.equal(row.compileMs, script.compileMs)
      assert.ok(row.compileMs > 0)
      const guideRow = guide.rows.find(([name]) => name === row.name)
      assert.ok(guideRow, row.name)
      for (const [i, engine] of ['release', 'before', 'preview', 'native'].entries()) {
        assert.ok(Math.abs(Number(guideRow[i + 1]) - row.work[engine]) <= .000501, row.name)
      }
    }
    for (const metric of isStartup ? ['wall'] : ['work', 'wall']) {
      const values = isStartup ? rust.startup : row[metric]
      assert.deepEqual(Object.keys(values).sort(), keys)
      for (const engine of keys) {
        const samples = script[metric + 'Ms'][engine]
        assert.equal(samples.length, rust.reps)
        assert.ok(samples.every(ms => Number.isFinite(ms) && ms > 0))
        assert.ok(Math.abs(values[engine] - median(samples)) < 0.000001, `${script.id} ${metric} ${engine}`)
      }
    }
  }
})

test('preview startup checks and web apps use separate samples from the release', () => {
  const raw = json(`${previewPath}/apps.json`)
  assert.equal(raw.verify_output, true)
  assert.equal(raw.iters, 100)
  const startup = json(`${previewPath}/startup.json`)
  for (const lang of ['php', 'python']) {
    const { engines, wallMs } = startup[lang]
    assert.deepEqual(engines, json(`${previewPath}/${lang}.json`).engines)
    assert.equal(engines.local.sha256, raw.engine_sha256.local)
    assert.equal(wallMs.local.length, 36)
    assert.equal(wallMs.native.length, 36)
    assert.deepEqual(preview.startup[lang], { reps: 36, zipp: median(wallMs.local), reference: median(wallMs.native) })
  }
  const table = guideTable('preview-apps')
  assert.equal(table.rows.length, 9)
  for (const app of preview.apps) {
    for (const [source, key, col] of [['local', 'current', 2], ['node', 'node', 3]]) {
      const runs = raw.observations.filter(r => r.kind === app.id && r.engine === source)
      assert.equal(runs.length, 6)
      assert.ok(runs.every(r => r.warm.length === 100))
      for (const [metric, field] of [['first', 'firstMs'], ['warm', 'warm'], ['wall', 'wall_ms']]) {
        const value = median(runs.map(r => metric === 'warm' ? median(r.warm) : r[field]))
        assert.ok(Math.abs(app[metric][key] - value) < 0.000051)
        const row = table.rows.find(r => r[0] === app.name && r[1].includes(`bench=apps&build=preview&measure=${metric}#`))
        assert.ok(Math.abs(Number(row[col].replaceAll(',', '')) - value) < 0.00056)
      }
    }
  }
})
