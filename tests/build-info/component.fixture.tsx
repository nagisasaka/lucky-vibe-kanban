import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createInstance } from "i18next";
import { I18nextProvider } from "react-i18next";
import { BuildInfoLabel } from "../../packages/ui/src/components/BuildInfoLabel";
import type { BuildInfo } from "../../shared/types";
import enCatalog from "../../packages/web-core/src/i18n/locales/en.json";
import jaCatalog from "../../packages/web-core/src/i18n/locales/ja.json";

const en = enCatalog.translations.common;
const ja = jaCatalog.translations.common;

export async function render(buildInfo?: BuildInfo | null, lng = "ja") {
  const i18n = createInstance();
  await i18n.init({
    lng,
    resources: { en: { common: en }, ja: { common: ja } },
  });
  return renderToStaticMarkup(
    createElement(
      I18nextProvider,
      { i18n },
      createElement(BuildInfoLabel, { buildInfo }),
    ),
  );
}
