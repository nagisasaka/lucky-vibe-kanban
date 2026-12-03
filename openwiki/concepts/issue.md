---
type: concept
title: Issue
description: Project の仕事、本文版と実施の関係。
tags: [issue, project, kanban]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-03T15:30:27.708Z
sources:
  - id: openwiki-source-9bf50baebc6a9d4f59193172
    resource: repo://crates/db/migrations/20261111220000_issue_versions.sql
  - id: openwiki-source-11f30d7cf467a4683969bf92
    resource: repo://crates/db/migrations/20261203000000_issue_acceptance_records.sql
  - id: openwiki-source-6fe5fbd6df406f973641b771
    resource: repo://crates/db/src/models/issue_number.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-b37734697a06dd5ddb19a3dc
    resource: repo://packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx
  - id: openwiki-source-b8d01ec27647e9c180f0e8bc
    resource: repo://packages/web-core/src/pages/kanban/IssueVersionEditor.tsx
  - id: openwiki-source-eff759069e25b56991b870ac
    resource: repo://packages/web-core/src/pages/workspaces/ReviewCommentRenderer.tsx
  - id: openwiki-source-61166cef821d8feeca190ceb
    resource: repo://packages/web-core/src/shared/components/LexicalMermaidPreview.tsx
  - id: openwiki-source-36a7e2e9cc92f3ca1e58bb21
    resource: repo://packages/web-core/src/shared/components/MermaidDiagram.tsx
  - id: openwiki-source-1302907005698efad4e6a002
    resource: repo://packages/web-core/src/shared/components/ProjectIssueEditor.tsx
  - id: openwiki-source-10caf2340da819f813f5ea62
    resource: repo://packages/web-core/src/shared/components/WYSIWYGEditor.tsx
  - id: openwiki-source-73a5bd0edbaa761e30d263e4
    resource: repo://tests/issue-versions/browser.mjs
generated: { by: "codex", at: "2026-12-03T15:30:27.708Z" }
---

# Issue

Issue は [Project](project.md) の仕事であり、本文に仕様と人間の意図を記録する。[Kanban board](kanban-board.md) には [Card](card.md) として現れ、一つの Issue に複数の [Workspace](workspace.md) を関連付けられる。[操作の段階](../quickstart.md#操作の段階)

Issue は UUID を持ち、表示番号は Project key と高水位番号から作る。commit 済み番号は Issue を削除しても戻らない。本文には名前付きの版があり、現在版は将来の起動や統合受付に用いる。版の切替は既に送信した入力を変えない。詳しくは [Project と Issue](project-and-issue.md) を参照する。

親子・関連・blocking、コメントと添付は [Issue の共同作業](issue-collaboration.md) にある。archive と削除は別操作である。[番号](../../crates/db/src/models/issue_number.rs)・[本文版](../../crates/db/migrations/20261111220000_issue_versions.sql)

## 仕様と受入記録

名前付きの Issue 版は本文・受入条件・受入結果を持つ。本文は目的と仕様、受入条件は満たすべき期待、受入結果はその版に対する根拠・判断・残余リスクの記録に使う。条件と結果は任意で、旧版は空欄のまま読める。新版を複製すると本文と条件を引き継ぎ、結果は空欄から始まる。[版の更新](../../crates/server/src/routes/local_remote/issue_versions.rs)

<!-- openwiki: broken internal link [../integrations/remote-access.md#mcp-で版を読む更新する] heading anchor "mcp-で版を読む更新する" does not exist in "../integrations/remote-access.md". Fix the href or restore the target, then delete this comment. -->
同じ版の本文や条件を編集しても既存の受入結果は保持する。結果だけの編集はその結果の更新時刻で競合を検査し、仕様の版 revision は進めない。現在版の編集や再読込の手順は [MCP で版を読む・更新する](../integrations/remote-access.md#mcp-で版を読む更新する) を参照する。現在版の結果は[検索](issue-search.md)と[採用時の控え](formal-integration.md#任意の-issue-本文アーカイブと回復)にも使われる。[保存と索引](../../crates/server/src/routes/local_remote/issue_versions.rs)

## 文書での Mermaid 表示

図を変更する場合は、閲覧時の描画と Markdown 原文の保存を別々に確認する。図を読めないときも判断に必要な制約は本文で読めるようにする。[作図の案内](coordinating-ai.md#lvk-文書の図解)

Issue の本文版、コメント、ワークスペースのレビューコメントでは、閲覧時に `mermaid` フェンスを図として表示する。Lexical はフェンスを既存のコードノードに保持し、表示層だけが図を追加する。Issue 本文の編集、保存、版切替、コピーでは Markdown 原文を使う。[版エディター](../../packages/web-core/src/pages/kanban/IssueVersionEditor.tsx)・[コメント](../../packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx)・[レビュー](../../packages/web-core/src/pages/workspaces/ReviewCommentRenderer.tsx)・[表示層](../../packages/web-core/src/shared/components/LexicalMermaidPreview.tsx)

共通エディターでは Mermaid は既定無効で、呼び出し側が閲覧表示に明示的に有効化する。転送された Project の Issue 本文は引き続き原文を表示する。[共通エディター](../../packages/web-core/src/shared/components/WYSIWYGEditor.tsx)・[転送本文の表示](../../packages/web-core/src/shared/components/ProjectIssueEditor.tsx)

[Notes](design-notes.md) と [Wiki](wiki.md) でも同じレンダラを使う。レンダラは明暗のテーマを反映し、`strict` で描画する。構文エラーなどで描画できない場合は、その図のエラーと原文を表示する。[レンダラ](../../packages/web-core/src/shared/components/MermaidDiagram.tsx)・[Issue Archive の保存](formal-integration.md#任意の-issue-本文アーカイブと回復)

[Chromium fixture](../../tests/issue-versions/browser.mjs) は Issue 本文と Notes の描画・編集・原文保持、Wiki プレビューと表示境界を模擬 API で確認する。稼働環境の Issue やレビュー画面全体の受入はこの試験の範囲外である。
