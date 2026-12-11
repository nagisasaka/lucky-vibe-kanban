---
type: concept
title: Change Manifest
description: Run の目的と判断を Git の実際の変更に結び付ける記録。
tags: [manifest, repository-memory, agent-run]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-11T17:08:26.153Z
sources:
  - id: openwiki-source-5144fccee237bf35dd134ccb
    resource: repo://crates/db/src/models/repository_state.rs
  - id: openwiki-source-21149aa9001849998cda42a2
    resource: repo://crates/db/src/models/repository_state/manifests.rs
  - id: openwiki-source-6067be8d6f85caa8ac03638f
    resource: repo://crates/services/src/services/repository_memory.rs
  - id: openwiki-source-fd6453471e243a7f8780b56d
    resource: repo://crates/utils/src/git_record_paths.rs
  - id: openwiki-source-a171e1a170f941fa2a4ba003
    resource: repo://crates/utils/src/repository_memory.rs
generated: { by: "codex", at: "2026-12-01T15:03:07.075Z" }
---

# Change Manifest

Change Manifest は [Agent Run](agent-run.md) の目的、変更、判断と未決点を伝える記録である。統合や Wiki の更新時に変更の意図を調べるために使う。現行動作の判断には source、tests、設定も確認する。[操作の段階](../quickstart.md#操作の段階)

## Run から確定記録へ

Host は semantic draft を Git から得た変更と source commit に結び付ける。変更がなければ空の Manifest を作らない。draft が欠落・不正な場合の Git-only checkpoint は、意図や検証が不明であることを明示する。[完了処理](../../crates/services/src/services/repository_memory.rs)

統合時は確定した commit と照合できる記録を読む。確定記録は instance DB に保存され、同じ identity の異なる内容は拒否される。保存先、統合時の選択、Wiki receipt と回復の境界は [Repository Memory](repository-memory.md) を参照する。[DB model](../../crates/db/src/models/repository_state/manifests.rs)

## Git に記録するパス

semantic draft では Repository 内の参照に相対パスを使う。Host が作る Git コミットは、登録済み Repository と実行中の worktree、照合できた Workspace の既知ルートを変換する。現在の Repository 配下は相対パスになり、別 Repository や共通 Workspace は `[repo:<UUID>]` と `[workspace]` で識別する。曖昧な一致や URL は保持する。[ルートの解決](../../crates/db/src/models/repository_state.rs)・[パスの変換](../../crates/utils/src/git_record_paths.rs)

件名の変換は200文字への切り詰め前に行い、Manifest 詳細を有効にした場合はコミット本文にも適用する。Git に渡すメッセージはコミット前に保存する。再試行はその記録を読み、DB の Manifest と semantic draft は原文を保持する。[件名と本文](../../crates/utils/src/repository_memory.rs)・[確定と再試行](../../crates/services/src/services/repository_memory.rs)

一時 Git と SQLite の試験は既知パスの変換と凍結メッセージの再試行を検査する。任意の絶対パスが変換される保証はない。[試験](../../crates/services/src/services/repository_memory.rs)
