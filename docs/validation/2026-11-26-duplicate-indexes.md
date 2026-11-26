# 存続テーブルの完全重複索引削除

## 変更と判断

LOCAL-513 v2 の調査を起点に、基準コミット `345045186390deaa1dbfde6ea2be3e3374d40fae` のスキーマと現行コードを再確認した。追加 migration `20261126020000_remove_duplicate_indexes.sql` は以下の非 UNIQUE 明示索引 5 本だけを削除する。既適用 migration は変更しない。

| 削除する明示索引 | 残す UNIQUE 索引 | 完全一致するキー |
| --- | --- | --- |
| `idx_agent_provider_sessions_session_id` | `idx_agent_provider_sessions_session`（明示 UNIQUE） | `session_id` |
| `idx_agent_turns_agent_run_id` | `sqlite_autoindex_agent_turns_2`（制約由来） | `agent_run_id` |
| `idx_eprs_process_repo` | `sqlite_autoindex_execution_process_repo_states_2`（制約由来） | `execution_process_id, repo_id` |
| `idx_workflow_attempts_workflow_id` | `sqlite_autoindex_workflow_attempts_2`（制約由来） | `workflow_id` |
| `idx_workspace_repos_lookup` | `sqlite_autoindex_workspace_repos_2`（制約由来） | `workspace_id, repo_id` |

各組はキー列順、照合順序、ASC/DESC、非 partial が一致する。削除対象は非 UNIQUE のため、UNIQUE 制約や FK 親キーを提供していない。保持する UNIQUE 索引には変更を加えない。コードと SQLx metadata に明示 `INDEXED BY` 依存はなかった。

`workflow_attempts` は現行 preset 開始処理（`crates/server/src/routes/workflow_presets.rs`）と Workflow API が利用している。テーブルと `workflow_id` の一意性を保持する。`migration_state` とその索引は人間が指定した LOCAL-516 の分担対象のため、この migration では一切扱わない。接頭辞だけが同じ索引も対象外とした。

番号は並列 Issue との調整により `20261126020000` とした。LOCAL-516 の `20261126010000` は Workflow Attempt 再構成時に `UNIQUE(workflow_id)` と重複明示索引を再作成する予定のため、その後に本削除を適用する必要がある。この作業では LOCAL-516 のコードを取り込んでおらず、組合せ検証は統合時に必要となる。

追加 migration は既存 5 索引の存在を前提とする厳密な `DROP INDEX` を使用する。正常履歴と異なるスキーマを `IF EXISTS` で隠さないという実装上の選択である。互換コード、追加索引、VACUUM、ANALYZE、optimize は追加しない。

## 検証

- `crates/db/tests/duplicate_indexes.rs` は正規の全 migration を適用する新規 DB と、直前の migration まで適用してデータを挿入した更新 DB の両方を検証する。
- 更新テストは削除前の 5 組の `pragma_index_xinfo` と UNIQUE/partial 属性を確認し、削除後の 5 読取結果と保持索引を使う実行計画を確認する。
- 5 テーブルの UNIQUE 拒否、FK 違反拒否、更新、親削除に伴う cascade、削除後の正常再挿入、`foreign_key_check`、`integrity_check` を検証する。
- `node scripts/dev-cargo.mjs test -p db --test duplicate_indexes`：2 件合格（`fresh_database_retains_unique_indexes` / `upgrade_preserves_keys_queries_and_writes`、2.16 秒）。新番号と LOCAL-516 順序コメントを反映した migration で実行。
- `node scripts/dev-cargo.mjs clippy -p db --all-targets -- -D warnings`、`pnpm run prepare-db:check`：合格。後者も正規の新規 DB に全 migration を適用し、SQLx metadata の整合を確認した。

### 稼働 DB の整合 snapshot による補助検証

読み取り専用で取得した整合 snapshot をさらにコピーし、heavy lock の排他取得中に新番号の DDL を適用した。Python SQLite 3.40.1 による補助検証の結果であり、製品が使用する SQLx/SQLite の検証とは区別する。

- 5 組の `index_xinfo` 全体が一致し、保持索引はいずれも UNIQUE・非 partial。
- 5 テーブルそれぞれに実在するキーを用いた読取で結果が一致。実行計画は適用前後とも表に示した保持 UNIQUE 索引の `SEARCH` だった。
- `foreign_key_check` は違反 0、`integrity_check` は `ok`。
- freelist は 28 ページ増加（ページサイズ 4,096 bytes、112 KiB）。DB ファイル縮小ではない。速度はこの検証では測定していない。
- 検証用コピーとその WAL/SHM は削除済み。再現スクリプト・集計 JSON は Workspace の `.lvk/local/session-sql/` に保持する。元 snapshot は SHA256 が不変であることを最終確認した後、WAL/SHM とともに削除済み。実データは Git に含めない。

### 現行 SQLx による正規 snapshot 更新

同じ読み取り専用 snapshot から新たに作った隔離コピーへ、SQLx 0.9.1 / SQLite 3.54.1、WAL/FULL で `migrate_compat`（`db::run_migrations`）を実行し、正規の更新経路が成功した。

- `_sqlx_migrations` の `20261126020000` は `success=1`。LOCAL-516 の `20261126010000` は取り込んでいない。
- 5 テーブルの実在キーを使った `SELECT *` の結果 digest が適用前後で一致し、保持 UNIQUE 索引の `SEARCH` を確認。
- 104 テーブル全ての件数をまとめた digest が適用前後で一致。全行内容を比較した証拠ではなく、全テーブル件数の一致として扱う。
- SQLx 接続で `foreign_key_check` は 0 行。適用後 DB の Python による `integrity_check` は `ok`。
- 保持 UNIQUE 索引 5 本の存在と削除対象 5 本の不在を確認した。

## 制約

索引保守と使用ページを削減する変更であり、API 速度改善の主張はしない。freelist に戻ったページは再利用できるが、DB ファイル自体が縮小することを意味しない。Session 一覧の SQL 改善とは別コミット・別検証として扱う。

稼働 DB への変更・負荷試験、main 統合、push、配備、再起動は行わない。実データを含む snapshot と raw 測定成果物は Git に含めない。
