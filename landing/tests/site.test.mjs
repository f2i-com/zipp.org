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

test('the archived bundle comparison agrees with its release notes', () => {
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

const json = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'))
const { latest } = json('../src/benchmark-data.json')
const runtimeCapture = (name, version = latest.version) => json(`../../bench/homepage/${version}-${name}.json`)
const appCapture = json(`../../bench/comparison/${latest.version}-apps.json`)
const guide = content.pages.find(page => page.slug === 'benchmarks')
const guideTables = id => {
  const section = guide.sections.find(section => section.id === id)
  assert.ok(section, `/benchmarks/#${id}`)
  return section.blocks.filter(block => block.type === 'table')
}
const releaseLabels = [`v${latest.previous}`, `v${latest.version}`]
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex')
const positive = ms => Number.isFinite(ms) && ms > 0
const median = (samples, count) => {
  assert.equal(samples.length, count)
  assert.ok(samples.every(positive))
  const sorted = [...samples].sort((a, b) => a - b)
  return (sorted[Math.floor((count - 1) / 2)] + sorted[Math.floor(count / 2)]) / 2
}
// Guide tables report milliseconds to three decimal places, including thousands separators.
const checkMs = (cell, value, label) => {
  assert.ok(Math.abs(Number(cell.replaceAll(',', '')) - value) <= 0.000501, `${label}: ${cell} vs ${value}`)
}

test('the current charts link to the paired release captures and the matching benchmark sections', () => {
  assert.deepEqual(releaseLabels, ['v0.0.53', 'v0.0.54'])
  assert.equal(latest.version, json('../package.json').zippEngineRelease)
  assert.equal(latest.source, json('../public/sandbox/manifest.json').commit.slice(0, 8))
  assert.equal(latest.measuredAt, '2026-12-24')
  assert.equal(latest.notes, `docs/releases/${latest.version}.md`)
  assert.equal(latest.report, `bench/comparison/${latest.version}.md`)
  for (const file of [latest.notes, latest.report]) assert.ok(existsSync(new URL(`../../${file}`, import.meta.url)), file)
  const page = html('/benchmarks/')
  assert.ok(page.includes('id="v0-0-54"'))
  const dataset = guide.extraStructuredData.find(item => item['@type'] === 'Dataset')
  assert.equal(dataset.datePublished, latest.measuredAt)
  const downloads = dataset.distribution.map(item => item.contentUrl)
  assert.equal(downloads.length, 6)
  for (const [chart, folder, suite, file = suite] of [
    ['BenchmarkSection', 'comparison', 'apps'],
    ['RustChart', 'rust', 'rust', 'windows'],
    ...['javascript', 'php', 'python', 'startup'].map(key => ['RuntimeChart', 'homepage', key]),
  ]) {
    const source = readFileSync(new URL(`../src/${chart}.tsx`, import.meta.url), 'utf8')
    const capture = `bench/${folder}/${latest.version}-${file}.json`
    assert.ok(source.includes(`${capture}?url&no-inline`), `${chart} offers ${capture}`)
    assert.ok(downloads.includes(`https://raw.githubusercontent.com/f2i-com/zipp.org/main/${capture}`), `Dataset links to ${capture}`)
    const id = `${suite}-54`
    const links = suite in latest.runtimes ? source.replaceAll('${language}', suite) : source
    assert.ok(links.includes(`/benchmarks/#${id}`), `${chart} links to #${id}`)
    assert.ok(page.includes(`id="${id}"`), `/benchmarks/#${id}`)
  }
})

test('the guide compares all eight WebAssembly downloads and the Full and Lite charts match the served files', () => {
  assert.deepEqual(latest.wasm.map(row => row.name), ['Full', 'Lite'])
  const release = content.pages.find(page => page.slug === 'releases')
  const assets = release.sections[0].blocks.find(block => block.type === 'table').rows
  const comparison = release.sections.find(section => section.id === 'javascript-downloads').blocks.find(block => block.type === 'table')
  assert.deepEqual(comparison.head.slice(2, 4), releaseLabels)
  assert.equal(comparison.rows.length, 4)
  // Each report records its own release beside the one before it, for both formats.
  const report = version => readFileSync(new URL(`../../bench/comparison/${version}.md`, import.meta.url), 'utf8').split(/\r?\n/)
  const [previousReport, archivedReport] = [report(latest.previous), report('0.0.51')]
  const cells = (lines, name) => lines.find(line => line.startsWith(`| ${name} |`))?.split(' | ')
  const [brotli, plain] = guideTables('wasm-downloads-54')
  const [oldBrotli, oldPlain] = guideTables('wasm-downloads')
  const bytes = cell => Number(cell.replaceAll(',', '').replace('−', '-'))
  const modules = [
    ['Full', 'JavaScript Full', 'javascript'], ['Lite', 'JavaScript Lite', 'javascript-lite'],
    ['TypeScript', 'JS + TypeScript', 'javascript-typescript'], ['PHP', 'JS + PHP', 'javascript-php'],
    ['Python', 'JS + Python with Torch', 'javascript-python'], ['Python base', 'JS + Python base', 'javascript-python-base'],
    ['Torch', 'Torch add-on', 'torch-package'], ['Rust', 'JS + Rust', 'javascript-rust'],
  ]
  for (const [table, archive, delivery, column, suffix] of [
    [plain, oldPlain, 'Raw', 2, ''], [brotli, oldBrotli, 'Brotli', 4, '.br'],
  ]) {
    assert.deepEqual(table.head.slice(1, 3), releaseLabels)
    assert.equal(table.rows.length, modules.length)
    for (const [label, oldName, variant] of modules) {
      const [prior, archived] = [cells(previousReport, oldName), cells(archivedReport, oldName)]
      assert.ok(prior && archived, oldName)
      assert.equal(archive.rows.find(([name]) => name === label)?.[2], archived[column - 1], `v0.0.50 ${label} ${delivery}`)
      const file = `zipp-${latest.version}-${variant}.wasm${suffix}`
      const current = assets.find(([name]) => name === `\`${file}\``)?.[1]
      assert.ok(current, `${file} in the published assets`)
      const row = table.rows.find(([name]) => name === label)
      assert.deepEqual(row?.slice(1, 3), [prior[column], current], file)
      assert.equal(bytes(row[3]), bytes(current) - bytes(prior[column]), file)
      const wasm = latest.wasm.find(entry => entry.name === label)
      if (!wasm) continue
      const chart = suffix ? [wasm.previousBr, wasm.currentBr] : [wasm.previous, wasm.current]
      assert.deepEqual(chart, [bytes(prior[column]), bytes(current)], file)
      const pair = comparison.rows.find(([name, format]) => name === label && format === delivery)
      assert.deepEqual(pair?.slice(2), row.slice(1), file)
      const path = label === 'Lite' ? `container-demo/runtime/engines/zipp-javascript-lite.wasm${suffix}` : `sandbox/${file}`
      assert.equal(readFileSync(new URL(`../public/${path}`, import.meta.url)).byteLength, chart[1], file)
    }
  }
})

test('the web app chart and guide use all three engines from the same 100-iteration run', () => {
  const engines = ['previous', 'current', 'node']
  const raw = appCapture
  assert.deepEqual(Object.keys(raw.engine_sha256).sort(), [...engines].sort())
  // SHA256SUMS for each release's Windows x86-64 portable CLI.
  assert.equal(raw.engine_sha256.previous, 'ecabf67e9b4e7ba085dedf73928a7b426fb07be060e7745be8597b335c46d219')
  assert.equal(raw.engine_sha256.current, '6f7e57ec3911a158c7c11969847cc6350539c3805a912ef641460e734afd0a5a')
  assert.equal(raw.verify_output, true)
  assert.equal(raw.imports, 'all')
  assert.equal(raw.mask, 0xff)
  assert.equal(raw.iters, 100)
  assert.equal(raw.reps, 6)
  assert.equal(latest.iters, raw.iters)
  assert.equal(latest.reps, raw.reps)
  assert.deepEqual(latest.apps.map(row => row.id), ['linkedom', 'defuddle', 'webforai'])
  assert.equal(raw.observations.length, latest.apps.length * engines.length * raw.reps)
  const [table] = guideTables('apps-54')
  assert.deepEqual(table.head.slice(2, 4), releaseLabels)
  assert.equal(table.rows.length, latest.apps.length * 3)
  for (const app of latest.apps) {
    const observations = raw.observations.filter(r => r.kind === app.id)
    assert.ok(observations.every(r => Number.isInteger(r.outLen) && r.outLen > 0 && r.head && r.tail))
    const signatures = observations.map(r => JSON.stringify([r.outLen, r.head, r.tail]))
    assert.equal(new Set(signatures).size, 1, `${app.name} output signatures`)
    for (const [metric, label, field] of [['first', 'First call', 'firstMs'], ['warm', 'Warm call', 'warm'], ['wall', 'Whole process', 'wall_ms']]) {
      const row = table.rows.find(([name, test]) => name === app.name && test === label)
      assert.ok(row, `${app.id} ${metric}`)
      for (const [index, engine] of engines.entries()) {
        const runs = observations.filter(r => r.engine === engine)
        assert.deepEqual(runs.map(r => r.rep).sort(), [0, 1, 2, 3, 4, 5])
        const times = runs.map(r => metric === 'warm' ? median(r.warm, raw.iters) : r[field])
        const value = median(times, raw.reps)
        assert.equal(app[metric][engine], value, `${app.id} ${metric} ${engine}`)
        checkMs(row[index + 2], value, `${app.id} ${metric} ${engine}`)
      }
      const times = app[metric]
      for (const [key, ref] of [['vsPrevious', 'previous'], ['vsNode', 'node']]) {
        assert.ok(Math.abs(times[key] - 100 * (times.current / times[ref] - 1)) <= 0.005001)
      }
    }
  }
})

for (const [key, language, references, groups] of [
  ['javascript', 'JavaScript', ['node', 'bun', 'deno', 'quickjs'], { main: 10, diagnostic: 3 }],
  ['php', 'PHP', ['php'], { php: 4 }],
  ['python', 'Python', ['cpython'], { macro: 6, micro: 30 }],
]) test(`${language} medians and both guide tables match the paired release capture`, () => {
  const capture = runtimeCapture(key)
  const archive = runtimeCapture(key, latest.previous)
  const suite = latest.runtimes[key]
  const names = ['zipp', ...references, 'previous']
  const { engines } = capture
  assert.equal(capture.suite, key)
  assert.equal(capture.mask, '0xff')
  assert.equal(capture.reps, key === 'javascript' ? 6 : 12)
  assert.deepEqual(Object.keys(engines).sort(), [...names].sort())
  assert.equal(engines.zipp.sha256, appCapture.engine_sha256.current)
  assert.equal(engines.previous.sha256, appCapture.engine_sha256.previous)
  assert.deepEqual(engines.previous, archive.engines.zipp)
  for (const ref of references) assert.deepEqual(engines[ref], archive.engines[ref])
  if (key === 'javascript') {
    assert.equal(engines.node.sha256, appCapture.engine_sha256.node)
    assert.equal(engines.node.version, latest.node)
    assert.match(engines.quickjs.version, /^QuickJS version /)
  } else {
    const dll = `zipp_lang_${key}.dll`
    assert.match(engines.zipp.plugin[dll], /^[a-f0-9]{64}$/)
    assert.notEqual(engines.zipp.plugin[dll], engines.previous.plugin[dll])
    if (key === 'php') assert.deepEqual(engines.php.args, ['-n'])
  }
  assert.equal(suite.date, capture.started.slice(0, 10))
  assert.equal(suite.date, latest.measuredAt)
  assert.equal(suite.reps, capture.reps)
  assert.deepEqual(suite.engines.map(e => e.id), names)
  for (const engine of suite.engines) {
    assert.equal(engine.version, engines[engine.id].version.match(/\d+[.-]\d+[.-]\d+/)[0])
  }
  assert.equal(suite.engines[0].version, latest.version)
  assert.equal(suite.engines.at(-1).version, latest.previous)
  assert.equal(suite.rows.length, capture.rows.length)
  assert.equal(capture.rows.length, archive.rows.length)
  for (const [group, count] of Object.entries(groups)) {
    assert.equal(suite.rows.filter(row => row.group === group).length, count)
  }
  const metrics = key === 'javascript' ? ['wall'] : ['wall', 'work']
  for (const [index, row] of suite.rows.entries()) {
    const script = capture.rows[index]
    assert.equal(row.id, script.path.split('/').pop().split('.')[0])
    assert.match(script.stdoutSha256, /^[a-f0-9]{64}$/)
    for (const field of ['path', 'sha256', 'stdoutSha256']) assert.equal(script[field], archive.rows[index][field])
    // The Windows captures used CRLF for JS and Python, LF for PHP. Check the same bytes on any checkout.
    const source = readFileSync(new URL(`../../${script.path}`, import.meta.url), 'utf8').replaceAll('\r\n', '\n')
    assert.equal(sha256(key === 'php' ? source : source.replaceAll('\n', '\r\n')), script.sha256, script.path)
    for (const metric of metrics) {
      const times = script[metric + 'Ms']
      assert.deepEqual(Object.keys(times).sort(), [...names].sort())
      assert.deepEqual(row[metric], names.map(id => median(times[id], suite.reps)), `${row.id} ${metric}`)
      if (metric === 'work') {
        for (const id of names) assert.ok(times[id].every((ms, i) => ms <= script.wallMs[id][i]))
      }
    }
  }
  const tables = guideTables(`${key}-54`)
  assert.equal(tables.length, 2)
  for (const [build, table, selected] of [['release', tables[0], 0], ['previous', tables[1], names.length - 1]]) {
    assert.ok(table.caption.includes(`v${suite.engines[selected].version}`), `${language} ${build} table names the right release`)
    assert.equal(table.rows.length, references.length * metrics.length)
    for (const ref of references) for (const column of metrics) {
      const index = names.indexOf(ref)
      const engine = suite.engines[index]
      const ratios = suite.rows.map(row => row[column][index] / row[column][selected])
      const mean = Math.exp(ratios.reduce((sum, ratio) => sum + Math.log(ratio), 0) / ratios.length)
      const filter = key === 'javascript' ? 'vs=' + ref : 'measure=' + column
      const link = `/?bench=${key}&build=${build}&${filter}#benchmarks`
      const entry = table.rows.find(row => row[2].includes(link))
      assert.ok(entry, link)
      assert.equal(entry[0], language)
      assert.equal(entry[1], `${engine.name} ${engine.version}`)
      assert.equal(entry[3], `${mean.toFixed(2)}×`)
      assert.equal(entry[4], `${ratios.filter(ratio => ratio > 1).length} of ${ratios.length}`)
      assert.ok(html('/benchmarks/').includes(`href="${escapeHtml(link)}"`))
    }
  }
})

test('Rust charts compare matching programs and keep startup and build times separate', () => {
  const { rust } = latest
  const capture = json(`../../bench/rust/${latest.version}-windows.json`)
  const { engines } = capture
  const keys = ['current', 'native', 'previous']
  assert.deepEqual(Object.keys(engines).sort(), keys)
  for (const [key, version] of [['current', latest.version], ['previous', latest.previous]]) {
    assert.equal(engines[key].sha256, appCapture.engine_sha256[key])
    assert.ok(engines[key].version.startsWith(`zipp ${version} `))
    assert.match(engines[key].pluginSha256, /^[a-f0-9]{64}$/)
  }
  assert.notEqual(engines.previous.pluginSha256, engines.current.pluginSha256)
  assert.equal(rust.compiler, engines.native.version.split(' ').slice(0, 2).join(' '))
  assert.deepEqual(engines.native.flags, ['--edition=2021', '-C', 'opt-level=3'])
  assert.equal(capture.rustc.split('\n')[0], engines.native.version)
  assert.equal(capture.mask, '0xff')
  assert.equal(capture.priority, 'default')
  assert.equal(rust.date, capture.started.slice(0, 10))
  assert.equal(rust.date, latest.measuredAt)
  assert.equal(rust.reps, capture.reps)
  assert.equal(rust.reps, 21)
  assert.equal(rust.rows.length, 8)
  assert.deepEqual(capture.rows.map(row => row.id), ['startup', ...rust.rows.map(row => row.id)])
  const [table] = guideTables('rust-54')
  assert.deepEqual(table.head.slice(1, 3), releaseLabels)
  assert.equal(table.rows.length, rust.rows.length)
  for (const script of capture.rows) {
    assert.equal(script.path, `bench/rust/${script.id}.rs`)
    assert.equal(sha256(readFileSync(new URL(`../../${script.path}`, import.meta.url))), script.sha256)
    assert.match(script.nativeSha256, /^[a-f0-9]{64}$/)
    assert.ok(positive(script.compileMs))
    const isStartup = script.id === 'startup'
    const row = rust.rows.find(row => row.id === script.id)
    if (isStartup) {
      assert.equal(script.output, 'ok\n')
      assert.equal(script.workMs, null)
    } else {
      assert.match(script.output, /^\d+\n$/)
      assert.equal(row.compileMs, script.compileMs)
      const guideRow = table.rows.find(([name]) => name === row.name)
      assert.ok(guideRow, row.name)
      for (const [i, engine] of ['previous', 'current', 'native'].entries()) {
        checkMs(guideRow[i + 1], row.work[engine], `${row.name} ${engine}`)
        assert.ok(script.workMs[engine].every((ms, j) => ms <= script.wallMs[engine][j]))
      }
    }
    for (const metric of isStartup ? ['wall'] : ['work', 'wall']) {
      const values = isStartup ? rust.startup : row[metric]
      const times = script[metric + 'Ms']
      assert.deepEqual(Object.keys(values).sort(), keys)
      assert.deepEqual(Object.keys(times).sort(), keys)
      for (const engine of keys) {
        assert.ok(Math.abs(values[engine] - median(times[engine], rust.reps)) < 0.000001, `${script.id} ${metric} ${engine}`)
      }
    }
  }
})

test('PHP and Python startup medians use 36 launches of each matching release and reference', () => {
  const startup = runtimeCapture('startup')
  const [table] = guideTables('startup-54')
  assert.deepEqual(table.head.slice(1, 3), releaseLabels)
  assert.equal(table.rows.length, 2)
  for (const [lang, label, native, source] of [
    ['php', 'PHP', 'php', '<?php echo "ok", PHP_EOL;'],
    ['python', 'Python', 'cpython', 'print("ok")'],
  ]) {
    const { zipp, previous, [native]: reference } = runtimeCapture(lang).engines
    const check = startup[lang]
    assert.deepEqual(check.engines, { zipp, previous, native: reference })
    assert.equal(check.source, source)
    assert.equal(check.mask, '0xff')
    assert.equal(check.started.slice(0, 10), latest.measuredAt)
    assert.equal(check.reps, 36)
    const { wallMs } = check
    assert.deepEqual(Object.keys(wallMs).sort(), ['native', 'previous', 'zipp'])
    const expected = {
      reps: 36, zipp: median(wallMs.zipp, 36), previous: median(wallMs.previous, 36), reference: median(wallMs.native, 36),
    }
    assert.deepEqual(latest.startup[lang], expected)
    const row = table.rows.find(([name]) => name === label)
    assert.ok(row, label)
    for (const [index, key] of ['previous', 'zipp', 'reference'].entries()) {
      checkMs(row[index + 1], expected[key], `${lang} startup ${key}`)
    }
  }
})

test('the archived v0.0.50 sweep accounts for every measured pair and every case', () => {
  // These captures have simple, unquoted fields. Refuse new formats until reviewed.
  const rows = (version, header) => {
    const file = new URL(`../../bench/comparison/${version}.csv`, import.meta.url)
    const [columns, ...data] = readFileSync(file, 'utf8').trimEnd().split(/\r?\n/)
    if (header) assert.equal(columns, header)
    return data.map(line => {
      assert.ok(!line.includes('"'))
      const [suite, name, ...fields] = line.split(',')
      return [suite, name, ...fields.map(Number)]
    })
  }
  const cases = new Map(rows('0.0.49-local').map(([suite, name]) => [suite + ',' + name, []]))
  assert.equal(cases.size, 558)
  for (const [suite, name, rep, a, b] of rows('0.0.50-pairs', 'suite,case,rep,previous_ms,current_ms')) {
    const samples = cases.get(suite + ',' + name)
    assert.equal(samples.length, rep)
    assert.ok(positive(a) && positive(b))
    samples.push([a, b])
  }
  const totals = new Map()
  const header = 'suite,case,previous_ms,current_ms,time_change_pct,losses,pairs'
  for (const [suite, name, before, after, change, losses, pairs] of rows('0.0.50', header)) {
    const key = suite + ',' + name
    const samples = cases.get(key)
    assert.ok(cases.delete(key), key)
    assert.equal(pairs, 4)
    assert.equal(before, median(samples.map(([a]) => a), pairs))
    assert.equal(after, median(samples.map(([, b]) => b), pairs))
    assert.equal(losses, samples.filter(([a, b]) => b > a).length)
    const delta = (median(samples.map(([a, b]) => b / a), pairs) - 1) * 100
    assert.ok(Math.abs(delta - change) <= 0.00000501, key)
    const group = suite === 'python-nojit' ? 'Python interpreter' : suite === 'python-jit' ? 'Python JIT'
      : suite.startsWith('interp-') ? 'JS interpreter'
        : /^(wasm-full|wasmX-javascript-|regex-full)/.test(suite) ? 'Full Wasm'
          : /^(wasm-lite|wasmX-lite-|regex-lite)/.test(suite) ? 'Lite Wasm' : 'Native JS and TS'
    for (const label of [group, 'All suites']) {
      const counts = totals.get(label) ?? [0, 0, 0, 0]
      counts[0]++
      if (delta < 0) counts[1]++
      if (delta > 0) counts[2]++
      if (delta >= 1 && losses >= 3) counts[3]++
      totals.set(label, counts)
    }
  }
  assert.equal(cases.size, 0)
  for (const [label, ...cells] of guideTables('release-sweep')[0].rows) {
    assert.deepEqual(cells.map(Number), totals.get(label), label)
    totals.delete(label)
  }
  assert.equal(totals.size, 0)
})

test('archived retained-object medians and paired deltas match the v0.0.50 memory checks', () => {
  const raw = json('../../bench/comparison/0.0.50-rss.json')
  const archivedApps = json('../../bench/comparison/0.0.50-apps.json')
  assert.equal(raw.all_healthy, true)
  assert.equal(raw.gate_passed, true)
  assert.equal(raw.reps, 6)
  assert.equal(raw.configuration.objects, 250000)
  for (const [i, key] of ['previous', 'current'].entries()) {
    assert.equal(raw.engines_before[i].sha256, archivedApps.engine_sha256[key])
    assert.equal(raw.engines_after[i].sha256, archivedApps.engine_sha256[key])
  }
  const table = guideTables('peak-memory')[0]
  assert.deepEqual(table.rows.map(([n]) => Number(n)), raw.configuration.key_counts)
  for (const [keys, ...cells] of table.rows) {
    const row = raw.summary[`retained-${keys}-keys`]
    const bytes = [row.baseline_median_peak_rss_bytes, row.candidate_median_peak_rss_bytes, row.median_paired_delta_bytes]
    for (const [i, value] of bytes.entries()) {
      assert.ok(Math.abs(value / 2 ** 20 - Number(cells[i].replace('−', '-'))) <= 0.005001)
    }
  }
})
