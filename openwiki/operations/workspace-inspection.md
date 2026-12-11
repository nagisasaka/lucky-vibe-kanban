---
type: operation
title: Workspace の確認
description: Workspace の状態、ファイル、差分と実行を確認する。
tags: [workspace, files, inspection]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-11T17:08:26.153Z
sources:
  - id: openwiki-source-a72a7581cf97c90cae7862d3
    resource: repo://crates/db/src/models/file.rs
  - id: openwiki-source-b688f8904e0728c38535a521
    resource: repo://crates/git/src/repository_read.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-2ac65265d4518e3d0e1d338e
    resource: repo://crates/server/src/remote_mcp/repository_read.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-4936f3b3e77c32b1d6e30fb0
    resource: repo://crates/server/src/repository_read.rs
  - id: openwiki-source-ff720f92402319bc9a7731c7
    resource: repo://crates/server/src/routes/local_remote/issue_attachments.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-75b2a3e21f7d8cbca4f8565a
    resource: repo://crates/server/src/routes/workspaces/attachments.rs
  - id: openwiki-source-4294e32943918c50b31813b6
    resource: repo://crates/services/src/services/file.rs
  - id: openwiki-source-7d788a7c8b1c5bf5122bab53
    resource: repo://crates/utils/src/assets.rs
  - id: openwiki-source-965b490de6f8364cb7695944
    resource: repo://crates/workspace-manager/src/workspace_manager.rs
  - id: openwiki-source-421d43a906fe5d0b0295abc6
    resource: repo://docs/changes/2026-12-06-LOCAL-590-5c2324b1.md
  - id: openwiki-source-25553b508ee8f5da5e6dbb67
    resource: repo://packages/web-core/src/features/workspace-files/model/markdownFrontmatter.ts
  - id: openwiki-source-a37c8f73174e9393571f496d
    resource: repo://packages/web-core/src/features/workspace-files/ui/viewers/MarkdownFileViewer.tsx
  - id: openwiki-source-ece894e6e087af564c07e38d
    resource: repo://packages/web-core/src/features/workspace-files/ui/WorkspaceFilePreviewPanel.tsx
generated: { by: "codex", at: "2026-12-10T17:39:59.454Z" }
---

# Workspace の閲覧と操作

一覧で名前、branch、Issue 番号を使って対象 [Workspace](../concepts/workspace.md) を探す。番号は部分一致で、複数 Project や Workspace に同じ候補があり得る。Project、branch、用途と履歴を確認する。[操作の段階](../quickstart.md#操作の段階)も区別する。[検索](../../packages/web-core/src/pages/workspaces/workspaceSearch.ts)

| 確認したい情報 | 参照する場所 |
| --- | --- |
| 実行の所有者、完了、公開 | 実行専用 Workspace の inspection |
| 現在の作業木と未公開 Wiki | 対象 Repo を選んだファイル・Wiki パネル |
| 起動済みの Preview と readiness | DevServer の状態・ログ |

通常応答の `workspace_root` は、有効な managed/worktree Workspace の共通ディレクトリの実体絶対パスで、複数の Repository に共通する。アーカイブ済み、worktree 削除済み、配置未確定、実体ディレクトリを確認できない場合、および external・direct_folder・execution_only では `null` を返す。共通ルート配下の `.lvk/local/` は `query_filesystem` と `change_filesystem` で扱える。利用には既存の scope、許可ルート、OS 権限が必要で、Git worktree の直接変更は禁止される。[ファイル操作](../concepts/runtime-access.md)

## 実行専用 Workspace の確認

`execution_only` では owner、状態、Session と公開結果を閲覧し、Stop は所有者の処理に委ねる。AgentRun の成功と Integration／Wiki の公開は別の結果である。archived や実行専用環境の閲覧は削除済み worktree を再生成しない。[inspection](../../packages/web-core/src/features/workspace-chat/ui/ExecutionInspectionPanel.tsx)・[状態](../../crates/server/src/routes/workspaces/usage.rs)・[読取](../../crates/services/src/services/container.rs)

MCP の `get_workspace` ではアーカイブ状態、worktree の削除状態、Session と Run の件数を確認できる。個別の実行 ID と状態は `list_runs` で確認する。[Workspace と Run の読取](../../crates/server/src/remote_mcp/runtime_read.rs)

## 物理削除に失敗したとき

1. 対象 Workspace の ID、管理種別、receipt、`archived`、`worktree_deleted`、`deletion_error` を照合する。 `archived=true` かつ `worktree_deleted=false` なら、Git checkout が消えていても共通 root に実体が残り得る。サーバーログの削除段階、対象パス、OS エラーから原因を確認する。[削除結果](../../crates/server/src/routes/workspaces/archive.rs)・[remote receipt](../integrations/remote-access.md#受付と-receipt)
2. 旧 `0500` のビルドディレクトリが原因の場合は、対象の管理 UID、所有範囲、実体、mount、他 Workspace・共有領域・稼働中の配備からの参照を読み取りで確認する。個別承認を得た場合に限り、管理者が必要な旧成果物ディレクトリに所有者の書き込み権限を足す。LVK の標準 cleanup は権限を自動調整しない。Git 所有証明を失った checkout が残る場合は再試行が拒否されるため、管理者の個別判断が必要になる。[削除実装](../../crates/workspace-manager/src/workspace_manager.rs)・[採用時の運用方針](../../docs/changes/2026-12-06-LOCAL-590-5c2324b1.md)
3. archive 済みの対象は現在の状態を確認し、利用者の承認後に単体の archive を再試行する。画面では確認を取り直し、MCP は `archive_workspace` に新しい request ID を使う。`worktree_deleted=true` と `deletion_error` の有無を確認する。未 archive の Workspace を削除する判断は個別に行う。[MCP と確認の流れ](../integrations/remote-access.md#受付と-receipt)・[所有境界](../concepts/workspace.md#物理削除の再試行)

## ファイル・差分と Wiki

Repo file API は Workspace membership と canonical root を検査し、親参照や root 外 symlink を拒否する。text preview は上限で切り詰められ得るので全文と決めつけない。差分の空、取得不能、未取得を区別する。[files](../../crates/server/src/routes/workspaces/files.rs)

Wiki panel は現在選択した Workspace の worktree を表示するため、未公開の変更を含み得る。Repo、branch、path と公開状態を確認する。reader は生成や修復を行わない。[panel](../../packages/web-core/src/features/wiki/ui/WorkspaceWikiPanel.tsx)・[保守](openwiki-maintenance.md)

### MCP でリポジトリを調べる

`query_repository` の行取得は1始まりで、1範囲または順序付きの `ranges` を指定する。行数や範囲数に旧来の固定上限はなく、続きは返却量に応じて `next_cursor` で取得する。応答の `actual_start_line` と `actual_end_line` で取得範囲を確認する。終了行が EOF を越えた場合は実際の末尾まで返す。空ファイル、開始行の範囲外、revision 不一致は個別に示す。長大行は切り詰めと元のバイト数を示し、次の行へ進む。[行範囲と継続](../../crates/git/src/repository_read.rs)

grep のページは返却する結果と除外記録の量で区切る。固定の走査ファイル数や合計走査バイト数で中断する仕組みは廃止した。認可・パスの除外と単一ソースの読み取り制約は適用される。grep の診断は `context_lines` の範囲（0〜2）、query の UTF-8 バイト長や改行、正規表現、glob 構文を分ける。[対象解決](../../crates/server/src/remote_mcp/repository_read.rs)・[探索と診断](../../crates/git/src/repository_read.rs)

パスを指定しない diff の `stats=summary` は、許可パス内の変更ファイル数と取得できたテキストの増減を返す。バイナリなど行数が取得できないファイルがあれば `line_totals_complete` は偽になる。`stats=files` のファイル別結果は同じ条件と `next_cursor` で続けられる。Workspace の `workspace_target` 比較では保存された target branch を解決し、source・target・merge base を同じ観測に束縛する。tracked branch でも一覧・統計・パスの読取りで共通の基点を扱う。作業ツリーの観測中に対象が変化した場合は再取得する。[差分統計](../../crates/git/src/repository_read.rs)

### Markdown のメタデータとソース表示

ファイルエクスプローラの Markdown プレビューは、正しく閉じた先頭の YAML フロントマターを本文から分離し、既定で閉じた「メタデータ」（英語では Metadata）に表示する。本文を主役に保つため、`title` を自動で大見出しにしない。見出しをクリックするかキーボードで展開すると、ネスト・配列・複数行値を含む元の YAML テキストを読める。ファイルを切り替えると閉じた状態へ戻る。[表示](../../packages/web-core/src/features/workspace-files/ui/viewers/MarkdownFileViewer.tsx)

前処理は文頭の `---` と、`---` または `...` の終端で囲まれた有効な YAML mapping だけを分離する。BOM と CRLF に対応する。未閉鎖、構文エラー、mapping ではない曖昧な文書は全文を従来の Markdown 描画へ渡し、壊れたメタデータを理由に本文を消さない。YAML は構文木だけを検査し、alias 展開やオブジェクト変換をせず元テキストを表示する。[解析](../../packages/web-core/src/features/workspace-files/model/markdownFrontmatter.ts)

ソース表示にはフロントマターを含む取得内容をそのまま渡す。ファイル自体、本文中の水平線、フロントマターのない文書や他の Markdown 表示箇所はこの前処理で書き換えない。[表示の切替](../../packages/web-core/src/features/workspace-files/ui/WorkspaceFilePreviewPanel.tsx)・[Auto-merge の Issue 控え](../concepts/formal-integration.md#任意の-issue-本文アーカイブと回復)

## Workspace の添付

原本はインスタンスの `data/attachments/<Issue ID>/` または `data/attachments/_workspace/<Workspace ID>/` に置く。[所有と削除](../concepts/issue-collaboration.md#添付と通知) は追加した入口と紐づけで決まる。Issue 詳細と [Issue 添付 MCP](../integrations/remote-access.md#issue-原本を添付参照する) は原本を登録する。現在の作業位置へその場で添付を届けるときは Workspace チャットを使う。チャットへの添付は原本を登録して作業コピーを置く。Workspace 作成の下書きでは添付を扱わない。[原本とチャット](../../crates/services/src/services/file.rs)・[チャットの起点](../../crates/server/src/routes/workspaces/attachments.rs)

Linux の stdio MCP では、現在の Issue に紐づく Workspace の成果物を `path` から原本として登録できる。登録時は元ファイルを読み取り、作業コピーの配置は次の Run の準備で行う。[stdio の入口](../../crates/server/src/remote_mcp/mod.rs)・[添付の結果](../../crates/server/src/remote_mcp/attachments.rs)

Run の開始直前に、Workspace が所有する添付と、その時点で紐づく Issue が所有する有効な添付を集め、`.lvk/attachments/` にコピーする。配置済みファイルは内容を照合して再利用する。欠損、内容不一致、配置先の異常があれば provider の起動前に止まる。失敗時は対象 Issue と原本・作業先を確認し、異常を解消してから再実行する。[配置対象](../../crates/db/src/models/file.rs)・[起動前の検査](../../crates/local-deployment/src/agent_run_port.rs)

会話の添付リンクは、対象 Session と Workspace の所属および投稿元・配置済み履歴から取得を判定する。再紐づけは原本の所有や以前に置いたコピーに影響しない。古いリンクを追ったとき、原本が削除済みなら取得できない。[履歴の判定](../../crates/services/src/services/file.rs)・[取得 API](../../crates/server/src/routes/workspaces/attachments.rs)

添付の検証は隔離 DB・ファイルとオフライン Codex fixture で配置、履歴、旧 ID 拒否を扱う。[配置と破損の試験](../../crates/services/src/services/file.rs)・[Workspace 起動の試験](../../tests/review-mode/review.spec.ts)

## Preview と開発サーバー

terminal、script、dev server はファイル閲覧と別の副作用を持つ。開始後は process と readiness を確認し、停止要求と実際の停止を区別する。外部からの操作は [Runtime Access](../concepts/runtime-access.md) の設定と scope が必要である。[dev server](../../crates/server/src/remote_mcp/dev_server.rs)

チャット末尾の Workspace 累積トークンは保存された報告の部分集計であり、料金や現在の context 使用率ではない。[集計](../concepts/workspace.md#workspace-累積トークン)

[解析試験](../../packages/web-core/src/features/workspace-files/model/markdownFrontmatter.test.ts)と[ブラウザfixture](../../tests/file-viewer/frontmatter.test.mjs)は一般MarkdownとIssue控えの閉状態・展開・ソース表示、壊れた入力と明暗/画面幅を扱う。隔離部品の確認であり、稼働サービス全体の閲覧E2Eを証明しない。

[アーカイブの回帰試験](../../crates/server/src/routes/workspaces/archive.rs)は隔離した非 root の fixture で、旧 mode の削除失敗と限定補正後の再試行を扱う。実環境の残存物の救済や実 bind mount の作成は試験範囲外。
