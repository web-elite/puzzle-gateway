import { defineConfig } from "vite";

// The dashboard is served by the gateway itself in production. During
// development Vite proxies the admin API to the loopback server, so the admin
// key never has to travel anywhere but localhost.
//
// No React plugin is used on purpose: Vite's built-in esbuild transform already
// compiles TSX with the automatic JSX runtime (see `jsx` in tsconfig.json), and
// skipping the Babel-based plugin keeps the dependency tree small. The trade-off
// is a full page reload instead of React Fast Refresh during development.
export default defineConfig({
  server: {
    host: "127.0.0.1",
    port: 5173,
    strictPort: true,
    proxy: {
      "/admin/api": "http://127.0.0.1:9494",
    },
  },
  build: {
    outDir: "dist",
    sourcemap: false,
  },
});
