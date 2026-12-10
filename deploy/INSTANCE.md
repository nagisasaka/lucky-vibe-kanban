# LVK instance storage and manual cutover

An LVK process uses one instance root. Set `LVK_INSTANCE_DIR` to an absolute
path to select it. Use that root for server commands such as `server setup-token`.

Managed Workspace providers receive the paired `lvk-mcp` executable, `LVK_MCP_BACKEND_URL` and `LVK_MCP_TOKEN_FILE`. The paired Auto-merge worker receives its dedicated adapter. For operator stdio, set the trusted LVK origin in `LVK_MCP_BACKEND_URL` and the absolute path to an existing member bearer in `LVK_MCP_MEMBER_BEARER_FILE`. Supply a single credential type. Runtime scopes and developer-runtime availability govern operational access.

Before switching bundles, migrate any user-maintained MCP tool allow, deny or confirmation rules to the current server and tool names. Review restrictions on each source tool when several names map to one. Keep the previous bundle and its matching DB backup for manual recovery. Restoring that DB discards subsequent writes. Use the Web UI, local shell or existing start.sh if MCP is unavailable.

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

## Repository exploration memory

For `query_repository` list and grep, the 32 MiB budget covers the retained
candidate paths for one exploration. It counts the capacity of the candidate
`Vec` and its path strings. libgit2's index and status data and temporary
allocations during reallocation are outside this budget. Directory, name and
glob filters reduce the candidates retained. A live Workspace still observes
paths outside the filters so changes there can invalidate the repository
revision used to compare pages.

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

Web Push is optional and requires outbound HTTPS to browser Push services.
Administrators can set the VAPID contact URI under **Settings → Notifications
→ Advanced settings**. Use an HTTPS contact URL or a `mailto:` address. The
Push service receives this contact information. An empty setting uses the
configured public HTTPS origin (`LVK_PUBLIC_URL`). A local instance can use a
contact URI without publishing LVK. Subject changes take effect immediately
with the same key and device registrations. Apple can continue using the
previous Subject until its cached JWT's one-hour reuse window ends.

Web Push can use the Pet selected in the existing Pet settings. Selections
saved before the upgrade have no account association. To use one for
notifications, select it again in Pet settings. Until then the notification
uses the LVK clover, and the sidebar continues to show the saved Pet.

LVK manages its P-256 key in `data/web-push-vapid.pem`. Keep this file private
and save it with the matching `data/db.v2.sqlite` and server-access encryption
key. If this file is missing, corrupt or replaced and an identity is already
recorded, restore the original key from the matching backup before restarting.
The Push service binds the subscription to its original public key, so a
replacement key requires the affected browsers to subscribe again.

### Upgrade an instance that previously used a separate VAPID key

Existing automatically managed keys and their device registrations carry over
on upgrade. If the old installation loaded a separate private key file, retain
that key through these steps to keep its registrations.

1. Before stopping the old installation, record `public_key` from the
   authenticated `GET /api/web-push` response and retain the configured
   contact URI. Stop all instance writers and take a restricted backup of the
   complete instance.
2. Confirm the old PEM derives the recorded public key. The following prints
   the base64url-encoded uncompressed public point of a P-256 key.

   ```sh
   openssl ec -in /path/to/old.pem -pubout -conv_form uncompressed -outform DER |
     tail -c 65 | openssl base64 -A | sed 'y|+/|-_|; s/=*$//'
   ```

3. On the stopped instance, copy the verified PEM to
   `data/web-push-vapid.pem` with mode `0600` and the server account as owner.
   Record the same public key in the instance's `data/db.v2.sqlite` using
   SQLite. Replace the placeholder below with the verified public value.

   ```sql
   BEGIN IMMEDIATE;
   INSERT INTO web_push_managed_key (singleton, public_key)
   VALUES (1, 'VERIFIED_PUBLIC_KEY')
   ON CONFLICT (singleton) DO UPDATE SET public_key = excluded.public_key;
   COMMIT;
   ```

4. Start the new version and save the contact URI in Advanced settings if
   needed. Verify reception on a browser subscribed with that key. Browsers
   that had subscribed with another key need to unsubscribe and register again.

### Queue recovery and backups

LVK queues notifications after the event commits. An enqueue failure leaves
the Run and its questions available. Restart recovery handles jobs already
stored in `data/jobs.sqlite`. It attempts eligible jobs for up to one hour
after the event, using current subscription settings and Run state. An
unacknowledged attempt can be repeated. Old pending deliveries are discarded
at upgrade.

A stopped-instance backup can include `jobs.sqlite` and any SQLite sidecars
from the same stop. Follow the local storage and consistency requirements in
[SQLite WAL backups](SQLITE.md). To restore a past backup with an empty queue,
restore the matching primary DB, VAPID and access keys while the target is
stopped. Leave out the queue database and its sidecars from the restored
instance. LVK creates a new queue on start and resumes deliveries for new
events.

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
   question and an execution approval. Verify the localized event name and
   Issue number and title on the lock screen. Repeat on Windows Chrome, and
   check the enabled standard and custom Pet icons and the fallback icon.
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
the notification independently of question expiry. Subscribed browsers receive
the notifications on their own devices. The server host no longer displays
native notifications or plays notification sounds.

[Apple Web Push requirements](https://developer.apple.com/documentation/usernotifications/sending-web-push-notifications-in-web-apps-and-browsers) · [HTTP Web Push, RFC 8030](https://www.rfc-editor.org/rfc/rfc8030.html)
