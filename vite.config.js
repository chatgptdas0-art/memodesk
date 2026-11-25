import { defineConfig } from 'vite';

export default defineConfig({
  root: 'frontend',
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  build: {
    outDir: '../dist',
    emptyOutDir: true,
    target: ['es2022', 'chrome120'],
  },
});
