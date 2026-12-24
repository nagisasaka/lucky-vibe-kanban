# LOCAL-800 第2版 rev.34 のLinux結合試験

## 再現方法

リポジトリ直下で実行する。Linux、Node.js 22（node:sqlite）、Python 3、Git、OpenSSL、Playwright の Chromium が必要。試験中に実行ファイルとフロントエンドを差し替えない。各試験はループバックだけで通信し、一時ディレクトリにMain、Workerごとのインスタンス、HOME、資格情報とGitを作る。外部AI、実運用のDBやアカウントは使わない。

```sh
pnpm install --frozen-lockfile
pnpm --dir packages/local-web run build
node scripts/dev-cargo.mjs build --bin server --bin lvk-worker --bin agent-process-host --bin lvk-mcp
node tests/execution-hosts/live.mjs
node tests/execution-hosts/phase3.mjs --browser-create
node tests/execution-hosts/phase3.mjs --lifecycle
node tests/execution-hosts/phase3.mjs --mcp-only
node scripts/dev-cargo.mjs test -p server --lib workspace_mcp_deletion_matches_http_branch_selection
node tests/execution-hosts/phase3.mjs --no-browser --no-mcp --faults
node tests/execution-hosts/phase3.mjs --short --no-browser --no-mcp --snapshot-fault
node tests/execution-hosts/phase3.mjs --no-mcp --load
LVK_TEST_WORKER="$PWD/target/debug/lvk-worker" node scripts/dev-cargo.mjs test -p server --lib execution_hosts::tests -- --include-ignored --test-threads=1
node scripts/dev-cargo.mjs test --workspace --no-fail-fast
```

`phase3.mjs` は各 Worker の専用ディレクトリに `lvk-worker` だけをコピーする。既定は debug 版で、`LVK_TEST_WORKER` に [musl Release 成果物](../../deploy/developer/linux-worker.md) の絶対パスも指定できる。Main の補助バイナリは従来どおり用意する。

通常の phase3.mjs はMain、Worker 2台、APH、stdio MCP、Git、シェル、SQLite、HTTPS、WSSを使う。CLIの代役は [Codexの応答を返すPythonプロセス](../supervised/codex_fixture.py)。プロンプトに応じて承認、質問、失敗等を再現する。ファイルの編集や手動コミット、故障の注入は試験側で行う。TLS終端は試験用の自己署名証明書を使うローカルプロキシ。接続先の選択と移設は Chromium と MCP の独立した経路で操作する。

## 受入項目と検査箇所

| 項目 | 試験で検査すること |
|---|---|
| 一連の利用 | `--browser-create` でUIからWorkerを指定して起動。実セッションの画面で手動同期と閲覧。`remote-mcp.mjs` で start_workspace、get_workspace、start_session。正式回収後は /api/repository/read でSHAを指定し、Worker上で作成したファイルの内容を検査。同じWorkspaceの直接指定を拒否。Remote MCP側は worker_workspace_requires_commit_target_even_when_a_local_path_exists で模擬OAuthとGitを使用。統合の入力解決は server の remote_assignment_source_requires_matching_offline_receipt で回収記録がない場合と正式SHAが変わった場合を拒否する。 |
| 配置・実行 | 2 Repository、Mainにworktreeなし、ignore対象のコピー、追跡内容の保護、Setup前の公開、DevServerの開始・ログ・停止。共有bare、並行配置、差分Bundle、独立起点、配置の残置と旧世代の削除は worktree-manager の remote::tests。|
| ブラウザ切断 | `--lifecycle` で初回アップロードの応答とアーカイブ解除の checkout をそれぞれ保留し、Chromium を閉じる。成功時は Setup・Agent の起動回数とローカル復元を確認。別の試行で Worker 停止と checkout 失敗を起こして後始末と再試行を確認。 |
| 制御・切断 | 承認待ちのWorker再起動、オフラインの読取と操作拒否、取消、Resume、拒否、追加指示と回答、切断中に終了したAPHのJournal復旧、実APHへのSIGKILLと停止確認。`--faults` ではSetup・DevServer・承認待ちの各段階でMainを再起動し、同じ実行のログと状態を確認。DevServer単体の失敗、実APH消滅時の子孫プロセス識別情報の欠損、Journal途中の破損も別々に注入する。 |
| WSS | execution_hosts::tests は認証済み試験クライアントで8 MiB付近のイベントと16 MiB付近の応答、Heartbeat、制御、接続置換、1 MiB超CLI応答だけの拒否を検査。Workerのmanager試験はAPHのループバック通信を含む。 |
| stdio MCP | 実APHの資格情報を使い試験から起動した `lvk-worker __mcp` とWorkerのUnixソケットを経由。Run偽装、Issue外、パス逸脱の拒否、4 MiB付近の要求、16 MiB付近の応答、2 MiB超と20 MiB添付、上限超過、応答喪失・切断後の単一受付を確認。Webのmultipart添付もWorker側で照合。 |
| 同期・閲覧 | Gitの workspace_snapshot と Workspaceのfiles、diff、集計試験でignoreの遷移、削除、実行ビット、リンク、共通領域、変更行を検査。Chromiumで公開ツリー、テキスト、ダウンロードと外部エディタの非表示を検査。負荷は[測定記録](SNAPSHOT_LOAD.md)を参照。 |
| 復旧 | Main公開refを実際に削除して復旧。services の remote_workspace::tests は通信相手で切断・容量不足を注入し、実Gitの公開refをロックする。再構築回数、直前の公開内容と作業実体を検査する。git の workspace_snapshot 試験は過去のみに存在する破損と公開対象の破損を分け、特殊ファイル、読み取り権限と復旧を検査する。 |
| RetryとManifest | 成功後の新しいRetryをMain・Workerで拒否。同一Sessionの新規Run、取消後のResumeと回収だけの再試行を別々に実行。RepositoryとRunごとの保存件数、Attempt数を照合する。 |
| 成果確定 | 先行する進捗同期のHTTPS応答を保留して終了し、最終treeへの追記反映を確認。2本目だけのrefロックで部分失敗を起こし、旧Attemptの拒否、最初のSHAの維持、再試行後の全SHAと通知を検査。変更なし、非fast-forward、失敗時の未コミットも扱う。通知回数と永続化順はDB・portの試験を併用。 `--faults` は正常終了の記録後、先行同期の完了前と終了時の転送中にMainを強制終了し、中断後の手動回収と後続Runを確認。 |
| アーカイブ | 回収中は準備を拒否。Archive Scriptの非ゼロ終了後も削除し、応答を破棄して再接続時の照合で完了。MCPは接続時と切断時にWorkspaceとIssueを各1回の要求で処理。対象同期Gitの消失、共有cache、正式ブランチ、回収記録の残存を検査。 |
| アーカイブの中断と永久削除 | `--lifecycle` で接続状態を両方向に変化させて確認の失効を検査。一方が切断中のIssueで他方の削除をrefロックで妨げ、公開内容から移設。失効した割当の削除とブランチ選択も照合。未回収の有無の変化とDB確定失敗はserverの模擬Workerを使う。 |
| 移設・救出 | A→B→Main→Aで変更、削除、.lvk/local、Sessionを照合。`--faults` は開発用Gitの回収失敗、移動先Setupの失敗と切断、切断時移設の中断を注入。同じWorkerへの再移設で旧世代と新世代の独立と正式回収を確認。通常試験は実行中のWorkerを切断してUIから救出し、旧Workerを再接続しても旧ファイルが残り、旧Runが成功扱いされないことを確認。 |

通常移設と切断時移設では、移設元の過去にだけあるblobが新世代の両端のオブジェクトに含まれず、親なしコミットのtreeが一致することを調べる。`--snapshot-fault` では公開refのロック中に通常移設して前回のSnapshotを適用しないこと、最終同期の失敗後に正式回収し、切断時に古いSnapshotを未コミット変更として復元することを検査する。

## rev.34 で追加した検査

- `--lifecycle` で切断時の移設に失敗した2件を、Workspace単体とIssue経由でそれぞれ永久削除する。一時DBのトリガーで削除を中止して公開ストアの残存を確認し、成功時は割当のない世代を含む親ディレクトリの消失と旧Workerの同期refの維持を照合する。初回配置失敗後の削除ではMainの削除先を通常ファイルに置き換え、HTTPの成功とログ警告を確認する。
- `--faults` でMainからの移設中に仮世代の内容を読んでから、移動先Setup失敗、Main強制終了、Setup失敗に伴う片付け失敗を試す。移設元の作業内容、他世代と他Workspace、再移設後の最新内容を確認する。
- `--mcp-only` で接続中のWorkspace単体・Issueアーカイブ時にMainの削除を失敗させる。サーバーログだけに警告が出ることと、切断時には引き続きWorkerの残置が結果に出ることを照合する。
- serverのHTTP・Remote MCP永久削除比較は通常のテスト対象。アーカイブと同じヘルパーが対象の1件だけを一時インスタンスの子プロセスで実行し、終了状態と成功件数を確認する。
- gitの `unchanged_blobs_are_not_read_until_a_new_candidate_is_validated` はloose objectの末尾だけを壊し、Gitのtree作成に必要なヘッダー検査とblob全体の読込を区別する。Workerの無変更・小変更とMainの同一SHAは成功し、同じ破損を含む新しい公開候補は拒否される。

## 境界

- 移設ツールの実通信は内部認証の /api/mcp/native を使用する。Remote MCPの読み書き権限と救出の非公開は模擬OAuthによる /mcp のルート試験で確認する。実Auth0との相互運用は含まない。
- `--no-browser` はUI操作を同じMainのHTTP APIで代行する。`--no-mcp` はMCP経路を省略し、`--short` は複数Attempt、実APH消滅、実行中救出を省略する。容量不足はエラー注入であり、ディスクの物理的な枯渇試験は行わない。
- 正式ブランチとManifestの利用は入力の検証までとする。自動マージ、配布版、複数実機、外部AIはこの試験では扱わない。
