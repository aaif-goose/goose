import { resolve } from 'node:path';
import { defineConfig } from 'vite';

// https://vitejs.dev/config
export default defineConfig({
  resolve: {
    alias: {
      '@patbeam/craft': resolve(__dirname, '../../packages/patbeam-craft/src/index.ts'),
    },
  },
  build: {
    ssr: true,
    outDir: '.vite/build',
    rollupOptions: {
      input: 'src/preload.ts',
      output: {
        format: 'cjs',
        entryFileNames: 'preload.js'
      },
      external: ['electron']
    }
  }
});
