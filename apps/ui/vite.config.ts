import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

const apiTarget = process.env.XPANEL_API_ORIGIN ?? 'http://127.0.0.1:12083'

export default defineConfig({
  plugins: [react(), tailwindcss()],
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
