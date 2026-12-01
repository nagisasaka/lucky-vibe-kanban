# LVK contributor workflow

This optional kit is for developing LVK itself. Ordinary LVK users need neither
these commands nor an extra listener. No Docker socket or privileged container
is required. The standard server still runs the image's installed binary.

**Development → staging update and verification → release publication → stable update**

- Develop in a card worktree. Build/run an isolated instance on an internal port;
  run headless E2E against that port.
- Integrate into main, then build a pinned staging candidate. Expose it on HTTPS
  8443 for automated and human verification. No source watcher runs.
- Publish the verified commit through the existing GitHub image workflow. A
  successful image push does not update a running installation.
- Queue that immutable image digest for stable HTTPS 443 through `client.py`.
  End the requesting agent run so the host can observe an idle system.

Preview builds use `node scripts/dev-cargo.mjs build`: opt-level=0,
line-tables-only, strip=none, split-debuginfo=off and incremental=true
(release remains false).
Final targets are source-checkout-local; intermediates share the official Cargo
build-dir only when the checkout's Workspace common root has
`.lvk/shared/cache` (shared within that Project). Missing shared storage
uses the entry's reported fallback; no compiler cache daemon is required.

Staging describes an environment, not a Cargo profile. This kit uses debug
binaries with built frontend assets. Release images use the existing optimized
CI build and image smoke tests. Both binaries honor `LVK_INSTANCE_DIR`.

## Isolated state

`LVK_INSTANCE_DIR` is an absolute directory containing `data/` (DB, settings,
attachments), `runtime/` (execution/worktree state), and `ports/` (discovery).
The runner sets an explicit isolated root for all profiles. A native launch
without an override uses the OS data directory. Checkout watchers select a
dedicated root per checkout. See [instance storage and cutover](../INSTANCE.md)
for the exact paths and the source watcher override. Never copy a live SQLite
DB as a standalone file. Processes under the same OS user can access files
permitted to that user.

The runner uses `/var/tmp/lvk-instances/NAME` (override its parent with
`LVK_INSTANCES_ROOT`). Every card must use a different NAME. Agent credentials
remain in the user's existing HOME; do not repurpose HOME for an instance.
Do not delete the retained staging source snapshot: debug frontend assets are
read from it. Completed builds have a `build.json` with commit/profile/identity.
A failed build never becomes a runnable candidate or replaces a running server.

The sidebar shows the server binary's build-time Git SHA (seven characters).
Its details include the full SHA, development/release identity and dirty state;
unknown fields remain unknown and an unknown SHA hides the label. Launching the
binary from another checkout does not change this identity. Instance builds
embed the same revision/dirty values recorded in `build.json`. Direct Cargo
builds inspect their source checkout when Cargo runs the build script. Cargo
may reuse the previous revision and dirty state when reusing build outputs.

The existing image workflow passes `LVK_BUILD_REVISION`, `LVK_BUILD_KIND`
(`development` or `release`), `LVK_BUILD_RELEASE_TAG` (the existing `v*` tag for
releases) and `LVK_BUILD_DIRTY` (`true`/`false`) as Docker build arguments.
These are build inputs, not runtime overrides. An explicitly supplied revision,
even empty, disables Git fallback; unspecified fields stay unknown. Local image
builds without these arguments have no sidebar identity. No version is inferred
from package manifests or the nearest Git tag.

## Card development

From the card's worktree, after installing dependencies:

```bash
pnpm run instance:build card-example
# Use the build_id printed by the command. Keep this process in the foreground:
pnpm run instance:run card-example BUILD_UUID 4200
```

The build includes uncommitted work and marks its metadata dirty. Run browser
checks with `LVK_E2E_BASE_URL=http://127.0.0.1:4200` in the same container. The
backend serves the built frontend directly; no Vite watcher or published Docker
port is needed. An optional REF after NAME builds a detached source snapshot.

## Staging

```bash
pnpm run staging:build main
pnpm run staging:run BUILD_UUID
```

The build resolves main to a commit, creates a retained detached worktree,
installs locked dependencies, builds the frontend and both Rust binaries, and
records the commit. It never changes main or a card's checkout. Only revisions
containing the instance-directory support can be built with this runner.

The server binds `127.0.0.1:4020`; optional nginx ingress exposes it on host 8443.
Staging has independent authentication state. On its first public start, run the
built `server setup-token` with the same `LVK_INSTANCE_DIR` and enter the key at
the staging URL. A stable setup key does not configure staging. When stable
and staging share a hostname/IP, use separate browser profiles: cookies are
host-scoped, so a staging login in the same profile replaces the stable cookie.
The instance lock prevents two staging servers sharing a DB. A separate build
lock permits building the next candidate while the current server remains up.
Stop the previous foreground instance with Ctrl-C **after its agent sessions
and workflows finish**, then start the candidate. Logs go to the foreground
console; the hosting terminal/job should retain them. A signal stops only this
instance's process group. Builds and runs refuse to start during host maintenance.

For an explicit, externally validated development artifact cutover, see the
[development switch kit](switch/README.md). It provides synchronous CLI and a
dedicated MCP handoff with durable results; installation is an operator action.

Starting a new schema can migrate staging data. Back up idle staging state before
such a switch; rollback requires the matching data snapshot, not just an old
binary. Stable data is never used. Health/E2E failure after starting a candidate
requires inspection; this kit does not silently roll its DB backward.

Coordinate shared staging use with the people involved. Stop test processes after
use; human previews require an explicitly managed long-lived service. Independent
card tests use separate instance names and ports.

## One-time host migration from the old development container

This changes Docker publication and root-owned updater configuration. The
in-container update queue only changes image versions; it cannot perform this
migration. The host operator must do it once, during an idle maintenance window.

Before any image update, ensure free host disk space exceeds the backup size of
all persistent volumes plus 1 GiB. The updated host kit checks this before stopping
containers; older installations check only after stopping and must be checked
manually.

1. Publish or obtain the verified image. If the existing deployment predates
   the `/lvk` volume, coordinate this change with the
   [manual instance cutover](../INSTANCE.md). The host updater does not change
   storage layouts.
2. Finish agents/workflows/queued follow-ups in both environments. Resolve pending
   image-update jobs before changing the host kit. Preserve old development
   volumes and checkout `dev_assets`; no automatic DB migration/import is done.
3. Back up the deployment Compose files and `/etc/lvk-updater.json`. Copy reviewed
   `compose.staging.yaml`, `compose.updater.yaml` and the new updater Python code
   to the host kit/deployment directory. Do not execute writable repository code
   as root without reviewing/copying it to the host-owned kit.
4. Stop the old `development` service using its existing Compose files. Do not run
   `down -v`. Remove `compose.development.yaml` from subsequent invocations and
   from the updater's `compose_files`; add `compose.staging.yaml`. Keep existing
   base, ACME and updater overlays. Set updater `services` to `["lvk"]`.
5. Recreate only `lvk` using that Compose set and the verified image. Preserve the
   existing Compose project name and volumes. The mappings are now host
   **443 → container 8443** and host **8443 → container 8444**.
6. Verify stable 443, build/start staging inside LVK, then verify authenticated
   staging 8443, its API, and browser E2E. With no staging process, its ingress
   returns an upstream-unavailable response; stable health is independent.

For new installations, install.py defaults to stable-only updates. Pass
`--legacy-development` only when retaining the old two-container arrangement;
that adds `compose.updater-legacy-development.yaml` as a compatibility overlay.
The base Compose file and ordinary image startup do not enable staging.

The host updater waits for managed coding agents, not instance/build processes.
Container replacement stops staging and other non-agent processes. Start staging
explicitly after an image update; it is not automatically restarted with stale
artifacts. Host kit updates remain separate from image updates.
