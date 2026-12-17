---
type: workflow
title: Issue から統合まで
description: 要求から作業、成果確認、統合と公開までの順序。
tags: [workflow, issue, integration]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:33:27.549Z
sources:
  - id: openwiki-source-e2c7a649f3ab6be373c73099
    resource: repo://assets/instructions/interaction.yaml
  - id: openwiki-source-595d5d0308d670e38ef27fbf
    resource: repo://crates/server/src/routes/integrations/admission.rs
  - id: openwiki-source-6d88df283621a548f8021464
    resource: repo://skills/lvk-orchestration/SKILL.md
generated: { by: "codex", at: "2026-12-17T09:33:27.549Z" }
---

# Issue から実行・レビュー・統合まで

[Issue](../concepts/issue.md) は要求、[Workspace](../concepts/workspace.md) は作業場所、[Session と Agent Run](../concepts/session-and-agent-run.md) は会話と実行である。Issue には複数の Workspace を作れる。複数工程が必要な場合は通常の Run や [Codex Goal](../concepts/agent-run.md#現行-issue-を参照する初回-goal) を使い、手順を依頼内容に合わせる。[操作の段階](../quickstart.md#操作の段階)を区別する。

1. Issue から Repo と target branch を選び、Workspace と Session を準備し、担当 agent の Run を開始する。作成、link、Session 準備、起動は全て一つの transaction ではないため、失敗時は既存状態を確認する。[作成](../../crates/server/src/routes/workspaces/create.rs)
2. setup が必要な場合は設定された順序と gate を確認する。parallel setup は完了を待つ保証ではない。実行中の質問、承認、停止、続行は対象 Run に対して行う。[setup gate](../../crates/server/src/routes/sessions/setup_gate.rs)
3. 調査やレビューを委任する場合は通常の Run で REVIEW を選ぶ。実装に移る際は、Issue に残す仕様判断と実装の分担を区別する。Ready の Issue を並行して進められるかは、統合順とは別に依存、作業の干渉と検証責任から判断する。[Issue の仕様記録](../concepts/issue.md#仕様と受入記録)・[標準の起票案内](../../assets/instructions/interaction.yaml)
4. [ファイルと差分](../operations/workspace-inspection.md)を確認し、必要な検証とレビューを行う。Issue に共有レビューを記録するときは対象の現在版と観測した revision を確認する。[レビューとコメント](../concepts/issue-collaboration.md#コメントと共有レビュー)。Agent の終了、Issue の列、検証合格は異なる証拠である。同じ Workspace の複数 Session はファイルを共有する。
5. [正式 Integration](../concepts/formal-integration.md) では採用 Workspace と固定 source commit、local target と base を選ぶ。受付後の変更は黙って含めない。担当は候補、検証、必要な Wiki 更新、公開要求を進める。公開要求の受付と host による公開成功を分け、失敗や不明時は保存された状態と対象を確認する。[受付](../../crates/server/src/routes/integrations/admission.rs)
6. [GitHub PR](../integrations/github-review.md) や明示 push は別の外部公開操作である。Git の結果、Issue の完了、Workspace archive、Wiki の鮮度をそれぞれ確認する。archive では未 commit の作業が失われ得る。[Wiki 保守](../operations/openwiki-maintenance.md)・[Workspace](../concepts/workspace.md)
