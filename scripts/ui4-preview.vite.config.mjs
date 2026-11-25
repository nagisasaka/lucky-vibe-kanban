import { loadConfigFromFile } from "../packages/local-web/node_modules/vite/dist/node/index.js";
import { fileURLToPath } from "node:url";
import path from "node:path";
const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const web = path.join(repo, "packages/local-web");
const loaded = await loadConfigFromFile(
  { command: "serve", mode: "development" },
  path.join(web, "vite.config.ts"),
  web,
);
if (!loaded) throw Error("Existing Vite configuration missing");
export default {
  ...loaded.config,
  root: web,
  envDir: path.join(repo, "../.lvk/local/ui4-preview/empty-env"),
  cacheDir: path.join(repo, "../.lvk/local/ui4-preview/vite-cache"),
  server: {
    ...loaded.config.server,
    host: "127.0.0.1",
    port: 18444,
    strictPort: true,
    open: false,
    allowedHosts: ["preview2.luckyvibekanban.com"],
    cors: { origin: "https://preview2.luckyvibekanban.com" },
    hmr: {
      protocol: "wss",
      host: "preview2.luckyvibekanban.com",
      clientPort: 443,
    },
    proxy: {
      "/api": {
        target: "http://127.0.0.1:18446",
        changeOrigin: false,
        ws: true,
      },
    },
    fs: {
      strict: true,
      allow: [
        "packages/local-web/index.html",
        "packages/local-web/src",
        "packages/web-core/src",
        "packages/ui/src",
        "shared",
        "node_modules",
        "packages/local-web/node_modules",
        "packages/web-core/node_modules",
        "packages/ui/node_modules",
      ].map((p) => path.join(repo, p)),
      deny: [
        "**/.build/**",
        "**/scripts/ui4-preview.vite.config.mjs",
        "**/.lvk/local/**",
        "**/.lvk/shared/**",
        "**/.git/**",
        "**/.env*",
        "**/*.{pem,crt,key,sqlite,sqlite3,db,token}",
        "**/db.v2.sqlite*",
        "**/access-*.json",
        "**/auth*.json",
      ],
    },
  },
};
