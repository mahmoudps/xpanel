import { defineConfig } from 'vitest/config'

export default defineConfig({
  test: {
    environment: 'node',
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test-setup.ts'],
    // A whole page renders in 1 to 2 seconds; a busy machine takes several times that.
    testTimeout: 20_000,
  },
})
