// Run in a project containing LinkeDOM, then compare every JSON row to stock Node.
import { DOMParser, parseHTML } from 'linkedom';

const id = n => n === null ? null : n.id || n.localName;
function observe(fn) {
  try { return fn(); }
  catch (e) { return ['error', e.name, e.name === 'Error' ? e.message : '']; }
}
function row(...items) {
  console.log(JSON.stringify(items));
}
function probe(stage, root, node, selector) {
  const all = observe(() => Array.from(root.querySelectorAll(selector), id));
  const first = observe(() => id(root.querySelector(selector)));
  const match = observe(() => node.matches(selector));
  const closest = observe(() => id(node.closest(selector)));
  row(stage, selector, all, first, match, closest);
}

const { document } = parseHTML('<html><body><main id="m"><section id="a" class="hot"><i id="x" class="left"></i><span id="s" class="tag" data-code="ABC">pink</span><b id="z"></b></section><section id="b"><span id="t" class="tag">green</span></section></main></body></html>');
const [main, a, b, x, s, t, z] = ['m', 'a', 'b', 'x', 's', 't', 'z'].map(k => document.getElementById(k));
const selectors = [
  'span', 'SPAN', 'svg', '.hot', '.tag', '#s', 'section, i, .tag',
  '[DATA-CODE]', '[data-code="abc" i]', '[data-code="abc" s]', '[class~="tag"]',
  '.hot span', '.hot > span', 'i + span', '.left ~ span', 'span + b', 'section + section span',
  'section:has(.mark)', 'section:has(.mark) span', 'section:has(> .mark)',
  'section:has(+ section .mark)', 'section:has(:scope > span)', 'section:not(:has(.mark))',
  ':is(i, span):not(.mark)', ':where(.hot, .tag)', ':not(:is(.hot, .tag))',
  'span:contains(pink)', 'section:contains(green) span', 'section:icontains(GREEN)',
  'span:first-child', 'span:last-child', 'span:nth-child(2n+1)', 'span:empty',
  ':scope', ':scope > span', ':scope .tag', ':is(:scope > span, #x)', '> span', '+ span', '~ span'
];
function snapshot(stage) {
  for (const sel of selectors) {
    probe(stage + '/tree', main, s, sel);
    probe(stage + '/a', a, s, sel);
    probe(stage + '/b', b, t, sel);
  }
}
snapshot('initial');
s.className = 'mark tag';
s.setAttribute('data-code', 'abc');
s.textContent = 'green';
a.className = '';
snapshot('gain');
b.className = 'hot';
s.removeAttribute('data-code');
s.textContent = '';
b.insertBefore(s, t);
snapshot('move');
x.remove();
s.className = '';
t.className = 'mark';
b.appendChild(s);
snapshot('loss');
const fragment = document.createDocumentFragment();
fragment.appendChild(b);
snapshot('detach');
for (const sel of selectors) probe('fragment', fragment, s, sel);
main.insertBefore(b, a);
a.insertBefore(s, z);
a.insertBefore(x, s);
a.className = 'hot';
s.className = 'tag';
t.className = '';
s.textContent = 'pink';
snapshot('reattach');

// The same selectors must honor each document's tag and attribute casing.
const parser = new DOMParser();
const xml = parser.parseFromString('<root><Thing id="upper" DATA-X="A"/><thing id="lower" data-x="a"/></root>', 'text/xml');
const svg = parser.parseFromString('<svg><linearGradient id="gradient" viewBox="1"/><path id="pin" xlink:href="#shape"/></svg>', 'image/svg+xml');
const html = parseHTML('<main><Thing id="html" DATA-X="A"></Thing><svg><linearGradient id="lg" viewBox="1"></linearGradient></svg></main>').document;
for (const sel of ['Thing', 'thing', 'THING', '[DATA-X]', '[data-x]', 'Thing[DATA-X="A"]',
                   'linearGradient', 'lineargradient', 'svg', '[viewBox]', '[viewbox]',
                   '[xlink\\:href]', 'svg|path', '*|path', '[xlink|href]', 'svg > *']) {
  for (const [name, doc] of [['html',html], ['xml',xml], ['svg',svg], ['html2',html], ['xml2',xml]]) {
    probe(name, doc, doc.documentElement.firstElementChild, sel);
  }
}

// Repeating invalid queries alongside valid ones catches partial cache inserts.
s.id = '123';
s.className = 'a:b café 💡';
s.setAttribute('data-special', ':scope');
for (let i = 0; i < 3; ++i) {
  for (const sel of ['.a\\:b', '.caf\\e9 ', '.café', '.\\1f4a1 ', '#\\31 23', '[data-special=":scope"]',
                     'section:has(> :is(.a\\:b, .tag))', 'span,', 'span', '[', '[broken="', ':is(',
                     'x > > y', 'span)', ':not(.x,)', 'span::before', ':unknown', '', 'span,,b',
                     '__proto__', 'constructor', 'toString', 'length', 'span, .tag']) {
    probe('syntax' + i, main, s, sel);
  }
}

// Exercise keys displaced by more than 1,024 distinct successful compilations.
for (const n of [0, 1, 1024, 1025]) {
  s.setAttribute('data-k', String(n));
  probe('before', main, s, '[data-k="' + n + '"]');
}
for (let i = 0; i < 1030; ++i) probe('fill', main, s, '[data-k="' + i + '"]');
for (const n of [0, 1, 1024, 1025]) {
  s.setAttribute('data-k', String(n));
  probe('after', main, s, '[data-k="' + n + '"]');
}

// LinkeDOM passes context even for literal :scope inside attribute values.
for (const root of [a, b, a]) probe('literal', root, s, '[data-special=":scope"]');

// A cached predicate still has to perform each observable read. A reader
// may re-enter another query or throw, even on a hit.
const query = 'span[data-live]';
const saved = a.querySelectorAll(query);
const has = s.hasAttribute;
let reads = 0;
s.hasAttribute = function (name) {
  if (name !== 'data-live') return has.call(this, name);
  if (++reads === 2) throw new Error('attribute read');
  b.querySelectorAll(query);
  return reads % 2 === 1;
};
for (let i = 0; i < 4; ++i) {
  row('reader', observe(() => Array.from(a.querySelectorAll(query), id)), reads);
}
delete s.hasAttribute;
s.setAttribute('data-live', '');
const fresh = a.querySelectorAll(query);
row('identity', saved !== fresh, saved.length, fresh.length);

// User-provided functions and mutable token arrays belong to the caller.
const predicate = node => node === s;
predicate.includes = () => false;
row('callable', s.matches(predicate), t.matches(predicate));
const tokens = [[{type: 'tag', name: 'span', namespace: null}]];
for (const name of ['span', 'i', 'span']) {
  tokens[0][0].name = name;
  probe('tokens', a, s, tokens);
}
