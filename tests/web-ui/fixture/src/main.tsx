import { RepositoryWikiHarness } from "./RepositoryWikiHarness";
import { GithubCredentialsHarness } from "./GithubCredentialsHarness";
import { createRoot } from "react-dom/client";
import i18n from "../../../../packages/web-core/src/i18n/config";
import "./style.css";
import { RuntimeInputHarness } from "./RuntimeInputHarness";
import { SettingsSafetyHarness } from "./SettingsSafetyHarness";
import { RouteLoadingHarness } from "./RouteLoadingHarness";
import { DiffTreeHarness } from "./DiffTreeHarness";
Object.assign(window, {
  __setUiLanguage: (locale: string) => i18n.changeLanguage(locale),
});

const mode = new URLSearchParams(window.location.search).get("mode");

createRoot(document.getElementById("root")!).render(
  mode === "repository-wiki" ? (
    <RepositoryWikiHarness />
  ) : mode === "github-credentials" ? (
    <GithubCredentialsHarness />
  ) : mode === "diff-tree" ? (
    <DiffTreeHarness />
  ) : mode === "route-loading" ? (
    <RouteLoadingHarness />
  ) : mode === "settings-safety" ? (
    <SettingsSafetyHarness />
  ) : mode === "runtime-input" ? (
    <RuntimeInputHarness />
  ) : null,
);
