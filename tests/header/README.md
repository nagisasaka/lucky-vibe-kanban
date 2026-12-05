# Header / AppBar regression

From this checkout, build and run:

```sh
pnpm --dir packages/local-web run build
cargo build -j 1 --bin server --bin agent-process-host
LVK_CHROMIUM_EXECUTABLE=/opt/lvk-browsers/chromium-1217/chrome-linux64/chrome node tests/header/isolated.mjs
```

Run these commands sequentially; do not overlap builds, checks, or E2E.
The browser location is environment-specific; `LVK_CHROMIUM_EXECUTABLE` also
accepts an installed Chromium executable. The script uses this checkout's
`target/debug/server`, built frontend, a fresh dedicated `LVK_INSTANCE_DIR`,
local authentication, and OS-assigned loopback ports. It closes Chromium, stops
and waits for its server, and removes its temporary instance in `finally`. The server has a managed
process group so CLI capability-probe children also receive termination.
It never connects to the running development instance.

Real backend operations create a project and independent workspace in SQLite,
configure onboarding, and exercise both routes and their sidebar navigation.
Browser requests outside the isolated server are blocked and reported as test
failures. Both themes must display the GitHub link without a star-count badge and
load the bundled fonts. The retired releases API returns 404. The command bar
omits Feedback, and the 390px drawer still navigates between Workspaces and
Projects. Local onboarding redirects to the first project.

Results, cleanup receipt and screenshots default to `.build/header-validation/`.
Set `LVK_HEADER_EVIDENCE` to choose a different directory.
