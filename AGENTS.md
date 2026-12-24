# Repository Guidelines

## 1. Development Policy

- Before the first official public release, maintaining backward compatibility is generally unnecessary. Do not introduce or retain backward compatibility layers for hypothetical external users.
- Remove obsolete APIs, schemas, response formats, and adapters to avoid keeping parallel versions. Update actual consumers to use the new specification.
- Do not complicate interfaces or internal implementations for normal use merely to accommodate extreme edge cases.
- Assume one active LVK Server per instance database. Operators must wait for the previous Server process to exit before starting another on the same database. Running multiple Servers against one database is unsupported. LVK does not guarantee detection of a second startup. Preserve concurrent requests, multiple Agent Process Hosts, and independent instances using separate databases.
- When delegating a responsibility to a library, use its public API. If the API cannot meet a requirement, first consider whether relaxing or changing the requirement would still serve the user's goal. Before relying on library internals or reimplementing delegated behaviour, explain the trade-offs and agree on the design with the user.
- When a fix introduces a regression, revisit the original approach. Consider the original defect and all regressions uncovered during the fix together. Prefer a simpler design that addresses their shared cause over adding a special case for each symptom. Apply the same review to the cumulative diff before accepting the fix.
- As soon as an issue passes acceptance evaluation and is eligible for auto-merge, move it to `Ready to Merge`.
- After confirming that an auto-merge has been successfully published, the orchestrating AI must identify the source issues included in that publication from the confirmed publication result. Check each issue's current status immediately before moving it, and move it from `Ready to Merge` to `Done` only if it is still in `Ready to Merge`. Do not move issues excluded from the publication, issues in other columns, or issues whose publication has not been confirmed.
- Preserve existing user data, necessary migration paths, security, and data integrity.
- Do not commit secrets to Git.
- Do not read or modify files in other Workspaces, or run commands in those Workspaces, unless explicitly instructed by the user.

## 2. Repository Structure and References

- `crates/` is the Rust workspace. APIs and binaries are in `server`, authentication is in `server-access`, SQLx models and migrations are in `db`, agent execution is in `executors`, and shared application services are in `services`. See `Cargo.toml` for all members.
- `packages/local-web/` contains the React and TypeScript app entry point, shell, and routes (Vite and Tailwind).
- `packages/web-core/` contains shared frontend features, pages, and application services.
- `packages/ui/` contains reusable UI components and utilities.
- `shared/` contains generated TypeScript types and agent tool schemas (`schemas/`). Do not edit generated files directly.
- `assets/` contains packaged assets.
- `scripts/` contains development helpers, `deploy/` contains server distribution and contributor tooling, and `openwiki/` contains repository knowledge.

### 2.1 Task-Specific Guides

- Humans maintain the README with AI assistance. Put operational details in OpenWiki. Preserve the stable Wiki paths linked from the README.
- For frontend changes in `packages/local-web`, `packages/web-core`, or `packages/ui`, read the shared UI guidance in [`packages/local-web/AGENTS.md`](packages/local-web/AGENTS.md).

## 3. Development and Validation

### 3.1 Development Commands

Run commands from the repository root by default. Use the toolchain specified in `rust-toolchain.toml` and the pnpm version specified in `package.json`. See `package.json` and the Cargo manifests for command details.

- Install dependencies with `pnpm install --frozen-lockfile`.
- Run the web app and backend for development with `pnpm run dev`.
- Run the backend in watch mode with `pnpm run backend:dev`.
- Develop the frontend with `pnpm run local-web:dev`.
- Type-check the frontend with `pnpm run local-web:check`, `pnpm run web-core:check`, and `pnpm run ui:check`.
- Lint the frontend with `pnpm run local-web:lint` and `pnpm run ui:lint`.
- Validate the backend with `pnpm run backend:check`, `pnpm run backend:lint`, and `pnpm run backend:test`.
- For broad validation and formatting, use `pnpm run check`, `pnpm run lint`, and `pnpm run format`.

### 3.2 Generated Types and SQLx Metadata

- To change types or JSON Schema, edit the underlying Rust type definitions, `ts-rs` annotations, `crates/server/src/bin/generate_types.rs`, and `crates/server/src/bin/board_types/`. Do not edit generated files directly. Regenerate with `pnpm run generate-types` and verify with `pnpm run generate-types:check`.
- When changing SQLx queries or schemas, regenerate query metadata with `pnpm run prepare-db` and verify it with `pnpm run prepare-db:check`. Both commands require `sqlx-cli`. Do not run them concurrently in the same checkout.
- Use the actual UTC creation time to the second (`YYYYMMDDHHMMSS`, `date -u +%Y%m%d%H%M%S`) for new SQLx migrations. Never hardcode `000000`. Timestamps alone cannot guarantee uniqueness.
- For auto-merges involving migrations, integrate all sources and resolve conflicts first. Before each publication request, run this check for duplicate versions across all migrations in the final candidate. Repeat it whenever the candidate is rebuilt.

  ```sh
  (cd crates/db/migrations && printf '%s\n' *.sql | awk -F_ 'seen[$1] {print $1, seen[$1], $0; bad=1} {seen[$1]=$0} END {exit bad}')
  ```

- If the check reports duplicates, block publication. For each reported version and file pair, renumber only the unmerged migration to an unused version, update its references and rerun the check until it passes. Preserve applied versions, SQL, history and checksums.

### 3.3 Rust Build Cache

- Use `node scripts/dev-cargo.mjs <command>` when developing LVK from source. The pnpm commands for backend development, backend validation, and type generation use this entry point too.
- Choose the build purpose with `--purpose preview` (default, unoptimised), `--purpose dev` (optimised development server), or `--purpose stable` (distribution).
- Keep final artifacts in each repository's `target/` and share intermediates within the Project through `.lvk/shared/cache/lvk-dev-cargo-build` at the Workspace common root. If shared storage is unavailable, use the repository's `target/`.
- Keep this development build policy out of global Cargo settings, the LVK runtime environment, and other Projects. Invoke Cargo directly when you deliberately need a different build policy.
- **Do not use `cargo clean` to clear the shared cache.** It can also remove intermediate artifacts used by other Workspaces.
- For build and cache details, see `scripts/dev-cargo.mjs` and the [development guide](openwiki/operations/development.md).

### 3.4 Computing Resources and Temporary Artifacts

- Make active use of available CPU capacity. Choose build and test parallelism based on concurrent workloads, available memory, peak memory use, and memory pressure. Limit parallelism only when justified.
- Reuse the normal `target/` and installed dependencies. Do not create a new build environment for every retry.
- Keep temporary artifacts in a location owned by the task and clean them up when they are no longer needed. Retain requested deliverables and necessary validation evidence. Report the location of any large artifacts you retain and why you need to keep them.
- When disk space is low, check usage and clean up unneeded artifacts from your own work. Do not delete data from other Workspaces, shared storage, or running environments without authorization.
- Keep artifacts and source trees used by running services. Debug builds in particular may read frontend assets from the source tree at runtime.
- If safe cleanup cannot resolve a resource shortage, report the situation and ask for a decision.

### 3.5 Validation and Completion

- Choose the scope of validation based on the behaviour you changed and the consumers it affects. Run broad validation commands as the task warrants.
- Add meaningful regression tests for new behaviour and bug fixes using the existing test infrastructure. Documentation or formatting changes generally require no application build or tests.
- Before running tests that include `production_fallback_keeps_api_misses_out_of_spa` (including the full `backend:test` run), build the real frontend with `pnpm --dir packages/local-web run build` if needed. Placeholder HTML is insufficient.
- Format the changed files using the existing configuration and avoid unrelated formatting changes. Review the final diff and run `git diff --check`.
- Report what you validated, why you chose those checks, the results, and anything skipped or unverified. Do not report skipped checks as passing. Base any decision to repeat or expand expensive checks on new changes, failures, or unresolved concerns.
- Distinguish validation with mock IdPs, mock JWKS, or browser fixtures from interoperability testing with real authentication services or external AI.

## 4. Release and Deployment

- Distribute the LVK server as Docker images. Do not publish npm packages or require npm authentication for validation.
- Perform Docker release builds, publication, and deployment only when explicitly requested.
- You can use `pnpm run server:check` to validate server distribution changes. Use an immutable digest when deploying a published image.
- When validating with an isolated instance, use `LVK_INSTANCE_DIR` to separate its state from the running environment. The build mode (debug or release) provides no isolation. See [`deploy/developer/STAGING.md`](deploy/developer/STAGING.md) as needed.

### 4.1 Shared Development Instance

- Verify the target instance's `LVK_INSTANCE_DIR`. Do not reuse its live data or artifacts for builds or tests.
- Identify the artifacts to apply by their actual hashes or build metadata. Do not rely on the checkout's HEAD alone.
- Obtain approval before applying artifacts and preserve the instance's database, credentials, encryption keys, and launch settings.
- Follow [`deploy/developer/switch/README.md`](deploy/developer/switch/README.md) to apply artifacts. After applying them, verify the running instance and its revision.
