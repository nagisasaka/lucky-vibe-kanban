---
type: concept
title: Project と Issue
description: 仕事の識別、本文版、Board 状態と archive。
tags: [project, issue, kanban, lifecycle]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:57:16.058Z
sources:
  - id: openwiki-source-11356f66af906ebb06f3ef2e
    resource: repo://crates/api-types/src/issue.rs
  - id: openwiki-source-4b22159fbec6b4c6f06daedb
    resource: repo://crates/db/migrations/20261129000000_fixed_project_statuses.sql
  - id: openwiki-source-06598e7bd35558e63bc85fa3
    resource: repo://crates/db/migrations/20261202010000_plan_runs_do_not_move_issues.sql
  - id: openwiki-source-a8d53170ef81266aa961ce0e
    resource: repo://crates/db/migrations/20261203000002_monotonic_issue_revision.sql
  - id: openwiki-source-4d33c629124c1d4d07c81965
    resource: repo://crates/db/migrations/20261203041000_guard_unprojected_kanban_starts.sql
  - id: openwiki-source-aaff0d54f55624d2d38d871b
    resource: repo://crates/db/migrations/20261204000000_number_issue_versions.sql
  - id: openwiki-source-5c693a62e6ccf09ccb60592f
    resource: repo://crates/db/src/models/agent_runtime_kanban.rs
  - id: openwiki-source-672c8da0d18c56b60df745a2
    resource: repo://crates/db/src/models/board_tag.rs
  - id: openwiki-source-c01fa644be961cb7ee12d2b5
    resource: repo://crates/db/src/models/integration.rs
  - id: openwiki-source-0f48367503e71396b298f71a
    resource: repo://crates/db/src/models/issue_order.rs
  - id: openwiki-source-a6a66833efdc90f958755f54
    resource: repo://crates/server/src/remote_mcp/issue_tags.rs
  - id: openwiki-source-9e15762bf7a432b7605f8466
    resource: repo://crates/server/src/remote_mcp/issue_write.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-24838d7108e2888a7fdc2714
    resource: repo://crates/server/src/routes/local_remote/issue_archive.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-36bc16e51274306c238a63a2
    resource: repo://packages/web-core/src/features/kanban/model/hooks/useKanbanFilters.ts
  - id: openwiki-source-e0c2de9e01617a8949b78360
    resource: repo://packages/web-core/src/features/kanban/ui/KanbanContainer.tsx
  - id: openwiki-source-b08bc4b26d5050081ad17d9b
    resource: repo://packages/web-core/src/shared/hooks/useBoardProjects.ts
  - id: openwiki-source-d7fe437fc18ac571f2423f37
    resource: repo://shared/remote-types.ts
generated: { by: "codex", at: "2026-12-17T09:57:16.058Z" }
---

# Issue の識別・本文・状態

[Project](project.md) は関連する仕事、状態列、分類を集める単位である。[Issue](issue.md) は達成したい仕事で、Board の Card として表示する。作業場所は [Workspace](workspace.md)、会話と実行は [Session・Agent Run](session-and-agent-run.md) が持ち、一つの Issue に複数の実施を関連付けられる。[schema](../../crates/db/migrations/20260427000000_local_kanban.sql)・[操作の段階](../quickstart.md#操作の段階)

## Project と仕事の識別

Web は認証後に Organization の選択を介さず Project 一覧を取得する。一覧は Project 設定の並び順と作成時刻で整列する。表示用メンバーと旧 stdio の扱いは [ボードのメンバーと認証主体](organization-and-membership.md) を参照する。[Project 購読](../../packages/web-core/src/shared/hooks/useBoardProjects.ts)・[Project 一覧](../../crates/server/src/routes/local_remote.rs)

Project の Repo 群は新規 Workspace の作成プリセットであり、既存 Workspace の branch や Repo 構成を所有しない。作成時に選んだ Repo と target branch は Workspace に保存する。プリセットを後で変更しても既存作業場所は変わらない。[Workspace 作成](../../crates/server/src/routes/workspaces/create.rs)・[Workspace](workspace.md)

Issue の永続 identity は UUID である。表示用 `simple_id` は Project key と Project UUID ごとの高水位番号から作る。allocator は caller の `BEGIN IMMEDIATE` 内で番号を取得し、Issue 作成と一緒に commit する。rollback された未公開予約は再利用できるが、commit 済み番号は Issue 削除で戻らない。移行前に削除済みだった番号の全履歴は復元できない。[allocator](../../crates/db/src/models/issue_number.rs)・[migration](../../crates/db/migrations/20261027090100_issue_number_high_water.sql)

Priority、Tag、担当者、Follower と親子・関連・blocking は別の情報である。親は同じ Project に属し、自己参照と親子循環を拒否する。`related` は逆向き重複を同一関係として扱い、`blocking` は方向を持ち循環を許す。これらの関係は Issue に保存され、作業の優先順や関係の把握に使う。[関係](../../crates/server/src/routes/local_remote/issue_relations.rs)・[共同作業](issue-collaboration.md)

## Issue を分類するタグ

[分類タグ](glossary.md)の定義は Project ごとに共有する。Web・remote MCP・stdio MCP の作成と Web の改名は、前後の Unicode 空白を除いた名前を ASCII の大文字小文字を区別せず完全一致で照合する。新しい名前は1〜500 Unicode コードポイントとし、NUL と予約名 `system` を拒否する。既存の名前にも同じ照合を適用し、照合と書き込みを SQLite の `BEGIN IMMEDIATE` で直列化する。[タグ定義](../../crates/db/src/models/board_tag.rs)

同名が一件なら作成要求は既存の ID・名前・色を返す。旧データに複数候補があるときは候補の ID と名前を返して拒否し、既存行を保存する。Web の改名も別タグとの同名衝突を拒否する。Web が既存の ID を指定して再送する場合は Project・保存名を前後 trim した値・色が作成内容と一致する必要がある。[Web API](../../crates/server/src/routes/local_remote.rs)・[照合と再送](../../crates/db/src/models/board_tag.rs)

MCP からの定義前に確認する事項と再送手順は [MCP で分類タグを定義する](../integrations/remote-access.md#mcp-で分類タグを定義する)にある。Web で付与に失敗した場合は[起票とタグ付与の復旧](kanban-board.md#起票とタグ付与の復旧)を参照する。

## 本文版と現在仕様

Issue を開いたら、いま閲覧している版と起動や統合に使う現在版を確認する。過去の依頼を調べるときはその時点で固定した入力を読む。

`issue_versions` は Issue ごとに1から始まる連番と不変の版 ID を保存する。複製は選んだ版の本文と条件を最大番号の次へコピーし、結果は空にする。最大番号が現在仕様となる。複製時点で旧版の仕様と受入結果は固定され、閲覧タブの変更で採用仕様は変わらない。詳しくは [Issue の仕様と受入記録](issue.md#仕様と受入記録) を参照する。`local_issues.description` には現在版の本文を同期する。[版 schema](../../crates/db/migrations/20261204000000_number_issue_versions.sql)・[版 API](../../crates/server/src/routes/local_remote/issue_versions.rs)

版編集は観測した版の revision を照合する。Issue 側からの仕様編集は現行版 ID と版 revision も照合し、読取後に新しい版ができていれば拒否する。コメントの review target や統合 revision は別に管理する。版操作だけで Run は開始せず、既送信 prompt や受付済み統合 snapshot は保存時点の内容を保つ。[版 API](../../crates/server/src/routes/local_remote/issue_versions.rs)・[レビュー](issue-collaboration.md)

現在版の本文・受入条件・受入結果が変わると、同じトランザクションでキーワード索引も更新する。選択した版と現在のコメントを扱う意味索引の更新は [Issue 検索](issue-search.md) を参照する。[版 API](../../crates/server/src/routes/local_remote/issue_versions.rs)

Issue の更新時刻を使う revision は、手動編集、複製、列の自動遷移、archive などの書込みで単調に進む。SQLite で次の時刻を表せないときは書込みが失敗する。移行前に失われた時刻は復元できないため、現在版の仕様編集は現行版 ID と仕様 revision を照合し、Issue 属性の競合判定には Issue revision を使う。[revision の SQL](../../crates/db/migrations/20261203000002_monotonic_issue_revision.sql)・[版更新](../../crates/server/src/routes/local_remote/issue_versions.rs)

## Board の状態と実行

[Column](column.md) の固定種別と保存済みの実効モードが、自動更新を決める。通常 Issue の Ready・In Progress・In Review・Done と、TODO から始めた REVIEW を対象とする。受付や起動要求の段階では列を保ち、Host が保存した実プロセス開始を使う。Cancelled と手動列は自動で移動しない。[通常 Run](../../crates/db/src/models/agent_runtime_kanban.rs)・[実行モード](agent-run.md#実行モードと-plan-の完了)

| モード | 実行開始 | 一連の実行の終了 |
| --- | --- | --- |
| CODE / GOAL | In Progress に移り、実装 Run が所有権を持つ | 成否を問わず In Review に移る |
| PLAN / REVIEW | 所有者がいない対象列から一時的に In Progress に移り、元の列を保存する | 保存した列が有効なら復帰する |
| TODO の REVIEW | 実プロセス開始で一時的に In Progress に移り、REVIEW 限定が続く | 最後の関連 Run の終了またはリンク解除で TODO に戻る |

入力待ち・承認待ち・停止処理中は進行中として扱う。同じ Issue の別 Workspace／Session も含め、該当する進行中 Run が残っている間は終了先を確定しない。実装の開始は調査の所有権を引き継げる。実装の所有者候補は実プロセスの開始時刻で選び、同時刻の UUID は決定的な順序だけを与える。Run の成否は Run 側で確認する。[同期と所有権](../../crates/db/src/models/agent_runtime_kanban.rs)

手動で列を指定すると、同じ列を指定した場合も所有者と復帰先を解除する。保存された手動編集時刻が開始時刻と同じか新しければ、遅れて届いた Started は新しい所有者にならない。移行前から管轄する所有者は保持し、旧 Started の扱いには Running が投影済みだったかを使う。未投影の旧開始だけで移行前の手動指定を上書きしない。[手動更新](../../crates/server/src/routes/local_remote.rs)・[移行](../../crates/db/migrations/20261203041000_guard_unprojected_kanban_starts.sql)

Auto-merge や OpenWiki の専用 Issue は、生成時の由来と製品の結果記録から状態を更新する。手動列等では状態移動だけを省略し、製品の記録は保存する。[生成状態](../../crates/db/migrations/20261129000000_fixed_project_statuses.sql)・[Auto-merge](formal-integration.md)

Team / Personal は同じ Issue 集合に対する表示 preset であり、権限境界ではない。検索・filter・表示 sort は view 設定で、手動並べ替えや列間移動は共有 Issue の rank/status を変更する。「ブロック中を隠す」は、固定の Done または Cancelled にいる blocker を解決済みとして扱う。非表示の手動列や右端の手動列でもブロックは続く。[view](../../packages/web-core/src/shared/stores/useUiPreferencesStore.ts)・[固定終端の選択](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)・[filter](../../packages/web-core/src/features/kanban/model/hooks/useKanbanFilters.ts)

検索の直接一致は title・simple ID・番号で行う。関連展開は読み込み済み同一 Project の `related` を双方向にたどり、親子や blocking を勝手に展開せず、欠落端点を追加取得しない。[検索](../../packages/web-core/src/features/kanban/model/searchKanbanIssues.ts)

### 列内の手動順

通常の Web・remote MCP・stdio MCP 起票は、`sort_order` を省略してサーバーに順位の決定を任せる。手動順を選んでいる場合、サーバーは作成トランザクションで所属列の先頭を昇順なら最小値 − 1、降順なら最大値 + 1 に設定する。空列の初期順位は 0 である。呼び出し側が数値を明示した場合はその値を使う。タイトルなどの明示ソートや既定の優先度で並ぶ Personal では、自動の順位更新を省く。[順位の決定](../../crates/db/src/models/issue_order.rs)・[作成トランザクション](../../crates/server/src/routes/local_remote.rs)

本文・受入条件の保存と [Run](agent-run.md) の開始・新しい attempt の開始、入力待ち・承認待ちへの遷移、終端への遷移も手動順の先頭移動に反映する。Run は CODE・GOAL・PLAN・REVIEW で共通して、正規イベントを保存するトランザクションで、その時点の所属列の順位を更新する。自動で列が変わる場合は移動先の順位を設定する。同じ待機状態を繰り返し通知した場合、同じ attempt が待機を解除した場合、ログが届いた場合は順位を保つ。[本文保存](../../crates/server/src/routes/local_remote/issue_versions.rs)・[Run と順位](../../crates/db/src/models/agent_runtime_kanban.rs)

手動のドラッグ＆ドロップは観測した順位を照合して指定位置を保存する。照合前に別の更新で順位が進んだ場合は新しい順位を優先する。競合した操作が列間移動を伴う場合は移動先の先頭に反映する。[順位ガード](../../crates/server/src/routes/local_remote.rs)・[画面からの保存](../architecture/web-and-sync.md#board-snapshot-と書込み)

## Archive、削除、実施

Issue の `archived` は通常表示から外す属性で、status や Workspace archive と独立する。既存の関連実行は続けられるが、新規 Workspace・候補と新しい link は拒否される。解除後は再び可能になる。[archive schema](../../crates/db/migrations/20261025150000_issue_archive.sql)

Archive の確認は Issue とリンク集合、各 Workspace と任意の Workspace archive 指定を固定する。対象 Workspace を含める場合は、LVK が管理する実行・書き込み処理の収束と [配信中の開発用フロントエンドの保護](workspace.md#共有領域と寿命) を確認する。履歴と Git branch を保ちながら worktree を削除対象にする。確認 token は caller と対象に束縛され10分で失効する。物理変更後の DB 失敗は rollback だけでファイル復元を証明できず、結果不明として receipt と実状態を調べる。[archive](../../crates/server/src/routes/local_remote/issue_archive.rs)・[Workspace archive](workspace.md)

Issue の物理削除は archive と異なり復元操作ではない。単一 Issue の UI では直接リンクした Workspace の削除を任意に選べ、既定は OFF である。選択時は同じ稼働・配信保護を確認し、DB commit 後に物理 cleanup を記録する。外部 Workspace は除外し、失敗や結果不明を成功と扱わない。MCP は `prepare_issue_delete` で直接リンクした管理 Workspace を含む対象を確認できる。表示された対象を人が確認した後に `confirm_issue_delete` を使う。[削除](../../crates/server/src/routes/local_remote/issue_delete.rs)

通常の link は孤立した interactive Workspace を対象とし、既存 link を暗黙に付け替えない。unlink は関連の削除であって作業ファイルの削除ではない。実施から検証・統合までの順序は[作業フロー](../workflows/task-to-integration.md)に置く。[link](../../crates/server/src/routes/workspaces/links.rs)

Project の [Notes](design-notes.md) は、Issue とは独立して設計判断を記録する。Project 移送はインスタンス全体や Git の backup ではなく、選択した LVK 所有記録の追加 import である。[移送](project-transfer.md)

採番、状態投影、archive の DB・隔離 fixture は対応する競合と回復境界を検査する。稼働 DB、実 provider や物理端末の受入をこの説明から推定しない。[採番 tests](../../crates/db/src/models/issue_number_tests.rs)・[状態 tests](../../crates/db/src/models/agent_runtime_kanban_tests.rs)・[archive tests](../../tests/issue-archive/VALIDATION.md)
