// Instrumented projects only. Equal DOM results alone would also pass if the
// cache never ran, or if the two experimental modes did the same work.
import { DOMParser, parseHTML } from 'linkedom';
import { counts, prepareMatch } from './node_modules/linkedom/esm/shared/matches.js';

function check(test, message) {
  if (!test) throw new Error(message + ' ' + JSON.stringify(counts));
}
function element() {
  return parseHTML('<main class="a"></main>').document.documentElement;
}

const root = element();
const other = element();
const selector = 'main.a';
const original = prepareMatch(root, selector);
const again = prepareMatch(root, selector);
check((original === again) === (process.argv[2] === 'compiled'), 'predicate identity');
root.closest(selector);
root.matches(selector);
root.matches(selector);
other.querySelector(selector);
check(counts.hits === 3 && counts.inserts === 3, 'document and strict partitions');

const xml = new DOMParser().parseFromString('<main/>', 'text/xml');
for (let i = 0; i < 2; ++i) {
  xml.querySelector(selector);
  for (const value of [':scope', '[title=":scope"]', 'main:has(.a)', 'main > a',
                       'a, b:not(.c)', 'a'.repeat(257)]) {
    root.querySelector(value);
  }
  for (const invalid of ['*|main', 'main,']) {
    let failed = false;
    try { root.querySelector(invalid); }
    catch { failed = true; }
    check(failed, 'invalid selector must throw');
  }
}
check(counts.bypasses === 16 && counts.hits === 3 && counts.inserts === 3, 'bypass');

for (let i = 0; i < 32; ++i) root.querySelector('.k' + i);
check(counts.clears === 1 && counts.inserts === 35, 'capacity');
root.querySelector(selector);
root.matches(selector);
other.querySelector(selector);
check(counts.hits === 5 && counts.inserts === 36, 'overflow changed other partitions');
console.log(JSON.stringify(counts));
