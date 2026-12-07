import assert from "node:assert/strict";
import { X509Certificate } from "node:crypto";
import { EventEmitter } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execFileSync } from "node:child_process";
import { test } from "node:test";
import { parse } from "yaml";
import {
  previewRoutes,
  backendEnvironment,
  authority,
  certificateReloader,
  verifyCertificateIdentity,
  renderNginx,
  serverSettings,
  supervise,
  validateSecrets,
} from "./server.mjs";

const settings = serverSettings({
  LVK_HOST: "lvk.example.test",
  LVK_PREVIEW_DOMAIN: "preview.example.test",
});
// A test-only hash, never a production/default credential.
const hash = "test:$2y$05$" + "a".repeat(53);

test("configuration rejects missing/unsafe hosts and same-origin preview collisions", () => {
  for (const value of [
    "",
    "https://example.test",
    "example.test:443",
    "example.test/path",
    "x; auth_basic off;",
    "*.example.test",
    "UPPER.test",
    "a..test",
    "-a.test",
    "a".repeat(64) + ".test",
  ]) {
    assert.throws(() => serverSettings({ LVK_HOST: value }));
  }
  assert.deepEqual(
    serverSettings({
      LVK_HOST: "lvk.example.test",
      LVK_PREVIEW_DOMAIN: "bad old value",
    }),
    { app: "lvk.example.test" },
  );
  assert.deepEqual(serverSettings({ LVK_HOST: "lvk.example.test" }), {
    app: "lvk.example.test",
  });
});

test("all proxy routes inherit Basic auth and strip credentials; previews stay separate", async () => {
  const template = await readFile(
    new URL("./nginx.conf.template", import.meta.url),
    "utf8",
  );
  const config = renderNginx(template, settings);
  assert(!config.includes("@@"));
  assert.match(config, /auth_basic_user_file \/run\/lvk-secrets\/htpasswd/);
  assert(!config.includes("auth_basic off"));
  assert.match(config, /proxy_set_header Authorization ""/);
  assert.match(config, /proxy_set_header X-VK-Relayed ""/);
  assert.match(config, /proxy_buffering off/);
  assert.match(config, /proxy_set_header Upgrade \$http_upgrade/);
  assert.match(config, /preview\(\?:\/\|\$\).*return 403/);
  assert.match(config, /server_name lvk.example.test/);
  assert.doesNotMatch(
    config,
    /preview_target|proxy_pass http:\/\/127\.0\.0\.1:3001/,
  );
});

test("backend stays on loopback with only the app origin allowed", () => {
  const env = backendEnvironment(
    { HOST: "0.0.0.0", PORT: "80", VK_ALLOWED_ORIGINS: "*" },
    settings,
  );
  assert.equal(env.HOST, "127.0.0.1");
  assert.equal(env.PORT, "");
  assert.equal(env.BACKEND_PORT, "3000");
  assert.equal(env.PREVIEW_PROXY_PORT, undefined);
  assert.equal(env.VK_ALLOWED_ORIGINS, "https://lvk.example.test");
  assert.equal(env.VK_PREVIEW_DOMAIN, undefined);
});

test("IP hosts use IP SANs and correctly formatted origins", async (t) => {
  assert.equal(
    serverSettings({ LVK_HOST: "2001:0DB8:0:0:0:0:0:10" }).app,
    "2001:db8::10",
  );
  for (const host of ["192.0.2.10", "2001:db8::10"]) {
    const config = serverSettings({ LVK_HOST: host });
    assert.equal(config.app, host);
    assert.equal(
      backendEnvironment({}, config).VK_ALLOWED_ORIGINS,
      `https://${authority(host)}`,
    );
    const dir = await mkdtemp(join(tmpdir(), "lvk-ip-test-"));
    t.after(() => rm(dir, { recursive: true, force: true }));
    const certPath = join(dir, "cert.pem"),
      keyPath = join(dir, "key.pem");
    execFileSync(
      "openssl",
      [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=ip-test",
        "-addext",
        `subjectAltName=IP:${host}`,
        "-keyout",
        keyPath,
        "-out",
        certPath,
      ],
      { stdio: "ignore" },
    );
    const certificate = await readFile(certPath),
      key = await readFile(keyPath);
    validateSecrets(certificate, key, hash, config);
    const peer = { raw: new X509Certificate(certificate).raw };
    assert.equal(verifyCertificateIdentity(host, peer), undefined);
    assert(verifyCertificateIdentity("192.0.2.11", peer) instanceof Error);
    assert.throws(
      () => validateSecrets(certificate, key, hash, { app: "192.0.2.11" }),
      /does not cover/,
    );
  }
  assert.throws(() => serverSettings({ LVK_HOST: "192.0.2.1:443" }));
  assert.throws(() => serverSettings({ LVK_HOST: "[2001:db8::1]" }));
});

test("public wrapper preserves DO_NOT_TRACK presence and value", () => {
  const settings = serverSettings({ LVK_HOST: "lvk.example.test" });
  assert.equal(
    Object.hasOwn(backendEnvironment({}, settings), "DO_NOT_TRACK"),
    false,
  );
  for (const value of ["", "test-value"]) {
    assert.equal(
      backendEnvironment({ DO_NOT_TRACK: value }, settings).DO_NOT_TRACK,
      value,
    );
  }
});

test("renewals validate before reload, retry failures and avoid duplicate reloads", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "lvk-renew-test-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  async function certificate(serial) {
    execFileSync(
      "openssl",
      [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=lvk.example.test",
        "-addext",
        "subjectAltName=DNS:lvk.example.test",
        "-set_serial",
        serial,
        "-keyout",
        join(dir, "key"),
        "-out",
        join(dir, "cert"),
      ],
      { stdio: "ignore" },
    );
    return {
      certificate: await readFile(join(dir, "cert")),
      key: await readFile(join(dir, "key")),
      passwords: hash,
    };
  }
  const initial = await certificate("1"),
    renewed = await certificate("2");
  let next = initial,
    reloads = 0,
    fail = false;
  const check = certificateReloader({
    initial,
    settings: { app: settings.app },
    read: async () => next,
    activate: async () => {
      if (fail) throw new Error("nginx check failed");
      reloads++;
    },
  });
  await check();
  assert.equal(reloads, 0);
  next = { ...renewed, key: initial.key };
  await assert.rejects(check(), /mismatch/);
  assert.equal(reloads, 0);
  next = renewed;
  fail = true;
  await assert.rejects(check(), /nginx check failed/);
  fail = false;
  await Promise.all([check(), check()]);
  await check();
  assert.equal(reloads, 1);
});

test("certificate and password preflight fails closed", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "lvk-secrets-test-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const certPath = join(dir, "cert.pem"),
    keyPath = join(dir, "key.pem");
  execFileSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-days",
      "1",
      "-subj",
      "/CN=lvk.example.test",
      "-addext",
      "subjectAltName=DNS:lvk.example.test,DNS:*.preview.example.test",
      "-keyout",
      keyPath,
      "-out",
      certPath,
    ],
    { stdio: "ignore" },
  );
  const cert = await readFile(certPath),
    key = await readFile(keyPath);
  validateSecrets(cert, key, hash, settings);
  assert.throws(
    () => validateSecrets(cert, key, hash, settings, 0),
    /not currently valid/,
  );
  assert.throws(
    () => validateSecrets(cert, key, hash, settings, Date.now() + 2 * 86400000),
    /not currently valid/,
  );
  assert.throws(
    () => validateSecrets(cert, key, hash, { app: "other.test" }),
    /does not cover/,
  );
  for (const passwords of [
    "",
    "admin:plaintext",
    "admin:$apr1$bad",
    hash + "\ninvalid",
  ]) {
    assert.throws(
      () => validateSecrets(cert, key, passwords, settings),
      /bcrypt/,
    );
  }
  execFileSync(
    "openssl",
    [
      "genpkey",
      "-algorithm",
      "RSA",
      "-pkeyopt",
      "rsa_keygen_bits:2048",
      "-out",
      join(dir, "other.pem"),
    ],
    { stdio: "ignore" },
  );
  assert.throws(
    () =>
      validateSecrets(
        cert,
        execFileSync("openssl", ["pkey", "-in", join(dir, "other.pem")]),
        hash,
        settings,
      ),
    /mismatch/,
  );
});

test("service failure terminates sibling process groups, then forces stuck processes down", async () => {
  const children = [],
    signals = [];
  const result = supervise(
    [["backend"], ["nginx"]],
    {},
    {
      shutdownMs: 10,
      spawnProcess() {
        const child = new EventEmitter();
        child.pid = 100 + children.length;
        children.push(child);
        return child;
      },
      signalProcess(pid, signal) {
        signals.push([pid, signal]);
        if (signal === "SIGKILL")
          queueMicrotask(() => children[-pid - 100].emit("exit", null, signal));
      },
    },
  );
  children[0].emit("exit", 1);
  assert.equal(await result, 1);
  assert.deepEqual(signals, [
    [-101, "SIGTERM"],
    [-101, "SIGKILL"],
  ]);
});

test("a spawn failure stops other services", async () => {
  const children = [];
  const result = supervise(
    [["backend"], ["nginx"]],
    {},
    {
      spawnProcess() {
        const child = new EventEmitter();
        child.pid = 100 + children.length;
        children.push(child);
        return child;
      },
      signalProcess(pid) {
        queueMicrotask(() => children[-pid - 100].emit("exit", 0));
      },
    },
  );
  children[0].emit("error", new Error("missing executable"));
  assert.equal(await result, 1);
  assert.equal(process.listenerCount("SIGTERM"), 0);
});

test("external shutdown is clean and removes signal handlers", async () => {
  const child = new EventEmitter();
  child.pid = 100;
  const result = supervise(
    [["backend"]],
    {},
    {
      spawnProcess: () => child,
      signalProcess: () => queueMicrotask(() => child.emit("exit", 0)),
    },
  );
  process.emit("SIGTERM");
  assert.equal(await result, 0);
  assert.equal(process.listenerCount("SIGTERM"), 0);
  await assert.rejects(supervise([], {}), /No services/);
});

test("a synchronous spawn exception also shuts down the already started service", async () => {
  const child = new EventEmitter();
  child.pid = 100;
  let calls = 0;
  const result = supervise(
    [["backend"], ["nginx"]],
    {},
    {
      spawnProcess() {
        if (calls++) throw new Error("simulated spawn failure");
        return child;
      },
      signalProcess(pid, signal) {
        assert.equal(pid, -100);
        assert.equal(signal, "SIGTERM");
        queueMicrotask(() => child.emit("exit", 0));
      },
    },
  );
  assert.equal(await result, 1);
  assert.equal(process.listenerCount("SIGTERM"), 0);
});

test("compose publishes HTTPS only and persists every runtime storage root", async () => {
  const compose = parse(
    await readFile(new URL("./compose.yaml", import.meta.url), "utf8"),
  );
  const service = compose.services.lvk;
  assert.deepEqual(service.ports, ["443:8443"]);
  assert.equal(service.build, undefined);
  assert.equal(service.privileged, undefined);
  assert.equal(service.network_mode, undefined);
  assert(service.volumes.includes("home:/home/appuser"));
  assert(service.volumes.includes("repos:/repos"));
  assert(service.volumes.includes("work:/var/tmp"));
  const secrets = service.volumes.find((v) => v.target === "/run/lvk-secrets");
  assert.equal(secrets.read_only, true);
  assert.equal(secrets.bind.create_host_path, false);
  assert.equal(service.restart, "unless-stopped");
});

test("each Compose service has a single declared instance volume", async () => {
  for (const [file, name, volume] of [
    ["compose.yaml", "lvk", "instance"],
    ["compose.local.yaml", "lvk", "instance"],
    ["compose.development.yaml", "development", "development-instance"],
  ]) {
    const compose = parse(
      await readFile(new URL(file, import.meta.url), "utf8"),
    );
    const service = compose.services[name];
    assert.equal(service.environment.LVK_INSTANCE_DIR, "/lvk");
    assert(Object.hasOwn(compose.volumes, volume));
    assert.deepEqual(
      service.volumes.filter(
        (entry) => typeof entry === "string" && entry.includes(":/lvk"),
      ),
      [`${volume}:/lvk`],
    );
    if (name === "development")
      assert.equal(service.environment.LVK_DEV_INSTANCE_DIR, "/lvk");
  }
});

test("optional MCP defaults do not register either managed harness endpoint", async () => {
  const config = JSON.parse(
    await readFile(
      new URL("../../crates/executors/default_mcp.json", import.meta.url),
      "utf8",
    ),
  );
  assert.equal(config.vibe_kanban, undefined);
  assert.equal(config.lvk, undefined);
  assert.ok(Object.values(config).every(({ command }) =>
    command !== "lvk-auto-merge-mcp" && command !== "lvk-mcp"));
});

test("MCP Compose override requires explicit configuration and leaves default services unchanged", async () => {
  const base = parse(
    await readFile(new URL("./compose.yaml", import.meta.url), "utf8"),
  );
  assert.equal(base.services.lvk.environment.LVK_MCP_CONFIG, undefined);
  const override = parse(
    await readFile(new URL("./compose.mcp.yaml", import.meta.url), "utf8"),
  );
  assert.deepEqual(Object.keys(override.services), ["lvk"]);
  assert.equal(
    override.services.lvk.environment.LVK_MCP_CONFIG,
    "/run/lvk-secrets/chatgpt-mcp.json",
  );
  assert.match(
    override.services.lvk.environment.LVK_MCP_INTROSPECTION_SECRET,
    /^\$\{LVK_MCP_INTROSPECTION_SECRET:\?/,
  );
  assert.equal(override.services.lvk.ports, undefined);
});

test("CSV route grammar agrees with the ACME parser fixtures", async () => {
  const cases = JSON.parse(
    await readFile(new URL("./preview-routes.cases.json", import.meta.url)),
  );
  for (const entry of cases) {
    if (entry.valid)
      assert.deepEqual(serverSettings(entry.env).routes ?? [], entry.routes);
    else
      assert.throws(
        () => serverSettings(entry.env),
        undefined,
        JSON.stringify(entry.env),
      );
  }
  assert.deepEqual(
    previewRoutes(
      {
        LVK_PREVIEW_ROUTES: " dev.example.com:04020\t,alias.example.com:4020 ",
      },
      "lvk.example.com",
    ),
    [
      { host: "dev.example.com", port: 4020 },
      { host: "alias.example.com", port: 4020 },
    ],
  );
  const routes = Array.from(
    { length: 101 },
    (_, i) => `p${i}.example.test:18443`,
  ).join(",");
  assert.equal(
    serverSettings({ LVK_HOST: "lvk.example.test", LVK_PREVIEW_ROUTES: routes })
      .routes.length,
    101,
  );
});

test("Compose passes the identical CSV to nginx and Certbot", async () => {
  for (const [file, service] of [
    ["compose.yaml", "lvk"],
    ["compose.acme.yaml", "certificates"],
  ]) {
    const config = parse(
      await readFile(new URL(file, import.meta.url), "utf8"),
    );
    assert.equal(
      config.services[service].environment.LVK_PREVIEW_ROUTES,
      "${LVK_PREVIEW_ROUTES:-}",
    );
  }
});

test("six independent hosts render direct upstreams including ordinary dev:4020", async () => {
  const routes = [
    "dev.example.com:4020",
    ...Array.from({ length: 5 }, (_, i) => `p${i}.example.com:18443`),
  ];
  const settings = serverSettings({
    LVK_HOST: "lvk.example.com",
    LVK_PREVIEW_ROUTES: routes.join(","),
  });
  const template = await readFile(
    new URL("./nginx.conf.template", import.meta.url),
    "utf8",
  );
  const config = renderNginx(template, settings);
  for (const { host, port } of settings.routes) {
    assert(config.includes(`server_name ${host};`));
    assert(config.includes(`proxy_pass http://127.0.0.1:${port};`));
  }
  assert.equal((config.match(/auth_basic off;/g) ?? []).length, 6);
  assert(!config.includes("preview_target"));
});
