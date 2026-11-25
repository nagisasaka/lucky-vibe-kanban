// Real observation, row and pet hooks; mock only HTTP and workspace summaries.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { build } from "esbuild";
import { chromium, expect } from "@playwright/test";
const root = process.cwd();
const fixture = `
import React,{useState} from 'react';
import {createRoot} from 'react-dom/client';
import i18n from 'i18next';import {initReactI18next} from 'react-i18next';
import {RunSpeechProvider} from './packages/web-core/src/features/kanban/ui/RunSpeechProvider';
import {useRunObservationIssueRefresh} from './packages/web-core/src/features/kanban/ui/useRunObservationIssueRefresh';
import {usePendingAsyncQuestions} from './packages/web-core/src/features/kanban/ui/usePendingAsyncQuestions';
import {usePetApproval} from './packages/web-core/src/features/pets/usePetApproval';
import {WorkspaceContext} from './packages/web-core/src/shared/hooks/useWorkspaceContext';
import {ProjectContext} from './packages/web-core/src/shared/hooks/useProjectContext';
import {IssueWorkspaceCard} from '@vibe/ui/components/IssueWorkspaceCard';
i18n.use(initReactI18next).init({lng:'en',resources:{en:{common:{}}},initImmediate:false});
function Board({project}){
 useRunObservationIssueRefresh(project);
 const pending=usePendingAsyncQuestions(project);
 const wave=usePetApproval({projectId:project});
 return <><output data-wave={String(wave)}/>{['one','two'].map(id=><section key={id} data-row={id}><IssueWorkspaceCard workspace={{id,localWorkspaceId:id,name:id,archived:false,prs:[],owner:null,updatedAt:'2026-01-01',isOwnedByCurrentUser:true,isRunning:true,hasPendingAsyncQuestion:pending.has(id)}}/></section>)}</>;
}
function App(){const [project,setProject]=useState('a');const [approval,setApproval]=useState(false);window.project=setProject;window.approval=setApproval;
return <RunSpeechProvider key={project} projectId={project}><ProjectContext.Provider value={{workspaces:[{project_id:'a',local_workspace_id:'one'}]}}><WorkspaceContext.Provider value={{activeWorkspaces:[{id:'one',hasPendingRunApproval:approval}],archivedWorkspaces:[]}}><Board project={project}/></WorkspaceContext.Provider></ProjectContext.Provider></RunSpeechProvider>}
createRoot(document.getElementById('root')).render(<App/>);`;
const js = await build({
  stdin: { contents: fixture, loader: "tsx", resolveDir: root },
  bundle: true,
  write: false,
  jsx: "automatic",
  format: "iife",
  alias: {
    "@": path.join(root, "packages/web-core/src"),
    shared: path.join(root, "shared"),
  },
  nodePaths: [path.join(root, "packages/web-core/node_modules")],
  loader: { ".css": "empty" },
  logLevel: "error",
});
// Use the actual attention CSS with theme tokens and panel utility defaults.
const styles = await readFile(
  "packages/web-core/src/app/styles/new/index.css",
  "utf8",
);
const css = styles.slice(styles.indexOf("/* Attention is independent"));
let pending = [];
let online = true;
let baselines = 0;
let requests = 0;
let failedRequests = 0;
const q = (workspace, run, reference) => ({
  workspace_id: workspace,
  run_id: run,
  reference,
  issue: "LOCAL-1",
  needs_async_answer: true,
});
const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
});
try {
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.includes("run-observations")) {
      requests++;
      if (!url.search) baselines++;
      if (!online) failedRequests++;
      return route.fulfill(
        online
          ? {
              json: {
                cursor: 1,
                events: [],
                active: ["run-1", "run-2"],
                pending: url.pathname.includes("/a/") ? pending : [],
              },
            }
          : { status: 503, body: "" },
      );
    }
    if (url.pathname.includes("/api/"))
      return route.fulfill({ json: { issues: [] } });
    return route.fulfill({
      contentType: "text/html",
      body: `<style>:root{--brand:25 82% 54%}.bg-panel{background:#eee}${css}</style><div id="root"></div><script>${js.outputFiles[0].text}</script>`,
    });
  });
  const row = page.locator('[data-row="one"] .workspace-question-attention');
  const wave = page.locator("output");
  await page.goto("http://fixture.invalid");
  await expect(wave).toHaveAttribute("data-wave", "false");
  pending = [q("one", "run-1", "q1"), q("one", "run-2", "q2")];
  await expect(row).toHaveCount(1);
  await expect(wave).toHaveAttribute("data-wave", "true");
  await expect(
    page.locator('[data-row="two"] .workspace-question-attention'),
  ).toHaveCount(0);
  assert.ok(await row.locator("[class*=animate-running-dot]").count());
  assert.equal(
    await row.evaluate((e) => getComputedStyle(e).animationDuration),
    "4s",
  );
  await page.emulateMedia({ reducedMotion: "reduce" });
  assert.equal(
    await row.evaluate((e) => getComputedStyle(e).animationName),
    "none",
  );
  assert.notEqual(
    await row.evaluate((e) => getComputedStyle(e).backgroundColor),
    "rgba(0, 0, 0, 0)",
  );
  await row.hover();
  assert.equal(
    await row.evaluate((e) => getComputedStyle(e).animationName),
    "none",
  );
  await page.emulateMedia({ reducedMotion: "no-preference" });
  pending.shift();
  await page.waitForTimeout(1150);
  await expect(row).toHaveCount(1);
  await page.reload();
  await expect(row).toHaveCount(1);
  await expect(wave).toHaveAttribute("data-wave", "true");
  const failedBefore = failedRequests;
  online = false;
  await expect.poll(() => failedRequests).toBeGreaterThan(failedBefore);
  const baselineBefore = baselines;
  pending = [];
  online = true;
  await expect(row).toHaveCount(0);
  await expect(wave).toHaveAttribute("data-wave", "false");
  await expect.poll(() => baselines).toBeGreaterThan(baselineBefore);
  pending = [q("one", "run-1", "q3")];
  await expect(row).toHaveCount(1);
  await page.evaluate(() => window.project("b"));
  await expect(row).toHaveCount(0);
  await expect(wave).toHaveAttribute("data-wave", "false");
  await page.evaluate(() => window.project("a"));
  await expect(row).toHaveCount(1);
  await page.evaluate(() => window.approval(true));
  pending = [];
  await expect(row).toHaveCount(0);
  await expect(wave).toHaveAttribute("data-wave", "true");
  await page.evaluate(() => window.approval(false));
  await expect(wave).toHaveAttribute("data-wave", "false");
  // Approval/input entries must never cause async highlighting.
  pending = [{ ...q("one", "run-1", "approval"), needs_async_answer: false }];
  await page.waitForTimeout(1150);
  await expect(row).toHaveCount(0);
  const before = requests;
  await page.waitForTimeout(2100);
  assert.ok(requests - before <= 3, "no dedicated attention polling");
  assert.deepEqual(errors, []);
  console.log(
    "PASS: speech OFF, running dots, workspace isolation, partial/final answers, reload/reconnect, project isolation, approval wave, reduced motion, shared polling",
  );
} finally {
  await browser.close();
}
