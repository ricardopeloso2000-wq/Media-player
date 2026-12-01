import fs from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import { build, defineConfig, type Plugin } from 'vite';

const __dirname = dirname(fileURLToPath(import.meta.url));
const rootDir = __dirname;
const srcDir = resolve(rootDir, 'src');
const publicDir = resolve(rootDir, 'public');
const outDir = resolve(rootDir, 'dist');

const webSdkDistEntry = resolve(rootDir, '../../packages/web-sdk/dist/index.js');
const sharedAliases = {
  '@floatplay/protocol': resolve(rootDir, '../../packages/protocol/src/index.ts'),
  '@floatplay/web-sdk': fs.existsSync(webSdkDistEntry)
    ? webSdkDistEntry
    : resolve(rootDir, '../../packages/web-sdk/src/index.ts'),
};

function buildMv3EntriesPlugin(): Plugin {
  return {
    name: 'floatplay-mv3-entries',
    apply: 'build',
    async closeBundle() {
      const scriptTargets: Array<{
        entry: string;
        fileName: string;
        format: 'es' | 'iife';
        name?: string;
      }> = [
        {
          entry: resolve(srcDir, 'background.ts'),
          fileName: 'background.js',
          format: 'es',
        },
        {
          entry: resolve(srcDir, 'content/videoDetector.ts'),
          fileName: 'content/videoDetector.js',
          format: 'iife',
          name: 'FloatPlayVideoDetector',
        },
        {
          entry: resolve(srcDir, 'content/stremioWebAdapter.ts'),
          fileName: 'content/stremioWebAdapter.js',
          format: 'iife',
          name: 'FloatPlayStremioWebAdapter',
        },
      ];

      for (const target of scriptTargets) {
        await build({
          configFile: false,
          publicDir: false,
          resolve: {
            alias: sharedAliases,
          },
          define: {
            'process.env.NODE_ENV': JSON.stringify('production'),
          },
          build: {
            outDir,
            emptyOutDir: false,
            sourcemap: false,
            minify: true,
            lib: {
              entry: target.entry,
              formats: [target.format],
              name: target.name,
              fileName: () => target.fileName,
            },
            rollupOptions: {
              output: {
                inlineDynamicImports: true,
                extend: false,
              },
            },
          },
        });
      }

      // Emit Firefox MV3 compatible bundle into dist-firefox/
      const firefoxOutDir = resolve(rootDir, 'dist-firefox');
      fs.rmSync(firefoxOutDir, { recursive: true, force: true });
      fs.cpSync(outDir, firefoxOutDir, { recursive: true });
      const manifestPath = resolve(firefoxOutDir, 'manifest.json');
      if (fs.existsSync(manifestPath)) {
        const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8')) as Record<
          string,
          unknown
        >;
        manifest.background = {
          scripts: ['background.js'],
          type: 'module',
        };
        manifest.browser_specific_settings = {
          gecko: {
            id: 'companion@floatplay.app',
            strict_min_version: '121.0',
          },
        };
        fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
      }
    },
  };
}

export default defineConfig({
  root: srcDir,
  publicDir,
  base: './',
  plugins: [react(), buildMv3EntriesPlugin()],
  resolve: {
    alias: sharedAliases,
  },
  build: {
    outDir,
    emptyOutDir: true,
    sourcemap: false,
    rollupOptions: {
      input: {
        popup: resolve(srcDir, 'popup/index.html'),
      },
      output: {
        entryFileNames: 'popup/[name].js',
        chunkFileNames: 'popup/[name]-[hash].js',
        assetFileNames: 'popup/[name]-[hash][extname]',
      },
    },
  },
});
