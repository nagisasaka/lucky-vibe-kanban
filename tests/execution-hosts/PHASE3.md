# LOCAL-800 第1版 rev.3 の検証記録

2026-12-17、Linux。初回実装 `a51bcf29f07a` に対する修正を検証。MainとWorkerに別々の実Gitを作成し、Mainの記録にはSQLiteを使用した。サービス間の要求・ファイル受け渡しだけをテスト用の `Peer` で代替した。本番用の代替通信経路はない。

## 独立レビューの再現条件と回帰試験

番号はレビュー Run `9e7e81dc-6bd8-429c-8680-1f7870f8b670` に対応する。

| 指摘 | 再現方法と判定 |
|---|---|
| ① 同期待ちで切断 | `queued_run_end_survives_disconnect_without_displacing_progress` で明示同期のBundleの返却を保留し、Run終了の `pending` をSQLiteで確認してから切断する。先行同期が変更を公開し、回収意図を維持する。再接続で手動コミットを回収し、進捗の再送なしで完了を通知する。 |
| ② 実行中の誤確定 | `only_a_confirmed_end_can_be_collected_or_release_the_next_run` でRun、Attempt、状態投影を順に実行中に変更する。未終了・不一致を受付、確定、記録の再利用で拒否し、失敗終了後も回収を許す。次Runの判定は初回と回収済みで通り、終了通知の到着前を含め未回収なら通らない。 |
| ③ 対象変更・失敗 | `changed_target_cannot_collect_but_rescue_still_works` でRun終了時と対象Runのない再配置時の双方で途中に新Runを挿入。完了記録は0件で、再接続で拒否された後も明示失効でき、Worker側に作業が残る。同一Run内でのAttempt変更は `relocation_never_adopts_a_later_attempt` で拒否。再配置の回収中も次Runを拒否する。 |
| ④⑤ 同期状態の喪失 | `interrupted_addition_and_lost_position_rebuild_before_collection` でファイル反映後、適用refの更新前に中断。受信ref・適用ref・objectsのいずれかを削除してWorker側の追加を取り消し、全量復旧後の余分なファイルの消失、両端のrefとtreeの一致、開発Gitの不変性を検査。再構築中のENOSPCはエラーで終了し、別要求で再試行する。 |
| ⑥ 初期配置の中断 | Mainでは作業場所の保存直前をSQLiteトリガーで失敗させ、同じ配置要求で作成途中の領域を作り直す。保存後はMainの準備が完了しており、同じ割当でWorkerへの配置を再試行できる。Workerでは予約後のmkdir直後とArchive展開中で中断。未予約領域、配置済みの作業、別Workspaceを保護する。 |
| 再集計 | `routine_sync_only_notifies_on_change_and_failed_final_is_retryable` で定期・明示同期の無変更時に同期時刻・状態だけが更新され、変更時に集計通知が届くことを確認。detached HEADで回収を失敗させ、ブランチに戻し、さらに書き込んで同じ要求を再試行。最初の最終Snapshotを維持し、進捗0 Bでも完了時に通知が届く。 |

⑦の型変更・`-diff` の表示と集計、⑧の個別コピー失敗時の警告と続行は現状を維持した。追加調査は行っていない。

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

## rev.3 実行結果

- 6クレートの通常試験はDB 6件、Git 13件、local-deployment 20件、server 68件、services 22件、worktree-manager 6件の計135件が成功。隔離用の子プロセスを重複計上していない。worktree-manager単独も既存の所有権検査を含む11件が成功した。
- 通常除外の5件のうち、実時間周期、1・4・8 Workspaceの負荷測定、`isolated_mcp_issue_attachment_round_trip` が成功した。dev-cargoでビルドした各試験バイナリを別々の一時インスタンスで実行した。無変更時は全構成でMainの実ファイル確認0件、進捗転送0 B。集計通知は同期サービスで、製品の集計値は既存の差分試験で確認した。
- `pnpm run prepare-db` と `pnpm run prepare-db:check` が成功。未使用クエリの可能性を示す警告があり、生成メタデータの差分はなかった。初回の一括試験はメタデータ再生成中のためコンパイルに失敗し、再生成後に再実行した。変更Rustファイルの書式と `git diff --check` は成功。
- 変更範囲に対応する試験を選択し、全バックエンドと厳格なlint、Boardと差分集計の長時間ベンチマークは今回再実行していない。

## 初回実装時の実行結果（rev.2）

- 6クレートの通常試験はDB 4件、Git 9件、local-deployment 20件、server 68件、services 19件、worktree-manager 5件、計125件が成功した。隔離用の子プロセスは重複計上していない。
- 通常除外の5件のうち、上記の実時間・負荷試験と、専用の一時インスタンスとキャッシュを用いた `isolated_mcp_issue_attachment_round_trip` を別途実行。既存のBoardと差分集計の長時間ベンチマークは未実施。worktree-manager単独では既存分を含め10件が成功した。
- MCPの呼び出し側を調整した後、ミラー保護と対象ブランチ変更の再試験8件、専用インスタンスでの `workspace_mcp_deletion_matches_http_branch_selection` が成功した。実時間試験を含む同期サービス3件も成功した。
- `pnpm run backend:check`、`pnpm run prepare-db`、`pnpm run prepare-db:check`、変更Rustファイルの書式、マイグレーション番号の重複検査、`git diff --check` が成功した。SQLxには未使用クエリの可能性を示す警告が出た。生成メタデータの差分はない。
- `pnpm run backend:lint` は変更していない `crates/mcp/src/bin/lvk_mcp.rs:176` と `crates/db/src/models/agent_runtime_events_tests.rs:840` の警告で停止した。通常のClippyも既存の `process_host.rs:1041` と `agent_run_port/tests/recovery_tests.rs:176` の診断で停止した。全対象を `--cap-lints warn` で再診断し、変更した行と新規ファイルに診断が残っていないことを確認した。厳格なlintの失敗は残る。

## 残る確認

- 初期配置の中断はDBエラーと作成途中のディレクトリで再現した。旧実装で割当がなく作業場所だけが保存された状態は、通常のローカルWorkspaceと区別できないため自動削除・引き継ぎを行わない。
- 無変更時は同期用Gitの実refと到達可能なオブジェクトを調べる。blobはヘッダーを確認し、本文後半だけの破損は未検証。継続書き込みは最終Snapshot後に追記する形で試験し、別プロセスによる連続書き込みとの競合は未検証。
- LOCAL-795の取り込みと実通信は今回の対象外。統合後に認証済みWorkerの識別、Workspace・世代・操作・Run・Attemptの照合、WSS命令とWorker起点HTTPSの接続、受付済み転送の継続、再試行時の再認可、切断・再接続・古い応答を実通信で確認する。Heartbeat・ACKと証明書処理はPhase 2のものを使用する。
- 実シェルの起動とScript選択を確認した。次Run開始判定を実際の起動処理に接続する作業、Agent・Scriptの実行制御、イベント連携、自動コミットとManifestはPhase 4、UI・MCPの全経路と再配置・救出の一連の操作はPhase 5、配布と実機はPhase 6で確認する。
- Linuxの `openat2` と `/proc/self/fd` を使用。負荷試験は同一ホストで実施した。長時間運用、実ディスクの枯渇、本番のネットワーク・認証やサーバー全体のプロセス再起動は再現していない。
