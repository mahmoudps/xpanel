import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

const apiTarget = process.env.XPANEL_API_ORIGIN ?? 'http://127.0.0.1:12083'

/**
 * One shell per panel: nginx answers each listener with its own, so the title and colours are the
 * panel's before any script runs. `index.html` is xPanel's.
 */
const panelShells = (): Plugin => ({
  name: 'panel-shells',
  enforce: 'post',
  generateBundle(_, bundle) {
    const index = bundle['index.html']
    if (index?.type !== 'asset') throw new Error('index.html was not emitted')
    for (const [surface, title] of [['xwhm', 'xWHM'], ['xmail', 'xMail']] as const) {
      const source = String(index.source)
        .replace('data-surface="xpanel"', `data-surface="${surface}"`)
        .replace('<title>xPanel</title>', `<title>${title}</title>`)
      if (!source.includes(`"${surface}"`) || !source.includes(`>${title}<`)) {
        throw new Error(`the ${surface} shell keeps xPanel's title or surface`)
      }
      this.emitFile({ type: 'asset', fileName: `${surface}.html`, source })
    }
  },
})

export default defineConfig({
  plugins: [react(), tailwindcss(), panelShells()],
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      '/api': {
        target: apiTarget,
        changeOrigin: false,
        ws: true,
      },
      '/branding': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/login/handoff': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/login/temporary': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/share': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/nic': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/hook': {
        target: apiTarget,
        changeOrigin: false,
      },
      '/mail/unsubscribe': {
        target: apiTarget,
        changeOrigin: false,
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    target: 'es2024',
    cssCodeSplit: false,
    rollupOptions: {
      // The panel, and the page a new server serves while xPanel is installed on it.
      input: ['index.html', 'setup.html'],
      output: {
        manualChunks(id) {
          if (id.includes('/node_modules/@xterm/')) {
            return 'terminal-vendor'
          }
          if (id.includes('/node_modules/react/') || id.includes('/node_modules/react-dom/') || id.includes('/node_modules/react-router/')) {
            return 'react-vendor'
          }
          if (id.includes('/node_modules/@radix-ui/')) {
            return 'radix-vendor'
          }
          if (id.includes('/node_modules/lucide-react/')) {
            return 'icons-vendor'
          }
          return undefined
        },
      },
    },
  },
})
