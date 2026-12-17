# LOCAL-800 第1版 rev.2 の検証記録

2026-12-17、Linux。基準は `65b8721693dd`。MainとWorkerに別々の実Gitを作成し、Mainの記録にはSQLiteを使用した。サービス間の要求・ファイル受け渡しだけをテスト用の `Peer` で代替した。本番用の代替通信経路はない。

## 確認した範囲

| 受入条件 | 試験と判定内容 |
|---|---|
| ① 配置・再利用 | `worktree_manager::remote::tests` で同一Repositoryの並行配置、複数Repository、別Workspaceの分離、初回・保有済み・増分・欠損後の再取得を確認。ローカルの作成・再開・削除は既存のcontainer試験も使用。 |
| ② 初期内容・保護 | 独立インスタンスで既存の作成・コピー処理、ダミーのignore済みファイル、直下の指示ファイルを確認。Archiveの添付・リンク・管理パス除外、応答喪失後の再展開防止、Worker側の実シェルと環境変数を検査。HTTP・MCP・Agent・Script・添付・自動コミット・閲覧の代表経路を検査。 |
| ③ 同期範囲 | `git::workspace_snapshot` の試験で配置直後を基点にし、削除、追跡・除外の遷移、実行ビット、リンク、資料、ディレクトリ置換の拒否と訂正を検査。実index・HEAD、リンク先、共有領域の不変性も検査。 |
| ④ タイミング | `remote_workspace` でアイドル、同一Workspaceの直列化、終了・再配置前の両要求、誤ったAttemptの拒否、実時間の周期を検査。周期試験は明示要求の転送を61秒保留し、その完了から60秒後に次の周期が来ることを確認する。最終要求の再試行には同じSnapshotを使う。 |
| ⑤ 復旧・GC | 共通の中断試験で受信直後、複数の編集位置、応答喪失を切り替える。ENOSPCは注入。ref・blob・ストアを実際に削除し、片側だけの親なしcommitへの切替も試験。復旧では初期コピーの一覧や控えを作らず、再配布しない。 |
| ⑥ 正式回収 | 3 Repositoryのうち2本で手動コミット、1本は不変。進捗0 B、2本目の失敗、部分成功の保持、再接続、amend・reset、未コミット残存を検査。Workerを切り離し、同期用Gitを削除。新規プロセスが読取専用DBとMainの開発Gitから確定SHAとtreeを確認する。採用処理は入力解決までを試験し、統合・公開は行わない。 |
| ⑦ 差分・負荷 | 製品の差分ストリームと集計を検査。強制追加、追跡解除、ignore済み初期コピー、末尾改行のみの変更、merge-base移動を含めてGitのnumstatと照合。負荷・容量とPoCとの差は[測定記録](SNAPSHOT_LOAD.md)を参照。 |
| ⑧ アーカイブ・救出 | 切断、依頼なしの消失、削除前の中断、削除後の通知喪失を区別。Worker作業ブランチの削除、共有bare・起点ref・別Workspace・Mainの正式ブランチ・完了記録・Session保持、失効した割当の公開拒否と実体残置を検査。 |

## 再現用のコマンド

リポジトリ直下で実行する。実時間試験と負荷測定は通常のテスト対象から除外しているため別途実行する。

```sh
node scripts/dev-cargo.mjs test -p server -p db -p services -p local-deployment -p worktree-manager -p git --lib -- \
  remote_workspace workspace_snapshot workspace_assignment workspace_usage::tests attachment_tests:: container::tests \
  workspace_diff_stats::tests remote::tests:: remote_mirror workspaces::archive::tests local_remote::issue_archive::tests \
  public_workspace_and_session_routes_reject_before_handler_side_effects environment_http_workspace_paths_file_changes_and_launch routes::integrations::tests::
node scripts/dev-cargo.mjs test -p services --lib -- remote_workspace --include-ignored
node scripts/dev-cargo.mjs test --locked --offline -p worktree-manager --lib
node scripts/dev-cargo.mjs test -p git --lib workspace_snapshot::tests::load -- --ignored --nocapture --test-threads=1
```

## 実行結果

- 6クレートの通常試験はDB 4件、Git 9件、local-deployment 20件、server 68件、services 19件、worktree-manager 5件、計125件が成功した。隔離用の子プロセスは重複計上していない。
- 通常除外の5件のうち、上記の実時間・負荷試験と、専用の一時インスタンスとキャッシュを用いた `isolated_mcp_issue_attachment_round_trip` を別途実行。既存のBoardと差分集計の長時間ベンチマークは未実施。worktree-manager単独では既存分を含め10件が成功した。
- MCPの呼び出し側を調整した後、ミラー保護と対象ブランチ変更の再試験8件、専用インスタンスでの `workspace_mcp_deletion_matches_http_branch_selection` が成功した。実時間試験を含む同期サービス3件も成功した。
- `pnpm run backend:check`、`pnpm run prepare-db`、`pnpm run prepare-db:check`、変更Rustファイルの書式、マイグレーション番号の重複検査、`git diff --check` が成功した。SQLxには未使用クエリの可能性を示す警告が出た。生成メタデータの差分はない。
- `pnpm run backend:lint` は変更していない `crates/mcp/src/bin/lvk_mcp.rs:176` と `crates/db/src/models/agent_runtime_events_tests.rs:840` の警告で停止した。通常のClippyも既存の `process_host.rs:1041` と `agent_run_port/tests/recovery_tests.rs:176` の診断で停止した。全対象を `--cap-lints warn` で再診断し、変更した行と新規ファイルに診断が残っていないことを確認した。厳格なlintの失敗は残る。

## 残る確認

- LOCAL-795は基準ブランチに未統合。指定コミットのGitオブジェクトを参照した。統合後に認証済みWorkerの識別、Workspace・世代・操作・Run・Attemptの照合、WSS命令とWorker起点HTTPSの接続、受付済み転送の継続、再試行時の再認可、切断・再接続・古い応答を実通信で確認する。Heartbeat・ACKと証明書処理はPhase 2のものを使用する。
- 実シェルの起動とScript選択を確認した。Agent・Scriptの実行制御、イベント連携、自動コミットとManifestはPhase 4、UI・MCPの全経路と再配置・救出の一連の操作はPhase 5、配布と実機はPhase 6で確認する。
- Linuxの `openat2` と `/proc/self/fd` を使用。負荷試験は同一ホストで実施した。長時間運用、実ディスクの枯渇、本番のネットワーク・認証やサーバー全体のプロセス再起動は再現していない。
