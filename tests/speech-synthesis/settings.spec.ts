import { test, expect, type Page } from "@playwright/test";

async function mockSpeech(page: Page) {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "languages", {
      value: ["ja-JP", "en-US"],
      configurable: true,
    });
    Object.defineProperty(navigator, "language", {
      value: "ja-JP",
      configurable: true,
    });
    (window as any).SpeechSynthesisUtterance = class {
      voice = null;
      rate = 1;
      lang = "";
      constructor(public text: string) {}
    };
    const synthesis = new EventTarget();
    Object.assign(window, {
      speechCalls: [],
      speechCancels: 0,
      testVoices: [],
    });
    Object.assign(synthesis, {
      getVoices: () => (window as any).testVoices,
      speak: (utterance: any) => (window as any).speechCalls.push(utterance),
      cancel: () => (window as any).speechCancels++,
    });
    Object.defineProperty(window, "speechSynthesis", {
      value: synthesis,
      configurable: true,
    });
  });
}
const voice = {
  voiceURI: "fixture:ja",
  name: "Fixture Japanese",
  lang: "ja-JP",
};
const voiceId = JSON.stringify([voice.voiceURI, voice.name, voice.lang]);
async function setVoices(
  page: Page,
  voices = [
    voice,
    { ...voice, name: "Second Japanese", voiceURI: "fixture:second" },
  ],
) {
  await page.evaluate((voices) => {
    (window as any).testVoices = voices;
    window.speechSynthesis.dispatchEvent(new Event("voiceschanged"));
  }, voices);
}

test("defaults, delayed voices, save/reload, missing voice and preview without enabling board", async ({
  page,
}) => {
  await mockSpeech(page);
  await page.goto("/");
  await expect(
    page.getByRole("combobox", { name: "Voice", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("combobox", { name: "Speaking rate" }),
  ).toHaveValue("1");
  await setVoices(page);
  await expect(
    page.getByRole("option", { name: "Fixture Japanese (ja-JP)" }),
  ).toHaveCount(1);
  await page
    .getByRole("combobox", { name: "Voice", exact: true })
    .selectOption(voiceId);
  await page
    .getByRole("combobox", { name: "Speaking rate" })
    .selectOption("1.7");
  await page.reload();
  expect(
    await page.evaluate(
      () =>
        JSON.parse(localStorage.getItem("speech-synthesis-preferences")!).voice,
    ),
  ).toBe(voiceId);
  await expect(
    page.getByText("The saved voice is unavailable.", { exact: false }),
  ).toBeVisible();
  await expect(
    page.getByRole("combobox", { name: "Speaking rate" }),
  ).toHaveValue("1.7");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  expect(
    await page.evaluate(() => {
      const utterance = (window as any).speechCalls[0];
      const result = {
        rate: Number(utterance.rate.toFixed(1)),
        voice: utterance.voice,
        cancels: (window as any).speechCancels,
      };
      utterance.onend();
      return result;
    }),
  ).toEqual({ rate: 1.7, voice: null, cancels: 0 });
  await expect(
    page.getByRole("button", { name: "Turn on Run speech" }),
  ).toHaveAttribute("aria-pressed", "false");
  await setVoices(page);
  await expect(
    page.getByText("The saved voice is unavailable.", { exact: false }),
  ).toHaveCount(0);
  await setVoices(page, []);
  expect(
    await page.evaluate(
      () =>
        JSON.parse(localStorage.getItem("speech-synthesis-preferences")!).voice,
    ),
  ).toBe(voiceId);
  await page.getByRole("button", { name: "Toggle settings" }).click();
  expect(await page.evaluate(() => (window as any).speechCancels)).toBe(0);
});

test("another tab updates choices; preview and settings close preserve board utterance and queue", async ({
  page,
  context,
}) => {
  await mockSpeech(page);
  let requests = 0;
  await page.route(
    "**/api/projects/fixture/run-observations*",
    async (route) => {
      requests++;
      await route.fulfill({
        json: {
          cursor: requests,
          active: ["one", "two"],
          pending: [],
          events:
            requests === 2
              ? ["one", "two"].map((run_id) => ({
                  run_id,
                  issue: run_id,
                  attempt: 1, session_number: 1, other_active_sessions: 0, provider: "codex",
                  payload: {
                    type: "lifecycle_changed",
                    data: { status: "starting" },
                  },
                }))
              : [],
        },
      });
    },
  );
  await page.goto("/");
  const other = await context.newPage();
  await mockSpeech(other);
  await other.goto("/");
  await other
    .getByRole("combobox", { name: "Speaking rate" })
    .selectOption("1.4");
  await expect(
    page.getByRole("combobox", { name: "Speaking rate" }),
  ).toHaveValue("1.4");
  await page.getByRole("button", { name: "Turn on Run speech" }).click();
  await expect
    .poll(() => page.evaluate(() => (window as any).speechCalls.length))
    .toBe(1);
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await page.getByRole("button", { name: "Toggle settings" }).click();
  expect(
    await page.evaluate(() => ({
      count: (window as any).speechCalls.length,
      cancels: (window as any).speechCancels,
    })),
  ).toEqual({ count: 2, cancels: 0 });
  await other
    .getByRole("combobox", { name: "Speaking rate" })
    .selectOption("0.8");
  await page.evaluate(() => (window as any).speechCalls[0].onend());
  await expect
    .poll(() => page.evaluate(() => (window as any).speechCalls.length))
    .toBe(3);
  expect(
    await page.evaluate(() =>
      (window as any).speechCalls.map((u: any) => Number(u.rate.toFixed(1))),
    ),
  ).toEqual([1.4, 1.4, 0.8]);
  await page.getByRole("button", { name: "Turn off Run speech" }).click();
  expect(
    await page.evaluate(() => (window as any).speechCancels),
  ).toBeGreaterThan(0);
});

test("unsupported browser and Japanese mobile dark layout", async ({
  page,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, "speechSynthesis", { value: undefined });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?lang=ja");
  await page.evaluate(() => document.documentElement.classList.add("dark"));
  await expect(page.locator("html")).toHaveClass("dark");
  await expect(page.getByRole("heading", { name: "音声合成" })).toBeVisible();
  await expect(
    page.getByText("このブラウザは音声合成に対応していません。"),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "試聴", exact: true }),
  ).toBeDisabled();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await page.screenshot({
    path: "test-results/speech-synthesis/mobile-dark.png",
  });
});

test("desktop light layout and native API availability (no audible assertion)", async ({
  page,
}) => {
  await page.goto("/");
  await expect(
    page.getByRole("heading", { name: "Speech Synthesis" }),
  ).toBeVisible();
  console.log(
    "Native speech capability:",
    await page.evaluate(() => ({
      supported: "speechSynthesis" in window,
      voices: window.speechSynthesis?.getVoices().length,
    })),
  );
  await page.screenshot({
    path: "test-results/speech-synthesis/desktop-light.png",
  });
});

test("content mode defaults, persists and leaves preview available", async ({
  page,
}) => {
  await mockSpeech(page);
  await page.goto("/");
  const mode = page.getByRole("combobox", { name: "What to read aloud" });
  await expect(mode).toHaveValue("all");
  await mode.selectOption("results-and-action");
  await page.reload();
  await expect(mode).toHaveValue("results-and-action");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  expect(await page.evaluate(() => (window as any).speechCalls.length)).toBe(1);
  await expect(
    page.getByRole("button", { name: "Turn on Run speech" }),
  ).toHaveAttribute("aria-pressed", "false");
  await page.goto("/?lang=ja");
  await expect(
    page.getByRole("combobox", { name: "読み上げる内容" }),
  ).toHaveValue("results-and-action");
  await expect(
    page.getByRole("option", { name: "結果と要対応だけ", exact: true }),
  ).toHaveCount(1);
});

test("provider reads live content mode and never replays excluded events", async ({ page }) => {
  await mockSpeech(page);
  await page.addInitScript(() => {
    (window as any).SpeechSynthesisUtterance = class {
      text: string;
      constructor(text: string) { this.text = text; }
    };
  });
  let cursor = 0;
  const events: any[] = [];
  await page.route("**/api/projects/fixture/run-observations*", route => {
    const after = new URL(route.request().url()).searchParams.get("after");
    return route.fulfill({ json: { cursor, active: ["first", "excluded", "new"], pending: [],
      events: after === null ? [] : events.filter(e => e.cursor > Number(after)) } });
  });
  const add = (run_id: string) => events.push({ cursor: ++cursor, run_id, issue: run_id, attempt: 1, session_number: 1, other_active_sessions: 0, provider: "codex",
    payload: { type: "lifecycle_changed", data: { status: "starting" } } });
  await page.goto("/");
  await setVoices(page);
  await page.getByRole("combobox", { name: "Voice", exact: true }).selectOption(voiceId);
  await page.getByRole("combobox", { name: "Speaking rate" }).selectOption("1.7");
  await page.getByRole("button", { name: "Turn on Run speech" }).click();
  await expect(page.getByRole("button", { name: "Turn off Run speech" })).toHaveAttribute("aria-pressed", "true");
  add("first");
  await expect.poll(() => page.evaluate(() => (window as any).speechCalls.length)).toBe(1);
  expect(await page.evaluate(() => ({ rate: (window as any).speechCalls[0].rate, voice: (window as any).speechCalls[0].voice.name }))).toEqual({ rate: 1.7, voice: voice.name });
  await page.getByRole("combobox", { name: "What to read aloud" }).selectOption("results-and-action");
  add("excluded");
  await page.waitForTimeout(1200);
  await page.evaluate(() => (window as any).speechCalls[0].onend());
  await page.waitForTimeout(1200);
  expect(await page.evaluate(() => (window as any).speechCalls.length)).toBe(1);
  await page.getByRole("combobox", { name: "What to read aloud" }).selectOption("all");
  await page.waitForTimeout(1200);
  expect(await page.evaluate(() => (window as any).speechCalls.length)).toBe(1);
  add("new");
  await expect.poll(() => page.evaluate(() => (window as any).speechCalls.length)).toBe(2);
});

for (const scenario of [
  {
    name: "Windows multiple providers",
    voices: [
      { voiceURI: "g", name: "Google 日本語", lang: "ja-JP" },
      { voiceURI: "m", name: "Microsoft Haruka", lang: "ja_JP" },
      { voiceURI: "third", name: "Third-party Japanese", lang: "ja-JP" },
      { voiceURI: "en", name: "English voice", lang: "en-US" },
    ],
    selected: 2,
  },
  {
    name: "Android locale-only single voice",
    voices: [{ voiceURI: "ja-jp", name: "日本語 日本", lang: "ja_JP" }],
    selected: 0,
  },
]) {
  test(`${scenario.name}: named candidates and identical preview/board voice`, async ({
    page,
  }) => {
    await mockSpeech(page);
    let requests = 0;
    await page.route("**/api/projects/fixture/run-observations*", (route) => {
      requests++;
      return route.fulfill({
        json: {
          cursor: requests,
          active: [],
          pending: [],
          events:
            requests === 2
              ? [
                  {
                    run_id: "done",
                    issue: "LOCAL-1",
                    attempt: 1, session_number: 1, other_active_sessions: 0, provider: "codex",
                    payload: {
                      type: "lifecycle_changed",
                      data: { status: "succeeded" },
                    },
                  },
                ]
              : [],
        },
      });
    });
    await page.goto("/");
    await expect(
      page.getByRole("combobox", { name: "Voice", exact: true }),
    ).toHaveCount(0);
    await setVoices(page, scenario.voices);
    const chosen = scenario.voices[scenario.selected];
    const id = JSON.stringify([chosen.voiceURI, chosen.name, chosen.lang]);
    if (scenario.voices.length === 1) {
      await expect(
        page.getByText("日本語 日本 (ja_JP)", { exact: true }),
      ).toBeVisible();
      await expect(
        page.getByRole("combobox", { name: "Voice", exact: true }),
      ).toHaveCount(0);
      await page.setViewportSize({ width: 390, height: 844 });
      await page.evaluate(() => document.documentElement.classList.add("dark"));
    } else {
      await expect(
        page.getByRole("option", {
          name: "English voice (en-US)",
          exact: true,
        }),
      ).toHaveCount(0);
      for (const voice of scenario.voices.slice(0, 3)) {
        await expect(
          page.getByRole("option", {
            name: `${voice.name} (${voice.lang})`,
            exact: true,
          }),
        ).toHaveCount(1);
      }
      await page
        .getByRole("combobox", { name: "Voice", exact: true })
        .selectOption(id);
      await page.reload();
      await setVoices(page, scenario.voices);
      await expect(
        page.getByRole("combobox", { name: "Voice", exact: true }),
      ).toHaveValue(id);
    }
    await page.screenshot({
      path: `test-results/speech-synthesis/${scenario.selected === 0 ? "single-mobile-dark" : "multiple-desktop"}.png`,
    });
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    await page.evaluate(() => (window as any).speechCalls[0].onend());
    await page.getByRole("button", { name: "Turn on Run speech" }).click();
    await expect
      .poll(() => page.evaluate(() => (window as any).speechCalls.length))
      .toBe(2);
    expect(
      await page.evaluate(() =>
        (window as any).speechCalls.map((u: any) => ({
          name: u.voice?.name,
          lang: u.lang,
        })),
      ),
    ).toEqual([
      { name: chosen.name, lang: "ja-JP" },
      { name: chosen.name, lang: "ja-JP" },
    ]);
    await page.getByRole("button", { name: "Turn off Run speech" }).click();
    if (scenario.voices.length > 1) {
      await setVoices(page, scenario.voices.slice(0, 2));
      await page.getByRole("button", { name: "Preview", exact: true }).click();
      expect(
        await page.evaluate(() => (window as any).speechCalls.at(-1).voice),
      ).toBeNull();
      expect(
        await page.evaluate(
          () =>
            JSON.parse(localStorage.getItem("speech-synthesis-preferences")!)
              .voice,
        ),
      ).toBe(id);
    } else {
      await page.evaluate(() => {
        Object.defineProperty(navigator, "languages", {
          value: ["en-US", "ja-JP"],
          configurable: true,
        });
        window.dispatchEvent(new Event("languagechange"));
      });
      await expect(
        page.getByText("No voices for your preferred language", {
          exact: false,
        }),
      ).toBeVisible();
      await expect(
        page.getByText("日本語 日本 (ja_JP)", { exact: true }),
      ).toHaveCount(0);
    }
  });
}
test("session labels and Markdown reach native speech in serial queue order", async ({
  page,
}) => {
  await mockSpeech(page);
  let events: any[] = [];
  let cursor = 0;
  await page.route("**/api/projects/*/run-observations*", async (route) => {
    const batch = events;
    events = [];
    await route.fulfill({
      json: {
        cursor: ++cursor,
        pending: [],
        active: ["a", "b", "c", "next"],
        events: batch,
      },
    });
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Turn on Run speech" }).click();
  await expect(
    page.getByRole("button", { name: "Turn off Run speech" }),
  ).toBeVisible();
  const emit = (
    run_id: string,
    number: number,
    others: number,
    type: string,
    data: any,
    provider = "codex",
  ) => {
    events.push({
      run_id,
      attempt: 1,
      issue: "LOCAL-480",
      session_number: number,
      other_active_sessions: others,
      provider,
      payload: { type, data },
    });
  };
  const texts = () =>
    page.evaluate(() => (window as any).speechCalls.map((u: any) => u.text));
  const finish = () =>
    page.evaluate(() => (window as any).speechCalls.at(-1).onend());
  emit("a", 1, 0, "lifecycle_changed", { status: "starting" });
  await expect
    .poll(texts)
    .toEqual(["LOCAL-480 セッション1の作業を Codex が開始しました"]);
  emit("b", 2, 1, "lifecycle_changed", { status: "starting" }, "claude_code");
  // Keep the first utterance in flight while another start is queued.
  await expect.poll(() => events.length).toBe(0);
  expect(await texts()).toHaveLength(1);
  await finish();
  await expect.poll(texts).toHaveLength(2);
  expect((await texts())[1]).toBe(
    "LOCAL-480 セッション2の作業を Claude Code が開始しました",
  );
  await finish();
  emit("a", 1, 1, "message", {
    final_output: false,
    message: {
      role: "assistant",
      content: "# 確認中\n\n- `a * b` と C++、[仕様](https://example.com)。",
    },
  });
  await expect.poll(texts).toHaveLength(3);
  expect((await texts())[2]).toBe(
    "LOCAL-480 セッション1：確認中 a * b と C++、 仕様 。",
  );
  await finish();
  emit("a", 1, 1, "lifecycle_changed", { status: "succeeded" });
  await expect.poll(texts).toHaveLength(4);
  expect((await texts())[3]).toBe("LOCAL-480 セッション1の作業を終了しました");
  await finish();
  emit("c", 3, 1, "lifecycle_changed", { status: "starting" });
  await expect.poll(texts).toHaveLength(5);
  expect((await texts())[4]).toBe(
    "LOCAL-480 セッション3の作業を Codex が開始しました",
  );
  await finish();
  emit("b", 2, 1, "lifecycle_changed", { status: "failed" });
  await expect.poll(texts).toHaveLength(6);
  expect((await texts())[5]).toBe("LOCAL-480 セッション2の作業が失敗しました");
  await finish();
  emit("c", 3, 0, "lifecycle_changed", { status: "succeeded" });
  await expect.poll(texts).toHaveLength(7);
  expect((await texts())[6]).toBe("LOCAL-480 の作業を終了しました");
  await finish();
  emit("next", 1, 0, "lifecycle_changed", { status: "starting" });
  await expect.poll(texts).toHaveLength(8);
  expect((await texts())[7]).toBe(
    "LOCAL-480 セッション1の作業を Codex が開始しました",
  );
});

test("board speech continues after generation and submission throw, using only shared observations", async ({
  page,
}) => {
  await mockSpeech(page);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const event = (issue: string, type: string, data: Record<string, string>) => ({
    run_id: issue,
    attempt: 1,
    issue,
    session_number: 1,
    other_active_sessions: 0,
    provider: "codex",
    payload: { type, data },
  });
  let events: ReturnType<typeof event>[] = [];
  let cursor = 0;
  let baselineRequests = 0;
  await page.route("**/api/projects/fixture/run-observations*", (route) => {
    const hasCursor = new URL(route.request().url()).searchParams.has("after");
    // A legacy speech-only request would stay unresolved throughout this test.
    if (!hasCursor && ++baselineRequests > 1) return;
    return route.fulfill({
      json: {
        cursor: ++cursor,
        events: hasCursor ? events.splice(0) : [],
        pending: hasCursor
          ? [{ run_id: "SUBMIT", issue: "SUBMIT", reference: "q" }]
          : [],
        active: ["SUBMIT"],
      },
    });
  });
  await page.goto("/");
  await page.evaluate(() => {
    const failures: string[] = [];
    Object.assign(window, { speechFailures: failures });
    const Utterance = window.SpeechSynthesisUtterance;
    window.SpeechSynthesisUtterance = class extends Utterance {
      constructor(text: string) {
        if (text.startsWith("GENERATE")) {
          failures.push("generation");
          throw new Error("generation failed");
        }
        super(text);
      }
    };
    const synthesis = window.speechSynthesis;
    const speak = synthesis.speak.bind(synthesis);
    synthesis.speak = (utterance) => {
      if (utterance.text.startsWith("SUBMIT")) {
        failures.push("submission");
        throw new Error("native speak failed");
      }
      speak(utterance);
    };
  });
  await page.getByRole("button", { name: "Turn on Run speech" }).click();
  await expect(
    page.getByRole("button", { name: "Turn off Run speech" }),
  ).toBeVisible();
  const texts = () =>
    page.evaluate(() =>
      (window as any).speechCalls.map((u: SpeechSynthesisUtterance) => u.text),
    );
  events = [
    event("GENERATE", "lifecycle_changed", { status: "succeeded" }),
    event("FIRST", "lifecycle_changed", { status: "succeeded" }),
  ];
  await expect.poll(texts).toEqual(["FIRST の作業を終了しました"]);
  await page.evaluate(() => (window as any).speechCalls[0].onend());
  events = [
    event("SUBMIT", "input_requested", { input_id: "q" }),
    event("SECOND", "lifecycle_changed", { status: "succeeded" }),
  ];
  await expect.poll(texts).toEqual([
    "FIRST の作業を終了しました",
    "SECOND の作業を終了しました",
  ]);
  expect(await page.evaluate(() => (window as any).speechFailures)).toEqual([
    "generation",
    "submission",
  ]);
  expect(baselineRequests).toBe(1);
  expect(errors).toEqual([]);
  expect(await page.evaluate(() => (window as any).speechCancels)).toBe(0);
});
