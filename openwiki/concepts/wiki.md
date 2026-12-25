---
type: concept
title: Wiki
description: 統合済み source に関する OpenWiki の知識と保守境界。
tags: [wiki, change-manifest, openwiki]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T03:33:29.159Z
sources:
  - id: openwiki-source-9f26829a8e4cd53214a6c346
    resource: repo://crates/db/src/models/repository_wiki.rs
  - id: openwiki-source-0545bff1ae2507a92137efaf
    resource: repo://crates/server/src/remote_mcp/repository_wiki.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-c1a5c9bda8d34af222d811c1
    resource: repo://crates/server/src/routes/repo.rs
generated: { by: "codex", at: "2026-12-25T03:33:29.159Z" }
---

# Wiki

Wiki は統合済み source についての知識を OpenWiki で保守するものである。[Change Manifest](change-manifest.md) や設計メモは意図の手掛かりであり、現在の動作は source、tests、設定で確かめる。[操作の段階](../quickstart.md#操作の段階)

## 読むときと更新するとき

Web からの文書管理は `/api/repos/{repo_id}/documentation` と配下の `sync`、`files`、`delete`、`rebuild` を使う。Repository ごとの設定と保守状態は [Wiki の DB モデル](../../crates/db/src/models/repository_wiki.rs) が管理する。[HTTP 経路](../../crates/server/src/routes/repo.rs)

内容を利用するときは対象 branch と source を確認する。明示的な保守の受付、writer の実行、内容の検証、Git 公開と現在の鮮度は別の事実である。外部 MCP の同期は対象 branch と source を固定し、存在しない Wiki を暗黙に初期生成しない。`get_wiki_status` では対象 branch の Git にある Wiki と現在の source を確認できる。完了した Sync の公開証拠は対応する `get_run` の `wiki_result` で確認する。手順と回復は [OpenWiki 保守](../operations/openwiki-maintenance.md) を参照する。[受付](../../crates/server/src/routes/openwiki.rs)
