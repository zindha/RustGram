import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { readFileSync } from 'node:fs';

export default defineConfig({
  plugins: [react(), {
    name: 'media-license-notices',
    generateBundle() {
      const notices = [
        ['Noto Emoji', 'node_modules/@fontsource/noto-emoji/LICENSE'],
        ['Lottie Web', 'node_modules/lottie-web/LICENSE.md'],
        ['Emoji Mart Data', 'node_modules/@emoji-mart/data/LICENSE'],
      ].map(([name, path]) => `${name}\n${readFileSync(new URL(path, import.meta.url), 'utf8')}`).join('\n\n');
      this.emitFile({ type: 'asset', fileName: 'media-licenses.txt', source: notices });
    },
  }],
  envPrefix: 'VITE_',
  server: {
    host: '127.0.0.1',
    port: 1420,
    strictPort: true,
  },
  clearScreen: false,
});
