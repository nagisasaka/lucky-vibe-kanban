// Browser-only fixture: no database, native files, provider or live server calls.
export function installFixtureApi() {
  const calls: string[] = [];
  const localeSaves: Array<{
    language: string;
    browserLanguage: string | null;
  }> = [];
  Object.defineProperty(window, "__fixtureLocaleSaves", { value: localeSaves });
  Object.defineProperty(window, "__settingsFixtureCalls", { value: calls });
  const params = new URLSearchParams(location.search);
  const role = params.get("role") ?? "admin";
  const mode = params.get("auth") ?? "basic";
  const config = {
    config_version: "v2",
    theme: "SYSTEM",
    language:
      params.get("browserLanguage") === "true"
        ? "BROWSER"
        : params.get("lang") === "en"
          ? "EN"
          : "JA",
    executor_profile: { executor: "CODEX", variant: null },
    disclaimer_acknowledged: true,
    onboarding_acknowledged: true,
    notifications: {
      sound_enabled: false,
      push_enabled: false,
      sound_file: "ABSTRACT_SOUND1",
    },
    editor: { editor_type: "VS_CODE", entries: [] },
    github: {},
    analytics_enabled: false,
    workspace_dir: null,
    git_branch_prefix: "fixture",
    hidden_agents: [],
    pr_auto_description_enabled: true,
    pr_auto_description_prompt: null,
    manifest_in_commit_body: false,
    showcases: {},
    send_message_shortcut: "ModifierEnter",
    integration_skip_validation: false,
  };
  let runtime = {
    revision: 0,
    source: "default",
    settings: {
      files_enabled: true,
      execution_enabled: false,
      file_roots: ["/fixture"],
    },
  };
  let loginAuthenticated = params.get("fixtureSignedIn") === "true";
  let vectorIndexReads = 0;
  let vectorIndexReset = false;
  const nativeFetch = window.fetch.bind(window);
  window.fetch = async (input, init) => {
    if (
      params.get("approvalBridge") === "true" &&
      String(input).startsWith("/api/agent-settings")
    ) {
      return nativeFetch(input, init);
    }
    const url = new URL(
      input instanceof Request ? input.url : String(input),
      location.href,
    );
    if (!url.pathname.startsWith("/api/")) return nativeFetch(input, init);
    const path = url.pathname;
    calls.push(path);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : {};
    const json = (data: unknown, status = 200) =>
      Promise.resolve(
        new Response(JSON.stringify(data), {
          status,
          headers: { "Content-Type": "application/json" },
        }),
      );
    const success = (data: unknown) => json({ success: true, data });
    if (path === "/api/vector-search/status" && method === "GET") {
      const indexError = params.get("vectorIndexError") === "true";
      const complete = !vectorIndexReset || vectorIndexReads++ > 0;
      return success({
        state: indexError ? "error" : complete ? "ready" : "indexing",
        totalIssues: 8,
        indexedIssues: indexError || !complete ? 0 : 8,
        error: indexError ? "indexing_failed" : null,
      });
    }
    if (path === "/api/vector-search/regenerate" && method === "POST") {
      if (params.get("vectorIndexError") === "true")
        return json({ message: "Fixture regeneration unavailable" }, 503);
      vectorIndexReset = true;
      vectorIndexReads = 0;
      return new Response(null, { status: 204 });
    }
    if (path === "/api/access/status") {
      if (params.get("view") === "login" && params.get("statusDelay"))
        await new Promise(resolve => setTimeout(resolve, Number(params.get("statusDelay"))));
      if (params.get("view") === "login" && params.get("statusFailure") === "true")
        return json({error: "Fixture status unavailable"}, 503);
      return json({
        mode,
        deployment: mode === "local" ? "local" : "public",
        authenticated:
          mode !== "locked" &&
          (params.get("view") !== "login" || loginAuthenticated) &&
          !sessionStorage.getItem("settings-fixture-logged-out"),
        management: role === "admin" && mode !== "locked" && mode !== "local",
        limited: false,
        csrf: "fixture-csrf",
        public_url: location.origin,
        forced_mode: null,
        configuration_error: params.get("configurationError") === "true",
        user:
          mode === "locked"
            ? null
            : {
                id: "fixture-user",
                admin: role === "admin",
                display_name:
                  params.get("identity") === "missing"
                    ? null
                    : params.get("identity") === "blank"
                      ? "   "
                      : mode === "basic"
                        ? "sample-basic-user"
                        : "Sample Auth0 Person",
              },
      });
    }
    if (params.get("view") === "login" && path === "/api/access/basic-login") {
      await new Promise(resolve => setTimeout(resolve, 300));
      if (params.get("loginFailure") === "true") return json({error: "Fixture sign-in rejected"}, 401);
      loginAuthenticated = true;
      return json({});
    }
    if (params.get("view") === "login" && path === "/api/access/login")
      return json({authorize_url: "/?view=login&auth=auth0&fixtureSignedIn=true&lang=" + params.get("lang")});
    if (params.get("view") === "login" && path === "/api/access/setup") return json({});
    if (path === "/api/access/logout" && params.get("allowLogout") === "true") {
      if (params.get("logoutFailure") === "true")
        return json({ error: "Fixture logout failed" }, 503);
      sessionStorage.setItem("settings-fixture-logged-out", "true");
      return json({});
    }
    if (path.startsWith("/api/access/")) {
      if (role !== "admin")
        return json({ error: "Fixture: administrator required" }, 403);
      if (path.endsWith("/basic") && params.get("allowHandoff") === "true")
        return json({});
      if (path.endsWith("/auth0/chatgpt-credentials")) {
        if (body.action === "status")
          return json({ available: true, client_id: "fixture-chat" });
        if (body.action === "save")
          return json({ available: true, client_id: body.client_id });
      }
      if (path.endsWith("/configuration"))
        return json({
          public_url: location.origin,
          callback_url: location.origin + "/api/access/callback",
          logout_url: location.origin,
          resource: "fixture",
          scopes: [],
          current: {
            mode,
            username: "demo",
            issuer: "https://fixture.invalid/",
            client_id: "fixture-client",
            secret_configured: true,
            mcp_enabled: false,
          },
        });
      if (path.endsWith("/confirmation")) return json({ ready: false });
      if (path.endsWith("/members"))
        return json({
          members: [
            {
              id: "fixture-user",
              display_name: "Demo administrator",
              issuer: "fixture",
              subject: "demo",
              role: "admin",
              state: "active",
            },
          ],
        });
      if (path.endsWith("/audit"))
        return json({
          events: [
            {
              id: 1,
              at: 0,
              actor: "fixture",
              action: "login",
              outcome: "sample",
            },
          ],
        });
      if (path.endsWith("/chatgpt/credentials"))
        return json({ credentials: [] });
      return json(
        { error: "Fixture: authentication mutations are disabled" },
        403,
      );
    }
    if (path === "/api/info")
      return success({
        config,
        version: "settings-prototype",
        environment: {
          os_type: "linux",
          os_version: "fixture",
          os_architecture: "x86_64",
          bitness: "64",
        },
        executors: { CODEX: { DEFAULT: {} } },
        capabilities: {},
        machine_id: "fixture",
        login_status: { status: "loggedout" },
      });
    if (path === "/api/config" && method === "PUT") {
      localeSaves.push({
        language: body.language,
        browserLanguage: new Headers(init?.headers).get(
          "X-LVK-Browser-Language",
        ),
      });
      if (params.get("failSave") === "true")
        return json({ success: false, message: "Fixture save rejected" }, 409);
      Object.assign(config, body);
      return success(config);
    }
    if (path === "/api/runtime-access-settings") {
      if (method === "PUT")
        runtime = { ...body, revision: runtime.revision + 1, source: "saved" };
      return json(runtime);
    }
    if (params.has("web-push-load-error") && path === "/api/web-push")
      return json({ message: "Private push fixture endpoint secret" }, 503);
    if (path === "/api/web-push" || path === "/api/web-push/status")
      return json({ public_key: null, registrations: [], projects: [] });
    if (path === "/api/profiles")
      return success({
        content: '{"executors":{"CODEX":{"DEFAULT":{}}}}',
        path: "/fixture/profiles.json",
        revision: "fixture",
        sensitive_values_included: false,
      });
    if (path === "/api/agent-tools")
      return success({ providers: [], errors: [] });
    if (path === "/api/agent-settings")
      return success({ providers: [], errors: [] });
    if (
      path === "/api/repos" ||
      path === "/api/tags" ||
      path === "/api/agent-settings/profiles"
    )
      return success([]);
    // Fail closed for unsupported fixture endpoints instead of proxying live APIs.
    return json(
      {
        success: false,
        message: "Not available in the isolated settings fixture",
      },
      503,
    );
  };
}
