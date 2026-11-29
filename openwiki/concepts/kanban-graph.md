---
type: concept
title: カンバングラフ
description: Project の Issue 履歴を意味空間と家系図で閲覧する。表示条件、座標、索引、再生成の関係を説明する。
tags: [kanban, graph, issues, embeddings]
verified:
  - by: openwiki/0.9.0
    at: 2026-11-29T08:19:23.984Z
sources:
  - id: openwiki-source-1b4d2dc77c790ecba9cb02b4
    resource: repo://crates/server/src/routes/kanban_graph.rs
  - id: openwiki-source-f6d906575e3214c9bd80dad4
    resource: repo://packages/web-core/src/features/kanban-graph/model/lineageLayout.ts
  - id: openwiki-source-1a046059429a19bdac5c013f
    resource: repo://packages/web-core/src/features/kanban-graph/model/semanticLayout.ts
  - id: openwiki-source-5600aa5276cb54f2050cdaec
    resource: repo://packages/web-core/src/features/kanban-graph/model/useKanbanGraph.ts
  - id: openwiki-source-d9b3af5c92b23af806a2a8b1
    resource: repo://packages/web-core/src/features/kanban-graph/ui/KanbanGraph.tsx
  - id: openwiki-source-e0c2de9e01617a8949b78360
    resource: repo://packages/web-core/src/features/kanban/ui/KanbanContainer.tsx
  - id: openwiki-source-0ad0f63c3eed1e5f4164b0ec
    resource: repo://packages/web-core/src/shared/hooks/useProjectIssueParams.ts
generated: { by: "codex", at: "2026-11-29T08:19:23.984Z" }
---

# カンバングラフ

カンバングラフは、同じ Project の Issue 履歴を閲覧するビューである。Project の切り替えメニューから開き、関連する仕事や過去の判断を探すときに使う。初期の対象にはアーカイブ済み、非表示列、子 Issue も入る。カードから Issue 詳細を開ける。状態や順序を変更するときはボードを使う。[ビューの入口](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)・[Kanban board](kanban-board.md)

## 配置と線

| 表示方式 | 見える情報 |
| --- | --- |
| 意味空間型 | 有効な代表ベクトルを持つ Issue の近傍を UMAP で二次元に配置する。固定 seed と入力順を使い、重なるカードを移す。 |
| 家系図型 | 親 Issue を作成時刻で配置し、子 Issue と記録済みの親子・関連・blocking を線で表示する。索引がない Issue も配置する。 |

サーバーは現行索引の完了済み chunk から Issue ごとの平均ベクトルを求めて正規化する。欠落や異常値で代表ベクトルを作れない Issue は意味空間の配置と家系図の補助線から外れる。登録の完了・chunk 数と、配置に使った有効ベクトル数は別に表示する。既存の検索索引を読み、グラフの座標を DB へ保存しない。[スナップショット](../../crates/server/src/routes/kanban_graph.rs)・[意味空間の配置](../../packages/web-core/src/features/kanban-graph/model/semanticLayout.ts)・[Issue Search](issue-search.md)

家系図の補助線は、外部の明示関係を持たない親 Issue からコサイン距離で最大5件を選ぶ。しきい値は候補の第1四分位を初期値にし、0〜2で線を絞る。明示関係と候補は別の線として扱い、しきい値の変更やパンで座標を再生成しない。補助線は探索の手掛かりであり、時系列や近さは因果の根拠にならない。[家系図の配置](../../packages/web-core/src/features/kanban-graph/model/lineageLayout.ts)・[描画](../../packages/web-core/src/features/kanban-graph/ui/GraphCanvas.tsx)

## 絞り込みと再生成

通常の条件と保存フィルターは既存ボードの条件を使い、対象外のカードと接続線を隠す。条件を外すと元の座標に戻る。現行の保存フィルター結果で対象外になった選択は詳細と URL を解除する。[表示と選択](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)・[保存フィルター](saved-filters.md)

配置は Project・閲覧者・表示方式ごとにブラウザーのメモリに保持する。画面を開き直すたびに現在の閲覧権限と Issue 集合を照合し、削除済みのカードは旧配置からも除く。入力の変化が表示されたら「再生成」を押す。Worker の配置生成と既存ボードの Issue・列・関係の再取得が揃った後に再照合する。軽量な状態取得はベクトルを転送せず、生成要求だけがベクトルを取得する。[更新とキャッシュ](../../packages/web-core/src/features/kanban-graph/model/useKanbanGraph.ts)・[API と認可](../../crates/server/src/routes/kanban_graph.rs)

[Chromium の隔離試験](../../tests/kanban/graph.mjs) は既存ベクトルを使い、旧列と移行済み列、絞り込みと座標、Project 切り替え、既存ボード操作、パンを検証する。実モデルの再推論や外部認証サービスを含む試験は別途必要になる。
