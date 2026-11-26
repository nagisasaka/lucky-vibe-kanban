// Browser contract for summary scopes, on-demand canonical bodies and previews.
// Real hooks/collections/card; HTTP is mocked and timings are not benchmarks.
import assert from 'node:assert/strict';
import path from 'node:path';
import { build } from 'esbuild';
import { chromium, expect } from '@playwright/test';
const root = process.cwd();
const fixture = `
import React, {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {QueryClient,QueryClientProvider} from '@tanstack/react-query';
import i18n from 'i18next';import {initReactI18next} from 'react-i18next';
import {ProjectProvider} from './packages/web-core/src/shared/providers/remote/ProjectProvider';
import {useProjectContext} from './packages/web-core/src/shared/hooks/useProjectContext';
import {useIssueDetail} from './packages/web-core/src/shared/hooks/useIssueDetail';
import {getIssueDetail} from './packages/web-core/src/shared/lib/remoteApi';
import {refreshShapeFallback} from './packages/web-core/src/shared/lib/electric/collections';
import {PROJECT_ISSUES_SHAPE,ISSUE_MUTATION} from 'shared/remote-types';
import {KanbanCardContent} from './packages/ui/src/components/KanbanCardContent';
i18n.use(initReactI18next).init({lng:'en',resources:{en:{common:{kanban:{previewCodeBlock:'Code block'}}}},initImmediate:false});
function Editor(){return <input data-draft defaultValue=''/>;}
function Board(){
 const [id,setId]=useState(null),[duplicate,setDuplicate]=useState('');
 const {issues:data,error}=useProjectContext();
 const detail=useIssueDetail(id,data.find(i=>i.id===id)?.updated_at);
 window.openDetail=setId;
 window.refresh=()=>refreshShapeFallback(PROJECT_ISSUES_SHAPE,{project_id:'project'});
 window.duplicate=async id=>setDuplicate((await getIssueDetail(id)).description);
 return <><div data-rows>{data.map(i=><div key={i.id} data-row={i.id}><KanbanCardContent displayId={i.simple_id} title={i.title} description={i.description_preview} priority={null} tags={[]} assignees={[]}/></div>)}</div><pre data-detail>{detail.data?.description??''}</pre><pre data-duplicate>{duplicate}</pre><span data-error>{error?.message??''}</span>{detail.data && data.some(i=>i.id===id) && <Editor/>}</>;
}
function App(){const [scope,setScope]=useState('active');window.changeScope=setScope;window.issueParams=scope==='active'?{project_id:'project'}:{project_id:'project',scope:'all'};return <ProjectProvider projectId='project'><Board/></ProjectProvider>;}
createRoot(document.getElementById('root')).render(<QueryClientProvider client={new QueryClient({defaultOptions:{queries:{retry:false}}})}><App/></QueryClientProvider>);
`;
const bundle = await build({
  stdin: { contents: fixture, loader: 'tsx', resolveDir: root },
  bundle: true,
  write: false,
  jsx: 'automatic',
  format: 'iife',
  alias: {
    '@': path.join(root, 'packages/web-core/src'),
    shared: path.join(root, 'shared'),
  },
  nodePaths: [path.join(root, 'packages/web-core/node_modules')],
  loader: { '.css': 'empty' },
  logLevel: 'error',
  // Route/store scope selection is controlled here; provider/collections remain real.
  plugins: [
    {
      name: 'fixture-scope',
      setup(build) {
        build.onLoad({ filter: /useProjectIssueParams\.ts$/ }, () => ({
          contents:
            'export function useProjectIssueParams(){return window.issueParams;}',
          loader: 'ts',
        }));
      },
    },
  ],
});
const fullBody =
  '```ts\n' + 'const value = 1;\n'.repeat(100) + '```\nCANONICAL-END';
let revision = 'v1',
  failSummary = false,
  delaySummary = 0;
const row = (id, archived) => ({
  id,
  project_id: 'project',
  simple_id: id,
  title: id + revision,
  description_preview: fullBody.slice(0, 512),
  archived,
  updated_at: revision,
});
const requests = [];
const browser = await chromium.launch({
  headless: true,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.route('http://summary.test/**', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === '/')
      return route.fulfill({
        contentType: 'text/html',
        body: '<div id="root"></div>',
      });
    requests.push(url.pathname + url.search);
    if (url.pathname.endsWith('/fallback/issues')) {
      if (delaySummary)
        await new Promise((resolve) => setTimeout(resolve, delaySummary));
      if (failSummary)
        return route.fulfill({ status: 503, json: { message: 'offline' } });
      return route.fulfill({
        json: {
          issues:
            url.searchParams.get('scope') === 'all'
              ? [row('active', false), row('archived', true)]
              : [row('active', false)],
        },
      });
    }
    if (url.pathname.includes('/fallback/')) {
      const name = url.pathname.split('/').at(-1);
      const table = name === 'project_workspaces' ? 'workspaces' : name;
      return route.fulfill({ json: { [table]: [] } });
    }
    const id = url.pathname.split('/').at(-1);
    return route.fulfill({
      json: {
        issue: {
          ...row(id, id === 'archived'),
          description: fullBody + revision,
        },
      },
    });
  });
  await page.goto('http://summary.test/');
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await expect(page.locator('[data-row]')).toHaveCount(1);
  await expect(
    page.locator('[data-testid="issue-description-preview"]')
  ).toHaveText('Code block');
  assert.equal(requests.filter((p) => !p.includes('/fallback/')).length, 0);
  await page.evaluate(() => window.changeScope('all'));
  await expect(page.locator('[data-row]')).toHaveCount(2);
  assert.equal(requests.filter((p) => !p.includes('/fallback/')).length, 0);
  await page.evaluate(() => window.openDetail('archived'));
  await expect(page.locator('[data-detail]')).toContainText('CANONICAL-END');
  assert.equal(
    requests.filter((p) => p.endsWith('/issues/archived')).length,
    1
  );
  await page.evaluate(() => window.duplicate('active'));
  await expect(page.locator('[data-duplicate]')).toContainText('CANONICAL-END');
  await page.evaluate(() => window.changeScope('active'));
  await expect(page.locator('[data-row]')).toHaveCount(1);
  // TanStack releases its previous live-query subscription on the GC timer.
  await page.waitForTimeout(100);
  const start = requests.length;
  await page.evaluate(() => window.refresh());
  assert.deepEqual(requests.slice(start), [
    '/api/local/v1/fallback/issues?project_id=project',
  ]);
  await page.evaluate(() => window.openDetail('active'));
  await expect(page.locator('[data-draft]')).toBeVisible();
  await page.locator('[data-draft]').fill('unsaved version draft');
  delaySummary = 200;
  await page.evaluate(() => window.changeScope('all'));
  await expect(page.locator('[data-draft]')).toHaveValue(
    'unsaved version draft'
  );
  await expect(page.locator('[data-row]')).toHaveCount(2);
  await expect(page.locator('[data-draft]')).toHaveValue(
    'unsaved version draft'
  );
  delaySummary = 0;
  failSummary = true;
  await page.evaluate(() => window.refresh());
  await expect(page.locator('[data-error]')).toContainText('offline');
  failSummary = false;
  revision = 'v2';
  await page.evaluate(() => window.refresh());
  await expect(page.locator('[data-error]')).toBeEmpty();
  await expect(page.locator('[data-row="active"]')).toContainText('activev2');
  await expect(page.locator('[data-draft]')).toHaveValue(
    'unsaved version draft'
  );
  await expect(page.locator('[data-detail]')).toContainText('CANONICAL-ENDv2');
  assert.deepEqual(errors, []);
  console.log(
    'PASS: summary-only initial/archive fetch, bounded fenced preview, canonical detail/duplicate, active-only refresh after archive closes, dirty draft preservation, error recovery and detail revision refresh'
  );
} finally {
  await browser.close();
}
