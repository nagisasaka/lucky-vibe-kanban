---
type: operation
title: Workspace の確認
description: Workspace の状態、ファイル、差分と実行を確認する。
tags: [workspace, files, inspection]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T12:48:54.116Z
sources:
  - id: openwiki-source-a72a7581cf97c90cae7862d3
    resource: repo://crates/db/src/models/file.rs
  - id: openwiki-source-d83dfc60bdfadf451d836df3
    resource: repo://crates/git/src/reference.rs
  - id: openwiki-source-b688f8904e0728c38535a521
    resource: repo://crates/git/src/repository_read.rs
  - id: openwiki-source-383cd2db9955b0f1e462bbf4
    resource: repo://crates/git/src/repository_read/text.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-6d66be7b3be70d60d66532e4
    resource: repo://crates/local-deployment/src/workspace_diff_stats.rs
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-0801a7e5bbcc064c12effc80
    resource: repo://crates/server/src/remote_mcp/environment.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-2ac65265d4518e3d0e1d338e
    resource: repo://crates/server/src/remote_mcp/repository_read.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-4936f3b3e77c32b1d6e30fb0
    resource: repo://crates/server/src/repository_read.rs
  - id: openwiki-source-b393e75029374eaf9cba5f7d
    resource: repo://crates/server/src/routes/integrations/runtime.rs
  - id: openwiki-source-7d4ba91114a7f1fd0e142dac
    resource: repo://crates/server/src/routes/local_remote/issue_archive/tests/split.rs
  - id: openwiki-source-ff720f92402319bc9a7731c7
    resource: repo://crates/server/src/routes/local_remote/issue_attachments.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-f178fbdd0db19291b533ad6c
    resource: repo://crates/server/src/routes/project_utilities.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-75b2a3e21f7d8cbca4f8565a
    resource: repo://crates/server/src/routes/workspaces/attachments.rs
  - id: openwiki-source-37945a97e2b18bbb762fafc9
    resource: repo://crates/server/src/routes/workspaces/files.rs
  - id: openwiki-source-5590f47e4cee001a35a42117
    resource: repo://crates/server/src/routes/workspaces/wiki.rs
  - id: openwiki-source-4294e32943918c50b31813b6
    resource: repo://crates/services/src/services/file.rs
  - id: openwiki-source-7d788a7c8b1c5bf5122bab53
    resource: repo://crates/utils/src/assets.rs
  - id: openwiki-source-965b490de6f8364cb7695944
    resource: repo://crates/workspace-manager/src/workspace_manager.rs
  - id: openwiki-source-25553b508ee8f5da5e6dbb67
    resource: repo://packages/web-core/src/features/workspace-files/model/markdownFrontmatter.ts
  - id: openwiki-source-00e03c2c818cac7c5046e9b2
    resource: repo://packages/web-core/src/features/workspace-files/model/useWorkspaceFileTree.ts
  - id: openwiki-source-a37c8f73174e9393571f496d
    resource: repo://packages/web-core/src/features/workspace-files/ui/viewers/MarkdownFileViewer.tsx
  - id: openwiki-source-ece894e6e087af564c07e38d
    resource: repo://packages/web-core/src/features/workspace-files/ui/WorkspaceFilePreviewPanel.tsx
  - id: openwiki-source-986a5914454c708e7540f1e6
    resource: repo://packages/web-core/src/shared/components/ui-new/containers/NavbarContainer.tsx
  - id: openwiki-source-c5a9c96ec268b20e3e06e4b5
    resource: repo://scripts/poc-788/README.md
  - id: openwiki-source-f5f89af07a1ae1969b3d636c
    resource: repo://scripts/poc-788/run.py
  - id: openwiki-source-9086732787142e629d9ab604
    resource: repo://tests/execution-hosts/workspace-browser.mjs
  - id: openwiki-source-b1f4325353088fa9d003b939
    resource: repo://tests/server-access/workspace-wiki.mjs
generated: { by: "codex", at: "2026-12-25T12:48:54.116Z" }
---

# Workspace の閲覧と操作

一覧で名前、branch、Issue 番号を使って対象 [Workspace](../concepts/workspace.md) を探す。番号は部分一致で、複数 Project や Workspace に同じ候補があり得る。Project、branch、用途と履歴を確認する。[操作の段階](../quickstart.md#操作の段階)も区別する。[検索](../../packages/web-core/src/pages/workspaces/workspaceSearch.ts)

| 確認したい情報 | 参照する場所 |
| --- | --- |
| 実行の所有者、完了、公開 | 実行専用 Workspace の inspection |
| 現在の作業木と未公開の編集 | ファイルと差分 |
| 元リポジトリの正式版 | [Wiki の目次と本文](#公開済みの-wiki-を読む) |
| 起動済みの Preview と readiness | DevServer の状態・ログ |

## 実行専用 Workspace の確認

`execution_only` では owner、状態、Session と公開結果を閲覧し、Stop は所有者の処理に委ねる。AgentRun の成功と Integration／Wiki の公開は別の結果である。archived や実行専用環境の閲覧は削除済み worktree を再生成しない。[inspection](../../packages/web-core/src/features/workspace-chat/ui/ExecutionInspectionPanel.tsx)・[状態](../../crates/server/src/routes/workspaces/usage.rs)・[読取](../../crates/services/src/services/container.rs)

MCP の `get_workspace` ではアーカイブ状態、worktree の削除状態、Session と Run の件数を確認できる。個別の実行 ID と状態は `list_runs` で確認する。[Workspace と Run の読取](../../crates/server/src/remote_mcp/runtime_read.rs)

## MCP で共通ルートを調べる

`get_workspace` の通常応答にある `workspace_root` は、アーカイブされていない管理下の対話用 worktree Workspace で、共通ディレクトリの実体を確認できるときに絶対パスを返す。複数リポジトリの場合も共通ルートを返す。アーカイブ済み、worktree 削除済み、External、DirectFolder、実行専用、パス未確定または欠損の場合は `null` になる。[対象の解決](../../crates/server/src/remote_mcp/runtime_read.rs)

Workspace 内の作業資料を扱うときは、そのパスを起点に `.lvk/local/` を指定する。外部 MCP の `query_filesystem` と `change_filesystem` はそれぞれの scope、許可ルート、OS 権限に従う。各 worktree は直接書き込みから保護される。[ファイル操作権限](../concepts/runtime-access.md#ファイルと管理-workspace)

## 物理削除に失敗したとき

再操作の前に、[管理 Workspace の専用領域](../concepts/workspace.md#管理-workspace-の専用領域)に残したいデータがあれば、許可された外部の保持先に退避する。内部を別登録していてもディレクトリごと消える可能性がある。

1. 対象 Workspace の ID、管理種別、receipt、`archived`、`worktree_deleted`、`deletion_error` を照合する。管理パスの `archived=true` かつ `worktree_deleted=false` は削除未確認を表す。処理中なら完了を待つ。中断後は一部が残った場合も、削除後の記録前に止まり実体がない場合もある。自動再削除は行わない。サーバーログの削除段階、対象パス、OS エラーから原因を確認する。[削除結果](../../crates/server/src/routes/workspaces/archive.rs)・[remote receipt](../integrations/remote-access.md#受付と-receipt)
2. 旧 `0500` のビルドディレクトリが原因の場合は、対象の管理 UID、所有範囲、実体、mount、他 Workspace・共有領域・稼働中の配備からの参照を読み取りで確認する。個別承認を得た場合に限り、管理者が必要な旧成果物ディレクトリに所有者の書き込み権限を足す。LVK の標準 cleanup は権限を自動調整しない。Git 所有証明を失った checkout が残る場合は再試行が拒否されるため、管理者の個別判断が必要になる。[削除実装](../../crates/workspace-manager/src/workspace_manager.rs)・[確認と再試行](../../crates/server/src/routes/workspaces/archive.rs)
3. archive 済みの対象は現在の状態を確認し、利用者の承認後に単体の archive を再試行する。画面では確認を取り直し、MCP は `archive_workspace` に新しい request ID を使う。`worktree_deleted=true` と `deletion_error` の有無を確認する。OpenWiki 単独同期の後片付けに失敗しても同期成功と更新済み Wiki は維持される。未 archive の Workspace を削除する判断は個別に行う。[MCP と確認の流れ](../integrations/remote-access.md#受付と-receipt)・[所有境界](../concepts/workspace.md#物理削除の再試行)

## ファイル・差分と Wiki

管理 Workspace の右サイドバーで「ファイル」を開く。単一 Repository でも共通 root から選ぶ。各 worktree の直下は先読み後に検索できる。深い場所の資料は親を展開して読み込む。たとえば `.lvk` → `local` → `AGENTS-ja.md` と進む。見つからないときは親の読込と実行先の同期状況を確認する。[ツリー](../../packages/web-core/src/features/workspace-files/model/useWorkspaceFileTree.ts)

| 実行先 | 閲覧対象と操作 |
| --- | --- |
| Main | 登録 worktree、共通 root 直下の許可された通常ファイル、`.lvk/local/` を扱う。選択ファイルを開くにはエディタの URI に `<lvk_file_path>` を使う。`<lvk_workspace_dir>` はフォルダを開く。 |
| Worker | 最新の公開 Snapshot の worktree と `.lvk/local/` をプレビュー、ダウンロードできる。外部エディタは使えない。 |

Workspace の `files/directory`、`files/content`、`files/raw` は共通 root 相対の `path` を使う。差分には配置名を含むパスが一致するときだけ移動できる。Kanban は元の Repository ごとに表示する。[エディタ](../../crates/server/src/routes/workspaces/integration.rs)・[Kanban](../../crates/server/src/routes/project_utilities.rs)

**注意点**

- 共通 root の `.lvk/shared/` と `.lvk/attachments/`、登録外ディレクトリ、別 worktree へのリンクは参照できない。子 Repository 内の同名ディレクトリは[通常の作業ファイル](../concepts/repository-shared-storage.md)として扱う。
- text preview は上限で切り詰められ得るので全文と決めつけない。差分の空、取得不能、未取得を区別する。[files](../../crates/server/src/routes/workspaces/files.rs)

[Auto-merge](../concepts/formal-integration.md#wiki-と公開) の公開が確定すると、採用した Workspace は次の Run を待たず、全 Repository の現在の差分を再計測する。Board や通常のサマリーを開き直して計測値を確認する。計測済みのゼロ、残っている変更、取得不能は区別する。計測は非同期であり、公開直後は前回値が残り得る。[再計測](../../crates/local-deployment/src/workspace_diff_stats.rs)・[公開 receipt](../../crates/server/src/routes/integrations/runtime.rs)

### 公開済みの Wiki を読む

[Kanban board](../concepts/kanban-board.md) と Workspace は、同じリポジトリを選ぶと元リポジトリの[対象ブランチの確定版](openwiki-maintenance.md)を表示する。古い worktree や元リポジトリの未コミット編集は反映されない。右サイドバーの常設 Wiki 欄は廃止された。

1. 画面上部の本アイコンで目次を開く。モバイルの Workspace では Wiki タブを選ぶ。
2. 複数の候補があれば、現在の Project または Workspace に属する有効なリポジトリから選ぶ。
3. 目次でページを選び、同じパネルで本文を読む。別のページを探すときは目次に戻る。閉じると目次と本文が消える。

**注意点**

- 対象がすべて無効なら入口は表示されない。直接フォルダを開いた Workspace は対象外となる。
- 未生成のリポジトリに切り替えると目次は空になる。閲覧操作では生成されないため、対象ブランチを確認して[初期生成の手順](openwiki-maintenance.md#開始と所有)に進む。
- 公開結果は[操作の段階](../quickstart.md#操作の段階)に沿って確認する。[Kanban board の取得処理](../../crates/server/src/routes/project_utilities.rs)・[Workspace の取得処理](../../crates/server/src/routes/workspaces/wiki.rs)・[閲覧パネル](../../packages/web-core/src/features/wiki/ui/WorkspaceWikiPanel.tsx)

### Workspace 片方向同期の Phase 0 実験

独立 PoC は、専用 Git に作業ファイルを取り込み、受領確認済みの Snapshot を基準に差分 Bundle を送る。正式な開発コミットは Repository ごとに別に回収する。作業ファイルが変わらず転送が0 Bでも、全 Repository の HEAD と実ファイルの再照合が揃うまで完了しない。PoC の ACK はメモリ上にあり、無変更時には同期用 ref・オブジェクト消失まで検知できない。[同期と完了判定](../../scripts/poc-788/run.py)・[再現手順と実測結果](../../scripts/poc-788/README.md)

実験を再現する場合は専用の使い捨て Linux fixture を使う。実測対象は同一マシン上の2つの linked worktree で、製品への組み込み、実ネットワーク、異種 OS は検証範囲外である。[実験条件](../../scripts/poc-788/README.md)・[測定表](../../scripts/poc-788/results.csv)

### MCP でリポジトリを調べる

remote MCP の `query_repository` は、作業木の通常ファイルを開いたまま逐次読み取り、Git revision の場合は libgit2 の blob バッファを借用する。read と grep はファイル全体に適用していた旧 4 MiB 上限を廃止した。連続して指定した同一パスの行範囲は、同じ読み取りで処理する。バイト列に NUL があればバイナリとして除外し、不正 UTF-8 は行単位で置換して `invalid_utf8` を示す。Git blob は libgit2 が全体をメモリに展開するため、大きな作業木ファイルとメモリ特性が異なる。[入力](../../crates/git/src/repository_read.rs)・[逐次処理](../../crates/git/src/repository_read/text.rs)

Workspace の stdio では現在の作業木をネイティブのファイル読取・`rg`・Git で調べる。`query_repository` では、`next_cursor` を元と同じ入力で使う。旧版のカーソルが拒否された場合は先頭から読み直す。[remote の登録](../../crates/server/src/remote_mcp/mod.rs)・[カーソルの検証](../../crates/git/src/repository_read.rs)

行取得は1始まりで、1範囲または順序付きの `ranges` を指定する。行数や範囲数に旧来の固定上限はなく、続きは返却量に応じて `next_cursor` で取得する。応答の `actual_start_line` と `actual_end_line` で取得範囲を確認する。終了行が EOF を越えた場合は実際の末尾まで返す。空ファイル、開始行の範囲外、revision 不一致は個別に示す。長大行は切り詰めと元のバイト数を示し、次の行へ進む。[行範囲と継続](../../crates/git/src/repository_read.rs)

grep のページは返却する結果と除外記録の量で区切る。固定の走査ファイル数や合計走査バイト数で中断する仕組みは廃止した。認可・パスの除外と単一ソースの読み取り制約は適用される。grep の診断は `context_lines` の範囲（0〜2）、query の UTF-8 バイト長や改行、正規表現、glob 構文を分ける。[対象解決](../../crates/server/src/remote_mcp/repository_read.rs)・[探索と診断](../../crates/git/src/repository_read.rs)

パスを指定しない diff の `stats=summary` は、許可パス内の変更ファイル数と取得できたテキストの増減を返す。バイナリなど行数が取得できないファイルがあれば `line_totals_complete` は偽になる。`stats=files` のファイル別結果は同じ条件と `next_cursor` で続けられる。Workspace の `workspace_target` 比較では保存された target branch を解決し、source・target・merge base を同じ観測に束縛する。tracked branch でも一覧・統計・パスの読取りで共通の基点を扱う。作業ツリーの観測中に対象が変化した場合は再取得する。[差分統計](../../crates/git/src/repository_read.rs)

#### Git 履歴の絞り込みと日次集計

`operation.kind=log` は固定 head の履歴をトポロジー・時刻順でたどる。`first_parent: true` は各コミットの第一親に沿い、`base` を併用すると base 自身と全親経由の祖先を除く。日時はタイムゾーン付き RFC 3339 を使い、コミッター時刻が `since` 以上、`until` 未満の範囲で選ぶ。小数秒を保ち、同じ瞬間を表す異なるオフセットは等価になる。履歴上のコミッター時刻は逆行し得る。[履歴走査と日時比較](../../crates/git/src/repository_read.rs)

`author` と `committer` はそれぞれ名前またはメールを、`message` は件名と本文の全文を検索する。有効な UTF-8 を対象に大文字小文字を区別して部分一致を調べ、指定した条件すべてに合う履歴を返す。返却は長さを制限した名前・メールと要約で、切り詰めの有無を示す。[検索と返却](../../crates/git/src/repository_read.rs)

`path` には許可されたリポジトリ相対の通常ファイルパスを一つ指定する。コミットと第一親の blob ID・mode を比較し、root は空ツリーと比較する。改名は元パスの削除と先パスの追加として扱う。private path は入力で拒否される。コミットメッセージや署名は履歴のメタデータで、ファイルパスの除外規則とは別に扱われる。[パス検査](../../crates/git/src/reference.rs)・[ファイル履歴](../../crates/git/src/repository_read.rs)

日次集計では同じ commit SHA を head に固定し、`first_parent: true` と `limit: 1` でその日の開始と翌日の開始をそれぞれ `until` に指定する。開始・終了より前にある最初の結果の SHA を集計の両端にして、`diff` の `comparison: direct` と `stats: summary` を使う。正式公開の日時は [Auto-merge の公開記録](../concepts/formal-integration.md#wiki-と公開)で確認する。[日次境界と差分の試験](../../crates/git/src/repository_read.rs)

ページの上限値は remote MCP で50件に丸められ、出力バイト予算も適用される。条件と実効 `limit` を揃えて `next_cursor` で続ける。カーソルは固定した head・base と走査位置を保持し、非該当のコミットも走査位置に数える。予算からあふれた該当項目は次ページに残る。最終ページが空でも、`complete` と `next_cursor` で終端を確認できる。[継続と予算](../../crates/git/src/repository_read.rs)・[remote の丸め](../../crates/server/src/remote_mcp/repository_read.rs)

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
