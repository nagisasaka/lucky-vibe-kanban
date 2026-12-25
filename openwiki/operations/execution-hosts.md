---
type: operations
title: 実行ホストと Worker の登録・接続管理
description: Linux の Worker を Main に登録し、Workspace を配置し、実行結果の回収や切断時の移設を行う手順。
tags: [execution-host, worker, linux, authentication]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T03:33:29.159Z
sources:
  - id: openwiki-source-c5dbbfb26df4830631b907d3
    resource: repo://crates/db/migrations/20261217134006_execution_hosts.sql
  - id: openwiki-source-55994467e1aae788622aa511
    resource: repo://crates/db/tests/remove_cleanup_script.rs
  - id: openwiki-source-8fc6dd108055c8a7ebd69eb0
    resource: repo://crates/execution-host/src/lib.rs
  - id: openwiki-source-6ffff23a8d503c380522c641
    resource: repo://crates/execution-host/src/manager.rs
  - id: openwiki-source-b284acf19fac16e2603b5efa
    resource: repo://crates/execution-host/src/worker.rs
  - id: openwiki-source-8068fd9f497a76fe81366b69
    resource: repo://crates/execution-host/src/worker/client.rs
  - id: openwiki-source-bf8736d76be337e8c9728c66
    resource: repo://crates/execution-host/src/worker/identity.rs
  - id: openwiki-source-1599478406343f243bd5a0fe
    resource: repo://crates/execution-host/src/workspace.rs
  - id: openwiki-source-4fa39ed95087d550ff8dc4ed
    resource: repo://crates/executors/src/actions/script.rs
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-5476775cd1f92ede5ed30c42
    resource: repo://crates/git/src/workspace_snapshot/files.rs
  - id: openwiki-source-88b13776759d742334a9d6ec
    resource: repo://crates/git/src/workspace_snapshot/mod.rs
  - id: openwiki-source-0ea8e6f66bb09597fd8f8766
    resource: repo://crates/local-deployment/src/agent_run_port/remote.rs
  - id: openwiki-source-e52ff0f3a08be8a07f83986f
    resource: repo://crates/lvk-worker/src/main.rs
  - id: openwiki-source-4a6ca44a905c0b9c236b4846
    resource: repo://crates/lvk-worker/tests/worker.rs
  - id: openwiki-source-14ce7a56fac890ae5043f690
    resource: repo://crates/server/src/execution_hosts/mod.rs
  - id: openwiki-source-a5728294b78017f4b025ddc7
    resource: repo://crates/server/src/execution_hosts/rpc.rs
  - id: openwiki-source-9b0226b6e4329173969a2380
    resource: repo://crates/server/src/execution_hosts/socket.rs
  - id: openwiki-source-05e2b1e673e21c6d265b3d40
    resource: repo://crates/server/src/execution_hosts/web.rs
  - id: openwiki-source-a5de255a5724c6e9e60a8fb7
    resource: repo://crates/server/src/remote_mcp/execution_hosts.rs
  - id: openwiki-source-b5eef61c63c11d3fe10b3ccf
    resource: repo://crates/server/src/remote_mcp/launch.rs
  - id: openwiki-source-0ce0e179a46d5c36c5f05ecf
    resource: repo://crates/server/src/remote_mcp/workspace_archive.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-6a0749527a9648c33ba957da
    resource: repo://crates/server/src/routes/workspaces/core.rs
  - id: openwiki-source-cd7225080344cfc44d5a5b7f
    resource: repo://crates/server/src/routes/workspaces/remote.rs
  - id: openwiki-source-6b5251a8e3a6eb70c27f215f
    resource: repo://crates/services/src/services/remote_workspace/mod.rs
  - id: openwiki-source-bc8d5cf786a86cf1dc654e1e
    resource: repo://crates/services/src/services/remote_workspace/placement.rs
  - id: openwiki-source-1f6e14c9e5a29c21d57a2e73
    resource: repo://crates/services/src/services/remote_workspace/publication.rs
  - id: openwiki-source-8460cd10ce9ff391c5e0d16a
    resource: repo://crates/services/src/services/remote_workspace/schedule.rs
  - id: openwiki-source-10421751699ed6a78737d7ea
    resource: repo://crates/worktree-manager/src/remote.rs
  - id: openwiki-source-c3e6d625f57242368fc99a51
    resource: repo://deploy/developer/linux-worker.md
  - id: openwiki-source-3dcf7a8a21e2e57355fe1c3f
    resource: repo://scripts/build-linux-worker.sh
  - id: openwiki-source-c6af8c7626dd0e962b906110
    resource: repo://tests/execution-hosts/PHASE3.md
generated: { by: "codex", at: "2026-12-25T03:33:29.159Z" }
---

# 実行ホストと Worker の登録・接続管理

[実行ホスト](../concepts/glossary.md) ごとに資源と CLI の状態を調べ、作業を配置するときに読む。Main 単独でも使える。Worker を登録すると、同じ PC 上でも別の Host ID で環境を比較できる。Worker の OS 権限と CLI アカウントを使うため、信頼できる環境だけを登録する。[操作の段階](../quickstart.md#操作の段階)も参照する。

## 登録して接続する

実行先で `uname -r` と `uname -m` を確認する。Workspace の保護に `openat2` を使うため、Linux カーネル 5.6 以上が必要になる。Linux amd64 のビルド環境で[対象 CPU 用のツールチェーン](../../deploy/developer/linux-worker.md)を準備し、リポジトリ直下でビルドする。

| 実行先 | コマンド | コピーするファイル |
| --- | --- | --- |
| amd64（`x86_64`） | `scripts/build-linux-worker.sh` | `target/x86_64-unknown-linux-musl/release/lvk-worker` |
| ARM64（`aarch64`） | `scripts/build-linux-worker.sh arm64` | `target/aarch64-unknown-linux-musl/release/lvk-worker` |

ARM64 ではホストのヘッダーが混ざらないよう、SQLite の型生成と AWS-LC のビルドにクロスコンパイラ側のヘッダーを使う。ヘッダーが見つからない場合は、クロス GCC の sysroot と ARM64 用の Linux UAPI を確認する。

[ビルドスクリプト](../../scripts/build-linux-worker.sh)は両方で ELF64 と対象 CPU を確認し、動的ローダー（`PT_INTERP`）や共有ライブラリ依存（`DT_NEEDED`）があると停止する。`--version` を実行するのは amd64 だけで、ARM64 のビルドに QEMU は不要。検査済みのファイルを実行先にコピーし、出力された SHA-256 と照合してから `chmod +x ./lvk-worker` を実行する。

[Worker](../../crates/lvk-worker/src/main.rs) は Agent Process Host と stdio MCP を同じ実行ファイルからそれぞれ別プロセスとして起動する。これにより配布を一本化しつつ、Worker の再接続中も Agent Process Host は独立して動作できる。Main では引き続き専用の実行ファイルを使う。

1. Linux の Worker から Main の HTTPS と WSS に接続できるようにする。プロキシでは `/api/worker/register` の POST と `/api/worker/connect` の WebSocket Upgrade、`/api/worker/transfer` の GET と POST を通す。Worker 側の待受ポートは不要。
2. 一般ユーザーの環境に Git、ログイン済みの Agent CLI、開発ツール、信頼する CA を用意する。保存先の既定は `~/.local/share/lvk-worker/`。複数台や既存の保存先を使う場合は登録時と起動時に同じ専用の絶対パスを指定する（例 `export LVK_INSTANCE_DIR="$HOME/lvk-worker-a"`）。Main や他の Worker と共有しない。
3. Web 管理者が「設定」→「ホストとペット」→「実行ホスト」で一覧を開き、「Worker を登録」から表示名を入力する。承認済みメンバーが既存権限の範囲で環境を共有する。実行ユーザーの OS 権限と CLI 利用枠を共有してよい環境だけに登録トークンを発行する。
4. 10 分以内に Worker で `./lvk-worker register https://main.example.org` を実行し、標準入力にトークンを一度だけ渡す。画面や端末の記録に注意する。私設 CA なら末尾に `--ca trusted.pem` を付ける。指定した PEM は OS の信頼ストアに代わり両経路で使われる。接続先名と証明書の検証は省略できない。
5. 表示された Host ID と Ed25519 公開鍵の指紋を確認する。Web の指紋と任意で照合できる。同じユーザーと保存先で `./lvk-worker run` を実行し、`Worker connected` と一覧のオンライン表示を確認する。再起動時もこのコマンドを使う。バックグラウンドで動かす場合は `nohup ./lvk-worker run > worker.log 2>&1 &` を使う。

ARM64 で実動作を確認するには、接続後にその Worker で Agent Run を開始する。stdio MCP の `get_workspace` が返す `execution_host_id` と登録時の Host ID を照合する。

[登録処理](../../crates/server/src/execution_hosts/mod.rs) はトークンのハッシュだけを DB に保存し、消費と公開鍵の登録を同じ取引で行う。[Worker の保存先](../../crates/execution-host/src/worker/identity.rs) は専用ルート内の `data/worker`（0700）と `identity.json`（0600）。秘密鍵を含むため Workspace、同期対象、ログに入れない。同じ OS ユーザーのプロセスからは読める。

## 接続と観測を判断する

Main と Worker の通信番号は `7` で揃える。Main は起動時に Repository ごとの Git 名義と統合先ブランチを渡す。更新前に Run・正式回収・Wiki 同期を終え、[バックアップ](server-container.md#更新前のバックアップと復元検証)を取得し、Main・Worker・Web を同じ変更に揃える。

[認証](../../crates/server/src/execution_hosts/socket.rs) では毎回、用途・通信番号・Host ID・その接続専用の乱数 32 バイトに Worker が署名する。Main は署名と登録の有効性を確認してから現接続を置換する。失効と置換の競合はホストごとに直列化する。古い接続の切断通知や遅れた応答は新接続に作用しない。

| 状態 | 判断と対処 |
| --- | --- |
| 接続中 | 認証直後と以後 30 秒ごとに Worker が資源を報告する。CPU・メモリ・Swap は Linux から見える範囲で、ディスクは作業先のファイルシステムが対象。取得不能は不明として扱う。 |
| 切断・期限切れ | Main は新しい報告、Worker は新しい ACK が 90 秒届かないと接続を破棄する。通信障害時は最大 30 秒間隔で再接続する。過去の値で空きを判断しない。未完了の照会は再接続後に改めて行う。 |
| Main 再起動後 | 登録は DB に残る。基本情報と最新の観測はメモリだけにあるため、再接続・再報告を待つ。Main 自身は一覧取得時に計測する。 |

[Remote MCP の照会](../integrations/remote-access.md#実行ホストを調べる) でも対象を指定できる。応答は未信頼データで、事前・事後指示は Main の設定に従う。JSON 全体で 1 MiB を超える Worker の CLI 照会応答は該当照会だけが `unavailable` になる。利用枠をホスト間で合算しない。

Worker 専用 HTTPS の Bearer は接続ごとに発行し、新しい報告 100 回ごとに ACK で更新する。現接続の最新と直前の世代だけが有効になる。切断・置換・失効で旧接続の全世代が無効になる。受付時に対象と許可操作も照合し、受付済み処理は打ち切らない。Git Bundle、追加ファイル、添付本体は Worker から開始する [HTTPS 転送](../../crates/server/src/execution_hosts/rpc.rs) を使う。Agent Process Host のイベントと stdio MCP の要求・応答は WSS で中継する。

## リモート Workspace の配置と実行

1. Linux の Main と Worker に Git を用意する。接続状態と利用する CLI のログインを確認する。
2. [Workspace](../concepts/workspace.md) 作成画面の「実行先」で接続中の Worker を選ぶ。Remote MCP では `list_execution_hosts` の UUID を `start_workspace` の `execution_host_id` に渡す。省略時は Main で実行する。
3. Main が Repository ごとに必要な履歴を送り、Worker が checkout する。「ファイルをコピー」は既存の宛先を保護するが、ignore 対象も転送し得る。機密ファイルを指定しない。初回配置が中断したら再接続後に配置状態を確認し、開始を再試行する。
4. `get_workspace` の `execution_host_id`、`generation`、`connected` を確認する。Session と Run は Workspace の割当に従う。質問への回答、承認、取消は Main 経由で行う。切断だけで停止したとは判断しない。

Worker は Repository の bare を共有し、作業ブランチ、起点 ref、worktree、同期用 Git は Workspace と[割当世代](../concepts/glossary.md)ごとに分ける。Main は DB と制御を担う。リモートの `workspace_root` は null で、Main のファイル操作から Worker の実体は開けない。回収したコードを `query_repository` で読むときは Main のコミットを指定する。

### Git のコミット名義

1. Main の Repository 設定で対象の名前とメールを確認する。変更する場合は本人が保存する。GitHub 認証とは独立し、ローカル Git 設定の変更はリンクした worktree にも及ぶ。
2. 次の Agent 起動時に Main から対象 Repository の `user.name` と `user.email` が届く。Worker は共有 bare に反映する。どちらかが空なら両方に空値を書き、以前の値や Worker の既定値を使わせない。実行中の即時反映や Attempt ごとの固定は保証しない。
3. 名義が不足しても閲覧・編集は続けられる。コミットを拒否されたら設定を直し、未コミットの変更を確認する。Agent の直接 Git でも `user.useConfigOnly=true` で推測を防ぐ。

### ファイル同期と正式回収

| 目的 | 操作と確認 |
| --- | --- |
| 途中経過を見る | 現世代で未終了の対象 Attempt または Setup Script の稼働中は約 60 秒周期で同期する。「今すぐ同期」でも更新できる。最終同期時刻、警告、差分を確認する。 |
| 比較の起点を更新する | 「統合先を更新」で Worker の起点 ref を更新する。通常の同期では起点を動かさない。 |
| コミットを受け取る | 正常終了時だけ最終同期と正式回収を試みる。Main が全 Repository の作業ブランチと SHA を確認し、Attempt ごとに回収を記録する。終了結果・同期警告・回収エラーを別々に確認する。 |

周期同期は移設などの保留がなく、失効していない割当を対象にする。Attempt は起動中、実行中、入力待ち、承認待ち、取消中を含む。Archive Script と DevServer だけでは開始しない。廃止した Cleanup Script の過去の履歴やログは参照できるが、実行も同期の起動も行わない。

閲覧用 Snapshot は追跡ファイル、ignore されていない未追跡ファイル、`.lvk/local/` を含む。特殊ファイルは除外する。公開に失敗すると直前の公開内容が残る。同期用 Git の基点喪失や履歴不整合などでは一度だけ再構築を試す。通信断や一時的なロックでは次の同期を待つ。

Worker は毎回対象を列挙し、同期専用 Git の永続 index と作業木を libgit2 で比較する。無変更と判定したファイルは既存の OID を使う。同期の進捗は ref で管理し、開発用 index は変更しない。初回、index の欠損・破損、差分取得時の作業ファイル読取エラーでは全件を読み直す。個別に読めないパスはその回だけ警告して除外する。index 保存失敗は同期全体のエラーになる。

**注意点**

- 別マウントも同じ選択規則で読み取る。共有データや大容量ファイルの配置に注意する。通常ファイルは生バイトと実行属性を扱い、リンクはリンク自体を保存する。
- [通常 Run の自動コミット](../concepts/change-manifest.md#通常-run-の終了時に確認すること)は初回の完了要求でのみ試みる。Worker は転送前に結果を保存する。手動回収は保存済みの結果があれば再利用し、自動コミットや最終同期を繰り返さない。Main は初めて正式回収を記録したときだけ付随する Manifest の保存を試みる。

Worker は割当世代ごとの `coding.json` に Attempt と開始 HEAD を記録する。初回の完了処理は自動コミット前に消費済みと記録し、転送前に結果を固定する。消費後に中断して確定結果がなければ、再回収は成否不明の警告を返す。別の Attempt の要求は拒否する。移設用の取得は現在の HEAD だけを返す。[Worker の確定処理](../../crates/execution-host/src/workspace.rs)

正常終了後に回収が失敗・中断しても Agent の成功は残る。再接続による自動再試行はない。次の Run を始める前に Worker を接続し、「回収を再試行」で同じ Attempt の不足分を回収する。最終同期の失敗だけでは[自動マージの採用](../concepts/formal-integration.md#採用するものと受付)を妨げない。

### 移設と切断時の復旧

1. Run、スクリプト、回収の終了を確認する。ignore 対象の未追跡ファイルは移らないため、必要なものを別途保全する。
2. 両端が利用可能なら「移動先」を選び「移動」を確定する。Remote MCP の `relocate_workspace` には `workspace_id`、現在の `generation`（Main は 0）、移動先の `execution_host_id`（`main` または UUID）、新規 UUID の `request_id` を渡す。応答を失ったら `get_operation` を確認し、再送には同じ入力を使う。
3. 新しい実行先を確認し、`start_session` で会話を開始する。Worker への移設は復元する tree の親なしコミットから同期を始める。開発用 Git の履歴は保持する。通常移設が切替前に失敗したら移設元で作業を続けられる。

**切断時の移設は UI で行う。** 最終同期時刻と公開内容を確認し、未同期分を失う可能性を了承できる場合だけ進める。Main に公開済みの Snapshot が必要になる。移動先ではその内容を作業変更として展開する。旧割当は失効し、移設失敗や Main の再起動でも復活しない。残った公開内容から移設を再試行するか、アーカイブする。

### アーカイブと削除

- 必要なコミットが Main に回収済みか確認する。UI は確認時からリスクが変わると再確認を求める。Remote MCP の `archive_workspace` と `archive_issue` は一回で実行するため、呼び出す前に確認する。切断中は Worker にファイルが残る。
- `unarchive_workspace` は Main の作業ブランチからローカルに復元する。未回収分は戻らない。Issue のアーカイブ解除だけでは Workspace は復元されない。
- 有効な割当がある場合、永久削除の前にアーカイブする。永久削除が DB で確定すると Main は全世代の同期用 Git を削除する。後処理の失敗はログで確認する。

## 更新・失効・登録失敗

1. 新規の実行を控え、Agent Run とスクリプトの終了を待つ。
2. Ctrl+C または SIGTERM で Worker を停止し、終了を確認してから検査済みの新版に差し替える。
3. 同じユーザーと保存先で `./lvk-worker run` を実行する。再登録は不要。Host ID と Workspace を確認する。

### 注意点

- 通信番号が違うと認証前に拒否される。`lvk-worker --version` と拒否理由を確認し、Worker を停止して番号の合うバイナリに交換する。専用ルートと実行ユーザーを維持して再起動する。製品版の一致は不要。
- 鍵紛失や漏えい時は管理者が該当 ID の「登録を失効」を確定する。一覧を更新して失効済みを確認する。旧鍵で再接続はできない。必要なら別の専用ルートで新規登録する。
- 登録結果が不明なら先に一覧とローカルの登録状態を確認する。登録済みで鍵を保存できなかった場合は使えない登録を失効させる。期限切れや消費済みのトークンは再発行する。既存の鍵は上書きできない。

[リモート実行試験](../../tests/execution-hosts/PHASE3.md) は同一 Linux 上の別プロセスと代替 CLI、模擬 OAuth を使う。WSL2 実機や複数実機間の動作は未検証。[隔離試験の記録](../../tests/execution-hosts/VALIDATION.md) は模擬 CLI とテスト用認証を含み、実 NAT、実プロバイダー、異なるリリース間の更新を保証しない。
