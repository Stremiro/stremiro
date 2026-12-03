import babel from '@rolldown/plugin-babel';
import tailwindcss from '@tailwindcss/vite';
import react, { reactCompilerPreset } from '@vitejs/plugin-react';
import { defineConfig, type ConfigEnv, type UserConfig } from 'vite';
import tauri from './src-tauri/tauri.conf.json' with { type: 'json' };

const host = process.env.TAURI_DEV_HOST;
const port = Number(new URL(tauri.build.devUrl).port);
const [webviewMajor] = tauri.bundle.windows.minimumWebview2Version.split('.');

export default defineConfig(({ command }) => {
  const compiler = { parallel: command === 'build', presets: [reactCompilerPreset()] };
  return {
    plugins: [
      react(),
      ...[false, true].map(async (sourceMap) =>
        Object.assign(await babel({ ...compiler, sourceMap }), {
          apply: (config: UserConfig, env: ConfigEnv) =>
            sourceMap === (env.command === 'serve' || Boolean(config.build?.sourcemap)),
        }),
      ),
      tailwindcss(),
    ],
    resolve: { tsconfigPaths: true },

    build: {
      target: `chrome${webviewMajor}`,
      modulePreload: { polyfill: false },
    },

    // Keep Rust compile errors visible instead of clearing the screen.
    clearScreen: false,
    server: {
      port,
      strictPort: true,
      host: host || false,
      ws: host
        ? {
            protocol: 'ws',
            host,
            port: port + 1,
          }
        : undefined,
      watch: {
        // Rust sources rebuild through Cargo, not Vite.
        ignored: ['**/src-tauri/**'],
      },
    },
  };
});
