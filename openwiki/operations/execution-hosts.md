---
type: operations
title: 実行ホストと Worker の登録・接続管理
description: Linux の Worker を Main に登録し、接続と資源を確認して、更新や失効に対処する手順。
tags: [execution-host, worker, linux, authentication]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T20:46:44.127Z
sources:
  - id: openwiki-source-c5dbbfb26df4830631b907d3
    resource: repo://crates/db/migrations/20261217134006_execution_hosts.sql
  - id: openwiki-source-8fc6dd108055c8a7ebd69eb0
    resource: repo://crates/execution-host/src/lib.rs
  - id: openwiki-source-b284acf19fac16e2603b5efa
    resource: repo://crates/execution-host/src/worker.rs
  - id: openwiki-source-8068fd9f497a76fe81366b69
    resource: repo://crates/execution-host/src/worker/client.rs
  - id: openwiki-source-bf8736d76be337e8c9728c66
    resource: repo://crates/execution-host/src/worker/identity.rs
  - id: openwiki-source-14ce7a56fac890ae5043f690
    resource: repo://crates/server/src/execution_hosts/mod.rs
  - id: openwiki-source-9b0226b6e4329173969a2380
    resource: repo://crates/server/src/execution_hosts/socket.rs
  - id: openwiki-source-05e2b1e673e21c6d265b3d40
    resource: repo://crates/server/src/execution_hosts/web.rs
generated: { by: "codex", at: "2026-12-17T20:46:44.127Z" }
---

# 実行ホストと Worker の登録・接続管理

[実行ホスト](../concepts/glossary.md) ごとに資源と CLI の状態を調べるときに読む。Main 単独でも使える。Worker を登録すると、同じ PC 上でも別の Host ID で環境を比較できる。ここで扱うのは登録と照会までで、Workspace の転送・割当や Run のリモート実行は提供していない。[操作の段階](../quickstart.md#操作の段階)も参照する。

## 登録して接続する

1. Linux の Worker から Main の HTTPS と WSS に接続できるようにする。プロキシでは `/api/worker/register` の POST と `/api/worker/connect` の WebSocket Upgrade を通す。Worker 側の待受ポートは不要。ソースから用意する場合は [開発環境](development.md) で `node scripts/dev-cargo.mjs build --bin lvk-worker` を実行し、`target/debug/lvk-worker` を使う。
2. Worker ごとに専用の絶対パスを用意し、実行ユーザーのシェルで例として `export LVK_INSTANCE_DIR="$HOME/lvk-worker-a"` を設定する。Main や他の Worker と共有しない。照会対象の CLI とログインはこのユーザーで準備する。
3. Web 管理者が「設定」→「ホストとペット」→「実行ホスト」で一覧を開き、「Worker を登録」から表示名を入力する。承認済みメンバーが既存権限の範囲で環境を共有する。実行ユーザーの OS 権限と CLI 利用枠を共有してよい環境だけに登録トークンを発行する。
4. 10 分以内に Worker で `lvk-worker register https://main.example.org` を実行し、標準入力にトークンを一度だけ渡す。画面や端末の記録に注意する。私設 CA なら末尾に `--ca trusted.pem` を付ける。指定した PEM は OS の信頼ストアに代わり両経路で使われる。接続先名と証明書の検証は省略できない。
5. 表示された Host ID と Ed25519 公開鍵の指紋を確認する。Web の指紋と任意で照合できる。同じユーザーと環境変数で `lvk-worker run` を実行し、`Worker connected` と一覧のオンライン表示を確認する。再起動時もこのコマンドを使う。

[登録処理](../../crates/server/src/execution_hosts/mod.rs) はトークンのハッシュだけを DB に保存し、消費と公開鍵の登録を同じ取引で行う。[Worker の保存先](../../crates/execution-host/src/worker/identity.rs) は専用ルート内の `data/worker`（0700）と `identity.json`（0600）。秘密鍵を含むため Workspace、同期対象、ログに入れない。同じ OS ユーザーのプロセスからは読める。

## 接続と観測を判断する

[認証](../../crates/server/src/execution_hosts/socket.rs) では毎回、用途・通信番号・Host ID・その接続専用の乱数 32 バイトに Worker が署名する。Main は署名と登録の有効性を確認してから現接続を置換する。失効と置換の競合はホストごとに直列化する。古い接続の切断通知や遅れた応答は新接続に作用しない。

| 状態 | 判断と対処 |
| --- | --- |
| 接続中 | 認証直後と以後 30 秒ごとに Worker が資源を報告する。CPU・メモリ・Swap は Linux から見える範囲で、ディスクは作業先のファイルシステムが対象。取得不能は不明として扱う。 |
| 切断・期限切れ | Main は新しい報告、Worker は新しい ACK が 90 秒届かないと接続を破棄する。通信障害時は最大 30 秒間隔で再接続する。過去の値で空きを判断しない。未完了の照会は再接続後に改めて行う。 |
| Main 再起動後 | 登録は DB に残る。基本情報と最新の観測はメモリだけにあるため、再接続・再報告を待つ。Main 自身は一覧取得時に計測する。 |

[Remote MCP の照会](../integrations/remote-access.md#実行ホストを調べる) でも対象を指定できる。応答は未信頼データで、事前・事後指示は Main の設定に従う。JSON 全体で 1 MiB を超える Worker の回答は該当照会だけが `unavailable` になる。利用枠をホスト間で合算しない。

Worker 専用 HTTPS の Bearer は接続ごとに発行し、新しい報告 100 回ごとに ACK で更新する。現接続の最新と直前の世代だけが有効になる。切断・置換・失効で旧接続の全世代が無効になる。受付時に対象と許可操作も照合し、受付済み処理は打ち切らない。この境界は模擬割当で検証しており、本番の転送経路はない。

## 更新・失効・登録失敗

- 通信番号が違うと認証前に拒否される。`lvk-worker --version` と拒否理由を確認し、Worker を停止して番号の合うバイナリに交換する。専用ルートと実行ユーザーを維持して再起動する。製品版の一致は不要。
- 鍵紛失や漏えい時は管理者が該当 ID の「登録を失効」を確定する。一覧を更新して失効済みを確認する。旧鍵で再接続はできない。必要なら別の専用ルートで新規登録する。
- 登録結果が不明なら先に一覧とローカルの登録状態を確認する。登録済みで鍵を保存できなかった場合は使えない登録を失効させる。期限切れや消費済みのトークンは再発行する。既存の鍵は上書きできない。

[隔離試験の記録](../../tests/execution-hosts/VALIDATION.md) は模擬 CLI とテスト用認証を含み、実 NAT、実プロバイダー、異なるリリース間の更新を保証しない。
