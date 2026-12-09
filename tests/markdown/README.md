# Markdown reading surfaces

Run from the repository root:

```sh
node --test tests/markdown/roundtrip.test.mjs
PLAYWRIGHT_BROWSERS_PATH=/opt/lvk-browsers node tests/markdown/reading.mjs
```

The roundtrip tests run the production Lexical mdast extension. They compare
edited output with a strict GFM parser and check a second import/export for
stability. Cases cover tables without outer pipes, blank cells, alignment,
escaped pipes, cell breaks, CJK formatting, code metadata, attachments,
references, footnotes, and protected quote/list blocks. The table examples are
synthetic because the original Claude Code Markdown was unavailable. The browser fixture mounts the real WYSIWYGEditor,
MarkdownPreview and KanbanIssuePanel with inert callbacks and local attachment
metadata. It never starts a backend, reads a database or executes an agent.

Coverage includes matching body typography, light/dark and narrow/wide panes,
long code/tables, explicit decision/standard alerts versus ordinary quotes,
Japanese/duplicate headings, document switches, pane-only outline navigation,
keyboard focus, no onChange from viewing/navigation, edit/export/reload,
source copy, safe links, attachment and inline-code file actions, and existing
sanitized details behavior. It does not prove authenticated application/API
integration, external preview routing, OS clipboard interoperability or physical
mobile behavior.

Screenshots and measurements are written to ignored `.build/markdown-reading-review/`.
For a before comparison across a dependency migration, run the fixture from
the pinned base source with its own frozen lockfile. Each run uses the renderer
and dependencies installed for that revision.

The break sample measures text line positions: MarkdownPreview collapses ordinary
soft breaks, both viewer profiles preserve explicit hard breaks, and the scoped profile
preserves soft breaks. The fixture also checks in-editor table entry and Tab
navigation, no-edit submission, input locks, and scoped links and image cards. It also checks all six alert types across multiple
paragraphs, re-render, edit/export/reload and exact source copy, including that
hiding a marker span does not leave an extra first line. The adjacent DECISION /
IMPORTANT sample produces an investigation-only teal-border candidate image;
that candidate is never written to product CSS.

Visual context: this inert fixture uses `bg-primary` for the comparison surface.
The Issue component below it now has a `bg-secondary` outer surface matching
the Issue pane token; it still uses synthetic data and inert callbacks, not an
authenticated application session. Product background colors remain unchanged.

These are regression fixtures, not a public preview server. Use the existing
managed DevServer workflow for preview2; verify its authentication, isolated
backend data context and ownership before startup. Do not expose this fixture
through a new unauthenticated route or connect it to shared development data.

For Issue title / body heading comparisons and wrapping measurements:

```sh
PLAYWRIGHT_BROWSERS_PATH=/opt/lvk-browsers MARKDOWN_HEADINGS=1 node tests/markdown/reading.mjs
```

This also runs the existing reading regressions. The additional comparison uses
the actual Issue panel with a long Japanese title at 390/800px in both themes.
It captures the original scale, two candidate scales and the final product CSS,
checks title text/scroll dimensions, heading order and title/body editing, and
compares document heading sizes across the viewer profiles and the editor.
Images and measurements go to ignored `.build/markdown-heading-review/`. Candidate
CSS is injected only into the test browser; no saved Markdown or backend is used.

For thinking disclosure headings and canonical quote-label checks:

```sh
PLAYWRIGHT_BROWSERS_PATH=/opt/lvk-browsers MARKDOWN_CONVERSATION=1 node tests/markdown/reading.mjs
```

This adds a small real-component fixture for thinking summaries (single/grouped,
keyboard/click toggle, inline formatting, ellipsis and no nested links/HTML), plus
canonical DECISION and bold ordinary intent labels on chat, Issue and Wiki/file
renderer paths. A bold DECISION marker in a normal paragraph stays ordinary text.
Two thinking theme screenshots and one quote example go to ignored `.build/markdown-conversation-review/`.
This remains synthetic UI verification, not an authenticated live conversation.

## Isolated Board and conversation

```sh
PLAYWRIGHT_BROWSERS_PATH=/opt/lvk-browsers node tests/markdown/isolated.mjs
```

Use a built server with frontend assets. Set `LVK_TEST_SERVER` to select a
server binary and `LVK_TEST_FRONTEND` to serve a separately built frontend
on the isolated origin. The test uses a new SQLite instance with provider
stubs. It sends synthetic conversation events to the actual Workspace view.
It records screenshots, measurements, saved Markdown and server logs in
`.build/markdown-isolated/` or `LVK_TEST_EVIDENCE`.

The Board flow starts from an empty saved Issue and checks table authoring,
keyboard navigation, row and column operations, history, Markdown paste, and
the added formatting controls through save and reload. It separately measures
paragraph spacing and verifies that saving an empty paragraph preserves the
surrounding Markdown and code block. The conversation flow verifies partial,
complete, invalid and replayed Mermaid fences, the original Markdown copy and
the literal composer.
