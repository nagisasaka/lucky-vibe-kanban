# LVK development

## Instance storage

- Server and CLI use the same `LVK_INSTANCE_DIR`; official Compose mounts the named instance volume at `/lvk`. Use a separate explicit root for contributor instances and previews. Standard source watchers select a root per checkout unless `LVK_DEV_INSTANCE_DIR` is set.
- For an old deployment’s storage cutover, read `deploy/INSTANCE.md` in the target source revision. Preserve the old data, recorded worktree paths and matching rollback configuration. Obtain separate approval for the actual cutover.

## Applying developer artifacts

- Confirm the target shared dev instance, tested backend bundle and cutover authorization. Call `self_restart` on that dev connection with `project_id` and the absolute server-side `bundle` path.
- The response acknowledges launch. Reconnect normally to verify the running revision. Startup output goes to `INSTANCE/server.log`. Coordinate any manual data backup or recovery separately.
- For first use from a dev server with the old fixed switch kit, follow the legacy `self_restart` arguments in `deploy/developer/switch/README.md`.
- Keep stable-container updates on their existing host workflow.
