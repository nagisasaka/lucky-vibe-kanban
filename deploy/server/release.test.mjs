import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { parse } from "yaml";

const root = new URL("../../", import.meta.url);
test("release builds the server target before publishing and does not publish main", async () => {
  const workflow = parse(
    await readFile(
      new URL(".github/workflows/publish-server.yml", root),
      "utf8",
    ),
  );
  assert.deepEqual(workflow.on.push, { tags: ["v*"] });
  assert("workflow_dispatch" in workflow.on);
  const job = workflow.jobs["server-image"];
  assert.equal(job.permissions.packages, "write");
  assert.equal(workflow.permissions.contents, "read");
  const steps = job.steps;
  const build = steps.findIndex((step) =>
    step.uses?.startsWith("docker/build-push-action@"),
  );
  const smoke = steps.findIndex((step) =>
    step.run?.includes("embedding-smoke"),
  );
  const instance = steps.findIndex((step) =>
    step.run?.includes("verify-image.sh"),
  );
  const publish = steps.findIndex((step) => step.run?.includes("docker push"));
  const login = steps.findIndex((step) =>
    step.uses?.startsWith("docker/login-action@"),
  );
  assert(login >= 0 && login < build);
  assert.equal(steps[login].if, undefined);
  assert(
    build >= 0 &&
      smoke === build + 1 &&
      instance === smoke + 1 &&
      publish === instance + 1,
  );
  assert.equal(steps[instance].env.IMAGE, steps[smoke].env.IMAGE);
  assert.match(
    steps[smoke].run,
    /docker run.*--network none.*--read-only.*embedding-smoke/,
  );
  assert.equal(steps[smoke].env.IMAGE, "${{ steps.image.outputs.reference }}");
  assert.equal(steps[build].with.target, "server");
  assert.equal(steps[build].with.push, false);
  assert.equal(steps[build].with.load, true);
  // The executable must receive the same source identity as the OCI labels,
  // including in a Docker context with no .git directory.
  const buildArgs = steps[build].with["build-args"];
  assert.match(buildArgs, /LVK_BUILD_REVISION=\$\{\{ github.sha \}\}/);
  assert.match(
    buildArgs,
    /LVK_BUILD_RELEASE_TAG=\$\{\{ github.ref_type == 'tag' && github.ref_name \|\| '' \}\}/,
  );
  assert.match(
    buildArgs,
    /LVK_BUILD_KIND=\$\{\{ github.ref_type == 'tag' && 'release' \|\| 'development' \}\}/,
  );
  assert.match(buildArgs, /LVK_BUILD_DIRTY=false/);
  const docker = await readFile(new URL("Dockerfile", root), "utf8");
  const builder = docker
    .split("FROM dependencies AS builder")[1]
    .split("FROM node:")[0];
  for (const name of ["REVISION", "KIND", "RELEASE_TAG", "DIRTY"]) {
    assert.ok(builder.includes(`ARG LVK_BUILD_${name}=""`));
  }

  assert.equal(
    steps[build].with["cache-from"].trim().split("\n")[0],
    "type=registry,ref=${{ steps.image.outputs.cache }}",
  );
  assert.equal(
    steps[build].with["cache-to"],
    "type=registry,ref=${{ steps.image.outputs.cache }},mode=max",
  );
  // Different release tags must not race while replacing the shared cache.
  assert(!workflow.concurrency.group.includes("github.ref"));
  assert.equal(workflow.concurrency["cancel-in-progress"], false);
  assert.match(steps[publish].if, /github.event_name == 'push'/);
  assert.match(steps[publish].if, /github.ref_type == 'tag'/);
  assert(!JSON.stringify(workflow).includes(":latest"));
  for (const step of steps) {
    if (step.run)
      assert.equal(
        spawnSync("bash", ["-n"], { input: step.run }).status,
        0,
        step.name,
      );
  }
});

test("shell examples parse", async () => {
  const guide = await readFile(
    new URL("openwiki/operations/server-container.md", root),
    "utf8",
  );
  const examples = [...guide.matchAll(/```bash\n([\s\S]*?)```/g)];
  assert(examples.length > 0, "server guide must retain shell examples");
  for (const match of examples) {
    const checked = spawnSync("bash", ["-n"], {
      input: match[1],
      encoding: "utf8",
    });
    assert.equal(checked.status, 0, checked.stderr);
  }
});

test("Docker distribution includes the prebuilt app, process host, pinned tools, and a non-root entrypoint", async () => {
  const docker = await readFile(new URL("Dockerfile", root), "utf8");
  assert.match(docker, /--bin server --bin agent-process-host/);
  assert.match(
    docker,
    /COPY --from=builder \/usr\/local\/bin\/agent-process-host/,
  );
  assert.match(docker, /FROM runtime-base AS runtime/);
  assert.ok(
    docker.includes(
      "COPY --from=issue-embedding /opt/issue-embedding /opt/lvk/issue-embedding",
    ),
  );
  assert.match(docker, /FROM server-tools AS server/);
  assert.match(docker, /ARG CODEX_VERSION=\d+\.\d+\.\d+/);
  assert.match(docker, /rust-toolchain\.toml/);
  assert.match(
    docker,
    /COPY --from=rust-toolchain \/usr\/local\/cargo\/bin \/usr\/local\/bin/,
  );
  assert.match(docker, /USER appuser[\s\S]*ENTRYPOINT.*server\.mjs/);
  const entrypoints = docker.match(/^ENTRYPOINT .*$/gm);
  assert.match(entrypoints.at(-1), /tini.*server\.mjs/);
  const ignore = await readFile(new URL(".dockerignore", root), "utf8");
  for (const entry of [
    "**/secrets/",
    "**/.codex/",
    "**/.ssh/",
    "**/.lvk/shared/",
    "**/.lvk/attachments/",
  ])
    assert(ignore.includes(entry));
});
