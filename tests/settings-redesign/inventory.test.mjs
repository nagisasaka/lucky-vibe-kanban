import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { strict as assert } from "node:assert";
import test from "node:test";

// Preserve the current cards around the removal of host notifications.
// Compare whole card bodies, including handlers/defaults, rather than just labels.
const file =
  "packages/web-core/src/shared/dialogs/settings/settings/GeneralSettingsSection.tsx";
const baseline = execFileSync(
  "git",
  ["show", `fd23417109f161b20382b8192c1758d2261aa34d:${file}`],
  { encoding: "utf8" },
);
const current = readFileSync(file, "utf8");
const cards = (source) =>
  [...source.matchAll(/<SettingsCard\b[\s\S]*?<\/SettingsCard>/g)].map(
    (match) =>
      match[0]
        .replace(
          /<p className="text-xs text-low">\s*\{t\('settings\.scope\.[^']+'\)\}\s*<\/p>/g,
          "",
        )
        .replace(/\s+/g, "")
        .replace(/,([}\]])/g, "$1"),
  );

test("settings retain controls, defaults and handlers outside host notifications", () => {
  const before = cards(baseline);
  const retained = before.filter(
    (card) => !card.includes("settings.general.notifications.title"),
  );
  assert.equal(retained.length, before.length - 1);
  assert.deepEqual(cards(current), retained);
});
