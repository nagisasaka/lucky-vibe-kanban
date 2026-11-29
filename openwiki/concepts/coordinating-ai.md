---
type: concept
title: 上位AI
description: MCP から仕様相談、委任と進捗確認を行う AI の役割。
tags: [orchestration, mcp, agent]
verified:
  - by: openwiki/0.9.0
    at: 2026-11-29T02:55:02.126Z
sources:
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-7f0c7d14b7cd275ac092fde1
    resource: repo://plugins/lvk-orchestration/claude/skills/lvk-orchestration/SKILL.md
  - id: openwiki-source-a6112f33b0e8d6ebc86d6702
    resource: repo://plugins/lvk/skills/lvk-work/SKILL.md
generated: { by: "codex", at: "2026-11-29T02:55:02.126Z" }
---

# 上位AI

上位AI は人と仕様を相談し、MCP を通して Issue の作成、[coding agent](coding-agent.md) への委任や進捗確認を行う。Workspace 内で実際に作業する agent とは会話と責任が異なる。[操作の段階](../quickstart.md#操作の段階)

MCP の受付は実行や公開の成功ではない。対象の状態と receipt を確認し、結果不明の要求を別 ID で重複実行しない。接続、権限、receipt の契約は [外部 MCP](../integrations/remote-access.md) を参照する。[MCP server](../../crates/server/src/remote_mcp/mod.rs)

## LVK 文書の図解

ChatGPT 向け `lvk-work` と Claude 向け `lvk-orchestration` は、[Issue](issue.md)、[Notes](design-notes.md)、レビューコメントで構造や手順が伝わりやすくなる場合に、GitHub 互換構文の `mermaid` フェンスを使うよう案内する。必須の制約は本文にも明記し、未確定の設計にはその旨を記す。簡単な仕様は文章だけで伝えられる。利用中の Skill に適用される時点は各配信経路に依存する。[ChatGPT 向け Skill](../../plugins/lvk/skills/lvk-work/SKILL.md)・[Claude 向け Skill の正本](../../skills/lvk-orchestration/SKILL.md)・[配布手順](../../README.ja.md#claude-webからskillとmcp接続先を導入する)
