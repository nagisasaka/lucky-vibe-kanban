import test from "node:test";
import assert from "node:assert/strict";
import { build } from "../build-fixture.mjs";
import { chromium } from "@playwright/test";
import { fileURLToPath } from "node:url";

async function fixturePage(run) {
  const bundle = await build({
    entryPoints: [
      fileURLToPath(new URL("./lvk-attachments.fixture.tsx", import.meta.url)),
    ],
    bundle: true,
    write: false,
    format: "iife",
    jsx: "automatic",
    alias: { "@": fileURLToPath(new URL("../../packages/web-core/src", import.meta.url)) },

    nodePaths: [
      fileURLToPath(
        new URL("../../packages/web-core/node_modules", import.meta.url),
      ),
    ],
  });
  const browser = await chromium.launch({
    headless: true,
    args: ["--no-sandbox"],
  });
  try {
    const page = await browser.newPage();
    await page.route("http://attachment-fixture.test/", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: "<!doctype html><body></body>",
      }),
    );
    await page.goto("http://attachment-fixture.test/");
    await page.addScriptTag({ content: bundle.outputFiles[0].text });
    await run(page);
  } finally {
    await browser.close();
  }
}

test("production attachment nodes restore and serialize canonical LVK paths", async () => {
  await fixturePage(async (page) => {
    for (const [markdown, type] of [
      ["[report.pdf](.lvk/attachments/report.pdf)", "attachment"],
      ["[report\\].pdf](.lvk/attachments/report.pdf)", "attachment"],
      ["![image](.lvk/attachments/image.png)", "image"],
      ["[file](attachment://file-id)", "attachment"],
      ["[pending](pending-attachment://file-id)", "attachment"],
    ]) {
      const result = await page.evaluate(
        (value) => window.parseAttachments(value),
        markdown,
      );
      assert.equal(result.markdown.trimEnd(), markdown);
      assert.equal(result.state.root.children[0].children[0].type, type);
    }
  });
});

test("history previews the original and shows an unavailable original", async () => {
  await fixturePage(async (page) => {
    const base = "/api/workspaces/workspace-id/attachments";
    const present = "d1412d0e-a47c-4883-9e7b-d267a68ab931_写真.png";
    const missing = "a0fcf33a-b2c4-4c32-ba21-1fa2805ead9c_report.txt";
    const requests = [];
    const fileRequests = [];
    await page.route(`**${base}/metadata?*`, (route) => {
      const { searchParams } = new URL(route.request().url());
      const source = searchParams.get("path");
      requests.push([source, searchParams.get("session_id")]);
      return route.fulfill({
        json: {
          data:
            source === `.lvk/attachments/${present}`
              ? {
                  exists: true,
                  file_name: "photo.png",
                  format: "png",
                  size_bytes: 68,
                  proxy_url: `${base}/file/${present}?session_id=session-id`,
                }
              : { exists: false },
        },
      });
    });
    await page.route((url) => url.pathname.startsWith(base + "/file/"), (route) => {
      const url = new URL(route.request().url());
      fileRequests.push([decodeURIComponent(url.pathname), url.searchParams.get("session_id")]);
      return route.fulfill({
        contentType: "image/png",
        body: Buffer.from(
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aCesAAAAASUVORK5CYII=",
          "base64",
        ),
      });
    });
    await page.evaluate(
      ({ present, missing }) =>
        window.renderAttachments(
          `![photo.png](.lvk/attachments/${present})\n\n[report.txt](.lvk/attachments/${missing})`,
          false,
        ),
      { present, missing },
    );
    const image = page.getByRole("img", { name: "photo.png" });
    await image.waitFor();
    await page.waitForFunction(
      () => document.querySelector('img[alt="photo.png"]')?.naturalWidth === 1,
    );
    assert.equal(
      await image.getAttribute("src"),
      `${base}/file/${present}?session_id=session-id`,
    );
    await page.getByText("kanban.attachments.unavailable").waitFor();
    assert.equal(
      await page
        .getByRole("button", { name: "kanban.downloadAttachment" })
        .count(),
      0,
    );
    assert.deepEqual(fileRequests, [[`${base}/file/${present}`, "session-id"]]);
    assert.deepEqual(
      requests.sort(),
      [
        [`.lvk/attachments/${present}`, "session-id"],
        [`.lvk/attachments/${missing}`, "session-id"],
      ].sort(),
    );
  });
});

test("a new Workspace draft keeps pasted text and discards HTML images", async () => {
  await fixturePage(async (page) => {
    await page.evaluate(() => window.renderAttachments("", true));
    const editor = page.getByLabel("Attachment editor");
    await editor.focus();
    await editor.evaluate((element) => {
      const clipboard = new DataTransfer();
      clipboard.setData("text/plain", "Draft text");
      clipboard.setData(
        "text/html",
        '<p>Draft text<img src="data:image/png;base64,AA==" alt="pasted image" /></p>',
      );
      element.dispatchEvent(
        new ClipboardEvent("paste", {
          clipboardData: clipboard,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await editor.getByText("Draft text").waitFor();
    assert.equal(await editor.getByText("pasted image").count(), 0);
    assert.equal(await editor.locator("img").count(), 0);
  });
});
