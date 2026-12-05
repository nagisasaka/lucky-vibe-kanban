import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const command = process.env.LVK_TEST_COMPOSE || "docker";
const prefix = process.env.LVK_TEST_COMPOSE ? [] : ["compose"];
const available =
  spawnSync(command, [...prefix, "version"], { stdio: "ignore" }).status === 0;

test(
  "Compose resolves LVK storage and settings",
  { skip: !available && "Docker Compose is unavailable" },
  async () => {
    const temporary = await mkdtemp(join(tmpdir(), "lvk-compose-test-"));
    try {
      const envFile = join(temporary, ".env");
      await writeFile(envFile, "");
      const env = Object.fromEntries(
        Object.entries(process.env).filter(
          ([key]) => !/^(LVK_|COMPOSE_)/.test(key),
        ),
      );
      Object.assign(env, {
        LVK_IMAGE: "ghcr.io/example/lvk:test",
        LVK_HOST: "192.0.2.1",
        LVK_ACME_AGREE_TOS: "yes",
      });
      const files = [
        "compose.yaml",
        "compose.acme.yaml",
        "compose.development.yaml",
      ];
      const config = JSON.parse(
        execFileSync(
          command,
          [
            ...prefix,
            "--env-file",
            envFile,
            ...files.flatMap((file) => ["-f", file]),
            "--profile",
            "development",
            "config",
            "--format",
            "json",
          ],
          {
            cwd: fileURLToPath(new URL("./", import.meta.url)),
            env,
            encoding: "utf8",
          },
        ),
      );
      assert.equal(config.name, "lvk-server");
      assert.equal(config.services.lvk.image, "ghcr.io/example/lvk:test");
      for (const service of ["lvk", "development", "certificates"])
        assert.equal(
          config.services[service].environment.LVK_HOST,
          "192.0.2.1",
        );
      assert.equal(
        config.services.certificates.environment.LVK_ACME_AGREE_TOS,
        "yes",
      );
      assert.equal(Object.keys(config.volumes).length, 8);
      for (const [service, volume] of [
        ["lvk", "instance"],
        ["development", "development-instance"],
      ]) {
        assert.equal(
          config.services[service].environment.LVK_INSTANCE_DIR,
          "/lvk",
        );
        assert.equal(
          config.services[service].volumes.find(
            (mount) => mount.target === "/lvk",
          ).source,
          volume,
        );
      }
      for (const [key, volume] of Object.entries(config.volumes)) {
        assert.equal(volume.name, `lvk-server_${key}`);
        assert.equal(Boolean(volume.external), false);
      }
    } finally {
      await rm(temporary, { recursive: true, force: true });
    }
  },
);

test(
  "Public and local Compose pass DO_NOT_TRACK through without a default",
  { skip: !available && "Docker Compose is unavailable" },
  async () => {
    const temporary = await mkdtemp(join(tmpdir(), "lvk-compose-test-"));
    try {
      const envFile = join(temporary, ".env");
      await writeFile(envFile, "");
      const env = {
        PATH: process.env.PATH,
        LVK_IMAGE: "ghcr.io/example/lvk:test",
        LVK_HOST: "192.0.2.1",
      };
      for (const file of ["compose.yaml", "compose.local.yaml"]) {
        for (const value of [undefined, "", "test-value"]) {
          const config = JSON.parse(
            execFileSync(
              command,
              [
                ...prefix,
                "--env-file",
                envFile,
                "-f",
                file,
                "config",
                "--format",
                "json",
              ],
              {
                cwd: fileURLToPath(new URL("./", import.meta.url)),
                env:
                  value === undefined ? env : { ...env, DO_NOT_TRACK: value },
                encoding: "utf8",
              },
            ),
          );
          const resolved = config.services.lvk.environment;
          if (value === undefined) {
            // Compose versions can report an unresolved entry as null or omit it.
            assert.equal(resolved.DO_NOT_TRACK ?? null, null);
          } else {
            assert.equal(resolved.DO_NOT_TRACK, value);
          }
        }
      }
    } finally {
      await rm(temporary, { recursive: true, force: true });
    }
  },
);
