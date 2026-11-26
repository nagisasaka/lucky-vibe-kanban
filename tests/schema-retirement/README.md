# 廃止スキーマの移行検証（LOCAL-516）

既適用migrationは変更せず、`20261126010000`で廃止構造を除去する。
現行Issue/Workspace、添付、ファイルログ、Workflow preset・履歴、監査イベントを保持する。

| 対象 | 判断 |
| --- | --- |
| `access_preview_*` / `PREVIEW_SETTINGS` Scratch | 内蔵preview廃止後の専用構造・デシリアライズ互換を削除。現行access sessionは維持。 |
| `migration_state` / `projects.remote_project_id` | 上流Cloud移行用の未使用構造・setterを削除。SQLx履歴・Project transfer receiptは維持。 |
| `tasks` / `task_attachments` / `workspaces.task_id` | 現行IssueとWorkspace linkに置換済み。旧Taskの子Workspace branch追従のみ削除し、現行Git rename/rollbackを維持。 |
| `execution_process_logs` | 現行書き込みはファイル。旧DB→file移行とDB fallbackを削除。現行ファイル読み書き、監査DB、Project transfer履歴は維持。 |
| Arena | 現行3presetで使用しない廃止機能。専用表・列・状態制約・runtime・API・画面を除去。共通Workflow表・実行・履歴は維持。 |
| `scheduled_tasks` | 廃止された任意Workflowだけを起動する旧schedulerを除去。 |
| 旧fullstack/research templates | seedと旧定義upgrade互換を削除。現行3preset・内部OpenWiki bootstrapを保持。 |

`DraftTask` Scratchは現行Issueコメント下書きで使用する。Repository Memoryの
`task_id`とLinkedIssueInfoの`remote_project_id`も現行Issue/Project IDの契約があるため、
名前だけを根拠に削除しない。存続表の名前付き重複索引はLOCAL-517の担当とし、
`workflow_attempts`のUNIQUEと既存索引を維持する。

## 継続回帰

- `db/tests/retire_upstream_schema.rs`: 前schemaに旧行と有効なIssue/Workspace/添付/
  アクセスSession/Workflow履歴を投入し、正規migration、再実行、FK、integrity、
  UNIQUE、freshとのschema一致を確認。
- `services/tests/execution_log_storage.rs`: 隔離instanceでファイルログのappend/loadと欠損を確認。
- 既存のProject transfer、SQLite runtime、Workspace usage、Workflow preset/runtimeの回帰も実施する。

人間のDBはSQLite backup APIの読み取り専用接続から整合snapshotを取得し、以後は隔離copyだけを使用する。
以下は既に取得したsnapshotを扱う。稼働DBのパスを渡さない。

```sh
python3 tests/schema-retirement/verify_snapshot.py \
  --snapshot /path/to/disposable/snapshot.sqlite \
  --directory /path/to/empty/disposable/verification \
  --migrator target/debug/migrate_compat
```

検証器は正規`migrate_compat`で新規DBとsnapshotのcopyを更新する。現行table全行の内容hash、
旧migration checksum、埋込みDDLのSHA384、schema一致、FK/integrityを確認し、
生データを含まない`verification.json`を保存する。DB copyは機密データを含むためGitへ追加しない。
`before_objects`/`after_objects`は自動索引を含み、SQLite統計表を除外する。

516は通常のSQLxトランザクションでDDL・データ変更と適用台帳を一緒に確定する。
外部キーの参照先になる3表は列単位でCHECK制約を置換する。参照元のない
`node_executions`だけを再構築し、トランザクション内のFK検査で違反を検出する。
WAL/FULLの隔離ファイルDBで適用台帳INSERTを失敗させ、再接続、ロールバック確認、
再適用を既存DBと新規DBの両方で検証する。

```sh
SQLX_OFFLINE=true node scripts/dev-cargo.mjs test -p db --test retire_upstream_schema
```

## 2026-11-26 の初回実装検証（原子性修正前）

基準mainは`345045186390deaa1dbfde6ea2be3e3374d40fae`。
読み取り専用backup由来の隔離snapshotと空DBを正規migratorで移行し、最終SQLの
SHA384/適用receipt一致、両schema一致、FK違反0、integrity=okを確認した。
現行95テーブルの全行hashと件数、sqlite_sequenceが一致し、agent_events 180,305件、
workflow_runs 7件、node_executions 43件、workflow_attempts 2件を保全した。
表は106→97、索引は293→259、trigger 65・view 1は維持。

SQLx生成/検査、型生成/検査、frontend型検査、対象Rust回帰294件とWorkflow frontend
119件が成功。DB回帰にはProject transfer、添付FK、Workspace更新と撤去migrationを含む。
旧保存フィルター移行テストは、廃止表まで永久保持を要求しないよう対象migration版までの
検証に限定して再確認した。ファイルログとGit branch rename/rollbackも成功。

web-core scoped lintには変更前から同一の未使用binding 4エラーとeffect cleanup 1警告が残る。
UI scoped lintは成功。SQLx checkはunused query警告を伴って成功した。
全backend Clippy、ブラウザlifecycle/実GUI、実エージェント・外部サービスE2Eは未実施。
既存WALテストに含まれる小規模な時間計測は性能比較の根拠に採用していない。
稼働DBの変更、main統合、push、配備、再起動は行っていない。
