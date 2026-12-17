---
type: architecture
title: システム構成
description: Web、ローカル実行基盤、永続化と起動回復の責任。
tags: [architecture, startup, persistence, deployment]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T20:46:44.127Z
sources:
  - id: openwiki-source-b50ba7975e31fb9a56845b2c
    resource: repo://crates/db/migrations/20261016000000_remove_project_chat.sql
  - id: openwiki-source-10d17e1bff4912c80336fdf4
    resource: repo://crates/db/migrations/20261126010000_retire_upstream_schema.sql
  - id: openwiki-source-5c2565a649f8be059d306209
    resource: repo://crates/db/src/lib.rs
  - id: openwiki-source-1392831d3cfae4a595949bb7
    resource: repo://crates/db/src/ui_changes.rs
  - id: openwiki-source-92a1ceb146fe14016a595480
    resource: repo://crates/db/tests/retire_project_chat.rs
  - id: openwiki-source-8f764b18c09d50d3a23ae446
    resource: repo://crates/execution-host/src/resource_observation/disk.rs
  - id: openwiki-source-924baab776720cd5d824af2d
    resource: repo://crates/git-host/src/azure/cli.rs
  - id: openwiki-source-d254ecaf5a9cc6c431ef182a
    resource: repo://crates/git-host/src/github/cli.rs
  - id: openwiki-source-040941dd1546f1e0a90b6c5f
    resource: repo://crates/git/src/cli.rs
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-01f541b4ef43a9a25097e1a3
    resource: repo://crates/mcp/src/bin/lvk_mcp.rs
  - id: openwiki-source-a13fe4db1eee073d0a7e2c4d
    resource: repo://crates/server/src/main.rs
  - id: openwiki-source-a9b6d4be264787a78357c9d6
    resource: repo://crates/server/src/routes/config.rs
  - id: openwiki-source-65c0f36670a161dc05040e69
    resource: repo://crates/server/src/routes/mod.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-ed8c84278dba8a1f45af40e9
    resource: repo://crates/server/src/startup.rs
  - id: openwiki-source-eb873d94d8055fac8e86afb4
    resource: repo://crates/services/src/services/events.rs
  - id: openwiki-source-7f84e8f484287846115ca7a9
    resource: repo://crates/services/src/services/execution_process.rs
  - id: openwiki-source-dd14ba47f6d5e604d8574f1d
    resource: repo://crates/utils/src/shell.rs
  - id: openwiki-source-242397ee8799952aff2294c4
    resource: repo://deploy/SQLITE.md
  - id: openwiki-source-885dd847089548e8a75b35be
    resource: repo://packages/web-core/src/pages/kanban/GraphConsultationPanel.tsx
  - id: openwiki-source-4da1fcbefae4945006795406
    resource: repo://packages/web-core/src/pages/kanban/ProjectKanban.tsx
  - id: openwiki-source-23775c3de52f3ab95a13cb8b
    resource: repo://README.md
generated: { by: "codex", at: "2026-12-17T20:46:44.127Z" }
---

# システム境界と起動順序

LVK は [Kanban board](../concepts/kanban-board.md) で仕事を管理し、ホスト上の Git と coding agent を使って実行する self-hosted 製品である。システムを横断する変更や起動障害の調査時に、所有者と保存先を区別するための入口である。[README](../../README.md)・[操作の段階](../quickstart.md#操作の段階)

```mermaid
flowchart LR
  Web[Local Web] --> API[Axum API]
  MCP[外部 MCP client] --> API
  API --> Deployment[LocalDeployment]
  Deployment --> DB[(SQLite)]
  Deployment --> Git[Git と Workspace]
  Deployment --> Host[Agent process host]
  Host --> Provider[Provider CLI]
```

## 責任と保存先

`server` は HTTP・WebSocket と製品操作を受け、`server-access` は認証とメンバーを扱う。`Deployment` の実装である `LocalDeployment` は DB、Git、Workspace、実行 port などを組み立てる。`executors` は provider の通信を扱い、独立 host は実プロセスと監査を所有する。[server](../../crates/server/src/lib.rs)・[組立](../../crates/local-deployment/src/lib.rs)・[Agent Runtime](agent-runtime.md)

[上位AI](../concepts/coordinating-ai.md) は公開 MCP の Issue、Workspace、Session、Run と Goal の操作を使って実行手順を組み立てる。OpenWiki の初期生成と全面再構成も通常の Codex Goal で動く。[外部アクセス](../integrations/remote-access.md)・[OpenWiki 保守](../operations/openwiki-maintenance.md)・[固定 Workflow の退役](workflow-runtime.md)

SQLite は Board、実行の canonical 状態、確定 Change Manifest などを保持する。Git worktree、Native Audit、Repository Memory の作業用 journal やユーザーの共有成果物は別の寿命を持つ。DB のコピーだけでそれらを復元できると仮定しない。[記憶の境界](../concepts/repository-memory.md)・[サーバーのバックアップ](../operations/server-container.md)

DB 起動は SQLx migration と Agent Runtime schema guard を実行する。Project key の既知の履歴について互換 migration source を選ぶが、未知の不整合を一般に修復するものではない。主DBの通常接続、migration用pool、after-connect付きpoolはWALと `synchronous=FULL` を使い、busy timeoutは5秒を維持する。[DB 初期化](../../crates/db/src/lib.rs)・[互換選択](../../crates/db/src/migration_compat.rs)

現行の ExecutionProcess ログ本体は Session ごとのファイルに保存する。退役した DB ログからの移行・読取 fallback は終了した。Agent Run の canonical イベントは引き続き SQLite にあり、生の Native Audit は別ファイルに保存する。[ファイルログ](../../crates/services/src/services/execution_process.rs)・[旧スキーマの移行](../operations/development.md#廃止スキーマを含むdbの更新検証)

WALはreaderとwriterの並行性を改善するが、同時writerは1つである。配置は同一ホストのローカルfilesystemを前提とし、Project移送用package DBとは分けて扱う。[WAL配置と復元](../operations/server-container.md#sqlite-walの配置と復元条件)

Workspace・ExecutionProcess・ScratchのUI投影は、commit完了後の通知を受けて確定DBを読み直す。旧update/preupdate hookから行イベントを配信する方式は使用しない。通知は同一pool内で共有され、独立したDB writer間の同期機構ではない。[通知所有者](../../crates/db/src/ui_changes.rs)・[Web同期](web-and-sync.md#commit後のui投影とsse)

Web と stdio MCP は同じローカル Board データを利用する。通常 stdio の `lvk-mcp` はサーバーの共通 MCP dispatcher へ中継する。自動マージ専用の `lvk-auto-merge-mcp` はホストに割り当てられた候補を扱う。歴史的な `local_remote` や `remote-types.ts` という名前は Cloud backend の存在を意味しない。[router](../../crates/server/src/routes/mod.rs)・[Web の同期](web-and-sync.md)

LVK の利用統計と障害の自動送信は廃止された。server はローカルの tracing を出力し、独立 stdio MCP は診断ログを標準エラーへ出力する。利用者は必要に応じて診断内容を選び、GitHub Issues で報告できる。利用者が使う provider の通信と、インスタンス内で参照する監査記録や利用量は引き続き利用できる。[報告方針](../../README.md)・[server のログ](../../crates/server/src/main.rs)・[stdio MCP のログ](../../crates/mcp/src/bin/lvk_mcp.rs)・[監査と表示](agent-runtime.md#監査と表示の経路)・[Workspace のトークン集計](../concepts/workspace.md#workspace-累積トークン)

`DO_NOT_TRACK` が設定された通常起動では、停止対象の追跡がない旨をログに表示する。`GET /api/info` の環境欄は OS 種別に絞る。ディスク容量の観測は worktree 保存先の1件を対象とする。[起動ログ](../../crates/server/src/main.rs)・[情報 API](../../crates/server/src/routes/config.rs)・[資源観測](../../crates/execution-host/src/resource_observation/disk.rs)

MCP の共通処理を実行する server は rmcp のログを警告以上に制限する。通常 stdio は JSON-RPC を中継し、接続設定エラーを標準エラーへ出す。[server のフィルタ](../../crates/server/src/main.rs)・[stdio のフィルタ](../../crates/mcp/src/bin/lvk_mcp.rs)

Main と [Worker](../operations/execution-hosts.md) は Linux の計測処理を共有する。Web と Remote MCP は同じ接続状態を参照する。

## 起動と回復

通常の Server は local deployment を組み立てる。現行配布は Docker のサーバーで、旧 Tauri 用の起動入口は退役した。同じ DB を使う Server の切替は[サーバー運用](../operations/server-container.md#公開配置と永続化)を参照する。[配布](../../README.md)・[起動 API](../../crates/server/src/startup.rs)

Standalone の help・version・不正引数は同期入口で処理する。通常起動は実際に bind したアドレスを Deployment に渡してから回復へ進む。主 DB の移行後に認証と任意の Web Push worker を準備する。[CLI](../../crates/server/src/main.rs)・[組立](../../crates/server/src/startup.rs)

Standalone の通常起動は主 Tokio ランタイムを一つ構築する。実行ファイル探索は同期処理で完結し、非同期の呼出元は現在のランタイムのブロッキングプールへ委譲する。CLI の探索に使っていた補助ランタイムは、スレッドごとの解放済みメモリの保持を減らすために廃止した。[主ランタイム](../../crates/server/src/main.rs)・[実行ファイル探索](../../crates/utils/src/shell.rs)・[利用可否 API](../../crates/server/src/routes/config.rs)

固定ホストツールの `git`、`gh`、`az` は、最初に見つかった実行ファイルのパスをプロセス終了まで保持する。未検出の場合は次の呼出しで再探索する。探索成功後の PATH 順の変更や、別の場所に移動した実行ファイルの選択には、そのプロセスの再起動が必要になる。[探索とキャッシュ](../../crates/utils/src/shell.rs)・[Git](../../crates/git/src/cli.rs)・[GitHub CLI](../../crates/git-host/src/github/cli.rs)・[Azure CLI](../../crates/git-host/src/azure/cli.rs)

回復は DB の初期化後に[残留制御命令の終了処理](agent-runtime.md#再起動時の入口)から始まる。続いて Deployment が Host を再照合し、Server が Setup 待機、OpenWiki の既存保守 Run、Auto-merge の順に監視を復旧する。

旧 ExecutionProcess の孤児処理は、新しい Agent Run の生存中 Host を誤判定し得るため、この回復には流用しない。[通常起動](../../crates/server/src/main.rs)・[回復処理](../../crates/server/src/startup.rs)

## 旧 Project Chat のデータ

内蔵 Astra / Project Chat の `discuss` と `operate`、専用モデル設定、サーバー内の専用会話 worker は廃止された。現在の Project 画面はボードやカンバングラフを表示する。グラフの会話タブは通常の Workspace と Session を使う。[カンバングラフでの相談](../concepts/kanban-graph.md)[Project 画面](../../packages/web-core/src/pages/kanban/ProjectKanban.tsx)・[ルーター](../../crates/server/src/routes/mod.rs)・[サーバー起動](../../crates/server/src/main.rs)

内蔵 Astra / Project Chat の専用通知 trigger と `project_chat_operations`、`project_chat_messages`、`project_chat_events`、`project_conversations` は前進 migration で削除される。Project、Issue、Workspace、Session と質問回答の共有状態は存続する。質問回答に残る `Astra operation` marker は配送済み receipt の互換情報である。旧履歴が必要なら移行前の保全コピーを確認する。[移行](../../crates/db/migrations/20261016000000_remove_project_chat.sql)・[移行テスト](../../crates/db/tests/retire_project_chat.rs)・[質問回答](../../crates/server/src/routes/sessions/questions.rs)

現在の会話からの操作は[外部 MCP](../integrations/remote-access.md)、製品の質問は[対話ヘルプ](../concepts/interactive-help.md)を使う。

## 変更時の境界

公開サーバーの HTTPS、認証、永続 volume は[サーバー運用](../operations/server-container.md)で扱う。認証の状態と provider のログインは別である。[サーバー認証](../concepts/server-access.md)・[provider](../integrations/agent-providers.md)

Rust の公開型は TypeScript に生成されるため、API の変更は Web の利用側も含めて検証する。開発用 Cargo と SQLx の具体的なコマンドは[開発・検証](../operations/development.md)に置く。[型生成](../../crates/server/src/bin/generate_types.rs)・[package scripts](../../package.json)

Project の SQLite 移送は選択した Project データの追加 import であり、インスタンス全体のバックアップや Git・worktree の移送ではない。[Project 移送](../concepts/project-transfer.md)

DB fixture の対象は起動時の migration と schema、旧 Project Chat の専用表の削除と共有状態の保持である。実サーバーの復元、旧設定ファイルの消去、外部 provider の受入は別途確認する。[起動テスト](../../crates/db/tests/startup.rs)
