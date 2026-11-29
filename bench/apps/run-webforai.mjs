import { htmlToMarkdown } from 'webforai';
import { run } from './workloads.mjs';

await run('webforai', { htmlToMarkdown }, process.argv[2]);
