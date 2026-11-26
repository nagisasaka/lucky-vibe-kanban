---
type: concept
title: Arena
description: 廃止された比較機能 Arena と、旧 DB 更新時の扱い。
tags: [arena, workspace, comparison, lifecycle]
verified:
  - by: openwiki/0.9.0
    at: 2026-11-26T15:56:00.583Z
sources:
  - id: openwiki-source-10d17e1bff4912c80336fdf4
    resource: repo://crates/db/migrations/20261126010000_retire_upstream_schema.sql
generated: { by: "codex", at: "2026-11-26T15:56:00.583Z" }
---

# Arena の履歴と互換性

Arena は一つの [Issue](project-and-issue.md) に複数の [Workspace](workspace.md) を用意し、候補を比較する旧機能である。旧 DB や会話に Arena の用語が残っている場合に読む。現在の複数工程の実行は [Workflow preset](workflow-attempt.md) が受け持つ。[現行 preset](../../crates/workflow/src/presets.rs)

## 廃止後のデータ

移行 `20261126010000` は Arena 専用のテーブル、Workspace の候補状態、Arena 専用 orchestration を削除する。共通の Workflow Run、Attempt、NodeExecution に残る `awaiting_arena` は `failed` に変換する。Agent Run と canonical 監査イベント、通常の Issue と Workspace は引き続き使う。[切替 SQL](../../crates/db/migrations/20261126010000_retire_upstream_schema.sql)・[移行と検証](../operations/development.md#廃止スキーマを含むdbの更新検証)

旧画面の候補操作、winner の適用、旧 Arena graph の互換実行は終了した。退役前の挙動が調査に必要な場合は、その版のコードを参照する。

[移行テスト](../../crates/db/tests/retire_upstream_schema.rs)は退役行のある隔離 DB で現行レコードの保存と移行を確認する。過去の Arena 実行の再現は対象外である。
