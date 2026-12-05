# LVK instance storage and manual cutover

An LVK process uses one instance root. Set `LVK_INSTANCE_DIR` to an absolute
path to select it. Run server commands such as `server setup-token` and
`vibe-kanban-mcp` with the same root as the server. MCP port discovery reads
`ports/vibe-kanban.port` in that instance. Use an explicit backend address only
when it names the intended instance.

Workspace provider processes receive `LVK_MCP_BACKEND_URL` and
`LVK_MCP_TOKEN_FILE` for the managed stdio connection. These variables have no
effect on server storage. Start a separate server from a Workspace by setting
`LVK_INSTANCE_DIR` to a dedicated absolute path for that launch. Native stdio
clients outside a Workspace can still use the instance root for port and
authentication discovery.

| Launch | Default root | Other placement |
| --- | --- | --- |
| Native server and CLI, any build profile | Linux `~/.local/share/lucky-vibe-kanban` (or `$XDG_DATA_HOME/lucky-vibe-kanban` with an absolute XDG path), macOS `~/Library/Application Support/com.luckyvibekanban.lucky-vibe-kanban`, Windows `%APPDATA%\luckyvibekanban\lucky-vibe-kanban\data` | Absolute `LVK_INSTANCE_DIR` |
| Official public or loopback Compose | `instance:/lvk` | Mount a writable directory with the image user’s UID/GID and set `LVK_INSTANCE_DIR` to its container path; the optional host updater supports the standard named volume at `/lvk` |
| Legacy separate source-development Compose service | `development-instance:/lvk` | The watcher reads the absolute `LVK_DEV_INSTANCE_DIR`; keep it equal to the service root |
| Checkout `pnpm run dev`, `backend:dev`, `dev:container` | `~/.lvk-dev/<SHA-256 of the canonical checkout path>` | `LVK_DEV_INSTANCE_DIR` selects a dedicated alternate root. The watcher overrides the parent’s `LVK_INSTANCE_DIR`. Direct binary launches use the native row |
| Contributor card instances and staging | `/var/tmp/lvk-instances/<name>` | `LVK_INSTANCES_ROOT` changes the parent; retain a distinct name and port |
| Managed shared dev and independent previews | Explicit roots selected by their launch configuration, including `/var/tmp/lvk-instances/dev` for shared dev | Retain the existing instance root when switching binaries; see the [dev switch procedure](developer/switch/README.md) |

The three managed children are `data/` (SQLite, settings, access/control
credentials and LVK-managed data), `runtime/` (worktrees, Project sharing and
runtime records) and `ports/` (regenerated on startup). A development override
may not overlap the native default, including through symlinks. The standard
Compose image runs as UID/GID 10001 and seeds the new named volume with matching
ownership. Keep `home:/home/appuser` for agent/provider accounts, `repos:/repos`
for original repositories and `work:/var/tmp` for optional contributor staging,
legacy retained paths and other temporary work. A direct `docker run` needs its
own volume mounted at `/lvk` to retain state on replacement.

Workspace configuration can place new managed worktrees on another disk through
`workspace_dir`. DirectFolder and External paths keep their original owners and
lifecycles. A Project’s backing directories are under
`runtime/project-shared/<project-id>/{persistent,cache}`; managed Workspace links
are provisioned under `.lvk/shared/`. Preserve Project `persistent/` and any
needed Workspace `.lvk/local/`. Only the Project `cache/` is intended to be
reproducible. Repository Memory, execution history and recovery records can also
live under runtime; inventory them before deciding what to retain. Provider
session files, credentials and repository storage remain separate.

Select the existing instance and Compose project when updating. When switching
between the loopback and public Compose files, explicitly keep the existing
project name and volume selection. Stop the previous service before starting
the new one against the same volume. The host
updater backs up the named volumes for image rollback. Backup scope and selective
retention are separate from the volume layout. For an uninstall that preserves
state, stop/remove the containers with `docker compose down`. Volume removal
(`down -v` or `docker volume rm`) is a separate data deletion. Native uninstall
likewise leaves the instance, external paths and provider accounts available for
recovery. See [SQLite WAL storage requirements](SQLITE.md).

## Manual cutover from a pre-instance layout

Schedule a maintenance window. The following procedure applies to an explicitly
approved cutover; regular start, update and install do not run it.

1. Record the exact old image/binary, Compose project, mounts and configuration
   (including overlays, environment and ports). Inventory installed dev, preview
   and staging instances separately. With old Linux binaries, the stable DB is
   normally in `~/.local/share/vibe-kanban` and managed worktrees in
   `/var/tmp/vibe-kanban/worktrees`; an old source watcher normally used checkout
   `dev_assets` and `/var/tmp/vibe-kanban-dev`. Confirm actual paths and
   overrides from the old deployment. An instance already using the standard
   `data/runtime/ports` layout can retain its root and use its normal switch
   procedure. Never feed one instance’s DB to another as part of the switch.
2. Finish active Runs, workflows, previews and queued updates. Preserve dirty and
   ignored files, unpushed branches and useful `.lvk/local/` files. Complete or
   integrate work first. Use the existing archive preview and confirmation flow
   to release disposable managed worktrees. Verify `worktree_deleted` on each
   released Workspace. Keep needed managed paths at their existing absolute
   locations, and keep External/DirectFolder paths and original repositories
   mounted at the same paths with the same ownership. Git worktrees contain
   absolute references and must not be copied into the new runtime root.
3. Stop the old application and all other writers to the affected state. Suspend
   the host updater timer/queue for the window. Make a restricted, verified
   backup of the stopped DB and its existing WAL/SHM as a set, application data,
   persistent runtime content, original Git repos/metadata, provider HOME and
   deployment configuration and secrets. Record checksums and the image digest.
   Keep the original files and volumes. Check SQLite integrity on a private
   restored copy before using it.
4. Prepare a separate destination with the correct owner and permissions. For
   Compose, create the new named volume in the existing Compose project; copy
   using an operator-controlled helper with the old volumes mounted read-only
   and the new volume writable. Make the volume root and its managed directories
   writable by UID/GID 10001 before starting LVK. Docker copies the image’s
   directory ownership only when first populating an empty volume. Copy the old
   data directory’s **contents** to
   `/lvk/data/` (or `$LVK_INSTANCE_DIR/data/` for native use), retaining modes and
   ownership. Include DB/sidecars, configuration, encryption keys, access state,
   conversation and execution logs, and attachments/Pets already stored under
   `data/attachments` and `data/pets`. The old attachment layout has its own
   lifecycle. Check Project persistent and required Repository Memory,
   transaction/audit/recovery records and any path-bearing metadata separately;
   copy supported retained content at the matching relative path under
   `runtime/`. Document any path references that must stay available at their
   old locations. Skip released worktrees, build outputs, caches, temp files,
   obsolete process state and port discovery. Inventory old Repository shared
   directories and other caches and leave them in place.
5. Install the new Compose files or set the new absolute root, keeping the old
   configuration for rollback. For source development set the watcher override
   separately. In Compose confirm `/lvk`, the original repo/home mounts, and
   any retained worktree or external path mounts before creating the service.
   Start the new binary with the same access policy. Check logs, the selected
   database, authentication, representative Issue and Session history, Project
   persistent contents, attachments/Pets where applicable, and instance-specific
   port discovery. Check that a new managed Workspace lands under
   `runtime/worktrees` (or its configured override) and that its Project links
   point to the new backing directories.
6. Archived Workspace history and retained branches remain available without a
   physical worktree. Unarchiving an existing Workspace can recreate the
   worktree at its recorded `container_ref`, which may be in the old
   `/var/tmp` volume or an external override. Keep that location writable and
   inspect the resulting Project links when using this path. When retiring the
   old runtime location, create a new Workspace from the retained branch under
   the new managed root and keep the old Workspace archived for history. Recheck
   any retained live Workspace’s generated links before resuming work. Update
   the optional host updater kit against the supported volume layout after
   validation and resolve pending jobs before enabling it again.

If validation fails, stop the new service, preserve its DB and logs for
diagnosis, and restore the old image/binary, deployment configuration, mounts
and matching old state. If any retained location shared by the two versions was
modified, restore it from the same pre-cutover backup. Do not run the old binary
against a newly migrated DB. Recheck access, history and worktrees before
resuming. Keep writes suspended until the operator decides how to account for
any data created after the cutover.

The [Linux cutover fixture](developer/test-instance-cutover.py) accepts the old
server, candidate server and candidate stdio MCP binaries. It creates private
databases and Git fixtures, tests a cutover and rollback, then deletes those
fixtures. Run the [image verifier](developer/verify-image.sh) separately on a
Docker host with the candidate image to check the non-root named volume across
restart and container recreation. Pass a previous image that already uses
`/lvk` as the second argument to exercise an image change on the same volume.

## Browser Web Push

For an instance with a configured public HTTPS origin (`LVK_PUBLIC_URL`), Web
Push uses that origin as the default VAPID subject. The server creates a P-256
key in `data/web-push-vapid.pem` on first use of the managed configuration.
Keep this file private. Back it up and restore it together with SQLite and the
server-access encryption key. Back up any separately configured VAPID key too.

An explicit `LVK_WEB_PUSH_PRIVATE_KEY_FILE` takes precedence over the managed
key. Keep this setting when upgrading an instance with existing subscriptions
using a manual key. Set `LVK_WEB_PUSH_SUBJECT` to a valid HTTPS contact URL or
`mailto:` contact if the public origin is unavailable or a vendor rejects the
default. Restart after configuration changes. The Notifications settings show
configuration failures. The server logs rejected delivery status codes without
including endpoint URLs or credentials.

If the managed key is lost or corrupt, restore the original key from the
matching backup and restart. If recovery is impossible, configure a replacement
P-256 key explicitly and restart. Have each affected user remove their old
registration and choose **Enable / re-register this device** on each Project
and browser. Replacing a VAPID key requires browser resubscription because the
Push service binds the subscription to the original public key. A registration
created after removal starts with all seven events enabled.

### Outbox recovery

The registration worker reads committed Run and question state separately from
the delivery worker. An Outbox registration error leaves that state available
for normal Run execution and answers. Check the server log for
`Web Push registration unavailable` and resolve the Outbox or storage error.

On the next healthy pass, including after restart, the worker can recover jobs
from the previous hour for subscriptions that were already opted in. It uses
the original event age, the source IDs present at each opt-in boundary,
and retained Outbox receipts to avoid replay. Events
older than an hour, removed subscriptions, and events before the current opt-in
or Workspace link are outside that recovery window. The worker only sees
committed source state that is still recorded. A replaced attempt's completion,
or a question that was answered or expired during the outage, is ineligible for
delivery. The existing limits on delivery age and retries also apply during
recovery. Outbox recovery does not guarantee delivery to a device.

### Mobile verification

Use an isolated HTTPS instance, a test Project and consenting test devices.
The server needs outbound HTTPS access to the browsers' Push services.

1. In Android Chrome open the instance. On iOS/iPadOS 16.4 or later add the web
   app to the Home Screen and open it from there. Sign in, select the test
   Project in **Settings → Notifications** and enable Web Push for this device.
   Grant permission from that action and confirm all seven event options.
2. Put LVK in the background and lock the screen. Then repeat with the LVK
   tab or Home Screen window closed and record the two outcomes separately.
   Launch a test run from another signed-in client in each case. Exercise start,
   success, failure, cancellation, a nonblocking question, a blocking PLAN
   question and an execution approval. Verify the generic lock-screen text.
   With the default subject still configured, record whether the Apple device
   receives several consecutive notifications. LVK reuses the Apple VAPID
   token for at least one hour per key. Servers sharing the instance data
   directory also share the token across restart. If Apple rejects the subject,
   configure an explicit valid subject and repeat with a fresh event after
   the current token's reuse window ends.
3. Tap an unanswered notification. If signed out, sign in and check that the
   target Issue, Workspace and Session reopen with the specific pending question,
   batch or approval. Tap a second notification after answering its question and
   check that LVK shows its current status. Answer in LVK. Check that a
   nonblocking question leaves the run active. With a second nonblocking
   question unanswered, let its run finish. Check that a previously delivered
   notification opens the Session and shows the question is no longer waiting.
   Turn off its event and repeat with a new run. Other enabled events should
   still be received.
4. Disconnect the test phone, produce a fresh event and reconnect within the
   event's TTL. Repeat while using Low Power Mode or Android battery saver.
   Record device and browser versions, timing, permissions, and whether the
   Push vendor accepted each event. Browser and OS policies affect delivery.
5. Unsubscribe in LVK and trigger a fresh event. Re-register and trigger one
   more. Restart the isolated instance and verify that the same subscription
   and event preferences still work.

Push services can return a shorter retention time than LVK's requested TTL.
Urgency is a delivery hint that the Push service and OS may act on. After a
service accepts a notification, LVK cannot guarantee withdrawal. Tapping the
notification opens current LVK state. A nonblocking question expires when its
run ends. LVK suppresses queued notifications for questions that were answered
or expired before delivery. The Push service's TTL controls its retention of
the notification independently of question expiry. Browser Web Push is scoped to subscribed
browsers. The separate OS notification settings apply to the server host.

[Apple Web Push requirements](https://developer.apple.com/documentation/usernotifications/sending-web-push-notifications-in-web-apps-and-browsers) · [HTTP Web Push, RFC 8030](https://www.rfc-editor.org/rfc/rfc8030.html)
