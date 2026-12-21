// Import this module from the prepared project to use its LinkeDOM instance.
import { Defuddle } from 'defuddle/node';
import { parseHTML } from 'linkedom';

export async function toMarkdown(html, url) {
  const { document } = parseHTML(html);
  const result = await Defuddle(document, url, { markdown: true, useAsync: false });
  return result?.contentMarkdown ?? result?.content ?? '';
}
