---
type: concept
title: Change Manifest
description: Run の目的と判断を Git の実際の変更に結び付ける記録。
tags: [manifest, change-manifest, agent-run]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T04:01:26.848Z
sources:
  - id: openwiki-source-b3365a628bda5eb07022f8b4
    resource: repo://crates/db/migrations/20261217080804_manifest_search.sql
  - id: openwiki-source-6cc234d05c844f80faa7f274
    resource: repo://crates/db/src/manifest_search.rs
  - id: openwiki-source-b68dc467c7310169eab76b4b
    resource: repo://crates/db/src/models/change_manifest.rs
  - id: openwiki-source-625a31e6d7c4d3232d9fe66d
    resource: repo://crates/execution-host/src/source.rs
  - id: openwiki-source-1599478406343f243bd5a0fe
    resource: repo://crates/execution-host/src/workspace.rs
  - id: openwiki-source-bd15422ef1716eca23408f1f
    resource: repo://crates/git/src/lib.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-343f68138e6e2d3312d2774c
    resource: repo://crates/local-deployment/src/container.rs
  - id: openwiki-source-dbe8e23a7fcb7bf62d21a097
    resource: repo://crates/server/src/change_manifests.rs
  - id: openwiki-source-0987a696c656ec0d4f318f44
    resource: repo://crates/server/src/remote_mcp/run_events.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-db4c22ce97a6cbe3960a88aa
    resource: repo://crates/services/src/services/config/schema.rs
  - id: openwiki-source-4c62afefe26ab11f0b23be0f
    resource: repo://crates/utils/src/change_manifest.rs
  - id: openwiki-source-fd6453471e243a7f8780b56d
    resource: repo://crates/utils/src/git_record_paths.rs
  - id: openwiki-source-965b490de6f8364cb7695944
    resource: repo://crates/workspace-manager/src/workspace_manager.rs
  - id: openwiki-source-836e84e1482a0c9fd9b1bba1
    resource: repo://packages/web-core/src/features/change-history/ChangeHistory.tsx
  - id: openwiki-source-08b0defd8494ff32a0973c3b
    resource: repo://packages/web-core/src/features/change-history/history.ts
  - id: openwiki-source-610afa0d6261b0f84fb72d3e
    resource: repo://packages/web-core/src/features/change-history/HistoryFilters.tsx
  - id: openwiki-source-1e74fe18c679cf9314faa5d5
    resource: repo://packages/web-core/src/features/change-history/ManifestDiff.tsx
  - id: openwiki-source-5c1c44051dad4b7162917108
    resource: repo://tests/kanban/change-history.mjs
generated: { by: "codex", at: "2026-12-25T04:01:26.848Z" }
---

# Change Manifest

Change Manifest は [Agent Run](agent-run.md) の目的、変更、判断と未決点を伝える記録である。統合や Wiki の更新時に変更の意図を調べるために使う。現行動作の判断には source、tests、設定も確認する。[操作の段階](../quickstart.md#操作の段階)

## Run から確定記録へ

通常の coding Run では実行の試行（Attempt）ごとに、実行先で各 Repository の開始 HEAD と統合先を記録する。Main は `agent_run_attempts.source_start` を使い、[Worker](../operations/execution-hosts.md) は割当世代の記録を使う。再開前にコミット済みの作業を重ねて数えず、残った未コミット変更は次の成功時に扱える。上流の取り込みや履歴の書き換えで開始 HEAD が比較に適さない場合は分岐点を使う。[起動](../../crates/local-deployment/src/agent_run_port.rs)・[完了](../../crates/local-deployment/src/container.rs)

草稿は Attempt 単位の一時ファイルで、失敗や取消を含む終了時に破棄する。`manifest_in_commit_body` は既定で無効である。有効にすると自動コミット本文に要約を加える。本文から DB の確定記録を復元する機能はない。[設定](../../crates/services/src/services/config/schema.rs)

Host は semantic draft を Git から得た変更と source commit に結び付ける。変更がなければ空の Manifest を作らない。draft が欠落・不正な場合の Git-only checkpoint は、意図や検証が不明であることを明示する。[完了処理](../../crates/execution-host/src/source.rs)

統合時は確定した commit と照合できる記録を読む。確定記録は instance DB に保存され、同じ identity の異なる内容は拒否される。Repository ID と Run ID の組がキーになる。同じ内容の再送は許可する。[自動マージ](formal-integration.md)で選んだ記録と [Wiki の公開結果](../operations/openwiki-maintenance.md)は別に確認する。[DB model](../../crates/db/src/models/change_manifest.rs)

### 通常 Run の終了時に確認すること

対象の Run が成功すると実行ホストで変更をステージする。差分が残るときだけ Git hook を通して自動コミットする。Agent 自身のコミットを amend しない。実際の HEAD と基準コミットを比較するので、hook が再ステージした変更も入り、作業木だけに残った変更は入らない。

- 自動コミット失敗時も Run の成功は残る。当該 Repository の Manifest は作らず、ローカルでは Session のキューが一時停止する。Run のシステムメッセージで原因を確認し、作業木の変更を確認して名義や hook の問題を直す。
- コミット後の Manifest 作成・保存だけが失敗した場合は、その Run に警告する。コミットは有効で、正式回収や統合を続けられる。後続操作で過去の処理を自動再試行しない。
- MCP では `get_run` の `auto_commit_warning` が失敗または成否不明を示す。診断が終了後に届くため、欄がなくても成功とは限らない。Manifest 単独の警告は `list_run_events` で確認する。

## Project の変更履歴

Project の「変更履歴」には、確定した Manifest が未統合分も含めて1件ずつ並ぶ。記録時の Issue が所属を決める。Workspace の付け替えで所属は移らず、記録時の Issue がない、または削除された場合、原本は Project の履歴・直接リンクに出ない。記録は Repository UUID とイベント UUID の組で識別する。[参照範囲と所有者](../../crates/server/src/change_manifests.rs)・[索引とトリガー](../../crates/db/migrations/20261217080804_manifest_search.sql)

本文や判断をキーワードで探し、Issue、Repository、Workspace、期間、変更パス、source SHA で絞り込める。キーワードには既存 Issue 検索と同じ Unicode 正規化と2文字単位の FTS5 を使う。パスと source SHA は独立した条件で、本文での言及は一致に含まない。検索用データは原本から再構築でき、候補を抽出してから必要な原本を確認する。[検索条件とページング](../../crates/server/src/change_manifests.rs)・[索引補完](../../crates/db/src/manifest_search.rs)

詳細画面の Diff は Manifest に記録された base と source の比較であり、現在のブランチ先端の比較は行わない。共有 URL は `/projects/{projectId}/change-history` を使う。`manifests` に `Repository UUID.イベント UUID` のカンマ区切りを渡すと選んだ記録に固定され、`issues` や検索条件のリンクは開いた時点の該当記録を表示する。検索集合は[カンバングラフ](kanban-graph.md)へ渡せる。通常 MCP での取得は[外部アクセス](../integrations/remote-access.md#mcp-で確定した変更履歴を読む)を参照する。[画面](../../packages/web-core/src/features/change-history/ChangeHistory.tsx)・[記録時の差分](../../packages/web-core/src/features/change-history/ManifestDiff.tsx)・[リンク状態](../../packages/web-core/src/features/change-history/history.ts)

### 変更理由と差分を見比べる

履歴を選び、詳細の「並べて表示」を押すと、共通の見出しの下で左に変更内容、右に同じ記録の Diff が並ぶ。左右は独立してスクロールできる。別の履歴を選ぶと両方が切り替わる。ファイルや Wiki を開く右ペーンは独立して使える。

[検索欄](../../packages/web-core/src/features/change-history/HistoryFilters.tsx)は AND/OR を含めて最大 48rem で、検索操作がその隣にまとまる。タイトルは詳細領域の幅で折り返す。本文を読みやすく保つため、並列表示の左列は詳細幅の半分を上限 76ch で使い、残りを Diff に割り当てる。

| 表示 | URL の `tab` |
| --- | --- |
| 変更内容 | 省略または `content` |
| Diff | `diff` |
| 並べて表示 | `split` |

タブを切り替えても検索条件と選択中の記録は保たれる。画面幅で表示は自動的に切り替わらない。狭い画面では単独表示を選べる。一覧に戻って別の記録を開いても選んだタブを引き継ぐ。新しい検索を実行すると「変更内容」に戻る。

## 確定記録の保持期間

履歴を残したいときは [Workspace](workspace.md) をアーカイブする。worktree の片付けや Workspace を残す Issue 削除でも記録は残る。完全削除の前に[削除予告](../integrations/remote-access.md#workspace-のターゲット変更と完全削除)で対象を確認する。

単独削除でも Issue との同時削除でも、実際に完全削除する Workspace の ID で全 Repository・全 Run の確定記録を削除する。統合済みの変更や Run 行がない記録も対象になる。Workspace 本体と検索索引を含む削除は同じトランザクションで確定する。[共通の削除処理](../../crates/workspace-manager/src/workspace_manager.rs)

遅れて届く保存で履歴が復活しないよう、[確定処理](../../crates/db/src/models/change_manifest.rs)は SQLite の書き込み権を取得してから Workspace の存在を確認する。削除が先に確定していれば保存を拒否する。

## Git に記録するパス

semantic draft では Repository 内の参照に相対パスを使う。Host が作る Git コミットは、登録済み Repository と実行中の worktree、照合できた Workspace の既知ルートを変換する。現在の Repository 配下は相対パスになり、別 Repository や共通 Workspace は `[repo:<UUID>]` と `[workspace]` で識別する。曖昧な一致や URL は保持する。[ルートの解決](../../crates/local-deployment/src/container.rs)・[パスの変換](../../crates/utils/src/git_record_paths.rs)

件名の変換は200文字への切り詰め前に行い、Manifest 詳細を有効にした場合はコミット本文にも適用する。DB の Manifest と semantic draft は原文を保持する。[件名と本文](../../crates/utils/src/change_manifest.rs)・[確定処理](../../crates/execution-host/src/source.rs)

[変換試験](../../crates/utils/src/change_manifest.rs) は既知ルートの変換を扱う。任意の絶対パスが変換される保証はない。
