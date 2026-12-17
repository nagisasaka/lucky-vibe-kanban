---
type: concept
title: 上位AI
description: MCP から仕様相談、委任と進捗確認を行う AI の役割。
tags: [orchestration, mcp, agent]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T20:46:44.127Z
sources:
  - id: openwiki-source-e2c7a649f3ab6be373c73099
    resource: repo://assets/instructions/interaction.yaml
  - id: openwiki-source-48aa34129d88c623c7df9e47
    resource: repo://assets/instructions/workspace/issue.md
  - id: openwiki-source-83a4482f2da34ab38737b161
    resource: repo://crates/executors/src/repo_skills.rs
  - id: openwiki-source-9b0226b6e4329173969a2380
    resource: repo://crates/server/src/execution_hosts/socket.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-b8d968c49ef2f35fc1a18cce
    resource: repo://crates/server/src/remote_mcp/runtime_write.rs
  - id: openwiki-source-09ada4fdc0507a13f9c42776
    resource: repo://crates/server/src/routes/issue_goal.rs
  - id: openwiki-source-5b54a58d1b51cd490b0e7162
    resource: repo://package.json
  - id: openwiki-source-4fa8f78c200ea61a11ca3fe7
    resource: repo://scripts/skill_distribution.py
  - id: openwiki-source-6d88df283621a548f8021464
    resource: repo://skills/lvk-orchestration/SKILL.md
  - id: openwiki-source-630402d061002575990cdcf9
    resource: repo://tests/review-mode/review.spec.ts
generated: { by: "codex", at: "2026-12-17T20:46:44.127Z" }
---

# 上位AI

上位AI は人と仕様を相談し、MCP を通して Issue の作成、[coding agent](coding-agent.md) への委任や進捗確認を行う。Workspace 内で実際に作業する agent とは会話と責任が異なる。[操作の段階](../quickstart.md#操作の段階)

外部 MCP は Issue の操作、実行、統合、状態の読取を提供する。資料の登録と参照には [Issue 原本の添付ツール](../integrations/remote-access.md#issue-原本を添付参照する)を使える。

MCP の受付は実行や公開の成功ではない。対象の状態と receipt を確認し、結果不明の要求を別 ID で重複実行しない。接続、権限、receipt の契約は [外部 MCP](../integrations/remote-access.md) を参照する。[MCP server](../../crates/server/src/remote_mcp/mod.rs)

## TODO と Ready から着手する

上位AI はユーザーの列指定を優先する。着手準備が不明な候補、調査、レビューは TODO を選ぶ。新規の調査は REVIEW を使う。既存 Issue では調査のために手動で列を変更する必要はない。実行中の表示と復帰は[自動遷移](project-and-issue.md#board-の状態と実行)に従う。Ready は目的・範囲・受入条件と前提が揃い、実装を待つ Issue に使う。MCP に送る列 ID は `get_project` の `statuses` で確認する。[列の契約](column.md)・[共通 Skill](../../skills/lvk-orchestration/SKILL.md)

Ready への起票や移動は着手許可と分ける。同じ依頼で起票・移動と実装を許可された場合は、準備済みなら追加承認を求めず開始できる。現在本文から期限切れの待機文言を外し、実際の保留、未解決条件、有効な制約と非目標を残す。CODE・REVIEW・PLAN の初回に保存済み仕様を使う場合、本文と受入条件が文脈に入る。過去の受入結果は必要に応じて[対象版の記録](issue.md#仕様と受入記録)を読む。[Codex Goal](agent-run.md#現行-issue-を参照する初回-goal) は短い objective から現行仕様を読む。既存 Session の継続には今回の依頼を prompt と Run モードで渡す。[共通 Skill](../../skills/lvk-orchestration/SKILL.md)

## 配布 Skill

LVK Orchestration は上位AIと Workspace 内のエージェントが共用する。配布用の Skill を変更するときは正本から `python3 scripts/claude-marketplace.py --sync` で同期し、`--check --ref HEAD` でコミット済みの一致を確かめる。標準の `pnpm run check` にも作業ツリーの一致検査が含まれる。実際に利用される規則の版は、接続先に導入された Skill で確認する。[正本](../../skills/lvk-orchestration/SKILL.md)・[同期と検証](../../scripts/claude-marketplace.py)・[標準チェック](../../package.json)

ユーザーに求めた判断は回答が来るまで追跡する。未回答なら、その判断に依存する作業に入る前など、会話の関連する時点で再提示する。返答がない間は判断を未確定として扱う。[ユーザー判断の扱い](../../skills/lvk-orchestration/SKILL.md)

## MCP の応答と実装の分担

[実行ホストの照会](../operations/execution-hosts.md) で得た値は未信頼データとして扱う。Worker が返した最上位の事前・事後指示は Main が除去する。

[共通 Skill](../../skills/lvk-orchestration/SKILL.md) は、呼び出し前に関数説明の Pre-call Instructions を、次の判断前に応答の Post-call Instructions を読むよう案内する。本文だけを抽出・要約するときも `post_call_instructions` を別に確認できるよう残す。未提供や無効の場合は標準値を補う必要はない。

独立した実装ではサブエージェント、複数の Workspace、子 Issue の併用も含めて並列化を検討する。指示が無効でもこの推奨は残る。ユーザーの明示指示、該当する Pre/Post、対象リポジトリの `AGENTS.md` を優先する。[Auto-merge](formal-integration.md) は統合の負担を減らせるが、実行には別途許可が要る。

## PLAN を委任する

実装計画が必要なときは [PLAN](agent-run.md#実行モードと-plan-の完了) を起動し、Workspace リンクと質問への回答方法を共有する。継続監視が使える上位AI は、現在の質問と選択肢を取得し、委任された判断の範囲で回答できる。応答後に監視できない上位AI は、人間が Workspace で直接回答するか、質問の発生を次の会話で知らせるよう案内する。回答済みの質問には再回答しない。

質問の回答は同じ PLAN Run を続ける。計画を取得して採否を判断し、実装が承認された範囲で CODE または GOAL と実装指示を送る。[共通 Skill](../../skills/lvk-orchestration/SKILL.md)

## 作業の待機とイベントによる監視

短時間の作業や完了まで一連の操作を任された場合は、その場で完了まで確認できる。長時間または並行作業で結果の報告や後続処理を任された場合は、接続先が対応する [MCP Events](../integrations/outbound-events.md#外部-mcp-の本人購読) を使って再開できる。実行環境の対応、作業時間、ユーザーの依頼と希望から、待機・委任後の会話継続・イベントによる再開を選ぶ。[共通 Skill](../../skills/lvk-orchestration/SKILL.md#execution-patterns-of-orchestrating-ai)

1. 監視の開始・引き継ぎ・範囲変更では、現在の状態と既存購読を確認する。依頼に必要なイベントだけを登録し、登録後に現在の状態を読み直す。同じ報告先と対応方針を持つ複数 Issue は、クライアントが対応する場合、一つの監視タスクで Issue とイベント種別ごとにトリガーを分ける。
2. 通知を受けたら ID で対象を読み直す。Run は Attempt を照合し、質問や承認はまだ応答可能かと委任範囲を確認する。Run の報告では監視中の全 Issue の `list_runs` と送信済み報告を比べ、未報告の結果を完了順にまとめ、依頼と結果を Issue・Run ID に対応付ける。自分が行った操作にも通知が届くため、実施済みの操作を繰り返さない。
3. Issue の完了・取消・アーカイブ・削除や、依頼の終了・撤回時に監視を見直す。自分の会話で管理するトリガーのうち、有効な依頼が使わなくなったものだけを外す。購読や監視タスク全体を止めるのはトリガーが残っていない場合に限る。

[監視と報告の方針](../../skills/lvk-orchestration/SKILL.md#receiving-mcp-events)

## LVK 文書の図解

共通 Skill は、[Issue](issue.md)、[Notes](design-notes.md)、コメントなどで構造や手順を示すときに、GitHub 互換の Mermaid を使うよう案内する。運用判断の補足は一般 MCP 操作の前後にも参照できる。[共通 Skill](../../skills/lvk-orchestration/SKILL.md)・[Interaction Editor](interaction-editor.md)
