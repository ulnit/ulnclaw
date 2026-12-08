import { defineConfig } from 'vitest/config'

import { workerSlotLimit } from '../upstream-scripts/vitest-worker-slots.mjs'

export default defineConfig(async () => ({
  test: {
    maxWorkers: await workerSlotLimit()
  }
}))
