import { defineConfig } from 'vite'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'

// Dev: `pnpm dev` serves the frontend on :5173 and proxies /api and /auth to the Rust backend.
// Prod: `pnpm build` writes static files to dist/, served by kutup-ai-gateway (static_dir) or any web server.
export default defineConfig({
  plugins: [tailwindcss(), react()],
  server: {
    port: 5173,
    proxy: {
      '/api': { target: 'http://127.0.0.1:18095', changeOrigin: false },
      '/auth': { target: 'http://127.0.0.1:18095', changeOrigin: false },
    },
  },
  build: { outDir: 'dist', sourcemap: false, chunkSizeWarningLimit: 1500 },
})
