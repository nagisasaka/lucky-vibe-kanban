---
type: concept
title: Issue の共同作業
description: コメント、レビュー、関係と添付の境界。
tags: [issue, collaboration, review, attachments]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T20:29:18.846Z
sources:
  - id: openwiki-source-f5f659b5e0c86d185f07d584
    resource: repo://crates/db/migrations/20261201140100_owned_attachments.sql
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-19967234b114611effc8ff35
    resource: repo://crates/server/src/remote_mcp/board_input.rs
  - id: openwiki-source-a43253b5be9686da077b8067
    resource: repo://crates/server/src/remote_mcp/issue_comments.rs
  - id: openwiki-source-24838d7108e2888a7fdc2714
    resource: repo://crates/server/src/routes/local_remote/issue_archive.rs
  - id: openwiki-source-ff720f92402319bc9a7731c7
    resource: repo://crates/server/src/routes/local_remote/issue_attachments.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-03dd6dd9ecb241eb669cb49c
    resource: repo://crates/server/src/routes/local_remote/issue_relations.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-6a0749527a9648c33ba957da
    resource: repo://crates/server/src/routes/workspaces/core.rs
  - id: openwiki-source-4294e32943918c50b31813b6
    resource: repo://crates/services/src/services/file.rs
generated: { by: "codex", at: "2026-12-17T20:29:18.846Z" }
---

# Issue のコメント・レビュー・添付・通知

[Issue](issue.md) には担当者、Follower、コメントと reaction を関連付けられる。共同レビューやコメントの取得・編集を変更するときは、意見の記録と要求の変更、通知の配送を区別する。[local API](../../crates/server/src/routes/local_remote.rs)・[操作の段階](../quickstart.md#操作の段階)

## コメントと共有レビュー

Assignee と Follower は Issue と user の別々の関連である。Follower の保存は通知配送の保証ではない。Comment は Issue、現在の認証 actor、任意の親と本文を持ち、reaction も actor に結び付く。旧 Cloud 通知 inbox の空状態と [Web Push](../integrations/web-push.md) は別である。[local API](../../crates/server/src/routes/local_remote.rs)・[通知 hook](../../packages/web-core/src/shared/hooks/useNotifications.ts)

外部 MCP の共有レビューは既存の通常コメントとして保存する。Issue の要求・status・revision を変更せず、Agent Run の開始や自動再レビューもしない。レビューは意見であり、モデル名、新しさや賛同数は採用権限を与えない。要求変更は別の Issue 更新である。[MCP comments](../../crates/server/src/remote_mcp/issue_comments.rs)

`reviewer_label` は自己申告であり、検証済み model identity ではない。`recorded_principal` は記録した認証主体で、同じ OAuth account を共有する client は同じ所有者となる。`review_target` は観測した Issue の `updated_at` revision であり、過去本文の保存や実際に読んだ証明ではない。現在 revision との差は status 等でも生じ、本文差分の証明にはならない。[入力と一覧](../../crates/server/src/remote_mcp/issue_comments.rs)・[コメント型](../../crates/api-types/src/issue_comment.rs)

レビュー前に `get_issue` で仕様を取得し、実際に読んだ `review_target` を投稿する。古い対象も保存できる。成功 receipt の `targets_current_revision` と `current_issue_revision` はコメントと同じトランザクションで確定し、同一キーの再送や `get_operation` でも保存時点の値を返す。通常コメントにはこの二項目を付けない。コメント一覧は照会時点の revision と比較する。[保存と一覧](../../crates/server/src/remote_mcp/issue_comments.rs)

コメントは Issue 全体に属する。新版を複製しても保存済み review target は観測時の参照を保つ。[本文版](project-and-issue.md)・[版 API](../../crates/server/src/routes/local_remote/issue_versions.rs)

## コメントの全文を読み、編集する

一覧は時系列の preview を最大50件、各256 Unicode scalar まで返す。全文は `get_issue_comment` の offset 0 から取得し、後続ページに初回の `comment_revision` と `next_offset` を渡す。不一致なら0から読み直す。offset は bytes や UTF-16 units ではなく Unicode scalar である。preview を全文ページへ前置しない。複数 request の一覧全体は固定 snapshot ではない。[tool contract](../../crates/server/src/remote_mcp/issue_comments.rs)・[text decoder](../../crates/server/src/remote_mcp/issue_comment_text.rs)

外部 HTTP MCP の編集は read/write scope、Project・Issue・comment の所属、保存済み issuer/subject の一致と `get_issue_comment` が返した編集用の `edit_token` を要求する。本文と更新時刻だけを変え、author、parent、label と review target を保持する。通常 Web 編集の契約は別であり、コメントは編集・削除可能なため改ざん不能な監査記録ではない。[編集](../../crates/server/src/remote_mcp/issue_comments.rs)・[Web 更新型](../../crates/api-types/src/issue_comment.rs)

追記・編集の再送は同じ principal、request ID と同じ入力を使う。単発の `create_issue_comment` は ID を省略でき、その成功 receipt が生成 UUID を返す。応答喪失で生成 UUID が不明なら一覧を確認する。省略のまま再送すると別投稿になり得る。レビューや復旧が必要な投稿は初回から明示キーを使う。応答を失ったら operation と現在のコメントを確認する。`failed` と `uncertain` は異なり、結果不明のまま新しい ID で重複投稿しない。[operation](../../crates/server/src/remote_mcp/operations.rs)・[外部 MCP](../integrations/remote-access.md)

## 添付と通知

添付の原本は一つの Issue または Workspace に属する。Issue 詳細の添付と、Issue に紐づいた Workspace のチャット添付は Issue 所有となる。未紐づけ Workspace のチャット添付は Workspace 所有になる。Issue 詳細からの保存・取得では Project と Issue の所属を検査する。後から同じ Project 内で Workspace を紐づけ直しても原本の所有者は変わらない。[Issue 添付](../../crates/server/src/routes/local_remote/issue_attachments.rs)・[所有モデル](../../crates/services/src/services/file.rs)

[Issue 原本の添付 MCP](../integrations/remote-access.md#issue-原本を添付参照する) は Issue 詳細と同じ原本を保存・参照する。MCP のアップロードは原本の登録で完了し、Issue の仕様版と [Run 開始前の作業コピー](../operations/workspace-inspection.md#workspace-の添付) はそれぞれの既存経路で扱う。[共通保存と参照](../../crates/server/src/remote_mcp/attachments.rs)

Issue と Workspace のアーカイブは、単独・連鎖・自動のいずれでも添付原本・メタデータ・履歴を保持する。Issue 単独なら配下の作業コピーも残る。管理 Workspace の作業コピーは、[論理確定後の物理削除](workspace.md#物理削除の再試行)が成功すると作業ディレクトリとともに消える。削除未確認のときはコピーの有無を断定できない。履歴からの原本参照には引き続き認可が必要で、解除後は通常の配置規則で原本を再利用できる。[Issue のアーカイブ](../../crates/server/src/routes/local_remote/issue_archive.rs)・[Workspace のアーカイブ](../../crates/server/src/routes/workspaces/archive.rs)

完全削除で消える原本は削除対象の所有者に属するものに限る。Issue 完全削除の応答では `attachment_cleanup_completed` を Issue と各削除対象 Workspace について確認する。失敗した原本の削除は cleanup 記録から再試行される。アーカイブ時に新しい原本削除を登録せず、解除時にも確定済みの削除を取り消さない。[Issue の完全削除](../../crates/server/src/routes/local_remote/issue_delete.rs)・[Workspace の完全削除](../../crates/server/src/routes/workspaces/core.rs)・[cleanup](../../crates/local-deployment/src/lib.rs)

旧 Project・共有添付の DB 関連表は退役した。旧添付 cache のファイルは自動で削除されない。新しい保存場所と Run のコピー、会話履歴の扱いは [Workspace の添付](../operations/workspace-inspection.md#workspace-の添付)にある。[所有モデルへの移行](../../crates/db/migrations/20261201140100_owned_attachments.sql)

ブラウザーの Web Push は Project と端末の明示登録を使い、Agent Run の特定 event を対象とする。コメント保存や Follower 追加で配送を開始する機能はない。旧サーバーホスト通知は退役した。[Web Push](../integrations/web-push.md)

コメントの scope・所有者・再送・長文の fixture と隔離 browser 試験は、実 Auth0 / ChatGPT との相互運用を証明しない。[handler tests](../../crates/server/src/remote_mcp/issue_comments.rs)・[browser spec](../../tests/server/specs/issue-comment-reviews.spec.ts)
