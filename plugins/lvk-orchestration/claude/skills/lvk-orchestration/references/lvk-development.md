# LVK development

## Instance storage

- Server and CLI use the same `LVK_INSTANCE_DIR`; official Compose mounts the named instance volume at `/lvk`. Use a separate explicit root for contributor instances and previews. Standard source watchers select a root per checkout unless `LVK_DEV_INSTANCE_DIR` is set.
- For an old deployment’s storage cutover, read `deploy/INSTANCE.md` in the target source revision. Preserve the old data, recorded worktree paths and matching rollback configuration. Obtain separate approval for the actual cutover.

## Applying developer artifacts

- Use the operator start script at `INSTANCE/switch/start.sh` for the authorized shared dev instance. Confirm the target and selected build with the operator.
- Run the script from a host terminal or service that survives the old dev server's shutdown. Afterward, confirm startup using ordinary logs and connections. Coordinate any manual data backup or recovery separately.
- Keep stable-container updates on their existing host workflow.
