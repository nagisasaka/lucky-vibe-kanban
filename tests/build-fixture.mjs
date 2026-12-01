// esbuild fixtures use Vite's normal glob transform for the catalog module.
import { build as esbuild } from "esbuild";
import { build as viteBuild } from "vite";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

const catalogs = fileURLToPath(
  new URL("../packages/web-core/src/i18n/catalogs.ts", import.meta.url),
);
let catalogBundle;

async function buildCatalogs() {
  const [{ output }] = await viteBuild({
    configFile: false,
    publicDir: false,
    logLevel: "silent",
    build: {
      write: false,
      minify: false,
      lib: { entry: catalogs, formats: ["es"] },
    },
  });
  return output[0].code;
}

export function build(options) {
  return esbuild({
    ...options,
    plugins: [
      ...(options.plugins ?? []),
      {
        name: "vite-catalogs",
        setup(builder) {
          builder.onLoad(
            { filter: /[/\\\\]i18n[/\\\\]catalogs\.ts$/ },
            async ({ path }) => {
              if (resolve(path) !== catalogs) return;
              catalogBundle ??= buildCatalogs();
              return { contents: await catalogBundle, loader: "js" };
            },
          );
        },
      },
    ],
  });
}
