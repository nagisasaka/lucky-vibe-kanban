// Component-local Chromium regression; no server, database, or shared device.
import assert from 'node:assert/strict';
import path from 'node:path';
import { build } from 'esbuild';
import { chromium, expect } from '@playwright/test';

const root = process.cwd();
const source = (file) => JSON.stringify(path.join(root, file));
const { outputFiles } = await build({
  stdin: {
    contents: `
      import React, { useState } from 'react';
      import { createRoot } from 'react-dom/client';
      import { IssueTagsRow } from ${source('packages/ui/src/components/IssueTagsRow.tsx')};
      import { SearchableTagDropdownContainer } from ${source('packages/web-core/src/shared/components/SearchableTagDropdownContainer.tsx')};
      import { createProjectTag } from ${source('packages/web-core/src/shared/lib/remoteApi.ts')};
      import { setLocalApiTransport } from ${source('packages/web-core/src/shared/lib/localApiTransport.ts')};
      import { createBlankCreateFormData, createInitialKanbanIssuePanelFormState, selectDisplayData } from ${source('packages/web-core/src/pages/kanban/kanban-issue-panel-state.ts')};
      import { buildPrioritySelectionPages } from ${source('packages/web-core/src/shared/dialogs/command-bar/selections/prioritySelection.ts')};
      const tags = [
        {id:'system',name:'system',color:'0 0% 50%'},
        {id:'bug',name:'bug',color:'355 65% 53%'},
        {id:'feature',name:'feature',color:'124 82% 30%'}
      ];
      window.initialPriority = createBlankCreateFormData('todo').priority;
      window.priorities = buildPrioritySelectionPages().selectPriority.buildGroups((key) => key)[0].items.map(i => i.priority.id);
      window.legacyPriority = selectDisplayData({
        state:createInitialKanbanIssuePanelFormState(), mode:'edit',
        createModeDefaults:createBlankCreateFormData('todo'),
        selectedIssue:{title:'legacy',description:null,status_id:'todo',priority:null},
        currentAssigneeIds:[],currentTagIds:[]
      }).priority;
      window.tagRequests = [];
      window.attachmentAttempts = [];
      window.failAttachment = false;
      window.cardClicks = 0;
      setLocalApiTransport({
        request: (url, options) => new Promise((resolve, reject) => {
          window.tagRequests.push({url, method: options.method, ...JSON.parse(options.body)});
          window.completeTag = (tag) => resolve(Response.json({data: tag, txid: 1}));
          window.failTag = () => reject(new Error('connection lost'));
        }),
      });
      function App() {
        const [selected, setSelected] = useState(['system','bug']);
        const [snapshot, setSnapshot] = useState(tags);
        const [target, setTarget] = useState('issue-a');
        window.updateSnapshot = (tag) => setSnapshot([...tags, tag]);
        window.switchIssue = () => {
          setTarget('issue-b');
          setSelected(['system']);
        };
        return <>
          <IssueTagsRow availableTags={snapshot} selectedTagIds={selected} onTagsChange={setSelected}
            onCreateTag={async () => 'created'}
            renderAddTagControl={({tags: choices,onTagToggle}) => <div data-testid="candidates">
              {choices.map(tag => <button key={tag.id} onClick={() => onTagToggle(tag.id)}>{'Add '+tag.name}</button>)}
            </div>} />
          <output>{selected.join(',')}</output>
          <div onClick={() => { window.cardClicks++; }}>
          <SearchableTagDropdownContainer key={target} tags={snapshot} selectedTagIds={selected}
            onTagToggle={id => setSelected((current) => current.includes(id) ? current.filter((tag) => tag !== id) : [...current,id])}
            onCreateTag={async (data) => (await createProjectTag({...data, project_id:'project'})).id}
            onSelectCreatedTag={async (id) => {
              if (selected.includes(id)) return;
              window.attachmentAttempts.push({target,id});
              if (window.failAttachment) throw new Error('attachment rejected');
              setSelected((current) => current.includes(id) ? current : [...current,id]);
            }}
            trigger={<button onClick={(event) => event.stopPropagation()}>Open tag picker</button>} disabled={false} contentClassName="" />
          </div>
        </>;
      }
      createRoot(document.getElementById('root')).render(<App />);
    `,
    loader: 'tsx',
    resolveDir: path.join(root, 'packages/web-core'),
  },
  bundle: true,
  write: false,
  platform: 'browser',
  format: 'iife',
  jsx: 'automatic',
  define: { 'process.env.NODE_ENV': '"production"' },
});
const browser = await chromium.launch({ headless: true });
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (e) => {
    errors.push(e.message);
    console.error(e.stack);
  });
  await page.setContent('<html><body><div id="root"></div></body></html>');
  await page.addScriptTag({ content: outputFiles[0].text });
  await expect(
    page.getByRole('button', { name: 'system', exact: true })
  ).toBeDisabled();
  await expect(
    page.getByTestId('candidates').getByText('Add system')
  ).toHaveCount(0);
  assert.deepEqual(await page.evaluate(() => window.priorities), [
    'urgent',
    'high',
    'medium',
    'low',
  ]);
  assert.equal(await page.evaluate(() => window.initialPriority), 'medium');
  assert.equal(await page.evaluate(() => window.legacyPriority), 'medium');
  await page.getByRole('button', { name: 'bug', exact: true }).click();
  await expect(page.locator('output')).toHaveText('system');
  await page.getByRole('button', { name: 'Add feature', exact: true }).click();
  await expect(page.locator('output')).toHaveText('system,feature');
  await page.getByRole('button', { name: 'Open tag picker' }).click();
  const search = page.getByRole('textbox');
  await search.fill('\u0085SyStEm\u3000');
  await search.press('Enter');
  await search.press('Enter');
  assert.equal(await page.evaluate(() => window.tagRequests.length), 0);
  await expect(page.locator('output')).toHaveText('system,feature');
  // Neither an existing system option nor a new reserved definition is offered.
  await expect(
    page
      .locator('[data-radix-popper-content-wrapper] button')
      .filter({ hasText: /^system$/ })
  ).toHaveCount(0);
  await search.fill('Release');
  await search.press('Enter');
  const create = page.getByRole('button', { name: 'buttons.create', exact: true });
  await page.getByRole('radio').nth(1).click();
  await page.keyboard.press('Enter');
  await expect(create).toBeDisabled();
  await page.keyboard.press('Enter');
  await expect(page.locator('output')).toHaveText('system,feature');
  assert.deepEqual(await page.evaluate(() => window.tagRequests), [{
    url: '/api/local/v1/tags', method: 'POST', project_id: 'project',
    name: 'Release', color: '24 95% 53%',
  }]);
  const release = { id: 'server-release', project_id: 'project', name: 'Release', color: '24 95% 53%' };
  await page.evaluate((tag) => window.completeTag(tag), release);
  await expect(page.locator('output')).toHaveText('system,feature,server-release');

  // The definition exists and is already selected, but the tag snapshot is
  // still stale. A click to define it again must never toggle it off.
  await search.fill('RELEASE');
  await page.getByRole('button', { name: /createTag.*RELEASE/ }).click();
  await create.click();
  await page.evaluate((tag) => window.completeTag(tag), release);
  await expect(search).toBeVisible();
  await expect(page.locator('output')).toHaveText('system,feature,server-release');
  await page.evaluate((tag) => window.updateSnapshot(tag), release);
  await page.keyboard.press('Escape');
  await expect(page.getByRole('button', { name: 'Release', exact: true })).toHaveCount(1);

  await page.getByRole('button', { name: 'Open tag picker' }).click();
  await search.fill('Retry tag');
  await search.press('Enter');
  await create.click();
  await page.evaluate(() => window.failTag());
  await expect(page.getByRole('alert')).toContainText('connection lost');
  assert.deepEqual(await page.evaluate(() => window.attachmentAttempts), [
    { target: 'issue-a', id: 'server-release' },
  ]);

  await create.click();
  const retryTag = { id: 'server-retry', project_id: 'project', name: 'Retry tag', color: '0 84% 60%' };
  await page.evaluate((tag) => {
    window.failAttachment = true;
    window.completeTag(tag);
  }, retryTag);
  await expect(page.getByRole('alert')).toContainText('attachment rejected');
  await expect(page.locator('output')).toHaveText('system,feature,server-release');
  await page.evaluate(() => { window.failAttachment = false; });
  await page.getByRole('button', { name: 'kanban.addTag', exact: true }).click();
  await expect(page.locator('output')).toHaveText('system,feature,server-release,server-retry');
  assert.equal(await page.evaluate(() => window.tagRequests.length), 4);

  await search.fill('Old scope');
  await search.press('Enter');
  await create.click();
  await page.evaluate(() => window.switchIssue());
  await expect(page.locator('output')).toHaveText('system');
  await page.evaluate(() => window.completeTag({
    id: 'old-issue-tag', name: 'Old scope', project_id: 'project', color: '0 84% 60%',
  }));
  await expect(page.locator('output')).toHaveText('system');
  assert.deepEqual(await page.evaluate(() => window.attachmentAttempts), [
    { target: 'issue-a', id: 'server-release' },
    { target: 'issue-a', id: 'server-retry' },
    { target: 'issue-a', id: 'server-retry' },
  ]);
  await page.keyboard.press('Escape');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.locator('html').evaluate((node) => node.classList.add('dark'));
  await expect(
    page.getByRole('button', { name: 'system', exact: true })
  ).toBeDisabled();
  assert.deepEqual(errors, []);
  assert.equal(await page.evaluate(() => window.cardClicks), 0);
  console.log(
    'PASS: classification and async tag definition by keyboard/click, delayed snapshots, retries, target changes, mobile/dark state'
  );
} finally {
  await browser.close();
}
