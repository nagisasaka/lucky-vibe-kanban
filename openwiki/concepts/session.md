---
type: concept
title: Session
description: Workspace 内で coding agent と行う独立した会話。
tags: [session, workspace, agent]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-05T19:11:57.275Z
sources:
  - id: openwiki-source-3e5425718d87b437a12edd60
    resource: repo://crates/db/src/models/session.rs
  - id: openwiki-source-f0616990372eebb94bc69e6f
    resource: repo://packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx
  - id: openwiki-source-8860c99d38e029d2bcc112c2
    resource: repo://packages/web-core/src/shared/hooks/useWorkspaceSessions.ts
  - id: openwiki-source-cf7deb2cd54542f4c2fd7515
    resource: repo://packages/web-core/src/shared/hooks/workspaceSessionSelection.ts
generated: { by: "codex", at: "2026-12-05T19:11:57.275Z" }
---

# Session

Session は [Workspace](workspace.md) 内の [coding agent](coding-agent.md) との会話である。同じ Workspace の Session は作業ファイルを共有するが、会話 context は独立する。複数の [Agent Run](agent-run.md) を含み、Run が終わっても会話を継続できる。[操作の段階](../quickstart.md#操作の段階)

## 一覧の更新と選択

同じ Workspace を別のブラウザーや MCP から開いて Session を作成・変更すると、開いている画面は対象の [Session 一覧](../architecture/web-and-sync.md#workspace-一覧と-session-一覧) を読み直す。表示中の Session が残る限り、その選択を保つ。新規作成を選んで入力した下書きも維持する。

初回取得で一覧が空と確定したときは、新規 Session の保存済み下書きを復元できる。一覧の取得前や Session がある場合、古い下書きが現在の選択を奪うことはない。Workspace や明示リンクを切り替えた場合は、その対象から選び直す。[選択と復元](../../packages/web-core/src/shared/hooks/workspaceSessionSelection.ts)・[一覧の取得](../../packages/web-core/src/shared/hooks/useWorkspaceSessions.ts)

## 会話を続ける

Session の ID と provider 固有の session ID は別である。Follow-up、Retry と provider の切替の違いは [Session と Agent Run](session-and-agent-run.md) を参照する。[Session model](../../crates/db/src/models/session.rs)
