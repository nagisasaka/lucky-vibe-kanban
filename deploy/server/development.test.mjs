import assert from "node:assert/strict";
import { test } from "node:test";
import { developmentEnvironment } from "./development.mjs";

test("source development overrides inherited production listeners and origin", () => {
  const env = developmentEnvironment(
    {
      HOST: "0.0.0.0",
      BACKEND_PORT: "3000",
      VK_ALLOWED_ORIGINS: "https://wrong",
      LVK_DEV_HTTPS_PORT: "9443",
    },
    { app: "2001:db8::1" },
  );
  assert.equal(env.HOST, "127.0.0.1");
  assert.equal(env.BACKEND_PORT, "4021");
  assert.equal(env.PREVIEW_PROXY_PORT, undefined);
  assert.equal(env.VK_ALLOWED_ORIGINS, "https://[2001:db8::1]:9443");
  for (const key of [
    "CARGO_INCREMENTAL",
    "CARGO_PROFILE_DEV_DEBUG",
    "CARGO_TARGET_DIR",
  ])
    assert.equal(env[key], undefined);
  assert.throws(() =>
    developmentEnvironment(
      { LVK_DEV_HTTPS_PORT: "443" },
      { app: "test.example" },
    ),
  );
});

test("backend authentication never publishes Vite development endpoints", () => {
  const settings = {
    app: "203.0.113.7",
    managedAccess: true,
    legacyBasic: false,
  };
  assert.equal(developmentEnvironment({}, settings).FRONTEND_MODE, "preview");
  assert.equal(
    developmentEnvironment({ FRONTEND_MODE: "preview" }, settings)
      .FRONTEND_MODE,
    "preview",
  );
  assert.throws(
    () => developmentEnvironment({ FRONTEND_MODE: "dev" }, settings),
    /requires FRONTEND_MODE=preview/,
  );
  assert.equal(
    developmentEnvironment({}, { ...settings, legacyBasic: true })
      .FRONTEND_MODE,
    "dev",
  );
});
