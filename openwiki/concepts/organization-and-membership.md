---
type: concept
title: ボードのメンバーと認証主体
description: ボードに表示されるメンバー、認証主体と管理権限、旧 Organization の移行。
tags: [membership, authorization, board, organization]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-06T12:22:54.417Z
sources:
  - id: openwiki-source-da6831e80a76b71f64f2a718
    resource: repo://crates/db/migrations/20261206000000_remove_local_organization.sql
  - id: openwiki-source-0927a386291f6153c004ae53
    resource: repo://crates/mcp/src/task_server/tools/organizations.rs
  - id: openwiki-source-20b72970921fabf5b536668c
    resource: repo://crates/server-access/src/handlers.rs
  - id: openwiki-source-9d15c737f5e087237387893e
    resource: repo://crates/server-access/src/store.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-699012344cbfd472d165f098
    resource: repo://crates/server/src/routes/local_remote/board_api/mod.rs
  - id: openwiki-source-ad2aad6bbf739a7df88e9f48
    resource: repo://crates/server/src/routes/local_remote/board_api/projects.rs
  - id: openwiki-source-b37734697a06dd5ddb19a3dc
    resource: repo://packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx
  - id: openwiki-source-385ab201194f6ae1e9ac21c7
    resource: repo://packages/web-core/src/shared/hooks/useBoardMembers.ts
  - id: openwiki-source-5ea1902fdf1213351e6386d9
    resource: repo://packages/web-core/src/shared/lib/api.ts
generated: { by: "codex", at: "2026-12-06T12:22:54.417Z" }
---

# ボードのメンバーと認証主体

LVK はボードの表示用メンバーを [サーバー認証](server-access.md) の主体から解決し、[Project](project.md) の一覧は直接取得する。担当者やコメントの表示、アクセス管理、旧 Organization からの移行を確認するときに読む。[ボード API](../../crates/server/src/routes/local_remote.rs)

## メンバーを識別する

Local モードでは固定の Local ユーザーを使う。Basic と Auth0 では認証済みの主体の ID を使い、Web もサーバー認証から得た本人 ID を使う。Auth0 の新規メンバーは issuer と subject の組で記録し、管理者の承認まで pending になる。ブラウザーセッションは active メンバーと認証設定のリビジョンに結び付く。最後の active 管理者は無効化・降格できない。[本人情報](../../packages/web-core/src/shared/lib/localIdentity.ts)・[認証ストア](../../crates/server-access/src/store.rs)・[メンバー管理](../../crates/server-access/src/handlers.rs)

Web の表示用一覧は `GET /api/local/v1/members` を使う。Local 主体には固定の Local メンバーを返し、他の主体には同じ issuer の active メンバーだけを返す。応答は ID、表示名、ロールを含む。承認待ちや無効化済みのメンバーを確認・管理する操作には管理者権限が要る。[表示用 API](../../crates/server/src/routes/local_remote.rs)・[管理 API](../../crates/server-access/src/handlers.rs)

旧 `fallback_users` が補っていた `Legacy local user (unattributed)` は現行一覧から廃止された。コメントの表示は保存済みの著者 ID でメンバーを引き、見つからない場合は不明なユーザーとして表示する。[メンバー参照](../../packages/web-core/src/shared/hooks/useBoardMembers.ts)・[コメント表示](../../packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx)

## 旧 Organization からの移行

前進マイグレーションは Project と保持用 Design Note Project の Organization 列、UI 設定の旧選択キーを取り除く。想定外の値を検出した場合は移行を中止し、保持用行では既存の NULL を許容する。Project 削除時の名前と削除時刻の記録は、作り直したトリガーで保持する。共有 dev に適用する前に、移行前の版へ回復できるよう整合したバックアップと復旧方法を確認する。[マイグレーション](../../crates/db/migrations/20261206000000_remove_local_organization.sql)・[バックアップと復元](../operations/server-container.md#更新前のバックアップと復元検証)

既存 stdio が使う旧 Board HTTP 読み取りでは、Organization の一覧・メンバーと Project の一覧・詳細に従来の外形を残す。固定 UUID はこの互換経路で合成される。消費側の移行と旧入口の撤去は LOCAL-610 が扱う。[旧 Board 入口](../../crates/server/src/routes/local_remote/board_api/mod.rs)・[旧 Project 入口](../../crates/server/src/routes/local_remote/board_api/projects.rs)

## 無効化時の確認

メンバーの無効化やセッション失効は新規要求と継続接続の認証に影響する。すでに受理されたエージェントの作業と、同じ OS 実行ユーザーのファイル権限は、それぞれの仕組みで管理される。認証の受付と作業の完了は[操作の別段階](../quickstart.md#操作の段階)にあたる。[WebSocket](../../crates/server/src/middleware/websocket.rs)・[運用境界](../operations/server-container.md)

実 Auth0・外部クライアントでの受入は fixture の検証範囲外である。初期設定と回復、provider ログインは[サーバー認証](server-access.md)と[エージェント provider](../integrations/agent-providers.md)を参照する。[認証テスト](../../crates/server-access/src/tests.rs)
