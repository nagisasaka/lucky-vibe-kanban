#!/usr/bin/env node
// Inspect all owned frontend packages. Inventory mode retains unresolved findings;
// CI checks catalog/reference/schema consistency and direct JSX text only.
// It does not assess translation quality or trace indirect UI strings.
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { webPushTitleKeys, webPushTitleSource } from "./web-push-i18n-keys.mjs";
const rootIndex = process.argv.indexOf("--root");
const root =
  rootIndex < 0
    ? fileURLToPath(new URL("../", import.meta.url))
    : path.resolve(process.argv[rootIndex + 1]);
const require = createRequire(
  new URL("../packages/web-core/package.json", import.meta.url),
);
const ts = require("typescript");
const findings = [];
const counts = {
  files: 0,
  calls: 0,
  dynamic: 0,
  resolvedDynamic: 0,
  defaultValues: 0,
};
const add = (kind, file, line, value) =>
  findings.push({ kind, file, line, value });
const namespaces = ["common", "settings", "projects", "tasks", "organization"];
const requiredLocales = ["en", "ja"];
const locales = Object.create(null);
const catalogObjectPaths = new Map();
const localeDirectory = path.join(root, "packages/web-core/src/i18n/locales");
const localeFile = (name) =>
  path.relative(root, path.join(localeDirectory, name));
const isObject = (value) =>
  value !== null && typeof value === "object" && !Array.isArray(value);

function checkDuplicates(file, content) {
  const source = ts.parseJsonText(file, content);
  function visit(node) {
    if (ts.isObjectLiteralExpression(node)) {
      const seen = new Set();
      for (const prop of node.properties) {
        const name = prop.name?.text;
        if (seen.has(name))
          add(
            "duplicate",
            file,
            source.getLineAndCharacterOfPosition(prop.getStart(source)).line +
              1,
            name,
          );
        seen.add(name);
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(source);
}

function flatten(
  value,
  file,
  required,
  objectPaths,
  prefix = "",
  out = Object.create(null),
) {
  for (const [key, item] of Object.entries(value)) {
    const name = prefix ? `${prefix}.${key}` : key;
    if (isObject(item)) {
      objectPaths.add(name);
      flatten(item, file, required, objectPaths, name, out);
    } else {
      if (Object.hasOwn(out, name)) add("duplicate", file, 0, name);
      if (
        typeof item !== "string" ||
        (!item.trim() && (required || item !== ""))
      )
        add("empty-or-invalid", file, 0, name);
      out[name] = item;
    }
  }
  return out;
}

for (const filename of fs
  .readdirSync(localeDirectory)
  .filter((name) => name.endsWith(".json"))) {
  const file = localeFile(filename);
  const content = fs.readFileSync(path.join(localeDirectory, filename), "utf8");
  let catalog;
  try {
    catalog = JSON.parse(content);
  } catch {
    add("invalid-json", file, 0, "Locale file must contain valid JSON");
    continue;
  }
  checkDuplicates(file, content);
  if (
    !isObject(catalog) ||
    !isObject(catalog.translations) ||
    Object.keys(catalog).length !== 3
  ) {
    add("invalid-catalog", file, 0, "Expected locale, name and translations");
    continue;
  }
  const { locale, name, translations } = catalog;
  let canonical;
  if (typeof locale === "string") {
    try {
      canonical = Intl.getCanonicalLocales(locale)[0];
    } catch {
      // Report malformed tags with the same diagnostic as noncanonical tags.
    }
  }
  if (
    !canonical ||
    canonical !== locale ||
    locale === "BROWSER" ||
    locale.length > 255 ||
    filename !== `${locale}.json`
  )
    add(
      "invalid-locale",
      file,
      0,
      "Expected a canonical locale matching the filename",
    );
  if (typeof name !== "string" || !name.trim())
    add("invalid-name", file, 0, "Expected a non-empty display name");
  if (!canonical) continue;
  const duplicate = Object.hasOwn(locales, canonical);
  if (duplicate) add("duplicate-locale", file, 0, canonical);

  const required = requiredLocales.includes(canonical);
  const dictionary = Object.create(null);
  for (const [ns, value] of Object.entries(translations)) {
    if (!namespaces.includes(ns)) add("extra-namespace", file, 0, ns);
    if (!isObject(value)) add("invalid-namespace", file, 0, ns);
    else {
      const objectPaths = new Set();
      dictionary[ns] = flatten(value, `${file}:${ns}`, required, objectPaths);
      catalogObjectPaths.set(dictionary[ns], objectPaths);
    }
  }
  for (const ns of namespaces) {
    if (!Object.hasOwn(translations, ns)) add("missing-namespace", file, 0, ns);
  }
  if (!duplicate) locales[canonical] = dictionary;
}

for (const language of requiredLocales) {
  if (!locales[language]) {
    add("missing-locale", localeFile(`${language}.json`), 0, language);
    locales[language] = {};
  }
}

const placeholders = (s) =>
  [
    ...new Set(
      [...s.matchAll(/{{\s*-?\s*([^},\s]+)(?:[^}]*)}}/g)].map((m) => m[1]),
    ),
  ]
    .sort()
    .join(",");
const pluralSuffix = /_(ordinal_)?(zero|one|two|few|many|other)$/;
const translated = (value) => typeof value === "string" && value.trim() !== "";
for (const key of webPushTitleKeys(root)) {
  for (const language of requiredLocales) {
    if (!translated(locales[language].common?.[key]))
      add("missing-web-push-title", webPushTitleSource, 0, `${language}:${key}`);
  }
}

// These callsites supply both count and formattedCount, or supply host for
// translations that mention it. Retain their existing interpolation choices.
const alternatePlaceholders = {
  "common:syncError.streamsAffected": "count",
  "tasks:diff.filesChanged": "count",
  "tasks:conversation.aggregated.operationCount": "count",
  "settings:settings.remoteProjects.form.defaultRepos.pickerDescription":
    "host",
};
// These existing English cardinal pairs use the unsuffixed string for one.
const englishSingularFallbacks = new Set([
  "common:workflow.editor.validationFound",
  "common:syncError.streamsAffected",
  "common:askQuestion.answeredCount",
  "common:asyncQuestions.pending",
  "common:notifications.fields",
  "common:notifications.comments",
  "common:notifications.times",
  "common:notifications.issues",
]);
const coverage = {};
for (const [language, dictionary] of Object.entries(locales)) {
  const categories = Object.fromEntries(
    ["cardinal", "ordinal"].map((type) => [
      type,
      new Intl.PluralRules(language, { type }).resolvedOptions()
        .pluralCategories,
    ]),
  );
  let total = 0;
  let present = 0;
  for (const [ns, english] of Object.entries(locales.en)) {
    const translations = dictionary[ns] ?? {};
    const families = new Map();
    for (const key of Object.keys(english)) {
      const suffix = key.match(pluralSuffix);
      if (!suffix) continue;
      const family = key.slice(0, suffix.index);
      const forms = families.get(family) ?? [];
      forms.push({ key, type: suffix[1] ? "ordinal" : "cardinal" });
      families.set(family, forms);
    }
    // i18next resolves objects before English fallback, including at the
    // unsuffixed base of a plural family and at locale-specific forms.
    for (const key of catalogObjectPaths.get(translations) ?? []) {
      const suffix = key.match(pluralSuffix);
      const base = suffix ? key.slice(0, suffix.index) : key;
      // For ordinal lookups i18next can also try the same category
      // without the ordinal prefix.
      const ordinalFallback =
        suffix && !suffix[1] && categories.ordinal.includes(suffix[2]);
      if (
        Object.hasOwn(english, key) ||
        families
          .get(base)
          ?.some(
            (form) =>
              !suffix ||
              (suffix[1]
                ? form.type === "ordinal"
                : form.type === "cardinal" || ordinalFallback),
          )
      )
        add(
          "object-at-string-key",
          localeFile(`${language}.json`) + `:${ns}`,
          0,
          key,
        );
    }
    for (const [key, value] of Object.entries(translations)) {
      const suffix = key.match(pluralSuffix);
      const base = suffix ? key.slice(0, suffix.index) : key;
      const type = suffix?.[1] ? "ordinal" : "cardinal";
      const forms =
        families.get(base)?.filter((form) => !suffix || form.type === type) ??
        [];
      if (
        suffix &&
        !categories[type].includes(suffix[2]) &&
        (type !== "cardinal" || suffix[2] !== "zero")
      ) {
        add(
          "invalid-plural-category",
          localeFile(`${language}.json`) + `:${ns}`,
          0,
          key,
        );
        continue;
      }
      if (!Object.hasOwn(english, key) && !forms.length) {
        add(
          language === "ja" ? "extra-ja" : "extra-key",
          ns,
          0,
          language === "ja" ? key : `${language}:${key}`,
        );
        continue;
      }
      if (language === "en" || !translated(value)) continue;
      const originals = Object.hasOwn(english, key)
        ? [english[key]]
        : forms.map((form) => english[form.key]);
      const actual = placeholders(value);
      if (
        !originals.some(
          (original) =>
            typeof original === "string" && placeholders(original) === actual,
        ) &&
        alternatePlaceholders[`${ns}:${base}`] !== actual
      )
        add("interpolation", ns, 0, `${language}:${key}`);
    }

    function checkCoverage(key, fallback) {
      total++;
      if (
        translated(translations[key]) ||
        (fallback && translated(translations[fallback]))
      )
        present++;
      else if (language === "en") add("missing-en-plural", ns, 0, key);
      else if (language === "ja" && translations[key] === undefined)
        add("missing-ja", ns, 0, key);
    }
    for (const key of Object.keys(english)) {
      if (language !== "en" && !pluralSuffix.test(key)) checkCoverage(key);
    }
    for (const [base, forms] of families) {
      for (const type of new Set(forms.map((form) => form.type))) {
        for (const category of categories[type]) {
          const key = `${base}_${type === "ordinal" ? "ordinal_" : ""}${category}`;
          const allowBase =
            language !== "en" ||
            (type === "cardinal" &&
              category === "one" &&
              englishSingularFallbacks.has(`${ns}:${base}`));
          checkCoverage(key, allowBase ? base : undefined);
        }
      }
    }
  }
  for (const [ns, translations] of Object.entries(dictionary)) {
    if (!Object.hasOwn(locales.en, ns))
      for (const key of Object.keys(translations))
        add(
          language === "ja" ? "extra-ja" : "extra-key",
          ns,
          0,
          language === "ja" ? key : `${language}:${key}`,
        );
  }
  if (language !== "en") coverage[language] = { present, total };
}

function walkFiles(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const file = path.join(dir, entry.name);
    return entry.isDirectory()
      ? walkFiles(file)
      : /\.(ts|tsx)$/.test(file) && !/\.(test|stories|d)\.tsx?$/.test(file)
        ? [file]
        : [];
  });
}
const packageFiles = new Map(
  ["local-web", "web-core", "ui"].map((pkg) => [
    pkg,
    walkFiles(path.join(root, "packages", pkg, "src")),
  ]),
);
const typePrograms = new Map();
function finiteStringValues(type) {
  if (type.flags & ts.TypeFlags.StringLiteral) return [type.value];
  if (type.isUnion() && type.types.length <= 256) {
    const values = type.types.map(finiteStringValues);
    if (values.every(Boolean) && values.flat().length <= 256)
      return [...new Set(values.flat())];
  }
  return null;
}
function finiteKeys(pkg, file, node, source) {
  // Use each owner's actual config. A broad string/any/template pattern stays unresolved.
  if (!typePrograms.has(pkg)) {
    const directory = path.join(root, "packages", pkg);
    const configPath = path.join(directory, "tsconfig.json");
    let options = {
      target: ts.ScriptTarget.ESNext,
      jsx: ts.JsxEmit.Preserve,
      strict: true,
      noEmit: true,
    };
    let rootNames = packageFiles.get(pkg);
    if (fs.existsSync(configPath)) {
      const config = ts.readConfigFile(configPath, ts.sys.readFile);
      if (config.error)
        throw new Error(
          ts.flattenDiagnosticMessageText(config.error.messageText, "\n"),
        );
      const parsed = ts.parseJsonConfigFileContent(
        config.config,
        ts.sys,
        directory,
      );
      if (parsed.errors.length)
        throw new Error(
          parsed.errors
            .map((e) => ts.flattenDiagnosticMessageText(e.messageText, "\n"))
            .join("\n"),
        );
      options = parsed.options;
      // Ambient declarations and configured roots affect the types of scanned expressions.
      rootNames = [...new Set([...parsed.fileNames, ...rootNames])];
    }
    const program = ts.createProgram(rootNames, {
      ...options,
      noEmit: true,
    });
    typePrograms.set(pkg, {
      program,
      checker: program.getTypeChecker(),
      nodes: new Map(),
    });
  }
  const context = typePrograms.get(pkg);
  const typedSource = context.program.getSourceFile(file);
  if (!typedSource) return null;
  if (!context.nodes.has(file)) {
    const nodes = new Map();
    function collect(n) {
      if (ts.isCallExpression(n) && n.arguments[0])
        nodes.set(n.arguments[0].getStart(typedSource), n.arguments[0]);
      ts.forEachChild(n, collect);
    }
    collect(typedSource);
    context.nodes.set(file, nodes);
  }
  const typedNode = context.nodes.get(file).get(node.getStart(source));
  if (!typedNode || typedNode.getText(typedSource) !== node.getText(source))
    return null;
  return finiteStringValues(context.checker.getTypeAtLocation(typedNode));
}
for (const [pkg, files] of packageFiles)
  for (const file of files) {
    const rel = path.relative(root, file);
    const source = ts.createSourceFile(
      file,
      fs.readFileSync(file, "utf8"),
      ts.ScriptTarget.Latest,
      true,
    );
    counts.files++;
    const literal = (n) =>
      n && (ts.isStringLiteral(n) || ts.isNoSubstitutionTemplateLiteral(n))
        ? n.text
        : undefined;
    const location = (n) =>
      source.getLineAndCharacterOfPosition(n.getStart(source)).line + 1;
    // Resolve the hook in the enclosing function, never a different component's namespace.
    function namespaces(node, callee, depth = 0) {
      if (depth > 4) return [];
      for (let scope = node.parent; scope; scope = scope.parent) {
        if (!ts.isFunctionLike(scope) && !ts.isSourceFile(scope)) continue;
        let result;
        function visit(n) {
          if (n !== scope && ts.isFunctionLike(n)) return;
          if (
            ts.isCallExpression(n) &&
            n.expression.getText(source) === "useTranslation"
          ) {
            const declaration = n.parent;
            if (
              !ts.isVariableDeclaration(declaration) ||
              !ts.isObjectBindingPattern(declaration.name)
            )
              return;
            const binding = declaration.name.elements.find(
              (element) =>
                (element.propertyName?.getText(source) ||
                  element.name.getText(source)) === "t" &&
                element.name.getText(source) === callee,
            );
            if (!binding) return;
            const arg = n.arguments[0];
            if (ts.isArrayLiteralExpression(arg ?? {})) {
              const declared = arg.elements.map(literal).filter(Boolean);
              const options = n.arguments[1];
              const mode =
                options && ts.isObjectLiteralExpression(options)
                  ? options.properties.find(
                      (property) =>
                        ts.isPropertyAssignment(property) &&
                        property.name.getText(source) === "nsMode",
                    )
                  : undefined;
              // react-i18next binds the first namespace by default. Only its
              // explicit fallback mode binds the full namespace list.
              result =
                literal(mode?.initializer) === "fallback"
                  ? declared
                  : [declared[0] || "common"];
            } else result = [literal(arg) || "common"];
          }
          ts.forEachChild(n, visit);
        }
        visit(scope);
        if (result) return result;
        if (ts.isFunctionDeclaration(scope) && scope.name) {
          const index = scope.parameters.findIndex(
            (p) => p.name.getText(source) === callee,
          );
          if (index >= 0) {
            const resolved = new Set();
            function callers(n) {
              if (
                ts.isCallExpression(n) &&
                n.expression.getText(source) === scope.name.text &&
                n.arguments[index]
              ) {
                for (const ns of namespaces(
                  n,
                  n.arguments[index].getText(source),
                  depth + 1,
                ))
                  resolved.add(ns);
              }
              ts.forEachChild(n, callers);
            }
            callers(source);
            if (resolved.size) return [...resolved];
          }
        }
      }
      return ["common"];
    }
    function visit(node) {
      if (
        ts.isCallExpression(node) &&
        /^(?:t|\w+T|i18n\.t)$/.test(node.expression.getText(source))
      ) {
        counts.calls++;
        const key = literal(node.arguments[0]);
        const options = node.arguments.find(ts.isObjectLiteralExpression);
        if (
          node.arguments.length > 1 &&
          (literal(node.arguments[1]) !== undefined ||
            options?.properties.some(
              (p) => p.name?.getText(source) === "defaultValue",
            ))
        )
          counts.defaultValues++;
        const keys =
          key === undefined && node.arguments[0]
            ? finiteKeys(pkg, file, node.arguments[0], source)
            : key === undefined
              ? null
              : [key];
        if (key === undefined) counts.dynamic++;
        if (!keys) {
          add(
            "dynamic-key",
            rel,
            location(node),
            node.arguments[0]?.getText(source),
          );
        } else {
          if (key === undefined) counts.resolvedDynamic++;
          for (const key of keys) {
            const explicitNs = options?.properties.find(
              (p) => p.name?.getText(source) === "ns",
            );
            const ns = key.includes(":")
              ? [key.split(":")[0]]
              : explicitNs
                ? [literal(explicitNs.initializer)]
                : namespaces(node, node.expression.getText(source));
            const name = key.includes(":")
              ? key.slice(key.indexOf(":") + 1)
              : key;
            if (
              !ns.some(
                (n) =>
                  locales.en[n]?.[name] !== undefined ||
                  locales.en[n]?.[`${name}_other`] !== undefined ||
                  locales.en[n]?.[`${name}_ordinal_other`] !== undefined,
              )
            )
              add("missing-en", rel, location(node), `${ns.join("|")}:${name}`);
          }
        }
      }
      if (ts.isJsxText(node) && /[A-Za-z\u3040-\u9fff]/.test(node.text.trim()))
        add(
          "hardcode-markup",
          rel,
          location(node),
          node.text.trim().replace(/\s+/g, " "),
        );
      ts.forEachChild(node, visit);
    }
    visit(source);
  }
// Generated executor schema annotations are dynamic translation callsites.
const schemaDirectory = path.join(root, "shared/schemas");
if (fs.existsSync(schemaDirectory)) {
  for (const filename of fs
    .readdirSync(schemaDirectory)
    .filter((name) => name.endsWith(".json"))) {
    const file = path.join(schemaDirectory, filename);
    const schema = JSON.parse(fs.readFileSync(file, "utf8"));
    for (const [property, field] of Object.entries(schema.properties ?? {})) {
      if (Array.isArray(field.enum)) {
        const labels = field["x-lvk-i18n-enum"];
        if (!Array.isArray(labels) || labels.length !== field.enum.length) {
          add("schema-enum-labels", path.relative(root, file), 0, property);
        } else
          labels.forEach((label, index) => {
            const canonical =
              field.enum[index] === null ? "null" : field.enum[index];
            const expected = `settings:executorSchemas.${filename.slice(0, -5)}.${property}.options.${canonical}`;
            if (label.key !== expected)
              add("schema-i18n-key", path.relative(root, file), 0, expected);
            const [namespace, name] = expected.split(":");
            if (locales.en[namespace]?.[name] !== label.source)
              add(
                "schema-source-drift",
                path.relative(root, file),
                0,
                expected,
              );
            if (!locales.ja[namespace]?.[name])
              add("schema-missing-ja", path.relative(root, file), 0, expected);
          });
      }
      for (const annotation of ["title", "description"]) {
        if (
          annotation === "description" &&
          typeof field.description !== "string"
        )
          continue;
        const key = field[`x-lvk-i18n-${annotation}`];
        const expected = `settings:executorSchemas.${filename.slice(0, -5)}.${property}.${annotation}`;
        if (key !== expected) {
          add("schema-i18n-key", path.relative(root, file), 0, expected);
          continue;
        }
        const [namespace, name] = key.split(":");
        if (locales.en[namespace]?.[name] !== field[annotation])
          add("schema-source-drift", path.relative(root, file), 0, key);
        if (!locales.ja[namespace]?.[name])
          add("schema-missing-ja", path.relative(root, file), 0, key);
      }
    }
  }
}
// Exceptions name exact tokens or generated-schema call expressions with a
// separately checked annotation contract, never directories or whole files.
const allowlistPath = path.join(root, "scripts/i18n-allowlist.json");
const allowlist = fs.existsSync(allowlistPath)
  ? JSON.parse(fs.readFileSync(allowlistPath, "utf8"))
  : [];
const allowlisted = [];
for (const entry of allowlist) {
  if (
    !["hardcode-markup", "dynamic-key"].includes(entry.kind) ||
    typeof entry.file !== "string" ||
    entry.file.includes("*") ||
    typeof entry.value !== "string" ||
    !entry.value ||
    typeof entry.reason !== "string" ||
    !entry.reason.trim()
  ) {
    add(
      "invalid-allowlist",
      "scripts/i18n-allowlist.json",
      0,
      JSON.stringify(entry),
    );
    continue;
  }
  let matched = false;
  for (let index = findings.length - 1; index >= 0; index--) {
    const finding = findings[index];
    if (
      finding.kind === entry.kind &&
      finding.file === entry.file &&
      finding.value === entry.value
    ) {
      matched = true;
      allowlisted.push({ ...finding, reason: entry.reason });
      findings.splice(index, 1);
    }
  }
  if (!matched) add("stale-allowlist", entry.file, 0, entry.value);
}
const report = {
  counts,
  coverage,
  allowlisted,
  summary: Object.fromEntries(
    [...new Set(findings.map((f) => f.kind))].map((k) => [
      k,
      findings.filter((f) => f.kind === k).length,
    ]),
  ),
  findings,
};
if (process.argv.includes("--json"))
  console.log(JSON.stringify(report, null, 2));
else {
  console.log(JSON.stringify({ counts, summary: report.summary }, null, 2));
  for (const [locale, { present, total }] of Object.entries(coverage))
    console.log(
      `${locale}: ${present}/${total} translated (${total - present} fall back to English)`,
    );
  for (const f of findings)
    console.log(`${f.kind} ${f.file}:${f.line} ${f.value}`);
}
if (!process.argv.includes("--inventory") && findings.length)
  process.exitCode = 1;
