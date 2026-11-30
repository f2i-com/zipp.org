// Historical entry point, loading all three packages for every workload.
import { Defuddle } from 'defuddle/node';
import { parseHTML } from 'linkedom';
import { htmlToMarkdown } from 'webforai';
import { run } from './workloads.mjs';

await run(process.argv[2] || 'defuddle', { Defuddle, parseHTML, htmlToMarkdown }, process.argv[3]);
