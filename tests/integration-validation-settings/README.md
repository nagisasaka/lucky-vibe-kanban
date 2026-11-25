# Repository DB 設定の検証

設定 API は `GET/PUT /api/repos/{repository_id}/integration-validation`。
GET は `{revision, content}`、PUT は `{expected_revision, content}` を扱う。
content は `{"commands":["..."]}` の JSON 文字列、または未設定を表す null。
1〜32 件、空文字・placeholder・未知フィールド・1 MiB 超過を拒否する。
未設定の初期 revision は `0`。保存・解除は新しい UUID revision を発行し、
古い revision の書込みは 409。保存はコマンド、Git、Integration を実行しない。

受付では一回の DB SELECT から値と revision を取り、既存 payload の
`validation_suggestions` と `validation_settings_revision` へ固定する。
DB evidence は `repository:{id}:validation-settings:{revision}`。
既存 Git evidence は変更しない。再開処理は最新設定を読み直さない。
設定なしや読取失敗は参考コマンドなしとなり、skip_validation の判断と独立する。

## 検証入口

- `node scripts/dev-cargo.mjs test -p server --lib routes::integration_validation::tests`
- `node tests/integration-validation-settings/browser.mjs`（実コンポーネントと模擬 API、EN/JA・テーマ・画面幅・競合・失敗・未設定）
- `python3 tests/integration-validation-settings/run-rust.py http`（新しい隔離 instance、実 HTTP/CSRF と保存・読戻し、既存 script executor の明示実行）

Rust の重い検証は順次実行する。HTTP fixture は fresh な `local130-validation-*`
の LVK_INSTANCE_DIR と local access/auth を必須とし、稼働 DB は利用しない。
実行証拠は test-results に出力し Git 管理しない。模擬 UI は実 DB の証明ではない。

## 一度限りの切替

[LOCAL-503 移行記録](../../deploy/developer/integration-validation-db-cutover.md) を参照。
起動時探索・暗黙取込み・旧ファイル fallback はない。
