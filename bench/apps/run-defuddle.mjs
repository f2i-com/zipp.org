import { Defuddle } from 'defuddle/node';
import { parseHTML } from 'linkedom';
import { run } from './workloads.mjs';

await run('defuddle', { Defuddle, parseHTML }, process.argv[2]);
