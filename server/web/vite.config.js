import { isAbsolute, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

const webRoot = fileURLToPath(new URL('.', import.meta.url));

async function releaseInventory() {
  const { XSSI_BUILD_TOOLS_DIR: tools, XSSI_FRONTEND_METADATA_FILE: output } = process.env;
  if (!tools && !output) return [];
  if (!tools || !output || !isAbsolute(tools) || !isAbsolute(output)) {
    throw new Error('Release inventory requires absolute tools and output paths');
  }
  const { runtimeInventory } = await import(pathToFileURL(join(tools, 'scripts/frontend_build.mjs')).href);
  return [runtimeInventory({ output, root: webRoot })];
}

export default defineConfig(async () => ({
  root: webRoot,
  plugins: [react(), ...await releaseInventory()],
  server: {
    proxy: {
      '/api': {
        target: process.env.HANDY_DESK_SERVER_WEB_API_ORIGIN || 'http://127.0.0.1:18104',
        // The server compares the incoming Host and Origin on admin writes.
        changeOrigin: false,
      },
    },
  },
}));
