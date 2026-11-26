# Session一覧・latestの履歴集計範囲縮小

## 変更と根拠

基準: `345045186390deaa1dbfde6ea2be3e3374d40fae`（着手時main）。LOCAL-513 v2の調査を受け、`Session::find_by_workspace_id` と同じ意味の `find_latest_by_workspace_id` のみ変更する。

Workspace条件で選んだSessionごとに、`execution_processes` / `agent_runs` を `session_id` で検索してMAXを計算する。全履歴のUNION ALL→全SessionのGROUP BY→LEFT JOINを除去し、新規索引・キャッシュは追加しない。UNION ALL自体は対象Session内に限定して残す。

保持する意味:

- canonical AgentRunと、`run_reason != 'devserver' AND dropped = FALSE` の現行legacy scriptを含む。
- 履歴のMAXがNULLならSession.created_atにfallbackする。履歴がcreated_atより古い場合にcreated_atとのMAXへ変えることはしない。
- 最新利用時刻の降順。既存SQL、呼出元、既存テストに同時刻の二次順序契約はないため、tie-breakを追加しない。latestは同率最新の集合から1件を返す。
- NULLのname/executor/working directory、旧形式の時刻文字列はそのまま扱う。現行の履歴created_atはNOT NULLだが、旧NULLを模した独立fixtureでもMAX/fallbackを検証する。

latestを使うscript起動、devserver、PR、CLIセットアップ、container経路も同じ集計になる。返却型・API・これらの呼出元は変更しない。Run観測poll、ボード一覧は対象外。

## 検証

- `node scripts/dev-cargo.mjs test -p db --lib models::session::tests`：3件合格。0/1/複数Session、複数Workspace/Project、同時刻、NULL/旧時刻、canonical/legacy混在、devserver/dropped除外、履歴なし・履歴が作成時刻より古い場合を検証した。
- `pnpm run prepare-db` でmetadataを再生成し、`pnpm run prepare-db:check` が合格。後者は索引migrationを `20261126020000` に変更した後、新規DBで再実行した。
- `node scripts/dev-cargo.mjs clippy -p db --all-targets -- -D warnings`、`git diff --check`：合格。
- snapshotの0/1/3 Sessionについて一覧・latestを各2回比較し、全列と順序を含む結果digestが一致した。同時刻は独立fixtureで集合と時刻の順序を検証した。
- 別Issueとの組合せ、全workspace/backend suite、HTTP/UI全体の性能測定は未実施。変更はDB内部の同じ返却型・APIに限定されるため、対象DBテストとSQLx/Clippyを選んだ。

## 計測方法と限界

稼働DBは `mode=ro` 接続からSQLite backup APIで整合snapshotを取得した（2026-11-26 02:18 UTC）。元DBにDDL/DML、checkpoint、負荷試験は行っていない。snapshotは読み取り専用で保持し、検証には別コピーを使った。最終検証後に元snapshotと検証用DBを削除した。実データ・識別子は本レポートに含めない。

性能測定は `/tmp/lvk-513-followups-heavy.lock` の排他取得中に行う。SQLxで取得済みの同一接続から逐次fetch_all完了までを測る。HTTP、pool待ち、製品モデルdecode、UIは含まない。結果digest算出は計測外。warm cache測定であり、共用ホストの無関係なサービス負荷までは停止しない。

SQLx 0.9.1 / SQLite 3.54.1、WAL / synchronous=FULL / foreign_keys=ON。最適化済みRust harnessで各SQLを3回warmup後100回測定し、実行順序を反転してもう100回測定した。開始直前2秒のCPU idleは95.2%。共通排他ロックを全計測中保持した。

単位ms。中央値・p95は第1回、再測定は第2回の中央値。

| 経路 | Session数 | Before中央値 / p95 | After中央値 / p95 | 再測定 Before→After |
| --- | ---: | ---: | ---: | ---: |
| 一覧 | 0 | 0.051 / 0.121 | 0.048 / 0.057 | 0.049→0.045 |
| 一覧 | 1 | 3.651 / 3.961 | 0.051 / 0.073 | 3.736→0.059 |
| 一覧 | 3 | 4.059 / 5.600 | 0.079 / 0.120 | 3.845→0.058 |
| latest | 0 | 0.053 / 0.102 | 0.049 / 0.064 | 0.051→0.047 |
| latest | 1 | 3.998 / 4.330 | 0.051 / 0.060 | 4.161→0.053 |
| latest | 3 | 3.930 / 4.558 | 0.052 / 0.060 | 3.715→0.054 |

3 Sessionの一覧はこのsnapshotでは約51～67倍。0件のBeforeは実行計画に全体集計が現れるが、実測は短く、履歴処理の実行省略が考えられる。0件に同じ高速化率を主張しない。

Beforeの `SCAN execution_processes` / `SCAN agent_runs`、`USE TEMP B-TREE FOR GROUP BY`、`AUTOMATIC COVERING INDEX` がAfterでは消えた。両経路とも `idx_sessions_workspace_id` でWorkspaceを選び、相関集計内で `idx_execution_processes_session_id` / `idx_agent_runs_session_id` をSEARCHする。最終並べ替えの `USE TEMP B-TREE FOR ORDER BY` は残る。

計測用harnessはLOCAL-513のSQLx実装を隔離先用に再利用した。専用manifestをdev-cargo経由でビルドする試行はポリシーにより拒否されたため、明示raw Cargoのrelease buildへ切り替えて成功した。製品ソースのテスト失敗ではない。小さなログ・集計JSON・harness sourceはWorkspace localに残すが、要点は本レポートに保全した。通常の `target/`（約8.2 GiB）は後続開発のため保持する。


## 制約

- DBファイル縮小、VACUUM、ANALYZE、履歴削除は行わない。
- 対象Session内に大量履歴がある場合の走査は残る。全Session集計を避ける変更であり、全APIの高速化率を示すものではない。
- 同時刻の任意の1件という既存契約を維持する。決定的な二次順序の導入は本変更に含まない。
- main統合・push・配備・再起動・共有環境変更は行わない。別Issueのスキーマ削除との組合せ検証は正式統合時の対象。
