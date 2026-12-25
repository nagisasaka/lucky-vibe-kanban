---
type: overview
title: クイックスタートと調査案内
description: LVK の目的、主要概念、操作段階と調査先。
tags: [overview, quickstart]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T03:33:29.159Z
sources:
  - id: openwiki-source-c2b406887bcde85e48eb07b0
    resource: repo://crates/server/src/remote_mcp/goals.rs
  - id: openwiki-source-c6cef0b7a19bde7c9d12ab1e
    resource: repo://crates/server/src/remote_mcp/interaction_settings.rs
  - id: openwiki-source-406c792263884bbf462d666c
    resource: repo://crates/server/src/routes/sessions/agent_run.rs
  - id: openwiki-source-e0c2de9e01617a8949b78360
    resource: repo://packages/web-core/src/features/kanban/ui/KanbanContainer.tsx
  - id: openwiki-source-1a337d16d294c4dc710f105d
    resource: repo://packages/web-core/src/pages/kanban/KanbanIssuePanelContainer.tsx
  - id: openwiki-source-3aadacf2cfbb65e09ae0a1cc
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/HostPetSettingsSection.tsx
  - id: openwiki-source-71c7c94338c94576d4db90b5
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/settingsRegistry.tsx
  - id: openwiki-source-7c060c65ce0a2223abcd1f12
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/VectorSearchSettingsSection.tsx
  - id: openwiki-source-23775c3de52f3ab95a13cb8b
    resource: repo://README.md
generated: { by: "codex", at: "2026-12-25T03:33:29.159Z" }
---

# クイックスタートと調査案内

Lucky Vibe Kanban（LVK）は、自分のサーバーや開発環境で動かす開発作業基盤である。[Kanban board](concepts/kanban-board.md) で仕事を選び、[coding agent](concepts/coding-agent.md) に依頼し、変更をレビューできる。導入、最初の依頼、運用やコードの調査を始めるときに読む。複数 Session、Git worktree、自動マージと OpenWiki を備える。[README](../README.md)・[システム構成](architecture/system.md)

## 最初の仕事を始める

1. 管理者は[サーバー配置](operations/server-container.md)と[初回認証](concepts/server-access.md#初回設定)を行い、サーバーの実行アカウントに [provider を準備](integrations/agent-providers.md)する。ソースから LVK を開発する場合は[開発と検証](operations/development.md)を使う。
2. [Project](concepts/project.md) を開き、[Issue](concepts/issue.md) に目的と受入条件を書く。起票フォームは列を指定でき、画面からの初期列指定がない場合は TODO を使う。実行できる仕様と前提が揃った仕事は Ready を選べる。上位AI への依頼は[起票と着手のガイド](concepts/coordinating-ai.md#todo-と-ready-から着手する)を参照する。使用する Repository と branch を選び、[Workspace](concepts/workspace.md) を準備する。
3. [Session](concepts/session.md) で一つの [Agent Run](concepts/agent-run.md) を開始する。TODO の Issue を調査するときは REVIEW を選ぶ。複数工程の作業は通常の Run を組み合わせるか、[Codex Goal](concepts/agent-run.md#現行-issue-を参照する初回-goal) に成果条件を渡す。実行後は差分と検証を確認し、採用する変更を統合する。[Issue から統合まで](workflows/task-to-integration.md)

## 操作の段階

| 段階 | 確認すること |
| --- | --- |
| 受付 | 対象、権限、固定 source と request ID。受付は実行完了ではない |
| 実行 | Run、質問・承認、停止と実 process の状態 |
| 完了 | 成果、固定 commit、検証結果と未確認事項。Agent の終了だけでは検証を証明しない |
| 公開 | [Auto-merge](concepts/formal-integration.md) や [PR](integrations/github-review.md) の実際の Git 結果。公開要求とは別 |
| 内容受入 | 成果や Wiki が目的と根拠を満たすかの判断。receipt や公開だけでは保証されない |

## 調査先

- 「ホストとペット」から Linux の Worker を接続するには [実行ホストと Worker の登録・接続管理](operations/execution-hosts.md) を読む。資源と CLI を比較する手順や、鍵の失効と再登録を扱う。

- 同じ Project の履歴やつながりを閲覧するには [カンバングラフ](concepts/kanban-graph.md) を開く。列の種類と移行後の名前は [Column](concepts/column.md) にある。

- 共通 root の資料や worktree の同名ファイルを開く手順は [Workspace のファイルと差分](operations/workspace-inspection.md#ファイル差分と-wiki) を参照する。

- 保持成果物と一時ファイルの保存先は [Project共有とWorkspace local](concepts/repository-shared-storage.md) を読む。共通root、所有者、寿命、cache削除、旧配置との境界を扱う。テストDBの隔離は [開発と検証](operations/development.md#cargo-testのdb隔離) を参照する。

- 盤面の一覧と、過去の判断をキーワードや意味から探す操作は [Issue 検索](concepts/issue-search.md) を読む。索引の進捗と再生成は設定の「ベクトル検索」で確認する。[設定入口](../packages/web-core/src/shared/dialogs/settings/settings/settingsRegistry.tsx)

- 一覧の表示条件と音声は [Kanban board](concepts/kanban-board.md) を参照する。Issue を精査して選んだ集合は[グラフの選出リンク](concepts/issue-search.md#mcp-から検索する)で共有できる。

- UI 言語の追加は[表示言語と通知](architecture/web-and-sync.md#ui-の表示言語と通知)、共有 dev の切替や preview は[開発と検証](operations/development.md#共有-dev-の分離ビルドと切替)を参照する。

- 概念の関係は [用語集](concepts/glossary.md)、実行と回復は [Agent Runtime](architecture/agent-runtime.md) を読む。
- 一般 MCP 操作の前後に提示する補足を調べるには [Interaction Editor](concepts/interaction-editor.md) を参照する。共通ガイドの配布経路は [上位AI](concepts/coordinating-ai.md#配布-skill) にある。
- ファイル・差分・実行状態は [Workspace の確認](operations/workspace-inspection.md)、外部接続と receipt は [外部 MCP](integrations/remote-access.md) を参照する。
- 設計意図は [Notes](concepts/design-notes.md) に記録する。将来の作業候補や仕様調査は [TODO 列](concepts/column.md) の Issue で管理する。一般質問は [対話ヘルプ](concepts/interactive-help.md) を参照する。
- 知識の鮮度と保全は [Change Manifest](concepts/change-manifest.md)、[Wiki の初期生成・再構成・同期](operations/openwiki-maintenance.md)、[バックアップ](operations/server-container.md#更新前のバックアップと復元検証)を参照する。worktree の分離だけで実機や DB の排他が成立するわけではない。
