---
type: concept
title: Issue
description: Project の仕事、本文版と実施の関係。
tags: [issue, project, kanban]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:57:16.058Z
sources:
  - id: openwiki-source-e2c7a649f3ab6be373c73099
    resource: repo://assets/instructions/interaction.yaml
  - id: openwiki-source-9bf50baebc6a9d4f59193172
    resource: repo://crates/db/migrations/20261111220000_issue_versions.sql
  - id: openwiki-source-11f30d7cf467a4683969bf92
    resource: repo://crates/db/migrations/20261203000000_issue_acceptance_records.sql
  - id: openwiki-source-6fe5fbd6df406f973641b771
    resource: repo://crates/db/src/models/issue_number.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-ed7fffb17643f4b83bd352a5
    resource: repo://packages/ui/src/components/KanbanIssuePanel.tsx
  - id: openwiki-source-b37734697a06dd5ddb19a3dc
    resource: repo://packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx
  - id: openwiki-source-b8d01ec27647e9c180f0e8bc
    resource: repo://packages/web-core/src/pages/kanban/IssueVersionEditor.tsx
  - id: openwiki-source-eff759069e25b56991b870ac
    resource: repo://packages/web-core/src/pages/workspaces/ReviewCommentRenderer.tsx
  - id: openwiki-source-e43fc86a21c713666db8bb2b
    resource: repo://packages/web-core/src/shared/components/MarkdownPreview.tsx
  - id: openwiki-source-36a7e2e9cc92f3ca1e58bb21
    resource: repo://packages/web-core/src/shared/components/MermaidDiagram.tsx
  - id: openwiki-source-1302907005698efad4e6a002
    resource: repo://packages/web-core/src/shared/components/ProjectIssueEditor.tsx
  - id: openwiki-source-10caf2340da819f813f5ea62
    resource: repo://packages/web-core/src/shared/components/WYSIWYGEditor.tsx
  - id: openwiki-source-6d88df283621a548f8021464
    resource: repo://skills/lvk-orchestration/SKILL.md
  - id: openwiki-source-73a5bd0edbaa761e30d263e4
    resource: repo://tests/issue-versions/browser.mjs
  - id: openwiki-source-20a2e4fd181cdd35fefda096
    resource: repo://tests/issue-versions/isolated.mjs
generated: { by: "codex", at: "2026-12-17T09:57:16.058Z" }
---

# Issue

Issue は [Project](project.md) の仕事であり、本文に仕様と人間の意図を記録する。[Kanban board](kanban-board.md) には [Card](card.md) として現れ、一つの Issue に複数の [Workspace](workspace.md) を関連付けられる。[操作の段階](../quickstart.md#操作の段階)

Issue は UUID を持ち、表示番号は Project key と高水位番号から作る。commit 済み番号は Issue を削除しても戻らない。本文には連番の版があり、最大番号の版が将来の起動や統合受付に使う現在仕様になる。複製や編集は既に送信した入力を変えない。詳しくは [Project と Issue](project-and-issue.md) を参照する。

親子・関連・blocking、コメントと添付は [Issue の共同作業](issue-collaboration.md) にある。archive と削除は別操作である。[番号](../../crates/db/src/models/issue_number.rs)・[本文版](../../crates/db/migrations/20261204000000_number_issue_versions.sql)

## 仕様と受入記録

Issue の範囲を決めるときは、将来独立して再検討する価値のある目的や設計判断を考える。実装の分担や着手順は別の判断として、候補の依存と検証の責任から組み立てる。実際に変えた方法は Git と [Change Manifest](change-manifest.md)、検証した内容と受入理由は受入結果や実行履歴からたどる。[共通 Skill](../../skills/lvk-orchestration/SKILL.md#semantic-structure-of-development-records)・[標準の起票案内](../../assets/instructions/interaction.yaml)

連番の Issue 版は本文・受入条件・受入結果を持つ。本文は目的と仕様、受入条件は満たすべき期待、受入結果はその版に対する根拠・判断・残余リスクの記録に使う。条件と結果は任意で、旧版は空欄のまま読める。新版を複製すると本文と条件を引き継ぎ、結果は空欄から始まる。[版の更新](../../crates/server/src/routes/local_remote/issue_versions.rs)

編集できるのは最大番号の現行版だけである。複製が確定すると直前の現行版の本文・受入条件・受入結果が固定され、空欄も含めて履歴として残る。過去版は閲覧・比較・複製できる。追記が必要なら版番号を記した Issue コメントを使う。保存先が書込み時に過去版ならサーバーは競合を返す。

現行版の本文や条件を編集しても既存の受入結果は保持する。結果だけの編集はその結果の更新時刻で競合を検査し、仕様の版 revision は進めない。現在版の編集や再読込の手順は [MCP で版を読む・更新する](../integrations/remote-access.md#mcp-で版と受入記録を扱う) を参照する。現在版の結果は[検索](issue-search.md)と[採用時の控え](formal-integration.md#任意の-issue-本文アーカイブと回復)にも使われる。[保存と索引](../../crates/server/src/routes/local_remote/issue_versions.rs)

現行版の本文・条件・結果は欄から離れると自動保存される。送信は編集した版 ID を固定し、同じ内容は通常保存のキューから省く。編集中にその版が過去版になった場合は、対象版と理由を表示し、競合した下書きをコピーできる形で保持する。「保存済みを使う」で破棄すると移動や複製を再開できる。明示的な再適用は現行版だけで利用できる。[保存キュー](../../packages/web-core/src/pages/kanban/IssueVersionEditor.tsx)・[版の条件](project-and-issue.md#本文版と現在仕様)

本文の表、段落余白、空段落の書き出しは[Markdown の編集契約](../architecture/web-and-sync.md#markdown-の閲覧と編集)を参照する。

Markdown の変換に失敗した欄はエラーを表示して編集状態を保持する。失敗中は別の版への切替や複製が止まり、変換できる状態に戻すと再開できる。フォーカスを外したり Escape を押したりしても失敗した本文は送信されない。[版エディター](../../packages/web-core/src/pages/kanban/IssueVersionEditor.tsx)・[編集と閲覧の共通契約](../architecture/web-and-sync.md#markdown-の閲覧と編集)

## 文書での Mermaid 表示

図を変更する場合は、閲覧時の描画と Markdown 原文の保存を別々に確認する。図を読めないときも判断に必要な制約は本文で読めるようにする。[作図の案内](coordinating-ai.md#lvk-文書の図解)

Issue の本文版、コメント、ワークスペースのレビューコメントでは、閲覧時に `mermaid` フェンスを図として表示する。共通 Markdown プレビューがフェンスを図へ渡し、Issue 本文の編集、保存、版切替と原文コピーでは Markdown 文字列を使う。[版エディター](../../packages/web-core/src/pages/kanban/IssueVersionEditor.tsx)・[コメント](../../packages/web-core/src/pages/kanban/IssueCommentsSectionContainer.tsx)・[レビュー](../../packages/web-core/src/pages/workspaces/ReviewCommentRenderer.tsx)・[表示層](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)

共通エディターでは Mermaid は既定無効で、呼び出し側が閲覧表示に明示的に有効化する。転送済みまたは転送状態の確認前の Project の Issue 本文は原文を表示する。[共通エディター](../../packages/web-core/src/shared/components/WYSIWYGEditor.tsx)・[転送本文の表示](../../packages/web-core/src/shared/components/ProjectIssueEditor.tsx)

[Notes](design-notes.md) と [Wiki](wiki.md) でも同じレンダラを使う。レンダラは明暗のテーマを反映し、`strict` で描画する。構文エラーなどで描画できない場合は、その図のエラーと原文を表示する。[レンダラ](../../packages/web-core/src/shared/components/MermaidDiagram.tsx)・[Issue Archive の保存](formal-integration.md#任意の-issue-本文アーカイブと回復)

[Chromium fixture](../../tests/issue-versions/browser.mjs) は Issue 本文と Notes の描画・編集・原文保持、Wiki プレビューと表示境界を模擬 API で確認する。別の[隔離 Board 試験](../../tests/issue-versions/isolated.mjs)は変換に失敗した下書きと保存済み本文を確認する。両試験の対象は模擬 API または試験用 SQLite であり、稼働環境の Issue やレビュー画面全体の受入は範囲外である。
