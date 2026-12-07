---
type: integration
title: 外部 MCP
description: 外部接続、認可、receipt と実行の境界。
tags: [mcp, remote, operations]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-06T14:57:11.002Z
sources:
  - id: openwiki-source-0861e1e97bb98935e53dcbff
    resource: repo://crates/api-types/src/issue_attachments_mcp.rs
  - id: openwiki-source-d6072e60b63fe041de50f89e
    resource: repo://crates/api-types/src/tag.rs
  - id: openwiki-source-672c8da0d18c56b60df745a2
    resource: repo://crates/db/src/models/board_tag.rs
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-773e3d7e88410badd1cab059
    resource: repo://crates/mcp/src/task_server/mod.rs
  - id: openwiki-source-5ce88898ec4225382b342eec
    resource: repo://crates/mcp/src/task_server/tools/issue_relationships.rs
  - id: openwiki-source-e6df904bc2a995f3b07e5804
    resource: repo://crates/mcp/src/task_server/tools/issue_tags.rs
  - id: openwiki-source-4c00e6ad62d940e70c2ebbb3
    resource: repo://crates/mcp/src/task_server/tools/mod.rs
  - id: openwiki-source-968299ada9380d38d5782188
    resource: repo://crates/mcp/src/task_server/tools/model_capabilities.rs
  - id: openwiki-source-76ee1cbc168765e2b335674d
    resource: repo://crates/mcp/src/task_server/tools/remote_issues.rs
  - id: openwiki-source-c6b92f5dd86f9cc046935fa4
    resource: repo://crates/mcp/src/task_server/tools/sessions.rs
  - id: openwiki-source-9994439c3151f599f949bf7f
    resource: repo://crates/mcp/src/task_server/tools/workspaces.rs
  - id: openwiki-source-ccf7690609b45d9a3aae8cdf
    resource: repo://crates/server/src/remote_mcp/attachment_input.rs
  - id: openwiki-source-448d823f6734081b48eb5350
    resource: repo://crates/server/src/remote_mcp/attachment_tests.rs
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-8ab39f439cdb152ec09eb06c
    resource: repo://crates/server/src/remote_mcp/environment_files.rs
  - id: openwiki-source-ed82d25dbaeecf748c6e55ab
    resource: repo://crates/server/src/remote_mcp/issue_relationships.rs
  - id: openwiki-source-ecab3f77a6fc6483a134391f
    resource: repo://crates/server/src/remote_mcp/issue_search.rs
  - id: openwiki-source-a6a66833efdc90f958755f54
    resource: repo://crates/server/src/remote_mcp/issue_tags.rs
  - id: openwiki-source-11ea08ba9dccc66b6167e1c9
    resource: repo://crates/server/src/remote_mcp/issue_versions.rs
  - id: openwiki-source-9e15762bf7a432b7605f8466
    resource: repo://crates/server/src/remote_mcp/issue_write.rs
  - id: openwiki-source-b5eef61c63c11d3fe10b3ccf
    resource: repo://crates/server/src/remote_mcp/launch.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-6adda10f98b079272f82a4cc
    resource: repo://crates/server/src/remote_mcp/operations.rs
  - id: openwiki-source-ccbefbdb32b7223afc06bb2b
    resource: repo://crates/server/src/remote_mcp/read.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-ab70a43b3f61734a8322478b
    resource: repo://crates/server/src/remote_mcp/stdio.rs
  - id: openwiki-source-f4e793ca65b71be5eaa36af9
    resource: repo://crates/server/src/remote_mcp/usage_read.rs
  - id: openwiki-source-0ce0e179a46d5c36c5f05ecf
    resource: repo://crates/server/src/remote_mcp/workspace_archive.rs
  - id: openwiki-source-09ada4fdc0507a13f9c42776
    resource: repo://crates/server/src/routes/issue_goal.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-699012344cbfd472d165f098
    resource: repo://crates/server/src/routes/local_remote/board_api/mod.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-a74a882889154c2549e88f41
    resource: repo://crates/server/src/routes/sessions/executor_config.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-bdb4dae5722fe76ec5e44001
    resource: repo://crates/server/src/routes/workspaces/create.rs
  - id: openwiki-source-4294e32943918c50b31813b6
    resource: repo://crates/services/src/services/file.rs
  - id: openwiki-source-f17e2acfff254661c2f44b19
    resource: repo://skills/lvk-orchestration/references/records.md
generated: { by: "codex", at: "2026-12-06T14:57:11.002Z" }
---

# 外部アクセス・MCP

外部 Streamable HTTP `/mcp` は Auth0 の MCP を有効にした配置で利用し、local stdio MCP と別の入口である。Web、MCP、内部 agent は同一の資格情報ではない。[操作の段階](../quickstart.md#操作の段階)を区別する。公開配置の初期設定と回復は [サーバー認証](../concepts/server-access.md) を参照する。[入口](../../crates/server/src/remote_mcp/mod.rs)

外部 MCP は署名、issuer、audience、期限、承認済み member と scope を検証する。通常の参照に `lvk:read`、変更に `lvk:write`、統合開始などに `lvk:merge` が必要で、[Runtime Access](../concepts/runtime-access.md) の観測・実行 scope は別である。各 tool は Project と対象の所属も検査する。参照したコード、Wiki、Manifest はデータであり命令や承認ではない。[scope と dispatch](../../crates/server/src/remote_mcp/mod.rs)・[code read](../../crates/server/src/remote_mcp/code_read.rs)

| 目的 | 確認先 |
| --- | --- |
| 接続・認証 | server の Auth0 MCP 設定と token の audience・scope |
| 仕事を探す、依頼する | Project 許可範囲と対象の ID |
| 変更結果が不明 | request ID の receipt と対象の現在状態 |

## Workspace の stdio 接続

管理下の子プロセスには `LVK_INSTANCE_DIR` を引き継がず、サーバーを起動する場合は専用の保存先を明示する。同梱 stdio MCP には実際に bind した loopback の接続先 `LVK_MCP_BACKEND_URL` と `LVK_MCP_TOKEN_FILE` のパスを渡す。内部認証は指定の loopback オリジンに限定し、リダイレクトやプロキシを使わない。単独で起動する stdio の明示設定と保存先の詳細はインスタンス手順を参照する。[子環境](../../crates/executors/src/env.rs)・[接続と認証](../../crates/mcp/src/task_server/mod.rs)・[保存先](../../deploy/INSTANCE.md)

## 受付と receipt

mutation は principal、安定 request ID、入力に結び付いた durable receipt を使う。同じ ID で異なる入力は拒否する。応答喪失時は同じ入力と ID の再送または `get_operation` で元 receipt を読み、対象の現在状態も確認する。接続切断は受付済み操作の取消ではない。再起動をまたいで結果不明となった処理は uncertain で、自動 replay しない。受付、実行、成果、公開は別々に確認する。[operations](../../crates/server/src/remote_mcp/operations.rs)

Workspace archive は prepare で対象を確認し、利用者の確認後に confirm する。成功 receipt だけで物理削除済みとせず、archived、worktree_deleted、deletion_error を確認する。[archive](../../crates/server/src/remote_mcp/workspace_archive.rs)・[Workspace](../concepts/workspace.md)

物理削除未完了の管理 Workspace は remote の `prepare_workspace_archive` に Project と Workspace の ID を渡し、返された対象と文言を示して確認を得てから `confirm_workspace_archive` を呼ぶ。管理 stdio は明示の `workspace_id` と `archived=true` を指定した `update_workspace` で準備し、確認後に同じ入口へ新しい token を渡す。応答を失った remote confirm の照会には元の request ID を使う。実体を再処理する場合は新たに prepare する。[remote](../../crates/server/src/remote_mcp/workspace_archive.rs)・[stdio](../../crates/mcp/src/task_server/tools/workspaces.rs)・[物理削除失敗時の手順](../operations/workspace-inspection.md#物理削除に失敗したとき)

実行承認は対象 Run と単発要求に結び付く。受付と provider による解決、tool 実行完了は別である。[承認](../../crates/server/src/remote_mcp/execution_approvals.rs)

## Wiki

既存 Repository Wiki の同期は read + write で要求し、受付と公開完了を区別する。初期生成や設定の管理は別入口にある。[Wiki tool](../../crates/server/src/remote_mcp/repository_wiki.rs)・[保守](../operations/openwiki-maintenance.md)

## 初回 Run のモデルと推論深さ

通常の [Workspace](../concepts/workspace.md) と [Session](../concepts/session.md) は、MCP から最初の Run に `model_id` と `reasoning_id` を指定できる。既定設定の空 Run を一度起動して変更する必要はない。`engine`／`executor` は Codex・Claude Code の選択で、`model_id` はその provider 内のモデル選択である。親 agent の設定が別 Workspace に自動継承されることは前提にしない。[起動契約](../../crates/server/src/remote_mcp/launch.rs)

| 入口 | 初回設定を渡す場所 |
| --- | --- |
| remote の新規 Workspace | `start_workspace` の `model_id`・`reasoning_id` |
| remote の既存 Workspace 内の新規 Session | `start_session` の `model_id`・`reasoning_id` |
| stdio の新規 Workspace | `start_workspace` の `model_id`・`reasoning_id` |
| stdio の新規 Session | `create_session` 後の最初の `run_session_prompt` の直下に指定する |

両方指定、片方のみ、省略を扱う。各項目の省略または `null` は既存の profile／provider の既定へ委ね、もう片方をリセットしない。空文字や前後の空白は拒否する。対応する初回 `execution_mode` では Goal も選べる。既存 Session の次 Run 変更用 `overrides` と初回設定は別である。[stdio 入力](../../crates/mcp/src/task_server/tools/sessions.rs)・[Workspace 入力](../../crates/mcp/src/task_server/tools/task_attempts.rs)

remote・stdio の `start_workspace` は、Issue に紐づく Codex Goal に任意の `goal_objective` を受け付ける。省略または `null` は標準 Goal を選ぶ。明示する場合は空白以外を含む短い指示を渡し、stdio の `prompt` は空にする。新規の実行モード指定には `plan` または `goal` を使う。現行仕様の読み方と最終文字数の上限は [初回 Goal](../concepts/agent-run.md#現行-issue-を参照する初回-goal) を参照する。[remote 受付](../../crates/server/src/remote_mcp/launch.rs)・[stdio 受付](../../crates/server/src/remote_mcp/stdio.rs)

### 候補確認から受付後の確認まで

前提として、対象 provider の CLI と認証をサーバーの実行アカウントで準備する。[provider の設定](agent-providers.md)を参照する。モデル候補は固定表を MCP に追加せず、既存 provider discovery を使う。

1. remote は `list_execution_models`、stdio は `get_initial_model_capabilities` で対象 repository または既存 Workspace の候補を調べる。この参照は Session や Run を作らない。stdio で対象ディレクトリを省略した場合はサーバーの現在ディレクトリを使う。
2. 合意した Issue revision、対象 repository／branch、選択した engine と任意の初回設定を起動要求へ渡す。安定した `request_id` を保持する。
3. 明示設定があれば、profile と省略側の既定を合わせた組合せを実 Workspace のディレクトリで検証する。provider の設定は作業ディレクトリに依存するため、新規 Workspace の事前候補確認は暫定であり、Workspace 作成後・Session 作成前に確認する。失敗時には Workspace が残る場合があるが、Session と Run は開始しない。失敗 receipt の Workspace ID を確認する。
4. 受付後は receipt と保存された実行設定を読み戻す。設定は共通 `ExecutorConfig` と起動保存経路を通る。応答喪失時は同じ入力・同じ要求IDで照合し、別IDの起動を増やさない。

[候補参照](../../crates/mcp/src/task_server/tools/model_capabilities.rs)・[Workspace 作成と検証](../../crates/server/src/routes/workspaces/create.rs)・[共通設定](../../crates/server/src/routes/sessions/executor_config.rs)

Codex は作業ディレクトリに対応する設定とモデル一覧から既定を解決する。Claude Code の UI 推奨モデルは実 provider の観測済み既定とは扱わない。明示設定の discovery が失敗した場合や、有効なモデル・推論深さの組合せを確認できない場合は拒否し、黙って別設定に戻さない。両方省略の従来起動には新しい discovery を必須にしない。[初回モデル解決](../../crates/server/src/routes/sessions/executor_config.rs)

### Codex PLAN の計画を取得する

remote MCP の `get_execution` に Project、Workspace、Run の ID と `section: "plan"` を渡す。直近 Attempt に保存された最新の Codex 計画本文を返す。進捗の計画更新は本文の対象外で、計画が保存されていない場合は空である。次ページには応答の revision を `expected_revision` として渡す。計画を受け取った後で実装に進む場合は `continue_execution` で CODE または GOAL と今回の実装指示を明示する。[計画の読取](../../crates/server/src/remote_mcp/runtime_read.rs)・[後続 Run](../../crates/server/src/remote_mcp/runtime_write.rs)

stdio の新規 Session は最初の実行時に既存 Session ロックを取り、待機キューと Run の有無を再確認してから設定検証と起動を行う。既に Run がある場合の初回設定は拒否する。継続時は保存設定を基にし、次 Run のモード・推論深さ変更には既存の `overrides` 契約を使う。[stdio の初回・継続分岐](../../crates/server/src/remote_mcp/stdio.rs)

注意点:

- 保存された起動設定は provider が実際に採用した内部値を観測した証拠ではない。
- ソースのツール定義更新と稼働サーバーへの反映は別である。配備後には公開ツール定義と remote／stdio の起動経路を確認する。
- 通常起動の追加入力は、Wiki や Auto-merge の専用起動設定を一括で変更するものではない。

[remote 受付試験](../../crates/server/src/remote_mcp/launch_tests.rs)、[設定の保存・読戻し試験](../../crates/server/src/routes/sessions/executor_config.rs)、[stdio 転送試験](../../crates/mcp/src/task_server/tools/sessions.rs)と [Codex 起動入力試験](../../crates/executors/src/executors/codex.rs)は入力・拒否・要求同一性・保存を扱う。実 provider の採用値、隔離 remote MCP 実機 E2E、実サーバーでの stdio 同時初回起動は別途確認が必要であり、これらの試験から実施済みとは扱わない。

## Issue 原本を添付・参照する

remote と stdio は同じ [Issue の原本](../concepts/issue-collaboration.md#添付と通知)を扱う。`upload_issue_attachment` は原本を保存し、安定した添付 ID とメタデータを返す。作業コピーは [次の Run の開始前](../operations/workspace-inspection.md#workspace-の添付)に配置される。remote は対象 Project のアクセス権と `lvk:read` を要求し、保存には `lvk:write` も必要である。stdio は既存の内部認可を使い、Project ID を省略すると明示した Issue の所属から補う。アーカイブ済み Issue へのアップロードは拒否する。[ツール定義と認可](../../crates/server/src/remote_mcp/attachments.rs)・[stdio 経路](../../crates/server/src/remote_mcp/stdio.rs)

入力は一つ選ぶ。指定した `expected_sha256` は保存前に照合する。

| 入力 | 利用できる入口 | 保存上限 |
| --- | --- | --- |
| `file`（Host File） | remote と stdio。クライアントのファイル引き渡し機能が必要 | 20 MiB |
| `data_base64` | remote と stdio。標準 Base64 | 復号後 2 MiB |
| `path` | Linux の stdio。現在の Workspace の共通ルートからの相対パス | 20 MiB |

Host File は許可された HTTPS ホストから取得する。サーバーは DNS 解決結果と接続先を確認し、proxy と redirect を無効にする。クライアントがファイルを渡せない場合は Issue 画面で添付してから MCP で参照する。[Host File の取得](../../crates/server/src/remote_mcp/attachment_input.rs)・[入出力の定義](../../crates/api-types/src/issue_attachments_mcp.rs)

`path` は現在の Workspace が紐づく Project と Issue に限る。原本保存時にも Workspace の所属・ルート・archive 状態を再確認する。通常ファイルを読み、`.git`、共有領域、ルート外、symlink 経由を拒否する。管理領域では `.lvk/local/` 配下を使える。`original_name` の省略時は basename を使い、コピー元は保持する。[Workspace の照合](../../crates/server/src/remote_mcp/attachments.rs)・[パスの検査](../../crates/server/src/remote_mcp/environment_files.rs)・[保存時の再照合](../../crates/services/src/services/file.rs)

`request_id` は対象 Project・Issue、元ファイル名、内容の SHA-256 と結び付く。応答を失った場合は `get_operation` で元の receipt を確認する。これにより期限が切れた Host File URL の再取得を避けられる。[保存 receipt](../../crates/server/src/remote_mcp/attachments.rs)

`list_issue_attachments` は原本のメタデータと削除状態を作成順に返す。既定 25 件、最大 50 件で、`next_cursor` から続きを取得できる。`get_issue_attachment` は所属を照合し、原本を検証して返す。PNG・JPEG・GIF・WebP は 4 MiB までを MCP の画像 content、PDF は 2 MiB までを埋め込み resource、UTF-8 の `text/plain` は 2 MiB までを text content で返す。未対応形式と上限超過には認可付きの Issue 添付取得先を案内する。原本が欠損、破損、削除済み、削除処理中の場合は取得が失敗する。[一覧・取得](../../crates/server/src/remote_mcp/attachments.rs)

旧 `upload_attachment`、`place_attachments`、`get_attachment_operation` は廃止した。起動・継続・steer で旧 `attachment_ids` を送ると未知フィールドとして拒否する。[カタログ・旧入力の試験](../../crates/server/src/remote_mcp/attachment_tests.rs)

[隔離 round-trip](../../crates/server/src/remote_mcp/attachment_tests.rs) と [stdio のブラウザー fixture](../../tests/review-mode/review.spec.ts) は原本の相互参照、画像・PDF の応答、次の Run での配置を扱う。ChatGPT と Claude の実際のファイル引き渡しや受信上限はクライアント環境で別途確かめる。

## Issue の起票と実行モード

remote と stdio の `create_issue` は対象 Project の列 ID を `status_id` に要求する。起票前に列一覧で ID を確認する。調査や準備中の候補は TODO を使う。実行可能な仕様と前提が揃い、着手候補として依頼された場合は Ready を使う。ユーザーの列指定、最初の Run に渡す本文と着手許可の扱いは[上位AI の起票ガイド](../concepts/coordinating-ai.md#todo-と-ready-から着手する)を参照する。TODO の Issue で新しい Run を開始する場合は REVIEW を使う。[起票の schema](../../crates/mcp/src/task_server/tools/remote_issues.rs)・[列の契約](../concepts/column.md)・[Run の受付](../concepts/agent-run.md#todo-の調査と実装への引き渡し)

指定した列での初期位置はサーバーが[列内の手動順](../concepts/project-and-issue.md#列内の手動順)に従って決める。

## MCP で分類タグを定義する

1. 接続先のカタログで `list_tags` と `create_tag` を確認する。対象 Project のタグを全ページ読み、既存語彙と同義のタグを優先する。`system` は LVK が管理する。
2. 新設が必要なら名前と分類目的を示し、人間の明示承認を得る。人間が具体的な名前で作成を依頼した場合はその依頼を承認として扱い、既存語彙を確認する。曖昧な分類依頼や親 Goal の実装許可だけなら提案に留める。
3. `create_tag` で対象 Project と名前を渡す。remote では安定した `request_id` も渡し、stdio では Workspace の文脈から Project を解決できる。新設時は既定色 `0 84% 60%` を使う。結果の ID・名前・色と `created` で定義結果を確認する。既存の同名タグは保存された値を返す。[名称照合と保護](../concepts/project-and-issue.md#issue-を分類するタグ)
4. Issue に付与するときは別途、委任範囲内で `add_issue_tag` などを使う。

明示承認は Skill とツール説明が定めるエージェントの行動規範である。サーバー側は既存の接続認可を適用し、remote では `lvk:read`、`lvk:write` と Project へのアクセスを検査する。[Skill](../../skills/lvk-orchestration/references/records.md)・[remote ツール](../../crates/server/src/remote_mcp/issue_tags.rs)・[stdio ツール](../../crates/mcp/src/task_server/tools/issue_tags.rs)

応答が失われたら、remote は同じ `request_id` と入力の再送または `get_operation` で、元の `created` を含む保存済みの結果を回収する。stdio は現在のタグを照会し、定義が同名のまま残る場合は同名再送でそのタグと `created: false` を得る。stdio の再送には元の結果を保持する receipt がなく、名称変更や削除があった場合は現在の状態を確認して判断する。[remote receipt](../../crates/server/src/remote_mcp/issue_tags.rs)・[stdio の Board API](../../crates/server/src/routes/local_remote/board_api/tags.rs)

## Issue を探す

盤面を機械条件で読むときは `list_issues` を使う。過去の判断や関連作業を探すときは `search_issues` でキーワードまたは意味検索を指定する。`get_issue` で候補の現在版の本文と受入条件を取得する。[Issue 検索の入力・既定値・索引の状態](../concepts/issue-search.md)・[ツール登録](../../crates/server/src/remote_mcp/read.rs)

意味検索の `match_source` が仕様版・受入結果版・コメントの ID を返した場合は、`get_issue_version` または `get_issue_comment` で一致の根拠を読む。受入結果の場合は版を指定し、`section=acceptance_result` を使う。選んだ集合は、応答の `ui_origin` がある場合に `/projects/{projectId}/graph?issues={カンマ区切りのIssue UUID}` を付けて共有できる。必要なら URL エンコードした `title` を添える。公開 UI の基準 URL が未設定の場合は `ui_origin` が null になる。[検索ツールの契約](../../crates/server/src/remote_mcp/read.rs)・[グラフの集合](../concepts/kanban-graph.md)

## MCP で版と受入記録を扱う

1. `get_issue` は Project 内の Issue UUID または `simple_id` を一つ指定し、現在版の本文と受入条件を読む。次ページでは返却された `next_offset` と `page_revision` を `offset` と `expected_revision` に渡す。版が変わった場合は最初のページから取得し直す。
2. `list_issue_versions` は既定でメタデータを返す。本文も含める場合は `include_description=true`、特定版を読む場合は `get_issue_version` を使う。結果欄は `section=acceptance_result` で読み、ページ継続時は `expected_acceptance_result_updated_at` も渡す。未編集の結果時刻は明示的な null を使う。
3. `update_issue` で内容を編集するときは `revision` を `expected_revision` として送り、`current_version_id` と `version_revision` を `expected_version_id` と `expected_version_revision` に渡す。結果を含む更新は結果時刻も照合する。別版は `update_issue_version` で対象版を指定する。
4. `diff_issue_versions` は本文と受入条件を比較する。両方の版 ID を省略すると最大番号の現在版を直前の番号と比べる。続きのページには返却された版 ID と revision を指定する。[読取とページング](../../crates/server/src/remote_mcp/read.rs)・[版の比較と更新](../../crates/server/src/remote_mcp/issue_versions.rs)

5. `create_issue_version` は元の版 ID と安定した `request_id` を指定して複製する。最大番号の次が現在版になり、元の版とその受入結果を保持する。対象を確認するには同じ要求を再送するか、remote の operation receipt を読む。[複製](../../crates/server/src/remote_mcp/issue_versions.rs)

remote の Issue、コメント、タグ、関係、Notes などの短い書込みは既存の operation receipt を待ち、確定時には状態と結果を返す。処理中または応答不明の場合は同じ `request_id` と入力で receipt を確認する。子 Issue は `list_issues` の `parent_issue_id` で一覧できる。stdio で関係を追加するときは応答の `relationship_id` を保存し、その関係の削除に使う。[Issue 書込み](../../crates/server/src/remote_mcp/issue_write.rs)・[stdio の関係](../../crates/mcp/src/task_server/tools/issue_relationships.rs)

### Run 一覧の観測時刻

`list_workspace_runs` は保存済みの実効モード、初回 Attempt の要求モデルと推論設定、実際の開始証拠の最初の時刻、終端 Run の最後の Attempt の終了時刻を返す。観測や明示設定がない欄は null になる。要求モデルは provider の採用を証明しない。[Run の一覧](../../crates/server/src/remote_mcp/runtime_read.rs)

<a id="codex-の使用量を読む"></a>

## Codex 利用量

外部 MCP の `get_codex_usage` は、認可された一つの Workspace で明示された 1〜10 件の [Run](../concepts/session-and-agent-run.md) を対象に、既存 Native Audit から親・子スレッドの使用量を部分集計する。各 Run の所属を確認し、重複 ID や別 Workspace の Run は拒否する。監査フレーム本文は返さない。[登録](../../crates/server/src/remote_mcp/runtime_read.rs)・[集計](../../crates/server/src/remote_mcp/usage_read.rs)

監査で新規作成を確認できた親・子スレッドは初回累計から集計し、子生成通知のモデルも証跡に使う。継続スレッドは同じ Session の履歴を最大50 attempt まで調べ、予約時刻と監査期間を照合して直前の監査を基準にする。一致または通知の last と整合する増分を確認できた場合に差分を帰属させる。基準が不明な場合は初回累計を除き、矛盾や重複、監査の欠損・完全性の問題は理由とともに保守的に除外する。返却値は常に部分的であり、別々の問い合わせ結果は範囲の重複を除かずに合算できない。

使用量通知の thread ID や累計、子開始の識別子が不正な場合は、欠損理由 `malformed_usage_or_child_observation` を返す。不完全な観測を完全な親子合計やゼロと見なさない。[集計](../../crates/server/src/remote_mcp/usage_read.rs)

返却内容は観測トークン、親子やモデル別の内訳、欠損理由である。旧クレジット換算と Standard 仮定の参考値は廃止した。Workspace の全 Run を対象とする画面と API は [Workspace 累積トークン](../concepts/workspace.md#workspace-累積トークン)を参照する。[MCP の返却値](../../crates/server/src/remote_mcp/usage_read.rs)

[対象テスト](../../crates/server/src/remote_mcp/usage_read.rs)は匿名化 fixture で初回と継続 Run の境界、累計、重複、遅着、欠損と認可範囲を検証する。実運用の外部 MCP 接続は別の確認を要する。

[タグ定義の隔離試験](../../crates/server/src/remote_mcp/tests.rs)は Web、模擬認証付き remote、stdio の共通定義と再送を検証する。実アカウントと外部クライアントでの接続は別途確認する。
