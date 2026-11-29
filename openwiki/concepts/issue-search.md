---
type: concept
title: Issue 検索
description: MCP で盤面の一覧と過去の判断の探索を使い分ける。キーワード・意味検索の入力、索引の同期と復旧を扱う。
tags: [issue, search, mcp, fts5, embedding]
verified:
  - by: openwiki/0.9.0
    at: 2026-11-29T02:55:02.126Z
sources:
  - id: openwiki-source-c1c301b3f33d24b1a6f25966
    resource: repo://crates/api-types/src/issue_search_mcp.rs
  - id: openwiki-source-2a4953612d25c7be2b4903e6
    resource: repo://crates/db/migrations/20261127000000_issue_search_fts.sql
  - id: openwiki-source-847ad045cf62f1a06e40cc3a
    resource: repo://crates/db/migrations/20261127000001_issue_embeddings.sql
  - id: openwiki-source-527fb08f80348ec060276d40
    resource: repo://crates/db/src/issue_embedding.rs
  - id: openwiki-source-2539d3f6aace4cdb79bb6f64
    resource: repo://crates/db/src/issue_search.rs
  - id: openwiki-source-aad1993d3d42d98d7814db89
    resource: repo://crates/server/src/issue_embedding.rs
  - id: openwiki-source-deff5e2ff51a6dd28b3276e6
    resource: repo://crates/server/src/issue_embedding/model.rs
  - id: openwiki-source-a13fe4db1eee073d0a7e2c4d
    resource: repo://crates/server/src/main.rs
  - id: openwiki-source-ecab3f77a6fc6483a134391f
    resource: repo://crates/server/src/remote_mcp/issue_search.rs
  - id: openwiki-source-ccbefbdb32b7223afc06bb2b
    resource: repo://crates/server/src/remote_mcp/read.rs
  - id: openwiki-source-ab70a43b3f61734a8322478b
    resource: repo://crates/server/src/remote_mcp/stdio.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-a0ad9c975b45ca6bfcf6a073
    resource: repo://crates/server/src/routes/vector_search.rs
  - id: openwiki-source-7c060c65ce0a2223abcd1f12
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/VectorSearchSettingsSection.tsx
generated: { by: "codex", at: "2026-11-29T02:55:02.126Z" }
---

# Issue 検索

[Issue](issue.md) の一覧は現在の盤面を把握するために使う。検索は現在のタイトルと選択中の本文から、アーカイブ済みの判断や関連する作業も見つけるために使う。検索で見つけた候補の本文は `get_issue` で読む。[検索の実装](../../crates/server/src/remote_mcp/issue_search.rs)・[操作の段階](../quickstart.md#操作の段階)

## MCP から検索する

| 呼び出し | 使い方 | 既定の `archived` |
| --- | --- | --- |
| `list_issues` | Project 内で状態、優先度、担当者、タグなどの機械条件に合う Issue を一覧する | `false` |
| `search_issues` の `keyword` | `keywords` の連続した部分一致を探す。複数語は既定で AND、`operator: "or"` で OR にする | `"all"` |
| `search_issues` の `semantic` | 空でない `query` で意味の近い Issue を探す。上限は特殊トークン込みで 2048 トークン | `"all"` |

`archived: true` はアーカイブ済みだけ、`false` は未アーカイブだけ、`"all"` は両方を対象とする。remote MCP は Project ID と対象 Project への読み取り権限を使い、stdio MCP は連携 Workspace の Project を既定にできる。両者は同じ検索処理を通る。キーワードは NFC 正規化と小文字化後に各語が 2 コードポイント以上必要で、空白・記号も文字として扱う。短すぎる語が一つでもあれば呼び出し全体が失敗する。全角と半角は区別する。[入力型](../../crates/api-types/src/issue_search_mcp.rs)・[stdio 経路](../../crates/server/src/remote_mcp/stdio.rs)

機械条件は AND で結合する。`simple_id` は大文字小文字を区別しない完全一致、`status` は UUID または同様に完全一致する名前で指定する。`priority`、`parent_issue_id`、`assignee_user_id`、`tag_id` と `tag_name` も指定できる。タグ ID とタグ名を併用するときは同じタグを選ぶ。旧 `list_issues` の文字列検索は、必要なら `archived: false` を明示した `search_issues` の `keyword` へ移す。[入力型](../../crates/api-types/src/issue_search_mcp.rs)・[旧呼び出しからの移行案内](../../plugins/lvk/skills/lvk-work/references/issue-discovery.md)

一覧と検索は既定 50 件、最大 200 件を返す。同じ Project・条件・検索モード・入力で `next_cursor` を続けて使う。一覧とキーワードは作成時刻と Issue ID の降順、意味検索はコサイン距離と Issue ID の昇順で並ぶ。件数は cursor 適用前の一致件数であり、検索の `coverage` は機械条件とアーカイブ範囲で絞った母集団のうち有効な索引を持つ件数を示す。件数と結果はページ内で同じ SQLite スナップショットから取得し、次ページは取得時点の状態を読む。[ページングと集計](../../crates/server/src/remote_mcp/issue_search.rs)

`coverage.complete` が偽なら索引済み部分だけの結果であり、0 件で判断を終えず索引状態を調べる。`complete` が真でも、意味上の関連性は候補の本文を確認して判断する。

## 索引の同期と復旧

キーワード索引は正規化した隣接 2 文字を ASCII トークンへ変換し、タイトルと本文を別々の FTS5 列に登録する。フレーズ照合が各列の中の連続一致を保証する。FTS5 の行 ID は Issue UUID に対応する永続整数キーで、削除時はキーが失われる前に索引行を削除する。[変換と同期](../../crates/db/src/issue_search.rs)・[FTS5 migration](../../crates/db/migrations/20261127000000_issue_search_fts.sql)

通常の作成や本文変更は同一トランザクションでキーワード索引を同期する。DB トリガーはタイトル・本文の実変更時に古い FTS 行とベクトルを無効化する。FTS のバックフィルは起動時・更新通知時・定期走査で未索引を拾い、書き込み前に現在の内容とキーを照合する。ベクトル推論が止まっても FTS の同期と補完は続く。[通知と補完](../../crates/db/src/issue_search.rs)・[ベクトル migration](../../crates/db/migrations/20261127000001_issue_embeddings.sql)・[起動](../../crates/server/src/main.rs)

意味検索はローカルの Granite モデルでクエリをベクトル化する。長文の索引はタイトルを添えた重なりのある分割で作る。現在のモデルで索引済みの Issue について、絞り込み後の全文分割の最小コサイン距離を Issue の距離とする。保存時は推論前に読んだ内容を再照合し、全分割を同時に確定する。モデルの初期化失敗時は意味検索が利用不可を返し、一覧とキーワード検索は継続する。[モデル入力](../../crates/server/src/issue_embedding/model.rs)・[推論と保存](../../crates/server/src/issue_embedding.rs)・[集合と距離](../../crates/server/src/remote_mcp/issue_search.rs)

全 Project のベクトル索引の進捗確認と再生成はシステム設定の「ベクトル検索」を使う。パッケージ不備や初期化失敗時はログを確認し、配布物を修復して再起動する。物理バックアップの検証は[サーバー運用](../operations/server-container.md#整合backupと独立復元)を参照する。[設定登録](../../packages/web-core/src/shared/dialogs/settings/settings/settingsRegistry.tsx)・[状態 API](../../crates/server/src/routes/vector_search.rs)

[FTS テスト](../../crates/db/src/issue_search/tests.rs)と[MCP テスト](../../crates/server/src/remote_mcp/issue_search/tests.rs)は移行・同期と検索契約の回帰を検査する。実配布イメージの推論や外部アカウントの動作は別途検証する。
