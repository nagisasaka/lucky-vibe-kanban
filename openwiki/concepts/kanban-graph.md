---
type: concept
title: カンバングラフ
description: Project の Issue を起票日でたどる家系図。表示集合、コード履歴による関係、右ペーンの相談を説明する。
tags: [kanban, graph, issues, git-history]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:57:16.058Z
sources:
  - id: openwiki-source-a6f7dceb18535694753f151f
    resource: repo://crates/db/migrations/20261130030000_kanban_code_history_cache.sql
  - id: openwiki-source-bfcf08b9feacd16360e862a4
    resource: repo://crates/executors/src/executors/claude.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-7170f2b799d2e06c4380f9bf
    resource: repo://crates/server/src/routes/graph_consultation.rs
  - id: openwiki-source-1b4d2dc77c790ecba9cb02b4
    resource: repo://crates/server/src/routes/kanban_graph.rs
  - id: openwiki-source-af295148ad0551ea573a1075
    resource: repo://crates/services/src/services/graph_consultation.rs
  - id: openwiki-source-6128ac853294ef1cd994f886
    resource: repo://crates/services/src/services/kanban_code_history/correlate.rs
  - id: openwiki-source-cc85723137747368dc75949f
    resource: repo://crates/services/src/services/kanban_code_history/mod.rs
  - id: openwiki-source-9ff837e8918314463caf4cd3
    resource: repo://crates/services/src/services/kanban_code_history/source.rs
  - id: openwiki-source-f7410fb786e9a362721ca134
    resource: repo://packages/local-web/src/app/navigation/AppNavigation.ts
  - id: openwiki-source-836e84e1482a0c9fd9b1bba1
    resource: repo://packages/web-core/src/features/change-history/ChangeHistory.tsx
  - id: openwiki-source-911af2371eb4b2d7a0353a1a
    resource: repo://packages/web-core/src/features/kanban-graph/model/graphDisplay.ts
  - id: openwiki-source-37048fc551243992aa89820b
    resource: repo://packages/web-core/src/features/kanban-graph/model/graphExploration.ts
  - id: openwiki-source-f6d906575e3214c9bd80dad4
    resource: repo://packages/web-core/src/features/kanban-graph/model/lineageLayout.ts
  - id: openwiki-source-5600aa5276cb54f2050cdaec
    resource: repo://packages/web-core/src/features/kanban-graph/model/useKanbanGraph.ts
  - id: openwiki-source-0df11174275e099b72608902
    resource: repo://packages/web-core/src/features/kanban-graph/ui/GraphCanvas.tsx
  - id: openwiki-source-d9b3af5c92b23af806a2a8b1
    resource: repo://packages/web-core/src/features/kanban-graph/ui/KanbanGraph.tsx
  - id: openwiki-source-e0c2de9e01617a8949b78360
    resource: repo://packages/web-core/src/features/kanban/ui/KanbanContainer.tsx
  - id: openwiki-source-f0616990372eebb94bc69e6f
    resource: repo://packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx
  - id: openwiki-source-885dd847089548e8a75b35be
    resource: repo://packages/web-core/src/pages/kanban/GraphConsultationPanel.tsx
  - id: openwiki-source-4da1fcbefae4945006795406
    resource: repo://packages/web-core/src/pages/kanban/ProjectKanban.tsx
  - id: openwiki-source-49a5ffd0b8f90d68fe8e66c0
    resource: repo://tests/kanban/graph-fixed-statuses.mjs
generated: { by: "codex", at: "2026-12-17T09:57:16.058Z" }
---

# カンバングラフ

カンバングラフは、同じ [Project](project.md) の [Issue](issue.md) を起票日でたどる家系図である。Project のビュー切替から開き、関連した仕事や過去の判断を調べるときに使う。初期の対象にはアーカイブ済み、非表示列、子 Issue が入る。システムタグで識別される Issue は母集団から外れ、その子が対象に残る場合は家系図の起点として表示する。状態や順序は通常のボードで操作する。[対象と明示関係](../../crates/server/src/routes/kanban_graph.rs)・[Kanban board](kanban-board.md)

## 配置と線

横軸は閲覧者のタイムゾーンによる起票日の列で、縦位置は家系のまとまりとカードの間隔で決まる。初期カメラは直近およそ5列を目安に表示する。空の列や余分な縦の隙間を詰めるときも日付の順序と親子関係を保つ。旧版の UMAP とベクトル補助線は廃止された。ベクトルは引き続き [Issue 検索](issue-search.md) に使う。[日付ベースの配置](../../packages/web-core/src/features/kanban-graph/model/lineageLayout.ts)・[初期カメラ](../../packages/web-core/src/features/kanban-graph/model/graphDisplay.ts)

| 線 | 表示の根拠 |
| --- | --- |
| 親子・関連・ブロック | Issue の記録済み関係。必要な外部線を家系の起点に集約し、詳細に実端点と種類を残す |
| コード変更 | 実 Issue の端点を結ぶ。比較元の blame、同じ旧 blob 上の変更範囲の重なり、同一 Repository のパスを根拠にする |

全体表示は明示関係を表示する。周辺・検索・選出集合では、集合内に両端があるコード線も表示する。コード線の色と太さは根拠の種類や関連する行数を示し、着目 Issue から出る一方向の blame は琥珀色になる。線は探索の手掛かりであり、仕事の意図や因果は仕様と履歴から確認する。[端点と描画](../../packages/web-core/src/features/kanban-graph/ui/KanbanGraph.tsx)・[線のスタイル](../../packages/web-core/src/features/kanban-graph/model/codeEdgeStyle.ts)

### コード履歴の生成

コード履歴は統合済みの固定 source と Git の到達性を照合し、未統合の Workspace や [Change Manifest](change-manifest.md) からも利用できる差分を拾う。同じ Issue の複数の成果を保持し、採用済みと暫定分の重複を避ける。比較には Repository ID、固定した base/source、旧 blob や比較元の行範囲を使う。帰属や比較ができない場合もカードと明示線を閲覧できる。[履歴の解決](../../crates/services/src/services/kanban_code_history/source.rs)・[関係候補と強さ](../../crates/services/src/services/kanban_code_history/correlate.rs)

コード履歴は閲覧の初回、定期ポーリング、設定からの再生成でバックグラウンド更新する。SQLite は固定 Git 事実の diff と blame を再利用できるよう保存する。返す前回の結果は現在の母集団へ絞る。取得状態と、不明・部分的・変更なしの区別はスナップショットに含める。カードを開く操作は生成済みの関係から集合を計算する。[背景生成と取得状態](../../crates/services/src/services/kanban_code_history/mod.rs)・[キャッシュ](../../crates/db/migrations/20261130030000_kanban_code_history_cache.sql)

## 絞り込みと再生成

全体図でカードを開くと、直接の親子・関連・ブロックと生成済みコード関係を集める。直接の相手がなければ全体図のまま詳細を開く。最初に定めた集合の中では、詳細を切り替えても集合、配置とカメラを保つ。初回の周辺表示では右ペーンの幅が落ち着いてから一度カメラを合わせる。背景で集合を解除するときは、最後に着目したカードの画面位置と倍率を保つ。[周辺探索](../../packages/web-core/src/features/kanban-graph/model/graphExploration.ts)・[カメラ](../../packages/web-core/src/features/kanban-graph/ui/GraphCanvas.tsx)

検索と、URL の `issues` による選出集合で絞り込める。結果のある日付列を詰め、条件が確定した時点で結果を画面に合わせる。確定した集合から外れた詳細は URL とともに解除する。[選択と表示](../../packages/web-core/src/features/kanban-graph/ui/KanbanGraph.tsx)・[選出 URL](issue-search.md#mcp-から検索する)

グラフの着目先や絞り込んだ Issue 集合を[変更履歴](change-manifest.md#project-の変更履歴)へ渡せる。変更履歴からは該当する Issue 集合をグラフに表示できる。通常のビュー切替で戻るときは、同じ Project と閲覧者の直前の検索と表示を復元する。[集合の選択](../../packages/web-core/src/features/kanban-graph/ui/KanbanGraph.tsx)・[ビュー切替](../../packages/local-web/src/app/navigation/AppNavigation.ts)

配置は Project、閲覧者、タイムゾーン、グラフ revision に基づいてブラウザーのメモリに保持する。再訪時は権限と Issue 集合を照合してから表示する。配置生成時は Worker と並行してボードの Issue・列・関係を再取得する。一時的な更新失敗では同じ訪問で確認済みの表示を保ち、拒否された場合は閉じる。手動のコード履歴再生成は Project 設定の「カンバングラフ」にある。[更新とキャッシュ](../../packages/web-core/src/features/kanban-graph/model/useKanbanGraph.ts)・[設定入口](../../packages/web-core/src/shared/dialogs/settings/settings/RemoteProjectsSettingsSection.tsx)

## 右ペーンで相談する

1. 右ペーンを開いて「会話」を選ぶ。対象の集合名と件数を確認する。対象には画面外のカードも入り、明示的な空集合は空のまま扱う。
2. 質問を送る。Project の Git 作業先が設定されている場合、初回は通常の「プロジェクト相談」Issue とリンク済み [Workspace](workspace.md) を用意する。表示や選択だけの操作では Run が始まらない。作業先を求められたら Project 設定で Repository と対象 branch を指定して送信し直す。
3. 相談は REVIEW で実行し、通常の [Session](session.md) に残す。「詳細」と「会話」を切り替えても会話は続く。話題を分けるには新しい会話を使い、「Workspace で開く」で同じ Session に移る。対象内の通常 Issue リンクは会話を開いたままグラフに表示できる。

送信時には、集合と着目先、条件、関係、取得状態、各 Issue の現在の仕様版、利用できる Manifest の参照と Repository の基準 revision を収集する。サーバーは現在の対象集合と権限を照合し、質問の資料を Workspace 内に固定する。集合の全 ID を資料ファイルに保持する。Run には入力原文と資料 ID を別々に保存し、起動時に相談専用の developer 指示へ資料参照を組み込む。後から表示条件を変えても送信済み質問の資料は変わらない。Claude Code では `/` で始まる質問を送信時だけ引用し、履歴には元の質問を残す。[相談画面](../../packages/web-core/src/pages/kanban/GraphConsultationPanel.tsx)・[準備と記録](../../crates/server/src/routes/graph_consultation.rs)

相談先は Issue のメタデータに保持した識別子で再利用する。相談 Issue がアーカイブ済みなら復帰が必要で、保存された Workspace が解除・削除された場合はその状態を確認する。相談中の追入力はキューで送信時の対象を準備する。[相談先と受付](../../crates/server/src/routes/graph_consultation.rs)・[相談キュー](../../packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx)

グラフ相談の専用 Issue は作成時に順位 `0` を指定する。Web や MCP からの通常起票の順位は[列内の手動順](project-and-issue.md#列内の手動順)を参照する。[相談先の作成](../../crates/server/src/routes/graph_consultation.rs)

[履歴の試験](../../crates/services/src/services/kanban_code_history/tests.rs)は固定 Git 根拠の再利用と隔離履歴を扱い、[相談 API 試験](../../tests/kanban/graph-consultation.mjs)は隔離 DB で相談先と文脈の準備を扱う。[ブラウザー回帰](../../tests/kanban/graph.mjs)は障害時の認可と通常の検索・削除・再訪を別のコンテキストで検査する。実モデルの回答品質と大規模運用時の応答性は別途確認する。
