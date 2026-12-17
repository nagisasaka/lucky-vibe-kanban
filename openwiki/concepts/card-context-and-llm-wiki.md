---
type: concept
title: Card context と LLM Wiki
description: 保存本文、並列参照と固定 source の境界。
tags: [issue, context, parallel-work, repository-memory]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:42:07.793Z
sources:
  - id: openwiki-source-bfd2cb2fc1373945b6f7d5f9
    resource: repo://assets/instructions/workspace/agents.md
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-83a4482f2da34ab38737b161
    resource: repo://crates/executors/src/repo_skills.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-09ada4fdc0507a13f9c42776
    resource: repo://crates/server/src/routes/issue_goal.rs
  - id: openwiki-source-391f34050223d13f679b3793
    resource: repo://crates/server/src/routes/parallel_context.rs
generated: { by: "codex", at: "2026-12-17T09:42:07.793Z" }
---

# 保存済み本文と並列作業の参照

[Issue](issue.md) の本文は人間の要求を保存する通常のテキストである。旧 Card Context と Pipeline の専用 UI・供給経路は退役している。保存文、起動時のガイド、他 Workspace の公開情報を変更するとき、それぞれの境界を区別する。[操作の段階](../quickstart.md#操作の段階)

## 保存本文と送信

意図した本文が届いていないように見える場合は、保存した本文、送信用 prompt、画面の Markdown 表示を順に確認する。

専用欄や hidden 部分の再結合を前提にせず、独自文、編集済み文、未知の Pipeline は通常本文として扱う。旧設定や本文を一括削除・移行する契約ではない。会話の表示も本文全体を通常 renderer へ渡し、Markdown の HTML comment が画面に見えることまでは保証しない。[Issue editor](../../packages/web-core/src/pages/kanban/KanbanIssuePanelContainer.tsx)・[会話表示](../architecture/web-and-sync.md)

保存 Issue を CODE・REVIEW・PLAN の初回入力に選ぶと、タイトル、保存本文、受入条件から入力を組み立てる。旧共有案内の自動除去は廃止され、既存本文中の marker も保存どおりに渡る。スラッシュで始まるタイトルは Markdown 見出しにして送る。GOAL では [Objective と現行 Issue の参照](agent-run.md#現行-issue-を参照する初回-goal)を使う。[初回入力の組み立て](../../crates/server/src/routes/issue_goal.rs)

## 現在の identity とガイド

通常起動の指示は現在の実行文脈を組み立て、provider の developer 指示として渡す。利用ガイドは必要になったときに共通の [LVK Orchestration Skill](coordinating-ai.md#配布-skill) を参照する。通常の Workspace ではネイティブの Skill 発見経路から利用できる。[指示合成](../../crates/executors/src/env.rs)・[Skill の探索](../../crates/executors/src/repo_skills.rs)

[Project shared storage](repository-shared-storage.md) は Workspace 共通 root から使う persistent/cache であり、共有 tmp はない。書込みが許可された agent の一時生成物は同じ root の `.lvk/local/` に置く。local は同じ Workspace の Session 間で使え、Run 終了では消えない。Git の著者 identity と [Change Manifest](repository-memory.md) の現在 identity は別である。[README](../../README.md)

共通 root の生成 AGENTS v2 があるとき、起動指示はその読込みを案内し、共有/local の説明を重複注入しない。親の指示がない経路では host が渡した local・Project共有の有無に応じて案内を加える。案内は書込権限を付与せず、readonly の制限を維持する。[指示合成](../../crates/executors/src/env.rs)・[起動文脈](../../crates/local-deployment/src/agent_run_port.rs)

通常 Run で OpenWiki を参照する場合は、利用可能な Skill や作業指示を手掛かりに必要な箇所を読む。共通 root の生成指示や通常の起動文脈への Wiki 固有案内・品質警告の自動追加は廃止された。[指示合成](../../crates/executors/src/env.rs)・[起動文脈](../../crates/local-deployment/src/agent_run_port.rs)

## 並列活動と固定した source

Parallel discovery は登録 Repo に属する interactive な worktree Workspace、現在の Issue link、実行数、観測時の branch HEAD と確定 Manifest 参照を返す。peer の worktree を再作成せず、共通 Repo の branch を読む。活動と Manifest は独立した snapshot であり、Manifest がないことは活動がない証明ではない。現在の Issue link を過去 event の帰属に読み替えない。[discovery](../../crates/services/src/services/parallel_context.rs)・[Manifest の正本](../../crates/db/src/models/repository_state/manifests.rs)

Workspace と Manifest は別 cursor でページングし、既定25件、最大100件を読む。memory 読取失敗は `memory_error` として返し、空結果と区別する。DirectFolder には自動共有リンクや peer discovery がない。Wiki の target・source・publication commit は観測情報であり、現在の作業木に最新 Wiki が配達された証明ではない。[discovery](../../crates/services/src/services/parallel_context.rs)

固定 snapshot API は指定 commit の Git object を読む。一覧は100件ずつで、本文は通常ファイルの UTF-8、128 KiB 以下に限る。symlink や submodule を辿らず、範囲外には理由を返す。組合せの試行は返された detached preview で行い、peer の作業木や target を変更しない。[snapshot と preview](../../crates/server/src/routes/parallel_context.rs)・[統合フロー](../workflows/task-to-integration.md)

旧 `.llm-wiki` は現在の OpenWiki と別である。旧互換 filter や Pipeline endpoint の撤去は、既存ファイルや保存 Issue の自動削除を意味しない。[router](../../crates/server/src/routes/mod.rs)・[Repository Memory](repository-memory.md)

初回入力と discovery の fixture は、保存本文の保持と選択された読取条件を検査する。実モデルによる案内の利用や全 peer の活動は対象外である。[入力の fixture](../../crates/server/src/routes/issue_goal.rs)・[discovery tests](../../crates/services/src/services/parallel_context.rs)
