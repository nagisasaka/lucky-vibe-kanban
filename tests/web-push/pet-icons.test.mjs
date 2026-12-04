import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve } from "node:path";
import test from "node:test";
import { chromium, expect } from "@playwright/test";
import { build } from "../build-fixture.mjs";

const endpoint = "https://fcm.googleapis.com/fcm/send/fixture";
const endpointHash = createHash("sha256").update(endpoint).digest("hex");
const owner = "2f7e6fee-fcea-4ea1-9f40-8a12406ec6a5";
const nextOwner = "5f58acb5-d332-40c1-8a13-d3698388f59f";
const customKey = "306b592c-acc1-4a12-817c-1dd2b674c6ab";
const attachmentId = "30a4ffc0-4b22-4ee4-aa55-337ac83a93a9";
const custom = {
  selected: customKey,
  hidden: false,
  notificationOwner: owner,
  pets: [
    {
      key: customKey,
      attachmentId,
      originalManifest: "{}",
      licenseText: "",
      manifest: {
        id: "custom",
        displayName: "Custom",
        description: "Fixture",
        spritesheetPath: "spritesheet.png",
        spriteVersionNumber: 2,
      },
    },
  ],
};

test("browser-generated Pet icons reach Chromium's background notification API with a closed LVK tab", async () => {
  const bundle = await build({
    stdin: {
      contents: `
        import { createElement } from 'react';
        import { createRoot } from 'react-dom/client';
        import { AppRuntimeProvider } from '@/shared/hooks/useAppRuntime';
        import { useUiPreferencesScratch } from '@/shared/hooks/useUiPreferencesScratch';
        import { setLocalServerUserId } from '@/shared/lib/localIdentity';
        import { setLocalApiTransport } from '@/shared/lib/localApiTransport';
        import { persistPetPreferences } from '@/shared/lib/petPreferencesPersistence';
        import { useUiPreferencesStore } from '@/shared/stores/useUiPreferencesStore';
        import { setWebPushPetAccount } from '@/shared/components/web-push/petNotificationCache';
        import { synchronizeWebPushPet } from '@/shared/components/web-push/useWebPushPet';
        window.activate = async (owner) => {
          setLocalServerUserId(owner);
          await setWebPushPetAccount(owner);
        };
        window.synchronize = (preferences) =>
          synchronizeWebPushPet(preferences, new AbortController().signal);
        const getRegistration = ServiceWorkerContainer.prototype.getRegistration;
        ServiceWorkerContainer.prototype.getRegistration = async function (...args) {
          if (window.pushLookupFailure === 'registration') throw new Error('getRegistration failed');
          return getRegistration.apply(this, args);
        };
        PushManager.prototype.getSubscription = async () => {
          if (window.pushLookupFailure === 'subscription') throw new Error('getSubscription failed');
          return window.endpoint ? { endpoint: window.endpoint } : null;
        };
        function ScratchFixture() {
          const { isLoading, isConnected } = useUiPreferencesScratch();
          return createElement('div', { id: 'scratch-ready' }, String(!isLoading && isConnected));
        }
        window.mountScratch = (data) => {
          // Give this tab only its initial socket snapshot, keeping it stale
          // while real Scratch PUTs from both tabs race at the fixture server.
          setLocalApiTransport({
            request: (path, init) => fetch(path, init),
            openWebSocket: () => {
              const socket = { close() {} };
              setTimeout(() => {
                socket.onopen?.();
                for (const message of [
                  { JsonPatch: [{ op: 'replace', path: '/scratch', value: { payload: { type: 'UI_PREFERENCES', data } } }] },
                  { Ready: true },
                ]) socket.onmessage?.({ data: JSON.stringify(message) });
              }, 0);
              return socket;
            },
          });
          createRoot(document.body.appendChild(document.createElement('div'))).render(
            createElement(AppRuntimeProvider, { runtime: 'local' }, createElement(ScratchFixture))
          );
        };
        window.petInStore = () => useUiPreferencesStore.getState().petPreferences;
        window.toggleRightSidebar = () => useUiPreferencesStore.getState().toggleRightSidebar();
        window.savePetSelection = async (preferences) => {
          await persistPetPreferences(preferences);
          useUiPreferencesStore.getState().setPetPreferences(preferences);
        };
      `,
      resolveDir: resolve("packages/web-core"),
      loader: "ts",
    },
    write: false,
    bundle: true,
    alias: { "@": resolve("packages/web-core/src") },
    define: { "import.meta.env.DEV": "false", "import.meta.hot": "undefined" },
  });
  const rabbit = await readFile(
    "packages/public/pets/lvk-rabbit/spritesheet.webp",
  );
  const badge = await readFile("packages/public/lvk-push-badge.png");
  const clover = await readFile("packages/public/apple-touch-icon.png");
  const worker = await readFile("packages/public/lvk-push-sw.js", "utf8");
  let owned = true;
  let customImage;
  let customFetches = 0;
  const server = createServer((request, response) => {
    switch (request.url) {
      case "/fixture.js":
        response
          .writeHead(200, { "content-type": "text/javascript" })
          .end(bundle.outputFiles[0].contents);
        break;
      case "/lvk-push-sw.js":
        // Fake only the endpoint. Chromium dispatches the event and carries out
        // CacheStorage, registration.showNotification and getNotifications.
        response
          .writeHead(200, { "content-type": "text/javascript" })
          .end(
            `PushManager.prototype.getSubscription = async () => ({ endpoint: ${JSON.stringify(endpoint)} });\n${worker}`,
          );
        break;
      case "/api/web-push":
        response.writeHead(200, { "content-type": "application/json" }).end(
          JSON.stringify({
            registrations: owned ? [{ endpoint_hash: endpointHash }] : [],
          }),
        );
        break;
      case `/api/pets/images/${attachmentId}`:
        customFetches++;
        if (customImage)
          response
            .writeHead(200, { "content-type": "image/png" })
            .end(customImage);
        else response.writeHead(404).end();
        break;
      case "/pets/lvk-rabbit/spritesheet.webp":
        response.writeHead(200, { "content-type": "image/webp" }).end(rabbit);
        break;
      case "/lvk-push-badge.png":
        response.writeHead(200, { "content-type": "image/png" }).end(badge);
        break;
      case "/apple-touch-icon.png?v=white-1":
        response.writeHead(200, { "content-type": "image/png" }).end(clover);
        break;
      default:
        response
          .writeHead(200, { "content-type": "text/html" })
          .end('<!doctype html><script src="/fixture.js"></script>');
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  let browser;
  try {
    browser = await chromium.launch({
      channel: "chromium",
      ...(process.env.LVK_CHROMIUM_PATH
        ? { executablePath: process.env.LVK_CHROMIUM_PATH }
        : {}),
    });
    const origin = `http://127.0.0.1:${server.address().port}`;
    const context = await browser.newContext();
    await context.grantPermissions(["notifications"], { origin });
    const page = await context.newPage();
    await page.goto(origin);

    // Both tabs load the same old scratch. While the stale tab's unrelated
    // write is in flight, the other tab explicitly chooses its Pet.
    const olderRabbit = { selected: "lvk-rabbit", hidden: false, pets: [] };
    const ownedRabbit = { ...olderRabbit, notificationOwner: owner };
    const staleTab = await context.newPage();
    let scratchData = {
      pet_preferences: olderRabbit,
      is_right_sidebar_visible: true,
    };
    const scratchPath = "**/api/scratch/UI_PREFERENCES/*";
    let unrelatedWrite;
    let unrelatedCommitted = false;
    let resumeUnrelatedWrite;
    const delayUnrelatedWrite = new Promise((resolve) => {
      resumeUnrelatedWrite = resolve;
    });
    await context.route(scratchPath, async (route) => {
      const incoming = route.request().postDataJSON().payload.data;
      const fromStaleTab = route.request().frame().page() === staleTab;
      if (fromStaleTab) {
        unrelatedWrite = incoming;
        await delayUnrelatedWrite;
      }
      scratchData = { ...scratchData, ...incoming };
      await route.fulfill({
        json: {
          success: true,
          data: { payload: { type: "UI_PREFERENCES", data: scratchData } },
        },
      });
      if (fromStaleTab) unrelatedCommitted = true;
    });
    await staleTab.goto(origin);
    await staleTab.clock.install();
    for (const tab of [page, staleTab]) {
      await tab.evaluate(
        (snapshot) => window.mountScratch(snapshot),
        scratchData,
      );
      await expect(tab.locator("#scratch-ready")).toHaveText("true");
      await expect
        .poll(() => tab.evaluate(() => window.petInStore()))
        .toEqual(olderRabbit);
    }
    try {
      await staleTab.clock.fastForward(125); // Initial store synchronization.
      await staleTab.evaluate(() => window.toggleRightSidebar());
      await staleTab.clock.fastForward(500); // Ordinary autosave debounce.
      await expect.poll(() => Boolean(unrelatedWrite)).toBe(true);
      await page.evaluate(
        (preferences) => window.savePetSelection(preferences),
        ownedRabbit,
      );
      assert.deepEqual(scratchData.pet_preferences, ownedRabbit);
    } finally {
      resumeUnrelatedWrite();
    }
    await expect.poll(() => unrelatedCommitted).toBe(true);
    assert.equal(Object.hasOwn(unrelatedWrite, "pet_preferences"), false);
    assert.deepEqual(scratchData.pet_preferences, ownedRabbit);
    assert.equal(scratchData.is_right_sidebar_visible, false);
    await staleTab.close();

    await page.evaluate(
      async ({ owner, endpoint }) => {
        window.endpoint = endpoint;
        await window.activate(owner);
        await navigator.serviceWorker.register("/lvk-push-sw.js", {
          scope: "/",
          updateViaCache: "none",
        });
        await navigator.serviceWorker.ready;
      },
      { owner, endpoint },
    );

    const state = (page) =>
      page.evaluate(async () => {
        const cache = await caches.open("lvk-push-pet-v1");
        return (await cache.match("/__lvk_push_pet__"))?.json();
      });
    const sync = (preferences) =>
      page.evaluate(
        (preferences) => window.synchronize(preferences),
        preferences,
      );
    for (const preferences of [
      null,
      {},
      { hidden: false, pets: [], notificationOwner: owner },
      {
        selected: "missing",
        hidden: false,
        pets: [],
        notificationOwner: owner,
      },
      {
        selected: "lvk-rabbit",
        hidden: false,
        pets: "invalid",
        notificationOwner: owner,
      },
      { selected: "lvk-rabbit", hidden: false, pets: [] },
    ]) {
      await sync(preferences);
      assert.equal(await state(page), undefined);
    }
    await sync(ownedRabbit);
    const standard = await state(page);
    assert(standard, "Chromium stored the generated frame set");
    const rows = ["running-right", "jumping", "failed", "waving", "waiting"];
    assert.deepEqual(Object.keys(standard.icons), rows);
    assert.equal(new Set(Object.values(standard.icons)).size, 5);
    assert.equal(standard.hash, endpointHash);
    const sizes = await page.evaluate(async (icons) => {
      return Promise.all(
        Object.values(icons).map(async (url) => {
          const image = await createImageBitmap(
            await (await fetch(url)).blob(),
          );
          const canvas = document.createElement("canvas");
          canvas.width = image.width;
          canvas.height = image.height;
          const drawing = canvas.getContext("2d");
          drawing.drawImage(image, 0, 0);
          const alpha = drawing.getImageData(
            0,
            0,
            image.width,
            image.height,
          ).data;
          return [image.width, image.height, alpha[3]];
        }),
      );
    }, standard.icons);
    assert.deepEqual(
      sizes,
      rows.map(() => [96, 104, 0]),
    );
    for (const [preferences, failure] of [
      [null, "registration"],
      [{ ...ownedRabbit, hidden: true }, "subscription"],
      [{ ...ownedRabbit, notificationOwner: nextOwner }, "registration"],
    ]) {
      await page.evaluate((method) => {
        window.pushLookupFailure = method;
      }, failure);
      await sync(preferences);
      assert.equal(
        await state(page),
        undefined,
        "invalid selection clears cached icons despite failed Push lookup",
      );
      await page.evaluate(() => {
        window.pushLookupFailure = null;
      });
      await sync(ownedRabbit);
      assert(await state(page));
    }
    // The current icon survives an unavailable Push API only while the
    // selected source remains the same.
    await page.evaluate(() => {
      window.pushLookupFailure = "subscription";
    });
    await assert.rejects(sync(ownedRabbit), /getSubscription failed/);
    assert.deepEqual(await state(page), standard);
    await assert.rejects(sync(custom), /getSubscription failed/);
    assert.equal(await state(page), undefined);
    await page.evaluate(() => {
      window.pushLookupFailure = null;
    });

    const encodedFixture = await page.evaluate(() => {
      const canvas = document.createElement("canvas");
      canvas.width = 1536;
      canvas.height = 2288;
      const ctx = canvas.getContext("2d");
      for (const [row, color] of [
        [1, "green"],
        [4, "red"],
        [5, "blue"],
        [3, "yellow"],
        [6, "violet"],
      ]) {
        ctx.fillStyle = color;
        for (let col = 0; col < 8; col++)
          ctx.fillRect(col * 192 + 50, row * 208 + 50, 90, 90);
      }
      return canvas.toDataURL("image/png").split(",")[1];
    });
    customImage = Buffer.from(encodedFixture, "base64");
    await sync(custom);
    const selected = await state(page);
    assert.deepEqual(Object.keys(selected.icons), rows);
    assert.notDeepEqual(selected.icons, standard.icons);
    assert.equal(customFetches, 1);
    await sync({ ...custom, hidden: true });
    assert.equal(await state(page), undefined);
    await sync(custom);
    assert.equal(customFetches, 2);

    // Keep DevTools attached to about:blank, then close the LVK page and
    // verify its worker can process pushes without an open same-origin tab.
    const inspector = await context.newPage();
    const cdp = await context.newCDPSession(inspector);
    const scope = new Promise((done) => {
      cdp.on("ServiceWorker.workerRegistrationUpdated", ({ registrations }) => {
        const registration = registrations.find(
          (item) => item.scopeURL === origin + "/",
        );
        if (registration) done(registration.registrationId);
      });
    });
    await cdp.send("ServiceWorker.enable");
    const registrationId = await Promise.race([
      scope,
      new Promise((_, reject) => {
        setTimeout(
          () => reject(new Error("No Chromium worker registration")),
          5000,
        ).unref();
      }),
    ]);
    await page.close();
    const modes = [
      ["started", "running-right"],
      ["succeeded", "jumping"],
      ["failed", "failed"],
      ["cancelled", "failed"],
      ["input_requested", "waving"],
      ["async_questions", "waiting"],
      ["approval_requested", "waving"],
    ];
    const send = (event, id) =>
      cdp.send("ServiceWorker.deliverPushMessage", {
        origin,
        registrationId,
        data: JSON.stringify({
          title: "LVK",
          body: "Event · LOCAL-628 Title",
          event,
          event_title: "Event",
          issue_line: "LOCAL-628 Title",
          url: "/projects/aa/issues/bb/workspaces/cc",
          tag: "lvk:" + String(id).padStart(39, "0"),
        }),
      });
    for (const [i, [event]] of modes.entries()) await send(event, i + 1);
    const inspect = () =>
      inspector.evaluate(async () => {
        const registration = await navigator.serviceWorker.ready;
        return (await registration.getNotifications()).map(
          ({ title, body, tag, icon, badge, data }) => ({
            title,
            body,
            tag,
            icon,
            badge,
            data,
          }),
        );
      });
    await inspector.goto(origin);
    await expect.poll(async () => (await inspect()).length).toBe(7);
    const shown = await inspect();
    for (const [i, [, state]] of modes.entries()) {
      const notification = shown.find(
        ({ tag }) => tag === "lvk:" + String(i + 1).padStart(39, "0"),
      );
      assert.equal(notification.title, "Event");
      assert.equal(notification.body, "LOCAL-628 Title");
      assert.equal(notification.icon, selected.icons[state]);
      assert.equal(notification.badge, origin + "/lvk-push-badge.png");
    }
    assert.equal(customFetches, 2, "background push uses the cache");

    await inspector.evaluate(
      async ({ endpoint, nextOwner }) => {
        window.endpoint = endpoint;
        await window.activate(nextOwner);
      },
      { endpoint, nextOwner },
    );
    assert.equal(await state(inspector), undefined);
    await inspector.evaluate((custom) => window.synchronize(custom), custom);
    assert.equal(await state(inspector), undefined);
    assert.equal(
      customFetches,
      2,
      "account cannot adopt another user's saved selection",
    );
    owned = false;
    const nextSelection = { ...custom, notificationOwner: nextOwner };
    await inspector.evaluate(
      (preferences) => window.synchronize(preferences),
      nextSelection,
    );
    assert.equal(await state(inspector), undefined);
    await send("started", 8);
    await expect
      .poll(
        async () =>
          (await inspect()).find(({ tag }) => tag.endsWith("8"))?.icon,
      )
      .toBe(origin + "/apple-touch-icon.png?v=white-1");

    owned = true;
    customImage = null;
    await assert.rejects(
      inspector.evaluate(
        (preferences) => window.synchronize(preferences),
        nextSelection,
      ),
    );
    assert.equal(await state(inspector), undefined);
    await send("started", 9);
    await expect
      .poll(
        async () =>
          (await inspect()).find(({ tag }) => tag.endsWith("9"))?.icon,
      )
      .toBe(origin + "/apple-touch-icon.png?v=white-1");
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
  }
});
