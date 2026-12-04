import fs from "node:fs";
import path from "node:path";

export const webPushTitleSource = "crates/server/src/routes/web_push/payload.rs";

export function webPushTitleKeys(root) {
  const source = path.join(root, webPushTitleSource);
  if (!fs.existsSync(source)) return [];
  const code = fs.readFileSync(source, "utf8");
  const declaration = code.match(/const TITLE_KEYS: &\[&str\] = &\[([^\]]*)\];/);
  if (!declaration) throw new Error(`Cannot read TITLE_KEYS in ${source}`);
  return [...declaration[1].matchAll(/"([a-z_]+)"/g)].map(([, key]) => `webPush.${key}`);
}
