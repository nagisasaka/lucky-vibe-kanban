# OpenWiki admission regression

## Public package compatibility (0.9.0)

The pin is `assets/openwiki-version`. Official release:
https://github.com/langchain-ai/openwiki/releases/tag/v0.9.0
The unscoped npm package is `openwiki`; Node.js >=22.22.0 is required.
Install test versions into disposable prefixes, never the shared global runtime.
Set `OPENWIKI_BIN` to the prefix's `node_modules/.bin/openwiki` and
`OPENWIKI_TEST_PACKAGE_ROOT` to its `node_modules/openwiki`. Use a disposable
`HOME` and `OPENWIKI_CONFIG_DIR` for installer/MCP tests; when invoking the Rust
driver, retain the existing `CARGO_HOME` and `RUSTUP_HOME` toolchain paths.
The installer adapter uses `openwiki` on PATH, so prepend the same prefix's bin.

```sh
node --test scripts/openwiki-probe.test.mjs
node scripts/test-openwiki-host.mjs
node scripts/test-openwiki-focused.mjs
# Production restoration/publication guard, including regular or absent CLAUDE.md:
node scripts/test-openwiki-host.mjs --lvk-setup --claude-file
node scripts/test-openwiki-host.mjs --lvk-setup --claude-absent
# Set OPENWIKI_PREVIOUS_BIN to an isolated public 0.7.2 CLI:
node scripts/test-openwiki-install.mjs
node scripts/dev-cargo.mjs test -p services openwiki --lib -- --include-ignored
```

These fixtures use temporary repositories and no model. The version probe uses
public MCP `initialize.serverInfo` and starts no generation lifecycle. In the
public 0.9.0 package, non-TTY `--help` can render an Ink raw-mode error while
exiting successfully; it is not a headless version check. Docker installation,
image smoke and the Rust adapter share `assets/openwiki-probe.mjs`.

The host retains six lifecycle and four retrieval tools. Public schema additions
are `submit_plan.deferUnplannedClaimIssues` and `read.includeProvenance` (both
optional). Begin returns at most 200 changed paths and 50 Claim issues, exact
totals/truncation flags, all Claim-issue page names and per-page-baseline commit
hints. Omitted paths must be investigated through Git; page-local issues are
available through `next_page`. Commit messages are hints, not source evidence.

For focused updates, unrelated stale Claim pages can be deferred by the public
plan flag. The focused fixture proves that debt survives restart and successful
finish, reappears on the next begin, and is automatically queued by a default
plan. A completed scoped lifecycle does not prove whole-Wiki reconciliation.
LVK's audit closure, source-drift rejection, sequential writer and publication
guards are unchanged. These tests do not prove a live model's research quality,
image execution, deployment or canonical Wiki publication.

## Explicit admission and Sync completion

Run from the repository root:

```sh
node --test tests/openwiki/admission.test.mjs
node scripts/dev-cargo.mjs test -p server --lib --no-run
```

The Node check covers the explicit UI and MCP Sync call sites. Run each of the
following filters separately with the server test binary printed by Cargo,
passing `--ignored` and a fresh absolute `LVK_INSTANCE_DIR` named
`lvk-openwiki-files-*` for each invocation.

- `same_sha_instruction_only_sync_publishes_frozen_text` exercises the Run
  subscription, contention with another Wiki operation, the Git guard before
  any write, publication, instruction restoration and Workspace release.
- `startup_wiki_sync_only_resubscribes_existing_run_and_releases_terminal_workspaces`
  exercises failure of an unlaunched reservation and reconnection to the
  terminal event stream of a simulated existing Run.

The isolated fixtures use Git and SQLite with stub writer evidence. Startup
checks existing ownership and resubscribes to ongoing Syncs. An interrupted
publication is checked against Git and the saved checkpoint. Formal Auto-merge
uses its existing candidate and publication record.

## Real generation, reconstruction and cancellation

Use a fresh local-auth server instance with an authenticated Codex provider,
the pinned OpenWiki CLI on PATH, its own OpenWiki registry, and the current
server and agent-process-host binaries. From the repository root run:

```sh
# Mark only a newly created disposable instance.
echo disposable > "$LVK_INSTANCE_DIR/.openwiki-generation-fixture"
python3 tests/openwiki/generation_live.py --instance "$LVK_INSTANCE_DIR" --pause
```

The fixture creates a project and a Git repository underneath that instance.
It exercises an initial Goal, removes a previously documented module, rebuilds
from the new source, then cancels another rebuild. It reads the generated Issue
and terminal owner through the instance's read-only SQLite connection and
verifies Git publication, retired pages, configuration preservation, and the
cancelled Issue's review state. The optional pause asks the live provider to
pause the initial Goal, resumes it using the regular Run API, and checks its
objective and budget. These requests use the configured model and provider quota.
