# LOCAL-503: 参考検証コマンドの一度限りの切替

これは切替時の操作記録・手順であり、通常動作の設定正本ではない。
今回の実装作業では稼働 DB の設定を変更しない。切替承認後に以下を一度実施する。

## 採用元（2026-11-25 読取確認）

- Repository: lucky-vibe-kanban / `40384b04-3346-4f93-a96e-8b42696b0aaa`
- local main / Workspace 起点: `aca14e3a9d8c9b84d4974e8b43712c2a00906eea`
- Git path: `.lvk/integration-validation.json`
- Git blob: `fbc4763bde37518099f89af7bd3d5324ef26c00a`
- 内容 SHA-256: `05909301ddbbb3c2e30d64cdf9d26bc713ab8b3f35fa9b16dd7b254d0b5ccf29`
- 登録 checkout `/repos/lucky-vibe-kanban` の HEAD も同じ commit。
- 登録 checkout、起点の作業コピー、正式受付の target commit の内容は一致。

```json
{"commands":["pnpm install --frozen-lockfile","pnpm --dir packages/local-web run build","pnpm run check","pnpm run lint","pnpm run backend:test"]}
```

## 切替手順

1. 通常の切替・バックアップ手順に従い、DB migration
   `20261125110000_repository_validation_settings.sql` 適用済みのサーバーを用いる。
   この migration は空テーブルを作るだけでファイルを探索しない。
2. 上記 commit の `git show <commit>:.lvk/integration-validation.json` を読み、
   blob と SHA-256 を照合する。他 branch / Workspace を探索しない。
3. 認証済み API の `GET /api/repos/40384b04-3346-4f93-a96e-8b42696b0aaa/integration-validation`
   を読み、`revision == "0"` かつ `content == null` を確認する。
   既に revision がある場合は上書きせず、既存の切替記録と照合する。
4. 同 API に `PUT {"expected_revision":"0","content":<手順2のJSONを文字列として格納>}`。
   通常の認証・CSRF を使う。API が入力検証を行い、競合は 409 とする。
   不正値は取り込まず、その事実を記録する。参考コマンドを必須契約へ変えない。
5. GET で content と返却 revision を照合し、Repository ID、採用元 commit/blob、
   DB revision、時刻、実行者を切替結果へ記録する。成功が不明な場合も再 PUT より
   先に GET で確認する。二重取込みや無条件の上書きをしない。
6. 設定 UI で同じ値を再読込する。新規 Integration は DB の参考値を固定する。
   既存・再開対象の payload、結果、Git evidence は変更しない。

API への保存だけでは検証実行・成功・省略・Integration 開始は発生しない。
バックアップ／移送は DB にこのテーブルを含める。設定専用の export/import API はない。
他ユーザー Repository の旧ファイルや Git 履歴は変更しない。

## 範囲と文書保守

503 は本体の旧設定ファイル・通常の読書き・旧設定の案内を撤去する。
426 は共有領域の変更と Repository 内 `.lvk/` 全体の最終整理を担当する。
Canonical OpenWiki は通常 coding Run では read-only のため変更しない。
統合時の Wiki 保守では `openwiki/concepts/formal-integration.md` の検証設定説明を、
DB 正本・Repository 単一設定・revision 競合・受付固定・新旧 evidence に更新する。
