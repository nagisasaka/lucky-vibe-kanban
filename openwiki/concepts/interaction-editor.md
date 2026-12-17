---
type: concept
title: Interaction Editor
description: 一般 MCP 関数の呼び出し前後に提示する判断知識の設定と配信を説明する。
tags: [mcp, interaction-editor, settings]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:33:27.549Z
sources:
  - id: openwiki-source-e2c7a649f3ab6be373c73099
    resource: repo://assets/instructions/interaction.yaml
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-c6cef0b7a19bde7c9d12ab1e
    resource: repo://crates/server/src/remote_mcp/interaction_settings.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-7f008783843cbd408c77fc83
    resource: repo://crates/utils/src/auto_merge.rs
  - id: openwiki-source-5ccda767d30763f2a7b053eb
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/InteractionSettingsSection.tsx
generated: { by: "codex", at: "2026-12-17T09:33:27.549Z" }
---

# Interaction Editor

Interaction Editor は、一般 MCP 関数を使うエージェントへの補足をインスタンス単位で管理する。設定画面の Interaction Editor で、関数ごとに呼び出し前の Pre と成功応答に添える Post を選ぶ。対象の権限や要求形式は MCP の接続と各関数が定める。[設定画面](../../packages/web-core/src/shared/dialogs/settings/settings/InteractionSettingsSection.tsx)・[MCP の操作](../integrations/remote-access.md)

## 設定を変更する

管理者は標準文の参照、独自文への変更、無効化、標準への復帰を前後それぞれに設定できる。標準文を使う項目には上書き値を保存しない。空文字を保存した項目は無効になり、同梱の標準文が更新された後も無効を維持する。CSV の取込みでは差分をプレビューし、保存の操作で確定する。[標準文](../../assets/instructions/interaction.yaml)・[設定の保存](../../crates/server/src/remote_mcp/interaction_settings.rs)

複数項目の保存は一つの revision で照合し、変更全体を一度に確定する。別の管理者が先に保存して競合した場合は、変更内容を控え、現在値を読み直して編集する。管理者の保存は監査に記録される。[保存と監査](../../crates/server/src/remote_mcp/interaction_settings.rs)

## 実際に配信される場所

| タイミング | 配信 |
| --- | --- |
| Pre | 通常の stdio・外部 MCP で、接続に見える関数の一覧を返す際に description へ追加する。既存クライアントの表示にはカタログの再取得が必要な場合がある |
| Post | 成功した JSON 応答に、応答時点で有効な `post_call_instructions` を添える。先頭 text を JSON として読んだ値と `structuredContent` は同じである。receipt の再送でも現在の設定を読み、添付取得では二番目のブロックに原本を保持する |

`get_run_result` など一つの長文を継続取得する関数の Post は、成功した先頭ページに付く。一覧やログのページングは引き続き Post の対象になる。長い結果を読む際は出力の Post と成果本文を区別し、次ページの有無はページング項目で判断する。設定の読取りに失敗したときは補足を省き、成功済みの操作の結果は保持する。[カタログと応答](../../crates/server/src/remote_mcp/mod.rs)・[前後の配信](../../crates/server/src/remote_mcp/interaction_settings.rs)

Run の開始・継続の標準 Post は、質問・承認・結果の確認を担当する場合に既存購読と現在の状態を調べるよう案内する。`start_auto_merge` の標準 Post にも、結果確認や後続処理を担当する場合の待機・購読の案内がある。監視の運用は [上位AI](coordinating-ai.md#作業の待機とイベントによる監視)を参照する。[標準文](../../assets/instructions/interaction.yaml)

専用 Auto-merge 操作は一般 MCP の編集対象から外れる。通常の UI 操作でも、一般 MCP の呼び出しが発生しなければ前後の補足は配信されない。[専用の統合契約](formal-integration.md)・[専用 MCP の型](../../crates/utils/src/auto_merge.rs)

[隔離試験](../../crates/server/src/remote_mcp/interaction_settings_tests.rs)は管理者権限、原子的な保存、復帰と無効化、ページング、receipt、設定読取り障害を扱う。クライアント全体の表示や長い標準 Post の実モデル上の影響には個別の確認が要る。
