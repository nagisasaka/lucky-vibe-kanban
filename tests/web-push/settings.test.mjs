import { createHash } from "node:crypto";
import test from "node:test";
import assert from "node:assert/strict";
import { build } from "../build-fixture.mjs";
import { chromium, expect } from "@playwright/test";
import { createServer } from "node:http";
import { mkdtemp, readFile, rm, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { resolve, join } from "node:path";
import { spawnSync } from "node:child_process";

for (const language of ["en", "ja"]) {
  test(`event settings persist, isolate registrations and render at mobile/desktop widths (${language})`, async () => {
    const scratch = await mkdtemp(join(tmpdir(), "lvk-push-settings-"));
    let browser;
    let server;
    try {
      const script = join(scratch, "fixture.js");
      await build({
        stdin: {
          contents: `import React from 'react';
          import {createRoot} from 'react-dom/client';
          import {updateLanguageFromConfig} from './src/i18n/config';
          import {WebPushSettings} from './src/shared/components/web-push/WebPushSettings';
          import {useWebPushLocale} from './src/shared/components/web-push/useWebPushLocale';
          window.__switchPushLanguage = updateLanguageFromConfig;
          function App() { useWebPushLocale(true);
            return <main className="p-base space-y-double" style={{maxWidth:768,marginInline:"auto"}}>
              <WebPushSettings/>
            </main> }
          updateLanguageFromConfig('BROWSER').then(() => createRoot(document.getElementById('root')).render(<App/>));`,
          resolveDir: resolve("packages/web-core"),
          loader: "tsx",
        },
        outfile: script,
        bundle: true,
        jsx: "automatic",
        define: { "import.meta.env.DEV": "false" },
        alias: { "@": resolve("packages/web-core/src") },
      });
      const cssPath = join(scratch, "fixture.css");
      const css = spawnSync(
        "pnpm",
        [
          "--dir",
          "packages/web-core",
          "exec",
          "tailwindcss",
          "-c",
          resolve("packages/local-web/tailwind.new.config.js"),
          "-i",
          resolve("packages/web-core/src/app/styles/new/index.css"),
          "-o",
          cssPath,
          "--content",
          [
            resolve("packages/web-core/src/**/*.{ts,tsx}"),
            resolve("packages/ui/src/**/*.{ts,tsx}"),
            script,
          ].join(","),
        ],
        { encoding: "utf8" },
      );
      assert.equal(css.status, 0, css.stderr);
      const files = {
        "/fixture.js": await readFile(script),
        "/fixture.css": await readFile(cssPath),
      };
      server = createServer((req, res) => {
        if (files[req.url]) {
          res.setHeader(
            "Content-Type",
            req.url.endsWith(".js") ? "text/javascript" : "text/css",
          );
          res.end(files[req.url]);
        } else {
          res.setHeader("Content-Type", "text/html");
          res.end(
            '<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"><div id="root"></div><script src="/fixture.js"></script>',
          );
        }
      });
      await new Promise((r) => server.listen(0, "127.0.0.1", r));
      const origin = `http://127.0.0.1:${server.address().port}`;
      browser = await chromium.launch({
        ...(process.env.LVK_CHROMIUM_PATH
          ? { executablePath: process.env.LVK_CHROMIUM_PATH }
          : {}),
      });
      const browserLocale = language === "ja" ? "ja-JP" : "en-US";
      const page = await browser.newPage({ locale: browserLocale });
      const errors = [];
      page.on("pageerror", (e) => errors.push(e.message));
      const registrations = [
        {
          id: "one",
          project_id: "p1",
          endpoint_hash: createHash("sha256")
            .update("https://fcm.googleapis.com/fcm/send/fixture")
            .digest("hex"),
          event_mask: 127,
        },
        { id: "two", project_id: "p2", endpoint_hash: "other", event_mask: 127 },
      ];
      let failSave = false;
      let keyUnavailable = false;
      let requiresSubject = false;
      let administrator = true;
      let subject = null;
      const subjects = [];
      let subscribeCalls = 0;
      const subscribePayloads = [];
      const localeUpdates = [];
      await page.route("**/*", async (route) => {
        const url = new URL(route.request().url());
        if (url.origin !== origin) return route.abort();
        if (!url.pathname.startsWith("/api/web-push")) return route.continue();
        const request = route.request();
        if (url.pathname.endsWith("/vapid-subject")) {
          assert.equal(request.method(), "PUT");
          if (!administrator) return route.fulfill({ status: 403 });
          const proposed = request.postDataJSON().subject;
          if (proposed !== null && !/^(https:\/\/|mailto:)/.test(proposed))
            return route.fulfill({ status: 400 });
          subject = proposed;
          subjects.push(subject);
          return route.fulfill({ status: 204 });
        }
        if (url.pathname.endsWith("/locale")) {
          localeUpdates.push({
            id: url.pathname.split("/")[3],
            locale: request.postDataJSON().locale,
          });
          return route.fulfill({ status: 204 });
        }
        if (url.pathname.endsWith("/events")) {
          if (failSave) return route.fulfill({ status: 500 });
          const id = url.pathname.split("/")[3];
          registrations.find((r) => r.id === id).event_mask =
            request.postDataJSON().event_mask;
          return route.fulfill({ status: 204 });
        }
        if (request.method() === "POST") {
          subscribeCalls++;
          subscribePayloads.push(request.postDataJSON());
        }
        return route.fulfill({
          json: {
            public_key: keyUnavailable || (requiresSubject && !subject) ? null : "BA",
            configuration_error: keyUnavailable
              ? "managed_key_unavailable"
              : requiresSubject && !subject ? "subject_required" : null,
            ...(administrator ? { vapid_subject: subject } : {}),
            registrations,
            projects: [
              { id: "p1", name: "Project One" },
              { id: "p2", name: "Project Two" },
            ],
          },
        });
      });
      await page.addInitScript(() => {
        Object.defineProperty(navigator.serviceWorker, "getRegistration", {
          value: async () => null,
        });
      });
      await page.goto(origin);
      await expect(page.locator("html")).toHaveAttribute("lang", language);
      await expect(
        page.getByText(
          language === "ja"
            ? "ブラウザのWeb Push通知"
            : "Browser Web Push notifications",
          { exact: true },
        ),
      ).toBeVisible();
      await expect(
        page.getByText(
          language === "ja"
            ? "Browser Web Push notifications"
            : "ブラウザのWeb Push通知",
          { exact: true },
        ),
      ).toHaveCount(0);
      keyUnavailable = true;
      await page.reload();
      await expect(
        page.getByText(
          language === "ja"
            ? "インスタンスのVAPID鍵の確認または復元"
            : "check or restore the instance’s VAPID key",
          { exact: false },
        ),
      ).toBeVisible();
      keyUnavailable = false;
      requiresSubject = true;
      await page.reload();
      const advanced = page.getByText(
        language === "ja" ? "詳細設定" : "Advanced settings",
        { exact: true },
      );
      const uri = page.getByRole("textbox", {
        name: language === "ja"
          ? "Web Pushの連絡先URI（VAPID Subject）"
          : "Web Push contact URI (VAPID Subject)",
      });
      const save = page.getByRole("button", {
        name: language === "ja" ? "保存" : "Save",
        exact: true,
      });
      await expect(advanced).toBeVisible();
      await expect(uri).toBeHidden();
      await advanced.click();
      await uri.fill("http://invalid.example");
      await save.click();
      await expect(page.getByRole("alert")).toBeVisible();
      for (const value of ["mailto:admin@example.com", "https://example.com/help", ""]) {
        await uri.fill(value);
        await save.click();
        await expect(page.getByRole("status")).toBeVisible();
      }
      assert.deepEqual(subjects, ["mailto:admin@example.com", "https://example.com/help", null]);
      administrator = false;
      await page.reload();
      await expect(advanced).toHaveCount(0);
      await expect(page.getByText(
        language === "ja" ? /設定を管理者に依頼してください/ : /Ask your administrator/,
      )).toBeVisible();
      requiresSubject = false;
      await page.reload();
      const inputs = page.locator("fieldset").first().getByRole("checkbox");
      await inputs.first().waitFor();
      assert.equal(await inputs.count(), 7);
      await expect(inputs.nth(0)).toHaveAccessibleName(
        language === "ja" ? /Run開始/ : /Run started/,
      );
      await expect(inputs.nth(2)).toHaveAccessibleName(
        language === "ja" ? /ノンブロッキング質問/ : /Nonblocking question/,
      );
      for (let i = 0; i < 7; i++) {
        await inputs.nth(i).click();
        await expect(inputs.nth(i)).not.toBeChecked();
        await page.waitForFunction(
          () => !document.querySelector("fieldset").disabled,
        );
      }
      assert.equal(registrations[0].event_mask, 0);
      assert.equal(registrations[1].event_mask, 127);
      await page.reload();
      await inputs.first().waitFor();
      for (let i = 0; i < 7; i++)
        assert.equal(await inputs.nth(i).isChecked(), false);
      await inputs.nth(4).click();
      await expect(inputs.nth(4)).toBeChecked();
      await page.waitForFunction(
        () => !document.querySelector("fieldset").disabled,
      );
      assert.equal(registrations[0].event_mask, 4);
      failSave = true;
      await inputs.nth(0).click();
      await page.getByRole("alert").waitFor();
      assert.equal(await inputs.nth(0).isChecked(), false);
      assert.equal(registrations[0].event_mask, 4);
      await page.evaluate(() => {
        Object.defineProperty(Notification, "requestPermission", {
          value: async () => "denied",
        });
      });
      await page
        .getByRole("button", {
          name:
            language === "ja"
              ? "この端末でON / 再登録"
              : "Enable / re-register this device",
        })
        .click();
      await expect(page.getByRole("alert")).toContainText(
        language === "ja"
          ? "通知が許可されていません"
          : "Notifications are not allowed",
      );
      assert.equal(subscribeCalls, 0);
      await page.evaluate(() => {
        Object.defineProperty(Notification, "requestPermission", {
          configurable: true,
          value: async () => "granted",
        });
        const subscription = {
          endpoint: "https://fcm.googleapis.com/fcm/send/fixture",
          toJSON: () => ({
            endpoint: "https://fcm.googleapis.com/fcm/send/fixture",
            keys: { p256dh: "fixture", auth: "fixture" },
          }),
        };
        let current = null;
        Object.defineProperty(Notification, "permission", {
          configurable: true,
          value: "granted",
        });
        const registration = {
          update: async () => {},
          pushManager: {
            getSubscription: async () => current,
            subscribe: async () => {
              current = subscription;
              return subscription;
            },
          },
        };
        Object.defineProperty(navigator, "serviceWorker", {
          configurable: true,
          value: {
            register: async () => registration,
            ready: Promise.resolve(registration),
            getRegistration: async () => registration,
          },
        });
      });
      await page
        .getByRole("button", {
          name:
            language === "ja"
              ? "この端末でON / 再登録"
              : "Enable / re-register this device",
          exact: true,
        })
        .click();
      await expect.poll(() => subscribeCalls).toBe(1);
      assert.equal(await page.evaluate(() => navigator.language), browserLocale);
      assert.equal(subscribePayloads[0].locale, language);
      assert.equal(subscribePayloads[0].project_id, "p1");
      assert.equal(
        subscribePayloads[0].subscription.endpoint,
        "https://fcm.googleapis.com/fcm/send/fixture",
      );

      await page.evaluate(
        (language) => window.__switchPushLanguage(language),
        language === "ja" ? "en" : "ja",
      );
      await expect
        .poll(() => localeUpdates.at(-1)?.locale)
        .toBe(language === "ja" ? "en" : "ja");
      assert(
        localeUpdates.every((update) => update.id === "one"),
        "never updates another device",
      );
      await page.evaluate(() => window.__switchPushLanguage("BROWSER"));
      await expect.poll(() => localeUpdates.at(-1)?.locale).toBe(language);
      failSave = false;
      await inputs.nth(1).click();
      await expect(inputs.nth(1)).toBeChecked();
      await expect(page.getByRole("alert")).toHaveCount(0);
      const output = resolve(".build/web-push-settings");
      await mkdir(output, { recursive: true });
      for (const [width, theme] of [
        [390, "light"],
        [1280, "dark"],
      ]) {
        await page.setViewportSize({ width, height: 1000 });
        await page.evaluate(
          (theme) =>
            document.documentElement.classList.toggle("dark", theme === "dark"),
          theme,
        );
        assert.equal(
          await page.evaluate(
            () => document.documentElement.scrollWidth <= innerWidth,
          ),
          true,
        );
        await page.screenshot({
          path: join(output, `${language}-${width}-${theme}.png`),
          fullPage: true,
        });
      }
      await page.addInitScript(() => {
        delete window.PushManager;
      });
      await page.reload();
      await expect(
        page.getByText(
          language === "ja"
            ? "この環境では利用できません。HTTPSの対応ブラウザを使用してください。"
            : "Unavailable in this environment. Use a supported browser over HTTPS.",
        ),
      ).toBeVisible();
      assert.deepEqual(errors, []);
      console.log(
        "UI fixture: 390px light / 1280px dark; API calls mocked, no Push sent.",
      );
    } finally {
      await browser?.close();
      if (server) await new Promise((r) => server.close(r));
      await rm(scratch, { recursive: true, force: true });
    }
  });
}
