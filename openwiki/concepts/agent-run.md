---
type: concept
title: Agent Run
description: Session 内の実行依頼と試行、状態の関係。
tags: [agent-run, session, lifecycle]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-13T14:39:26.701Z
sources:
  - id: openwiki-source-5c693a62e6ccf09ccb60592f
    resource: repo://crates/db/src/models/agent_runtime_kanban.rs
  - id: openwiki-source-d20a82e2192a07c687b838cb
    resource: repo://crates/db/src/models/agent_runtime.rs
  - id: openwiki-source-bfcf08b9feacd16360e862a4
    resource: repo://crates/executors/src/executors/claude.rs
  - id: openwiki-source-22b82518475034ade38104e6
    resource: repo://crates/executors/src/executors/codex.rs
  - id: openwiki-source-6338a80cf4d90c0032b8e4db
    resource: repo://crates/executors/src/executors/codex/slash_commands.rs
  - id: openwiki-source-a927dbd765c8b6113bb5a32f
    resource: repo://crates/executors/src/goal.rs
  - id: openwiki-source-1a19abe716ab0ea22c6fccd3
    resource: repo://crates/executors/src/instruction_delivery.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-8a84890d0ca9e2d7a26015b7
    resource: repo://crates/server/src/remote_mcp/run_evidence.rs
  - id: openwiki-source-eb32bd5746ca9a785ba1b6b5
    resource: repo://crates/server/src/remote_mcp/run_input.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-b8d968c49ef2f35fc1a18cce
    resource: repo://crates/server/src/remote_mcp/runtime_write.rs
  - id: openwiki-source-09ada4fdc0507a13f9c42776
    resource: repo://crates/server/src/routes/issue_goal.rs
  - id: openwiki-source-a74a882889154c2549e88f41
    resource: repo://crates/server/src/routes/sessions/executor_config.rs
  - id: openwiki-source-2b4c7ad36a9b595e1991b189
    resource: repo://crates/server/src/routes/sessions/review.rs
  - id: openwiki-source-bdb4dae5722fe76ec5e44001
    resource: repo://crates/server/src/routes/workspaces/create.rs
  - id: openwiki-source-7151ac14cb4570c5c04781dd
    resource: repo://crates/services/src/services/agent_runtime.rs
  - id: openwiki-source-379c8cd3e1e9932f9adda9ee
    resource: repo://crates/services/src/services/container.rs
  - id: openwiki-source-75b25962603e9daf745294b0
    resource: repo://packages/web-core/src/features/create-mode/model/useCreateModeState.ts
  - id: openwiki-source-f0616990372eebb94bc69e6f
    resource: repo://packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx
  - id: openwiki-source-649882ab70d5bba1d79459a5
    resource: repo://packages/web-core/src/shared/components/CreateChatBoxContainer.tsx
  - id: openwiki-source-f2fdb07edb2a73ea40538a98
    resource: repo://packages/web-core/src/shared/components/ModelSelectorContainer.tsx
  - id: openwiki-source-bfcca8eb0acec96215c9bf83
    resource: repo://packages/web-core/src/shared/lib/executorOverrides.ts
  - id: openwiki-source-f66eb76c24833219ccd50c84
    resource: repo://packages/web-core/src/shared/lib/modelSelector.ts
  - id: openwiki-source-630402d061002575990cdcf9
    resource: repo://tests/review-mode/review.spec.ts
  - id: openwiki-source-540291fed63f1f0f52cb1e86
    resource: repo://tests/run-selection/demand.spec.ts
generated: { by: "codex", at: "2026-12-13T14:39:26.701Z" }
---

# Agent Run

Agent Run は [Session](session.md) 内の一つの実行依頼である。実行を追跡し、再試行や終了を判断するときに読む。Run と実プロセスの寿命は同じではない。[操作の段階](../quickstart.md#操作の段階)

Run の各試行は Attempt として識別される。Retry は同じ Run の新しい試行であり、Follow-up は同じ Session の新しい Run である。過去 Run の実効モードが未記録なら、その状態を保ち、明示モードを指定した新しい Run を開始する。[Retry の判定](../../crates/db/src/models/agent_runtime.rs)Resume と Restart の違いや要求 ID の扱いは [Session と Agent Run](session-and-agent-run.md) を参照する。

Run は待機、起動、実行、入力・承認待ち、取消を経て終端状態に至る。終端表示だけでは実プロセスの終了や成果の統合を証明しない。永続イベント、監査と回復の経路は [Agent Runtime](../architecture/agent-runtime.md) にある。

[状態契約](../../crates/executors/src/runtime/contracts.rs)・[永続モデル](../../crates/db/src/models/agent_runtime.rs)

## TODO の調査と実装への引き渡し

[TODO 列](column.md) の Issue で新しく開始できるのは REVIEW である。初回 Workspace や継続 Run の受付では継承と上書きを解決し、保存した実効モードを遅延起動の直前にも照合する。待機中に Issue を TODO へ戻した場合、待機していた実装 Run は起動しない。プロセスホストも保存済みモードで起動する。[Run の受付と起動](../../crates/db/src/models/agent_runtime.rs)・[ホストへの引き渡し](../../crates/local-deployment/src/agent_run_port.rs)

TODO から始めた REVIEW は、プロセスの実開始で一時的に In Progress へ移動する。その間も新規開始は REVIEW に限る。関連する最後の非終端 REVIEW が終了するかリンクが解除されると TODO へ戻る。明示的な手動列変更を優先する。UI は保存済みの列ポリシーを読み、関連情報が不明な間も表示と送信を REVIEW に揃える。[列の入場と復帰](../../crates/db/src/models/agent_runtime_kanban.rs)・[UI のポリシー](../../packages/web-core/src/shared/hooks/useIssueRunPolicy.ts)

Codex と Claude Code の REVIEW は、その Run の調査と報告を指示する。Claude 専用レビューでモードを省略すると REVIEW になり、CODE などの矛盾する指定は拒否される。[Claude のプロンプト](../../crates/executors/src/executors/claude.rs)・[専用レビューの受付](../../crates/server/src/routes/sessions/review.rs)

実装へ移るときは Issue を Ready 等に置き、CODE または Codex GOAL を明示して今回の実装指示を送る。同じ Session を継続できる。以前の別モードに属する LVK の一時指示は、[実効モードの宣言](../architecture/agent-runtime.md#承認と指示配送)で失効する。Issue の範囲と有効な制約は引き続き適用する。列の自動更新規則は [Board の状態と実行](project-and-issue.md#board-の状態と実行) にある。

## 実行モードと PLAN の完了

| モード | 目的 | 対応 |
| --- | --- | --- |
| REVIEW | 調査・分析と報告 | Codex Default、Claude Code |
| PLAN | 現行コードを調べて実装計画を作る | Codex ネイティブ Plan |
| CODE | 実装と検証 | Codex Default、Claude Code |
| GOAL | 指定目標に向けて自律的に実装・検証する | Codex ネイティブ Goal |

PLAN は計画を成果として Run を終える。途中の構造化質問は既存の質問 UI または MCP で回答し、同じ PLAN Run を続ける。計画は会話履歴と [MCP の計画取得](../integrations/remote-access.md#保存済みの-run-成果を取得する)で読める。再検討は PLAN、実装は CODE または GOAL を明示した後続 Run で開始する。[実効モード](../../crates/executors/src/profile.rs)・[PLAN のブラウザー fixture](../../tests/review-mode/review.spec.ts)

## 現行 Issue を参照する初回 Goal

Codex Goal の最初の Run は、[Issue](issue.md) に保存されている合意済みの仕様を作業の正本として参照する。標準の objective は実装・検証・結果報告を求め、受付時の Project、Issue、版 ID と revision を含む。実行時は stdio MCP の `get_issue` から現行仕様の本文と受入条件を全ページ読み、合意済みのステアリングで仕様が変わった場合は再取得する。版 ID は受付時の記録として残る。全文を取得できない場合は作業を止め、阻害要因を報告する。[Goal の組み立て](../../crates/server/src/routes/issue_goal.rs)

Issue から作った下書きで自動入力を編集せず Goal を選ぶと、現行 Issue を使う。編集した文面は明示指示として扱う。入力元を記録していない旧下書きでは、入力を編集するか「現行 Issue で Goal を開始」を選ぶ。MCP 側の明示指定は [新規 Workspace の起動](../integrations/remote-access.md#初回-run-のモデルと推論深さ) を参照する。[作成画面](../../packages/web-core/src/shared/components/CreateChatBoxContainer.tsx)

4,000 Unicode 文字の上限は、明示指示に Issue 参照と設定由来の追記などを合わせた最終 objective に適用する。新規 Workspace の受付は起動前に上限を検査する。[受付](../../crates/server/src/routes/workspaces/create.rs)・[Codex の文字数検証](../../crates/executors/src/goal.rs)

手動の `/goal <objective>` は送信する Objective を受付と起動で検証する。不正な Objective は provider 接続や既存 Goal の一時停止より前に拒否する。有効な置換では旧 Goal を一時停止してから thread を再開するため、その後の provider 障害で旧 Goal が一時停止のまま残り得る。[受付](../../crates/executors/src/executors/provider_adapter.rs)・[手動 Goal の起動](../../crates/executors/src/executors/codex/slash_commands.rs)

## Goal の実行構成

Codex の GOAL では、合意済みの Issue 仕様が作業範囲を、Objective が達成目標を、LVK の GOAL 方針が実行構成の選び方を定める。標準 Objective と明示 Objective のどちらでも方針は [developer 指示として別に配送](../architecture/agent-runtime.md#承認と指示配送)されるため、Objective の 4,000 文字枠を消費しない。

メインエージェントは直接作業、同じ [Workspace](workspace.md) 内のネイティブ subagent、担当 subagent による stdio MCP 経由の子 Issue と別 Workspace への委任、それらの組み合わせから実行構成を選ぶ。四方式は対等で、作業の結合度、独立して受け入れられる成果、時間・計算資源・調整や統合検証の総コスト、進捗の可視性、介入、レビュー、履歴の価値を比べる。人間の制約、合意範囲、Objective、権限、実効設定が優先する。[GOAL 方針](../../crates/executors/src/instruction_delivery.rs)

分担する場合は、担当内と全体の受入条件を明確にし、共有部分の契約と編集を調整する。別 Workspace に委任する担当 subagent は、子 Issue の仕様・起票または再利用から、実行の追跡、質問、レビュー、修正、再検証、受入れまでを担う。親の合意範囲内で実装を委任する許可があるときは Ready を使い、範囲外の作業は承認に向けた提案に留める。メインは成果の集約と Goal 全体の受入検証を担い、根拠と未確認事項を報告する。[GOAL 方針](../../crates/executors/src/instruction_delivery.rs)・[TODO と Ready](coordinating-ai.md#todo-と-ready-から着手する)

### ネイティブ subagent の並列設定

| 設定 | Codex への反映 |
| --- | --- |
| Auto（未指定） | 有効化と上限は Codex の設定に委ねる |
| Off（0） | ネイティブ subagent を無効にする |
| Maximum（正の整数） | メインを除くネイティブ subagent の同時実行数を指定する |

`goal_max_concurrent_agents` はネイティブ subagent に適用される。許可済みの別 Workspace 委任には LVK の実行枠と委任先の設定が適用される。並列作業全般や別 Workspace 起動を制限する明示指示は、どの方式を選ぶ場合も守る。MCP の Session 設定は保存値を返す。対象 Workspace の対応能力まで調べる場合は `include_capabilities: true` を指定する。provider が採用した実効値は実行時の観測で確認する。[並列設定](../../crates/executors/src/executors/codex.rs)・[Objective への制約付加](../../crates/executors/src/goal.rs)・[remote MCP の設定読取](../../crates/server/src/remote_mcp/runtime_read.rs)

## 保存済みの成果と子の観測

MCP の `get_run_result` は `run_id` だけで保存成果を読み取る。既定では PLAN の保存済み計画、それ以外のモードでは最終応答を返す。Run の成否と本文の保存状態は別々に確認できる。手順は [外部 MCP の成果取得](../integrations/remote-access.md#保存済みの-run-成果を取得する)を参照する。[成果の解決](../../crates/server/src/remote_mcp/runtime_read.rs)

Codex の子の要約は、最新 Attempt に保存された活動から子の数と観測時刻を集計する。全観測子の最新の明示状態が終端で、終端時刻がそろう場合に終了時刻を返す。観測の欠落や不完全な記録があり得るため、現在動作中かどうかを判断するときは実行状態を別途確認する。[子の集計](../../crates/server/src/remote_mcp/run_evidence.rs)

`section` を省略した `get_run` は Run の状態、構造化された Goal、エラー、子の活動や最新 Attempt のトークン観測を返す。コンテキスト占有と累計の意味は [Run の使用量とプロバイダーの利用枠](../integrations/remote-access.md#run-の使用量とプロバイダーの利用枠)を参照する。

## 実行中の Run への追加入力

ステアリングは現在実行中の Codex Run へ追加指示を送る。入力欄は Run の投影が current で status が running のとき、受付時に確定して Run 一覧に返された実効モードを使って判定する。同じ [Session](session.md) の Goal が完了した後でも、後続の CODE Run はその Run ID を宛先にできる。[Run の実効モード](../../crates/services/src/services/agent_runtime.rs)・[入力欄](../../packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx)

入力欄の使用量は最新 attempt の [usage snapshot](../architecture/agent-runtime.md#監査と表示の経路) を表示する。現在の Run が Goal の場合は Goal が active のときにステアリングできる。実効モードが欠けた旧レコードでは、Goal があれば同じ状態制約を使う。キューは終了後の指示を明示的に登録する操作で、配信を拒否されたステアリングから自動登録されることはない。[配送先とキュー](../../packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx)

## 次の Run の設定を読む・変更する

実行前は変更したい項目だけを指定する。開始済み Run の調査では、その Run の状態と Attempt 番号を確認してから設定画面の表示と照合する。

入力欄のモデル・推論深さ・Codex の承認表示は、継承した値と今回の明示上書きを分ける。継承値は通常色、継承値と異なる明示上書きはその項目だけアクセント色で表示する。ツールチップとアクセシブル名にも出典を付ける。表示した値を見ただけでは Run の明示 override に変換しない。[入力欄](../../packages/web-core/src/shared/components/ModelSelectorContainer.tsx)・[送信値の解決](../../packages/web-core/src/shared/lib/executorOverrides.ts)

| 表示 | 意味 |
| --- | --- |
| 継承: プリセットの明示設定 | 選択した profile の値を表示している |
| 継承: 設定済みの値／プロバイダーの既定値 | 読み取りで解決した次 Run の設定または provider 既定値であり、実行後の観測値ではない |
| 明示上書き | その項目について継承値と異なる値を選んでいる |
| 未確認 | 安全に値を解決できていない。候補一覧から実行値を推測しない |
| 非対応 | provider が推論深さ非対応と確認したモデル。入力欄の推論深さ表示を隠す。候補の取得失敗や空配列だけでは非対応としない |

継承値と同じ値を選ぶと、その項目の override を外す。「上書きを解除」は上書きがある場合だけ表示する。モデルを別のものへ変えると古い推論深さを解除する。同じ実効モデルの冗長な override だけを外す場合は、独立した明示の推論深さを保持する。[選択処理](../../packages/web-core/src/shared/components/ModelSelectorContainer.tsx)・[変更の合成](../../packages/web-core/src/shared/lib/executorOverrides.ts)

再開 Session でも discovery が解決した次 Run のモデル・推論深さを表示する。承認は再開後の実値を確認していないため、discovery の承認値を隠す。解決できない項目は未確認のまま表示し、他の取得済み項目を消さない。空の native 設定だけを理由にモデルの設定を必須にするものではない。Codex と Claude の解決方法や承認の境界は [provider の設定](../integrations/agent-providers.md#run-の継承値と承認)を参照する。

Claude で継承モデルと異なるモデルを明示選択すると、そのモデルだけを追加照会する。候補一覧を開くだけでは候補ごとの照会を始めない。取得中は未解決の推論深さに loading を表示し、失敗時は未確認とする。解除や別モデルへの変更後に旧応答が到着しても、現在の選択へ適用しない。[選択時照会の回帰](../../tests/run-selection/demand.spec.ts)

[Run-selection ブラウザ fixture](../../tests/run-selection/selection.spec.ts)と[選択単体試験](../../packages/web-core/src/shared/lib/modelSelector.test.ts)は表示・送信分離、同値解除、モデル変更、未確認と非対応を検証する。fixture は実 provider の応答や通常／Goal の end-to-end 成功を証明しない。

[ステアリングのブラウザー試験](../../tests/review-mode/review.spec.ts) は同じ Session 内の配送に加え、長文 Issue の版切替、下書き復旧、Goal の文字数境界と添付配置を扱う。Codex の応答にはオフライン fixture を使う。
