---
type: architecture
title: 固定 Workflow と Arena の退役
description: 旧実行基盤の追加 migration、切替条件、通常の実行履歴と Wiki 公開記録の保全。
tags: [migration, sqlite, workflow-retirement]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-11T22:03:40.894Z
sources:
  - id: openwiki-source-10d17e1bff4912c80336fdf4
    resource: repo://crates/db/migrations/20261126010000_retire_upstream_schema.sql
  - id: openwiki-source-8598078d2f30df491491b230
    resource: repo://crates/db/migrations/20261210000000_retire_fixed_workflows.sql
  - id: openwiki-source-aedbfc456ce90f354cc07d19
    resource: repo://crates/db/tests/retire_upstream_schema.rs
generated: { by: "codex", at: "2026-12-11T03:46:23.378Z" }
---

# 固定 Workflow と Arena の退役

固定 Workflow は preset や graph を専用の実行基盤で進めていた。旧データを含む DB のアップグレードや移送を調べるときに読む。複数工程の通常作業は [Issue から統合まで](../workflows/task-to-integration.md)、Wiki の初期生成と再構成は [OpenWiki 保守](../operations/openwiki-maintenance.md) に現行の入口がある。

## 切替条件と保全

`20261210000000` は固定 Workflow 専用の6表と orchestration 専用の9表、および生成 Issue の旧投影を退役させる。旧 OpenWiki の実行・公開状態、生存中の旧 writer、未収束の Agent Run や process が残っている場合、切替条件の検査が migration を中断する。旧版の所有者を通じて対象を終了または取消し、公開結果と process の収束を確認する。[退役 migration](../../crates/db/migrations/20261210000000_retire_fixed_workflows.sql)

通常の Issue、Workspace、Session、Agent Run と公開履歴は保持する。旧 OpenWiki 所有者の保存済み公開結果や確認できる失敗・取消結果は旧親 ID を外して保持する。旧親 Workflow Run ID を通常 Agent Run ID として再利用する経路は廃止された。旧 DB での手順は [隔離更新検証](../operations/development.md#廃止スキーマを含むdbの更新検証) を参照する。[所有者と結果の移行](../../crates/db/migrations/20261210000000_retire_fixed_workflows.sql)・[Project 移送](../concepts/project-transfer.md)

## 旧 Arena の移行

Arena は一つの Issue の候補 Workspace を比較した旧機能である。先行の `20261126010000` が専用 orchestration と候補属性・表を除去し、当時の Workflow Run、Workflow Attempt、NodeExecution の `awaiting_arena` を `failed` に変換する。通常の Agent Run と canonical event は保持される。[旧 Arena の移行 SQL](../../crates/db/migrations/20261126010000_retire_upstream_schema.sql)

隔離 fixture は切替ガードと移送・公開記録の保全を検査し、稼働環境での writer の収束は運用時に確認する。[移送と切替のテスト](../../crates/db/tests/project_transfer.rs)
