import { resolve } from 'node:path';
import { defineConfig } from 'vite';

// https://vitejs.dev/config
export default defineConfig({
  build: {
    rollupOptions: {
      external: ['node:sqlite'],
    },
  },
  resolve: {
    alias: {
      '@patbeam/craft': resolve(__dirname, '../../packages/patbeam-craft/src/index.ts'),
    },
  },
  define: {
    'process.env.GITHUB_OWNER': JSON.stringify(process.env.GITHUB_OWNER || 'flowleap-ai'),
    'process.env.GITHUB_REPO': JSON.stringify(process.env.GITHUB_REPO || 'patbeam'),
    'process.env.GOOSE_BUNDLE_NAME': JSON.stringify(process.env.GOOSE_BUNDLE_NAME || 'PatBeam'),
    'process.env.GOOSE_DISABLE_UPDATES': JSON.stringify(process.env.GOOSE_DISABLE_UPDATES ?? ''),
  },
});
