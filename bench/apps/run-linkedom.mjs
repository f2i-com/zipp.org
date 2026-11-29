import { parseHTML } from 'linkedom';
import { run } from './workloads.mjs';

await run('linkedom', { parseHTML }, process.argv[2]);
