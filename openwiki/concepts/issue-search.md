---
type: concept
title: Issue 検索
description: MCP で盤面の一覧と過去の判断の探索を使い分ける。キーワード・意味検索の入力、索引の同期と復旧を扱う。
tags: [issue, search, mcp, fts5, embedding]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-13T10:51:04.997Z
sources:
  - id: openwiki-source-c1c301b3f33d24b1a6f25966
    resource: repo://crates/api-types/src/issue_search_mcp.rs
  - id: openwiki-source-2a4953612d25c7be2b4903e6
    resource: repo://crates/db/migrations/20261127000000_issue_search_fts.sql
  - id: openwiki-source-11f30d7cf467a4683969bf92
    resource: repo://crates/db/migrations/20261203000000_issue_acceptance_records.sql
  - id: openwiki-source-527fb08f80348ec060276d40
    resource: repo://crates/db/src/issue_embedding.rs
  - id: openwiki-source-2539d3f6aace4cdb79bb6f64
    resource: repo://crates/db/src/issue_search.rs
  - id: openwiki-source-7b198a3d484dee341fe67f44
    resource: repo://crates/server/Cargo.toml
  - id: openwiki-source-deff5e2ff51a6dd28b3276e6
    resource: repo://crates/server/src/issue_embedding/model.rs
  - id: openwiki-source-ecab3f77a6fc6483a134391f
    resource: repo://crates/server/src/remote_mcp/issue_search.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-ccbefbdb32b7223afc06bb2b
    resource: repo://crates/server/src/remote_mcp/read.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-a0ad9c975b45ca6bfcf6a073
    resource: repo://crates/server/src/routes/vector_search.rs
  - id: openwiki-source-7c060c65ce0a2223abcd1f12
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/VectorSearchSettingsSection.tsx
generated: { by: "codex", at: "2026-12-13T20:09:47.865Z" }
---

# Issue 検索

[Issue](issue.md) の一覧は現在の盤面を把握するために使う。キーワード検索はタイトルと最大番号の現在版に保存した本文・受入条件・受入結果を探す。意味検索は現在のコメントも対象にし、アーカイブ済みの判断や関連する作業を見つけるために使う。候補の仕様は `get_issue` で読む。受入結果を読むときは `section=acceptance_result` を指定する。[検索の実装](../../crates/server/src/remote_mcp/issue_search.rs)・[操作の段階](../quickstart.md#操作の段階)

## MCP から検索する

| 呼び出し | 使い方 | 既定の `archived` |
| --- | --- | --- |
| `list_issues` | Project 内で状態、優先度、担当者、タグなどの機械条件に合う Issue を一覧する | `false` |
| `search_issues` の `keyword` | `keywords` の連続した部分一致を探す。複数語は既定で AND、`operator: "or"` で OR にする | `"all"` |
| `search_issues` の `semantic` | 空でない `query` で意味の近い Issue を探す。上限は特殊トークン込みで 2048 トークン | `"all"` |

`archived: true` はアーカイブ済みだけ、`false` は未アーカイブだけ、`"all"` は両方を対象とする。remote と stdio は共通の検索処理で対象 Project の読み取り権限を検査する。キーワードは NFC 正規化と小文字化後に各語が 2 コードポイント以上必要で、空白・記号も文字として扱う。短すぎる語が一つでもあれば呼び出し全体が失敗する。全角と半角は区別する。[入力](../../crates/server/src/remote_mcp/board_input.rs)・[検索](../../crates/server/src/remote_mcp/issue_search.rs)

<!-- openwiki: broken internal link [../../plugins/lvk/skills/lvk-work/references/issue-discovery.md] file "../../plugins/lvk/skills/lvk-work/references/issue-discovery.md" does not exist. Fix the href or restore the target, then delete this comment. -->
機械条件は AND で結合する。`simple_id` は大文字小文字を区別しない完全一致、`status` は UUID または同様に完全一致する名前で指定する。`priority`、`parent_issue_id`、`assignee_user_id`、`tag_id` と `tag_name` も指定できる。タグ ID とタグ名を併用するときは同じタグを選ぶ。旧 `list_issues` の文字列検索は、必要なら `archived: false` を明示した `search_issues` の `keyword` へ移す。[入力型](../../crates/server/src/remote_mcp/board_input.rs)・[旧呼び出しからの移行案内](../../plugins/lvk/skills/lvk-work/references/issue-discovery.md)

一覧と検索の `limit` は既定50件で、200件を超える正の整数は200件に丸める。0などの不正なページサイズは拒否する。同じ Project・条件・検索モード・入力で `next_cursor` を続けて使う。一覧とキーワードは作成時刻と Issue ID の降順、意味検索はコサイン距離と Issue ID の昇順で並ぶ。件数は cursor 適用前の一致件数であり、検索の `coverage` は機械条件とアーカイブ範囲で絞った母集団のうち有効な索引を持つ件数を示す。件数と結果はページ内で同じ SQLite スナップショットから取得し、次ページは取得時点の状態を読む。[ページングと集計](../../crates/server/src/remote_mcp/issue_search.rs)

`coverage.complete` が偽なら索引済み部分だけの結果であり、0 件で判断を終えず索引状態を調べる。`complete` が真でも、意味上の関連性は候補の本文を確認して判断する。

## 索引の同期と復旧

キーワード索引は正規化した隣接 2 文字を ASCII トークンへ変換し、タイトルと現在版を別々の FTS5 列に登録する。現在版の本文・条件・結果には境界を入れ、同じフレーズが欄をまたいで一致することを防ぐ。FTS5 の行 ID は Issue UUID に対応する永続整数キーで、削除時はキーが失われる前に索引行を削除する。[変換と同期](../../crates/db/src/issue_search.rs)・[FTS5 migration](../../crates/db/migrations/20261127000000_issue_search_fts.sql)

通常の作成や現在版の変更ではキーワード索引を同じトランザクションで同期する。DB トリガーはタイトル・本文・条件・結果の変更や版切替で古い FTS 行を無効化し、起動時・更新通知・定期走査で未索引分を補完する。FTS はベクトル推論と独立して動く。[通知と補完](../../crates/db/src/issue_search.rs)・[起動](../../crates/server/src/main.rs)

意味検索はローカルの Granite モデルを使う。タイトル、現在版の仕様（本文と条件）、現在版の受入結果、現在の各コメントを別々に分割し、各 chunk に出典を付ける。機械条件で絞った母集団のうち、現行の fingerprint と完了状態を満たす Issue を比較する。各 Issue について最小コサイン距離の chunk を採り、`match_source` に`title`、`specification` の版 ID、`acceptance_result` の版 ID、または `comment` の ID を返す。結果由来なら `get_issue_version` の `section=acceptance_result` で照合する。[索引入力](../../crates/db/src/issue_embedding.rs)・[集合、距離と出典](../../crates/server/src/remote_mcp/issue_search.rs)

LVK はローカルの ONNX Runtime (ORT) セッションを保持し、推論のたびに CPU arena の縮小を要求する。長文の処理で増えた一時領域をセッションの生存中に解放できるようにするための設定である。旧 fastembed 経路は比較テストで使う。[推論の実装](../../crates/server/src/issue_embedding/model.rs)・[採用時の意図](../../docs/changes/2026-12-09-LOCAL-677-369c570d.md)

動的量子化の結果が同じバッチの別入力に左右されないよう、索引もクエリも 1 入力ずつ推論する。`last_hidden_state` の先頭トークンを L2 正規化して 384 次元の float32 ベクトルを得る。arena 縮小の導入時に保存形式と fingerprint を維持したため、この変更に伴う再索引は不要である。[推論と fingerprint](../../crates/server/src/issue_embedding/model.rs)

タイトル・選択仕様・選択版の結果・コメントの変更は該当 Issue を未完了に戻し、変更した出典の古い chunk を除く。索引処理は推論後に原文を再照合し、変更がない出典の chunk を再利用して、必要な出典が揃った時点で完了を記録する。受入記録対応の移行は既存の chunk と完了フラグを保存する。結果だけの変更では仕様の chunk を再利用できる。初期化失敗時は意味検索が利用不可を返し、一覧とキーワード検索は継続する。[出典と失効の移行](../../crates/db/migrations/20261130000000_issue_embedding_sources.sql)・[fingerprint](../../crates/server/src/issue_embedding/model.rs)・[推論と保存](../../crates/server/src/issue_embedding.rs)

全 Project のベクトル索引の進捗確認と再生成はシステム設定の「ベクトル検索」を使う。パッケージ不備や初期化失敗時はログを確認し、配布物を修復して再起動する。 共有 dev のモデル付き成果物の配置と起動には [共有 dev の手順](../operations/development.md#モデルを含む版への更新)を使う。物理バックアップの検証は[サーバー運用](../operations/server-container.md#整合backupと独立復元)を参照する。[設定登録](../../packages/web-core/src/shared/dialogs/settings/settings/settingsRegistry.tsx)・[状態 API](../../crates/server/src/routes/vector_search.rs)

[FTS テスト](../../crates/db/src/issue_search/tests.rs)と[MCP テスト](../../crates/server/src/remote_mcp/issue_search/tests.rs)は移行・同期と検索契約の回帰を検査する。[実モデル比較テスト](../../crates/server/src/issue_embedding/model.rs)は固定資材を使い、短文と 2048 トークンの出力を旧経路と要素ごとに絶対誤差 1e-6 以下で照合する。実行時間と取得可能な Linux RSS は計測ログに出力する。実配布イメージの推論や外部アカウントの動作は別途検証する。
