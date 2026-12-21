// Opt-in adapter for the pinned LinkeDOM ESM implementation. The caller owns
// the adapter and constructs the options. Do not wrap general css-select calls.
import { parse } from 'css-what';

function independent(groups) {
  if (groups.length === 0) return false;
  for (const group of groups) {
    if (group.length === 0) return false;
    for (const token of group) {
      // No scope, traversal, nested selectors, namespaces or stateful pseudos.
      if (token.namespace != null ||
          (token.type !== 'tag' && token.type !== 'universal' && token.type !== 'attribute'))
        return false;
    }
  }
  return true;
}

// css-select sorts groups and normalizes attribute names in place. Admitted
// tokens have only primitive fields, so copying each token is sufficient.
function copyGroups(groups) {
  return groups.map(group => group.map(token => ({ ...token })));
}

export function createSelectorCache(css, adapter, parsedOnly, stats) {
  const queries = new WeakMap();
  const tests = new WeakMap();

  function prepare(element, selector, options) {
    // LinkeDOM also passes context for literal ":scope" inside an attribute.
    // Preserve that decision even when the parsed selector looks independent.
    if (typeof selector !== 'string' || selector.length > 256 ||
        options.xmlMode || options.context !== undefined || options.adapter !== adapter) {
      if (stats) stats.bypasses++;
      return css.compile(selector, options);
    }
    const doc = element.ownerDocument;
    const documents = options.strict ? tests : queries;
    let entries = documents.get(doc);
    const saved = entries?.get(selector);
    if (saved !== undefined) {
      if (stats) stats.hits++;
      return parsedOnly ? css.compile(copyGroups(saved), options) : saved;
    }

    const groups = parse(selector);
    if (!independent(groups)) {
      if (stats) stats.bypasses++;
      return css.compile(groups, options);
    }
    // Publish only after a successful compile. Never store nodes, match
    // results or the returned NodeList. Each invocation reads the live DOM.
    const predicate = css.compile(parsedOnly ? copyGroups(groups) : groups, options);
    if (!entries) {
      entries = new Map();
      documents.set(doc, entries);
    }
    if (entries.size >= 32) {
      entries.clear();
      if (stats) stats.clears++;
    }
    entries.set(selector, parsedOnly ? groups : predicate);
    if (stats) stats.inserts++;
    return predicate;
  }

  function is(element, selector, options) {
    // css-select.is also accepts a user-supplied function.
    return typeof selector === 'string'
      ? prepare(element, selector, options)(element)
      : css.is(element, selector, options);
  }
  return { prepare, is };
}
