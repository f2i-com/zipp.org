import type { CloudflareConfig, WorkerConfig } from '@cloudflare/vite-plugin'
import config from './wrangler.json' with { type: 'json' }

// TypeScript widens string literals from JSON. The plugin validates this
// option when it loads the config.
type NotFoundHandling = NonNullable<WorkerConfig['assets']>['notFoundHandling']

// Vite plugin v2 builds the assets directory itself. Keep the Worker and
// routing settings shared with the standalone Wrangler CLI.
export default {
  worker: {
    name: config.name,
    compatibilityDate: config.compatibility_date,
    entrypoint: config.main,
    assets: {
      runWorkerFirst: config.assets.run_worker_first,
      notFoundHandling: config.assets.not_found_handling as NotFoundHandling,
    },
  },
} satisfies CloudflareConfig
