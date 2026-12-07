---
type: concept
title: Card
description: Kanban board 上の Issue と表示状態。
tags: [card, issue, kanban]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-07T10:53:52.693Z
sources:
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
generated: { by: "codex", at: "2026-12-07T10:53:52.693Z" }
---

# Card

Card は [Kanban board](kanban-board.md) に現れる [Issue](issue.md) の項目である。画面上の移動と仕事の状態を理解するときに読む。[操作の段階](../quickstart.md#操作の段階)も参照する。

Card の列は Project の status を表す。status と Agent Run の状態は別であり、Agent の成功だけで Done にはならない。自動移動と手動変更の優先関係は [Project と Issue](project-and-issue.md#board-の状態と実行) を参照する。

Board の一覧は Project と取得範囲を指定する。通常表示は対象列に加えて選択中の Issue と関連する祖先を含める。カードが見つからない場合は、Project とアーカイブ表示の条件を確認する。[Board の一覧](../../crates/server/src/routes/local_remote.rs)
