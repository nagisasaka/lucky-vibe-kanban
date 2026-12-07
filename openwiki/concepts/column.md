---
type: concept
title: Column
description: Project の Kanban board を状態ごとに分ける列。
tags: [kanban, status, project]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-07T10:53:52.693Z
sources:
  - id: openwiki-source-8065eb94d66949fa0c160022
    resource: repo://crates/api-types/src/project_status.rs
  - id: openwiki-source-4b22159fbec6b4c6f06daedb
    resource: repo://crates/db/migrations/20261129000000_fixed_project_statuses.sql
  - id: openwiki-source-4f9165aa0c6257ef20bc0d0d
    resource: repo://crates/db/migrations/20261202000000_remove_project_todos.sql
  - id: openwiki-source-bd2368d8ea8ce7f939c4b45c
    resource: repo://crates/db/src/models/project_status.rs
  - id: openwiki-source-eec300ba0fd0bf7307068218
    resource: repo://crates/db/src/project_transfer.rs
  - id: openwiki-source-3714547ade6c1ecb99864e24
    resource: repo://crates/server/src/remote_mcp/project_read.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
generated: { by: "codex", at: "2026-12-07T10:53:52.693Z" }
---

# Column

Column は [Kanban board](kanban-board.md) を仕事の状態ごとに分ける列である。Project ごとに状態を管理する。ボード上の状態と実際の処理を区別するときに読む。[操作の段階](../quickstart.md#操作の段階)

列は Project の仕事の整理に使い、プロセスの進捗は Agent Run で確認する。実開始や成功に伴う自動移動、手動変更との優先関係は [Project と Issue](project-and-issue.md#board-の状態と実行) を参照する。隠れた列や独自の列がある場合も、画面の状態だけから実行の成否を推定しない。

Board API は Project ID ごとの status を返す。MCP は `get_project` の `statuses` で取得する。[Boardの列](../../crates/server/src/routes/local_remote.rs)・[MCP](../../crates/server/src/remote_mcp/project_read.rs)

## 固定列と手動列

| 固定列 | 意味 |
| --- | --- |
| TODO | 将来候補、仕様調査、実装を決める前の仕事 |
| Ready | 現在の仕様で実装に着手できる仕事 |
| In Progress | 実作業中 |
| In Review | 成果の確認や統合を待つ仕事 |
| Done | 完了した仕事 |
| Cancelled | 取り消した仕事。新規 Project では非表示 |

列の固定種別は Project 内で一意であり、名前、色、表示順、非表示とは別に保存する。固定列は改名・削除できず、色・表示順・表示設定は編集できる。手動列は空のとき削除できる。固定名の前後の空白や大文字小文字を変えた名前も予約名に含む。[固定種別](../../crates/api-types/src/project_status.rs)・[列の変更](../../crates/server/src/routes/local_remote.rs)

TODO 列は [Issue](issue.md) の所属を表す。将来候補や仕様調査は通常の Issue としてこの列で管理する。TODO から始めた REVIEW は実行中だけ In Progress へ移る。[REVIEW の開始と復帰](agent-run.md#todo-の調査と実装への引き渡し)

## 既存 Project の移行

移行は旧 Project と列の由来を確認できる組だけを固定列に割り当てる。対象の既存 LVK Project では Not Started を Ready、To Do を TODO に改名し、列 ID と既存 Issue の参照を保つ。他の固定種別も由来を確認できる列を採用する。判定できない列は手動列のまま残し、予約名と衝突すると識別子を添えた名前へ変更する。足りない固定列を補う。[移行 SQL](../../crates/db/migrations/20261129000000_fixed_project_statuses.sql)

[旧 Project package の import](project-transfer.md) も元の ID で由来を確認してから、移送先の ID へ対応付ける。[import 実装](../../crates/db/src/project_transfer.rs)

旧 Project TODO リストは廃止された。廃止 migration を適用すると、旧リストの項目と採番テーブル、旧 MCP の作成・更新・削除の操作レシートが永続的に削除される。[廃止 migration](../../crates/db/migrations/20261202000000_remove_project_todos.sql)
