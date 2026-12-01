# LVK development

## Instance storage

- Server and CLI use the same `LVK_INSTANCE_DIR`; official Compose mounts the named instance volume at `/lvk`. Use a separate explicit root for contributor instances and previews. Standard source watchers select a root per checkout unless `LVK_DEV_INSTANCE_DIR` is set.
- For an old deployment’s storage cutover, read `deploy/INSTANCE.md` in the target source revision. Preserve the old data, recorded worktree paths and matching rollback configuration. Obtain separate approval for the actual cutover.

## LVK developer-only development-server self-restart

- `self_restart` is a required developer operations capability for LVK developers to switch development-server artifacts and restart that development instance. Keep this role distinct from ordinary users' stable-container image updates and host-level recovery of an already stopped LVK server; a stopped server cannot receive MCP requests. Do not require ordinary users to configure this capability.
- The dedicated `self_restart` path invokes the shared switching engine asynchronously; it is not ordinary `run_process` execution. Before offering to use it, verify actual tool exposure, the target instance, its configured engine/configuration, and the required instance-scoped grant. Do not infer readiness from merged code or bypass ordinary execution restrictions.
- Obtain the applicable deployment/restart authorization, submit the tested bundle directly, and retain the operation ID. The engine validates the copied artifacts and checks process and data ownership during the cutover. Use `get_self_restart_operation` for the persistent switching outcome and, after reconnection, verify the running revision and health before reporting success. Report unverified UI, authentication, or real-agent behavior separately.
