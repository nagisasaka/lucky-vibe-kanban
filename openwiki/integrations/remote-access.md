---
type: integration
title: 外部 MCP
description: 外部接続、認可、receipt と実行の境界。
tags: [mcp, remote, operations]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-18T19:07:32.559Z
sources:
  - id: openwiki-source-e2c7a649f3ab6be373c73099
    resource: repo://assets/instructions/interaction.yaml
  - id: openwiki-source-0861e1e97bb98935e53dcbff
    resource: repo://crates/api-types/src/issue_attachments_mcp.rs
  - id: openwiki-source-672c8da0d18c56b60df745a2
    resource: repo://crates/db/src/models/board_tag.rs
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-f4e0f9b2ce513d3f8b8b070e
    resource: repo://crates/executors/src/executors/provider_adapter.rs
  - id: openwiki-source-01f541b4ef43a9a25097e1a3
    resource: repo://crates/mcp/src/bin/lvk_mcp.rs
  - id: openwiki-source-dbe8e23a7fcb7bf62d21a097
    resource: repo://crates/server/src/change_manifests.rs
  - id: openwiki-source-ccf7690609b45d9a3aae8cdf
    resource: repo://crates/server/src/remote_mcp/attachment_input.rs
  - id: openwiki-source-448d823f6734081b48eb5350
    resource: repo://crates/server/src/remote_mcp/attachment_tests.rs
  - id: openwiki-source-b5d7c5a5b00efaa28b3e1777
    resource: repo://crates/server/src/remote_mcp/attachments.rs
  - id: openwiki-source-19967234b114611effc8ff35
    resource: repo://crates/server/src/remote_mcp/board_input.rs
  - id: openwiki-source-09ec6da6baffe6f91f3f2cee
    resource: repo://crates/server/src/remote_mcp/change_manifests.rs
  - id: openwiki-source-a5de255a5724c6e9e60a8fb7
    resource: repo://crates/server/src/remote_mcp/execution_hosts.rs
  - id: openwiki-source-c6cef0b7a19bde7c9d12ab1e
    resource: repo://crates/server/src/remote_mcp/interaction_settings.rs
  - id: openwiki-source-baadfd16fa9d31d06a1e6eb1
    resource: repo://crates/server/src/remote_mcp/issue_archive.rs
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
  - id: openwiki-source-62a076acbf3183e887b184c1
    resource: repo://crates/server/src/remote_mcp/merge_read.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-6adda10f98b079272f82a4cc
    resource: repo://crates/server/src/remote_mcp/operations.rs
  - id: openwiki-source-202693827acda4283453b799
    resource: repo://crates/server/src/remote_mcp/provider_usage.rs
  - id: openwiki-source-ccbefbdb32b7223afc06bb2b
    resource: repo://crates/server/src/remote_mcp/read.rs
  - id: openwiki-source-aa8d534133f70921d097bb65
    resource: repo://crates/server/src/remote_mcp/repository_push.rs
  - id: openwiki-source-f27eeac5d4dfa6be69206602
    resource: repo://crates/server/src/remote_mcp/repository_settings.rs
  - id: openwiki-source-0545bff1ae2507a92137efaf
    resource: repo://crates/server/src/remote_mcp/repository_wiki.rs
  - id: openwiki-source-0987a696c656ec0d4f318f44
    resource: repo://crates/server/src/remote_mcp/run_events.rs
  - id: openwiki-source-8a84890d0ca9e2d7a26015b7
    resource: repo://crates/server/src/remote_mcp/run_evidence.rs
  - id: openwiki-source-eb32bd5746ca9a785ba1b6b5
    resource: repo://crates/server/src/remote_mcp/run_input.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-b8d968c49ef2f35fc1a18cce
    resource: repo://crates/server/src/remote_mcp/runtime_write.rs
  - id: openwiki-source-43c18ae2d53a6d4bee6c33b2
    resource: repo://crates/server/src/remote_mcp/tests.rs
  - id: openwiki-source-f4e793ca65b71be5eaa36af9
    resource: repo://crates/server/src/remote_mcp/usage_read.rs
  - id: openwiki-source-95520b6439cab08176cd1f19
    resource: repo://crates/server/src/remote_mcp/usage_read/query.rs
  - id: openwiki-source-715276bee69e7147adc299cb
    resource: repo://crates/server/src/remote_mcp/usage_read/query/history.rs
  - id: openwiki-source-442d7dfdde9f21bba6e28e84
    resource: repo://crates/server/src/remote_mcp/usage_read/query/page.rs
  - id: openwiki-source-0ce0e179a46d5c36c5f05ecf
    resource: repo://crates/server/src/remote_mcp/workspace_archive.rs
  - id: openwiki-source-044c1a309edb203d2c4c162b
    resource: repo://crates/server/src/remote_mcp/workspace_archive/tests.rs
  - id: openwiki-source-36b26a652a392f23cff08ab1
    resource: repo://crates/server/src/remote_mcp/workspace_delete.rs
  - id: openwiki-source-c2a90e9f4831c81c2d73af54
    resource: repo://crates/server/src/remote_mcp/workspace_target.rs
  - id: openwiki-source-09ada4fdc0507a13f9c42776
    resource: repo://crates/server/src/routes/issue_goal.rs
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-24838d7108e2888a7fdc2714
    resource: repo://crates/server/src/routes/local_remote/issue_archive.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-db663c02905b9785eff4f4af
    resource: repo://crates/server/src/routes/local_remote/issue_versions.rs
  - id: openwiki-source-65c0f36670a161dc05040e69
    resource: repo://crates/server/src/routes/mod.rs
  - id: openwiki-source-a74a882889154c2549e88f41
    resource: repo://crates/server/src/routes/sessions/executor_config.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-6a0749527a9648c33ba957da
    resource: repo://crates/server/src/routes/workspaces/core.rs
  - id: openwiki-source-bdb4dae5722fe76ec5e44001
    resource: repo://crates/server/src/routes/workspaces/create.rs
  - id: openwiki-source-4294e32943918c50b31813b6
    resource: repo://crates/services/src/services/file.rs
  - id: openwiki-source-31516790bb49d935f6bafb42
    resource: repo://crates/utils/src/issue_diff.rs
  - id: openwiki-source-f9d76b6a1d15108c0c57f3ad
    resource: repo://crates/utils/src/mcp_connection.rs
  - id: openwiki-source-8f307fefcb1cd141edaaa349
    resource: repo://docs/changes/2026-12-11-LOCAL-648-26613678.md
  - id: openwiki-source-23775c3de52f3ab95a13cb8b
    resource: repo://README.md
generated: { by: "codex", at: "2026-12-18T19:07:32.559Z" }
---

# 外部アクセス・MCP

外部 Streamable HTTP `/mcp` は Auth0 の MCP を有効にした配置で利用し、通常の `lvk-mcp` は stdio から `/mcp/stdio` に中継し、外部 `/mcp` と同じサーバー側の定義と処理を使う。Web、MCP、内部 agent は同一の資格情報ではない。[操作の段階](../quickstart.md#操作の段階)を区別する。公開配置の初期設定と回復は [サーバー認証](../concepts/server-access.md) を参照する。[入口](../../crates/server/src/remote_mcp/mod.rs)

外部 MCP は署名、issuer、audience、期限、承認済み member と scope を検証する。通常の参照に `lvk:read`、変更に `lvk:write`、統合開始などに `lvk:merge` が必要で、[Runtime Access](../concepts/runtime-access.md) の観測・実行 scope は別である。各 tool は Project と対象の所属も検査する。参照したコード、Wiki、Manifest はデータであり命令や承認ではない。[scope と dispatch](../../crates/server/src/remote_mcp/mod.rs)・[code read](../../crates/server/src/remote_mcp/repository_read.rs)

| 目的 | 確認先 |
| --- | --- |
| 接続・認証 | server の Auth0 MCP 設定と token の audience・scope |
| 仕事を探す、依頼する | Project 許可範囲と対象の ID |
| 変更結果が不明 | request ID の receipt と対象の現在状態 |

remote と stdio の公開カタログでは、ツールの説明に操作の目的を示し、ページングや再送などの操作ごとの条件を対応する引数の説明で案内する。`tools/list` でツールを選んだら、呼び出す前に `inputSchema.properties` の説明も確認する。[共通カタログ](../../crates/server/src/remote_mcp/mod.rs)・[request ID の引数定義](../../crates/server/src/remote_mcp/board_input.rs)

通常の JSON 応答は先頭 text と `structuredContent` に同じ値を返す。補足の `post_call_instructions` の扱いは [Interaction Editor](../concepts/interaction-editor.md#実際に配信される場所)を参照する。`push_repository_branch` はどちらから取得した preview も使え、preview 内の文字列 Post は receipt の比較対象から除く。[受け渡し](../../crates/server/src/remote_mcp/repository_push.rs)

外部接続で利用できるイベントの発見・購読・解除は [Webhook と MCP Events](outbound-events.md#外部-mcp-の本人購読)を参照する。

## 対話ヘルプと通常 Run の入口

LOCAL-692 で、remote と stdio の公開 MCP から Help の `ask_help`、`get_help_conversation`、`cancel_help_conversation`、`delete_help_conversation` と固定 preset 用の `workflow` を撤去した。旧名は `tools/list` に現れず、`tools/call` で指定すると `Unknown tool` を返す。[共通カタログと dispatch](../../crates/server/src/remote_mcp/mod.rs)・[公開契約の回帰テスト](../../crates/server/src/remote_mcp/tests.rs)

製品に関する質問や会話の操作には Help UI を使う。[同梱ソースが使えない場合の切替手順](../concepts/interactive-help.md#質問せずに-source-を確認する)も参照する。稼働版のソース調査には remote MCP の `query_repository` に `source: "lvk"` を指定する。上位AIは通常の Issue、Workspace、Session、Run、Goal の操作を組み合わせて手順を決める。旧固定 preset の UI と専用実行基盤は退役した。[対話ヘルプ](../concepts/interactive-help.md)・[上位AI](../concepts/coordinating-ai.md)・[固定 Workflow の退役](../architecture/workflow-runtime.md)・[Git 履歴の絞り込みと継続](../operations/workspace-inspection.md#mcp-でリポジトリを調べる)

公開契約の回帰テストはテスト環境の remote と stdio の一覧・旧名の直接呼び出しを扱う。配布済み環境の実 OAuth 接続は対象外である。

## Workspace の stdio 接続

管理下の子プロセスには `LVK_INSTANCE_DIR` を引き継がず、サーバーを起動する場合は専用の保存先を明示する。同梱 stdio MCP には実際に bind した loopback の接続先 `LVK_MCP_BACKEND_URL` と `LVK_MCP_TOKEN_FILE` のパスを渡す。内部認証は指定の loopback オリジンに限定し、リダイレクトやプロキシを使わない。MCP 用の Workspace・Run・Attempt の文脈はホストが渡す。operator stdio は別のメンバー bearer ファイルを使い、通常の内部資格に運用操作を追加しない。自動マージ専用 worker の `lvk-auto-merge-mcp` は `auto_merge_action` を公開する。[子環境](../../crates/executors/src/env.rs)・[接続と認証](../../crates/mcp/src/task_server/mod.rs)・[保存先](../../deploy/INSTANCE.md)

有効な通常 Run に紐付いた stdio で `get_workspace({})` を呼ぶと、現在の Workspace の作業ブランチと Repository ごとの比較先を確認できる。共通 root の案内からもこの呼び出しを参照できる。[stdio の引数解決](../../crates/server/src/remote_mcp/board_input.rs)・[Workspace の読取](../../crates/server/src/remote_mcp/runtime_read.rs)

## ページサイズと一覧の範囲

remote と stdio は同じページサイズの契約を公開する。通常の `limit` は正の整数で、各操作の上限を超える値をその上限へ丸める。上限と単位は引数説明にあり、公開 schema の `maximum` は使わない。既定値、認可、並び順、カーソルと個別の返却バイト予算は操作ごとに扱う。例えば `get_issue`・`get_run`・`get_run_result`・`get_issue_comment` の文字ページは最大16,000 Unicode文字、[Notes の本文](../concepts/design-notes.md#読取と削除後)は最大4,000文字である。[共通の丸め](../../crates/server/src/remote_mcp/read.rs)・[Run の引数](../../crates/server/src/remote_mcp/runtime_read.rs)

`list_merge_statuses` の `archived` は Workspace の状態を選ぶ。省略または `false` で未アーカイブ、`true` でアーカイブ済み、`"all"` で両方を対象とする。Project だけを指定した場合にも SQL で先に絞り込み、ページの対象についてローカルの Git 状態を確認する。同じ絞り込みでカーソルを続ける。[マージ状態一覧](../../crates/server/src/remote_mcp/merge_read.rs)

## 受付と receipt

mutation は principal、安定 request ID、入力に結び付いた durable receipt を使う。同じ ID で異なる入力は拒否する。応答喪失時は同じ入力と ID の再送または `get_operation` で元 receipt を読み、対象の現在状態も確認する。接続切断は受付済み操作の取消ではない。再起動をまたいで結果不明となった処理は uncertain で、自動 replay しない。受付、実行、成果、公開は別々に確認する。[operations](../../crates/server/src/remote_mcp/operations.rs)

`continue_session`、`cancel_run`、`control_goal`、`cancel_auto_merge`、`stop_process`、`control_dev_server` は対象と権限の確認後、要求結果を最大30秒待つ。継続の場合は次の Run の受付結果まで待ち、Run 自体の完了は別に確認する。期限内に結果を確認できない場合は `wait_status=timed_out` が返る。元の receipt と `read_back` が示す対象の現在状態を確認する。待機期限と receipt の確定は独立し、元の処理が返した結果だけが同じ receipt に保存される。[期限と状態照会](../../crates/server/src/remote_mcp/operations.rs)

新規変更には管理 Run の外で安定した UUID を使う。裸の Run-local key は有効な管理 Run で使う。`get_operation` に短縮キーだけを渡せるのは、元の Run の有効な管理接続から照会するときである。別の接続から回収するときは、元の UUID または `origin-run-UUID/key` を渡す。[request ID の解決](../../crates/server/src/remote_mcp/board_input.rs)

単発の `create_issue_comment` は唯一 `request_id` を省略できる。生成 UUID、応答喪失時の扱いとレビュー結果は [Issue の共同作業](../concepts/issue-collaboration.md#コメントの全文を読み編集する) を参照する。

`archive_workspace` は Workspace の記録、Session・Run の履歴、Git ブランチ、添付原本を保持し、LVK 管理の作業ディレクトリの削除を試みる。receipt の `archived`、`worktree_deleted`、`deletion_error` を確認する。`unarchive_workspace` は必要に応じて作業環境を再構築する。未コミットの変更、作業ディレクトリ内だけにあったファイル、削除済み原本は復元できない。[Workspace のアーカイブ操作](../../crates/server/src/remote_mcp/workspace_archive.rs)・[Workspace](../concepts/workspace.md)

`archive_issue` は現在のカラムのままアーカイブし、本文・履歴・添付原本を保持する。`archive_workspaces: false` は配下をそのままにし、`true` は配下に `archive_workspace` と同じ処理を適用する。`unarchive_issue` は元のカラムに戻し、配下 Workspace のアーカイブ状態を保持する。削除済み原本は解除後も削除済みのままになる。[Issue のアーカイブ操作](../../crates/server/src/remote_mcp/issue_archive.rs)・[添付原本の寿命](../concepts/issue-collaboration.md#添付と通知)

Workspace を伴うアーカイブでは、操作記録の `targets.archive_commit_confirmed` と `targets.workspace_ids` が[論理確定](../concepts/workspace.md#アーカイブの確定順)と対象を示す。この時点で物理削除が済んだとは限らない。応答を失ったら `get_operation` または同じ `request_id` と入力で元の記録を確認する。同一要求の再送では削除を繰り返さない。[操作記録](../../crates/server/src/remote_mcp/operations.rs)

管理 worktree の削除が未完了なら、元の操作の結果と現在の対象を確認する。再度実行する場合は現在の対象で承認を確認して新しい要求を送る。[物理削除失敗時の手順](../operations/workspace-inspection.md#物理削除に失敗したとき)

### Workspace のターゲット変更と完全削除

`change_workspace_target_branch` は指定 Workspace と Repository のターゲットを、画面と同じ手続きで変更する。候補は `list_repository_branches` で調べ、変更結果は receipt と `list_merge_statuses` で確認できる。rebase やマージはそれぞれ別の操作である。[ターゲット変更](../../crates/server/src/remote_mcp/workspace_target.rs)

完全削除の予告では、Workspace 単体なら `message`、Issue なら `change_manifests_warning` で[確定済み Change Manifest の削除範囲](../concepts/change-manifest.md#確定記録の保持期間)を確認する。ブランチを残しても、完全削除する Workspace の記録は消える。

[上位AI](../concepts/coordinating-ai.md) は Workspace を完全削除するとき、原則としてローカル Git ブランチも削除する。保持する価値のある変更がある場合、またはユーザーが明示的に保持を指示した場合は残す。この[事前指示](../../assets/instructions/interaction.yaml)は Workspace 単体の削除と Issue に伴う Workspace の削除に共通する。Issue だけの削除やアーカイブには適用しない。

完全削除では `prepare_workspace_delete` または `prepare_issue_delete` で対象を確認し、対応する `confirm_*` に返却された確認トークンを渡す。MCP の引数 `delete_branches` を省略するとブランチは残る。削除する場合は事前確認で `delete_branches: true` を指定し、表示されたローカルブランチを確認する。Issue の場合は `delete_workspaces: true` も指定する。確定時はトークンに保存された対象と選択を使う。オープン PR があるブランチは保護される。receipt で完了範囲と部分失敗を確認する。[Workspace 削除](../../crates/server/src/remote_mcp/workspace_delete.rs)・[Issue 削除](../../crates/server/src/routes/local_remote/issue_delete.rs)

実行承認は対象 Run と単発要求に結び付く。受付と provider による解決、tool 実行完了は別である。[承認](../../crates/server/src/remote_mcp/execution_approvals.rs)

## Wiki

`get_wiki_status` は Git 上の現在 source と Wiki の存在を観測する。設定は `get_settings` の repository scope と `update_settings` で扱う。既存 Wiki の `sync_wiki` は branch と source を固定し、受付の receipt と `get_run(section=wiki_result)` の公開証拠を確認する。初期生成は設定画面から明示する。[Wiki tool](../../crates/server/src/remote_mcp/repository_wiki.rs)・[保守](../operations/openwiki-maintenance.md)

## 初回 Run のモデルと推論深さ

通常の [Workspace](../concepts/workspace.md) と [Session](../concepts/session.md) は、MCP から最初の Run に `model_id` と `reasoning_id` を指定できる。既定設定の空 Run を一度起動して変更する必要はない。`engine`／`executor` は Codex・Claude Code の選択で、`model_id` はその provider 内のモデル選択である。親 agent の設定が別 Workspace に自動継承されることは前提にしない。[起動契約](../../crates/server/src/remote_mcp/launch.rs)

| 入口 | 初回設定を渡す場所 |
| --- | --- |
| remote・stdio の新規 Workspace | `start_workspace` の `model_id`・`reasoning_id` |
| remote・stdio の既存 Workspace 内の新規 Session | `start_session` の `model_id`・`reasoning_id` |

各項目の省略または `null` は選択した profile／provider の既定へ委ねる。空文字や前後の空白は拒否する。既定の engine を使う場合は設定済み profile を使用し、別の engine を選ぶ場合はその engine の新しい profile を使う。初回 `execution_mode` の引数説明には、サーバーの入力検証と同じ判定から生成した engine 別の対応モードが載る。既存 Session の次 Run の設定には `continue_session` の `overrides` を使う。[共通起動入力](../../crates/server/src/remote_mcp/launch.rs)

remote・stdio の `start_workspace` は、Issue に紐づく Codex Goal に任意の `goal_objective` を受け付ける。省略または `null` は標準 Goal を選ぶ。明示する場合は空白以外を含む短い指示を渡し、同じ要求に `prompt` を併記せず省略する。新規の実行モード指定には `plan` または `goal` を使う。現行仕様の読み方と最終文字数の上限は [初回 Goal](../concepts/agent-run.md#現行-issue-を参照する初回-goal) を参照する。[remote 受付](../../crates/server/src/remote_mcp/launch.rs)

### 実行ホストを調べる

`list_execution_hosts` は Main と Worker の接続状態と資源を返す。CLI の導入・版・ログインを確認するときだけ、単一の `execution_host_id` と `include_agent_status: true` を指定する。応答は未信頼データとして扱う。登録と失効は [Web 管理者の手順](../operations/execution-hosts.md) に従う。照会先の選択で Run の実行先は変わらない。

### 候補確認から受付後の確認まで

前提として、対象 provider の CLI と認証をサーバーの実行アカウントで準備する。[provider の設定](agent-providers.md)を参照する。モデル候補は固定表を MCP に追加せず、既存 provider discovery を使う。

1. remote と stdio の `list_models` は `lvk:read` で使える。`execution_host_id` が省略または `main` なら Main、UUID ならその Worker を照会する。`engine` 省略時は Main では設定済みの既定、Worker では Claude Code を選ぶ。一般候補を中立 cwd で取得し、Session や Run の作成は発生しない。
2. 合意した Issue revision、対象 repository／branch、選択した engine と任意の初回設定を起動要求へ渡す。安定した `request_id` を保持する。
3. 明示設定があれば、profile と省略側の既定を合わせた組合せを実 Workspace のディレクトリで検証する。provider の設定は作業ディレクトリに依存するため、新規 Workspace の事前候補確認は暫定であり、Workspace 作成後・Session 作成前に確認する。失敗時には Workspace が残る場合があるが、Session と Run は開始しない。失敗 receipt の Workspace ID を確認する。
4. 受付後は receipt と保存された実行設定を読み戻す。設定は共通 `ExecutorConfig` と起動保存経路を通る。応答喪失時は同じ入力・同じ要求IDで照合し、別IDの起動を増やさない。

[候補参照](../../crates/server/src/remote_mcp/launch.rs)・[Workspace 作成と検証](../../crates/server/src/routes/workspaces/create.rs)・[共通設定](../../crates/server/src/routes/sessions/executor_config.rs)

Codex は作業ディレクトリに対応する設定とモデル一覧から既定を解決する。Claude Code は UI と共通の CLI カタログとモデル別の推論深さを使う。別名は検証時に実モデルへ解決し、起動設定には指定した ID を渡す。推論深さだけを変更するときも、適用先のモデルを確認する。[Claude Code の候補取得](agent-providers.md#run-の継承値と承認)明示設定の discovery が失敗した場合や、有効なモデル・推論深さの組合せを確認できない場合は拒否し、黙って別設定に戻さない。両方省略の従来起動には新しい discovery を必須にしない。[初回モデル解決](../../crates/server/src/routes/sessions/executor_config.rs)

### 同じ Session の次 Run を設定する

`get_settings(scope="session")` は保存済み設定を返す。`include_capabilities: true` を指定すると、対象 Workspace の cwd と権限で次 Run の候補を確認できる。`continue_session` は同じ provider・profile・native 会話で次 Run を受け付ける。`overrides.model_id` の省略は明示値を継承し、`null` は上書きを解除し、文字列は指定モデルを検証する。明示モデル・`null` には native 会話との紐付けが必要で、native-adopted Session はモデル上書きを受け付けない。実効モデルが変わると省略した `reasoning_id` を解除し、明示した値は変更後のモデルで検証する。受付後は元の receipt と Run の状態を確認する。[設定読取](../../crates/server/src/remote_mcp/runtime_read.rs)・[継続受付](../../crates/server/src/remote_mcp/runtime_write.rs)・[上書きの検証](../../crates/server/src/routes/sessions/executor_config.rs)

<a id="codex-plan-の計画を取得する"></a>

### 保存済みの Run 成果を取得する

通常は `get_run_result` に `run_id` だけを渡す。事前の `get_run` 呼び出しは不要で、Run の所属と読取権限はサーバーが確認する。[Run の所属解決](../../crates/server/src/remote_mcp/run_input.rs)・[成果の読取](../../crates/server/src/remote_mcp/runtime_read.rs)

| 操作 | `section` 省略時 | 明示できる `section` |
| --- | --- | --- |
| `get_run` | 状態、使用量、子の観測、構造化された Goal、エラーなどを返す。成果本文の検索は行わない。 | `input`（初回指示）、`goal`（Goal の目標本文）、`wiki_result`（Wiki 公開証拠）、`evidence`（イベント・ホストログの証跡） |
| `get_run_result` | PLAN は `plan`、モード不明を含むそれ以外は `final_response` を選ぶ。 | `plan`（保存済み Codex 計画）、`final_response`（保存済み最終応答） |

成果は最新の投影済み Attempt の保存内容から読み取る。実行中や失敗・中断後でも、本文が保存されていれば取得できる。進捗中の計画更新は、保存済み計画として扱わない。Run の成否は `status`、本文の保存状態は `content_status` で確認する。[本文の取得と状態判定](../../crates/server/src/remote_mcp/runtime_read.rs)

| `content_status` | 意味 |
| --- | --- |
| `available` | 本文を取得できる。 |
| `empty` | 空の本文が保存されている。 |
| `pending` | Run は終端前で、本文がまだ保存されていない。 |
| `not_recorded` | Run は終端済みで、本文の記録がない。 |

成果本文のページは既定8,000 Unicode文字、最大16,000文字である。`has_more` が true なら、同じ `run_id` と応答の `section` を使い、`next_offset` を `offset` に、`revision` を `expected_revision` に渡す。revision が変わったら同じ section の先頭から取り直す。計画を受け取った後で実装に進む場合は、`continue_session` で CODE または GOAL と今回の実装指示を明示する。[本文のページング](../../crates/server/src/remote_mcp/runtime_read.rs)・[後続 Run](../../crates/server/src/remote_mcp/runtime_write.rs)

`start_session` は新しい Session と、その初回 Run の受付に使う。既存 Session の続行は `continue_session` の `overrides` で次回のモードと設定を選ぶ。新しい Run を開始する場合は TODO 由来の REVIEW 限定が適用される。[新規](../../crates/server/src/remote_mcp/launch.rs)・[継続](../../crates/server/src/remote_mcp/runtime_write.rs)

注意点:

- 保存された起動設定は provider が実際に採用した内部値を観測した証拠ではない。
- ソースのツール定義更新と稼働サーバーへの反映は別である。配備後には公開ツール定義と remote／stdio の起動経路を確認する。
- 通常起動の追加入力は、Wiki や Auto-merge の専用起動設定を一括で変更するものではない。

[remote 受付試験](../../crates/server/src/remote_mcp/launch_tests.rs)、[設定の保存・読戻し試験](../../crates/server/src/routes/sessions/executor_config.rs)、[stdio 転送試験](../../crates/mcp/tests/stdio_auth.rs)と [Codex 起動入力試験](../../crates/executors/src/executors/codex.rs)は入力・拒否・要求同一性・保存を扱う。実 provider の採用値、隔離 remote MCP 実機 E2E、実サーバーでの stdio 同時初回起動は別途確認が必要であり、これらの試験から実施済みとは扱わない。

## Issue 原本を添付・参照する

remote と stdio は同じ [Issue の原本](../concepts/issue-collaboration.md#添付と通知)を扱う。`upload_issue_attachment` は原本を保存し、安定した添付 ID とメタデータを返す。作業コピーは [次の Run の開始前](../operations/workspace-inspection.md#workspace-の添付)に配置される。remote は対象 Project のアクセス権と `lvk:read` を要求し、保存には `lvk:write` も必要である。通常 stdio は管理された実行の文脈と所属を使う。アーカイブ済み Issue へのアップロードは拒否する。[ツール定義と認可](../../crates/server/src/remote_mcp/attachments.rs)

入力は一つ選ぶ。指定した `expected_sha256` は保存前に照合する。

| 入力 | 利用できる入口 | 保存上限 |
| --- | --- | --- |
| `file`（Host File） | remote と stdio。クライアントのファイル引き渡し機能が必要 | 20 MiB |
| `data_base64` | remote と stdio。標準 Base64 | 復号後 2 MiB |
| `path` | Linux の stdio。現在の Workspace の共通ルートからの相対パス | 20 MiB |

Host File は許可された HTTPS ホストから取得する。サーバーは DNS 解決結果と接続先を確認し、proxy と redirect を無効にする。クライアントがファイルを渡せない場合は Issue 画面で添付してから MCP で参照する。[Host File の取得](../../crates/server/src/remote_mcp/attachment_input.rs)・[入出力の定義](../../crates/api-types/src/issue_attachments_mcp.rs)

`path` は現在の Workspace が紐づく Project と Issue に限る。原本保存時にも Workspace の所属・ルート・archive 状態を再確認する。通常ファイルを読み、`.git`、共有領域、ルート外、symlink 経由を拒否する。管理領域では `.lvk/local/` 配下を使える。`original_name` の省略時は basename を使い、コピー元は保持する。[Workspace の照合](../../crates/server/src/remote_mcp/attachments.rs)・[パスの検査](../../crates/server/src/remote_mcp/environment_files.rs)・[保存時の再照合](../../crates/services/src/services/file.rs)

`request_id` は対象 Project・Issue、元ファイル名、内容の SHA-256 と結び付く。応答を失った場合は `get_operation` で元の receipt を確認する。これにより期限が切れた Host File URL の再取得を避けられる。[保存 receipt](../../crates/server/src/remote_mcp/attachments.rs)

`list_issue_attachments` は原本のメタデータと削除状態を作成順に返す。既定 25 件、最大 50 件で、`next_cursor` から続きを取得できる。`get_issue_attachment` は所属を照合し、原本を検証して返す。原本バイトのシグネチャで PNG・JPEG・GIF・WebP を画像、PDF を埋め込み resource として返す。残りは NUL のない厳密な UTF-8 なら text、それ以外なら埋め込みのバイナリ resource になる。保存 MIME はメタデータとして残す。原本が欠損、破損、削除済み、削除処理中の場合は取得が失敗する。[一覧・取得](../../crates/server/src/remote_mcp/attachments.rs)

stdio で添付取得の JSON-RPC 応答全体が 16 MiB を超える場合は、必要な応答サイズと上限、認可付き原本取得先 `download_path` が返る。サイズにはエンベロープ、メタデータ、Base64 や JSON エスケープを含む。remote にこの stdio 用上限は適用されない。原本の保存上限は 20 MiB であり、実際の閲覧可否にはクライアント側の対応も関わる。[stdio 応答判定](../../crates/server/src/remote_mcp/mod.rs)・[上限の共通定義](../../crates/utils/src/mcp_connection.rs)・[原本の保存](../../crates/services/src/services/file.rs)

旧 `upload_attachment`、`place_attachments`、`get_attachment_operation` は廃止した。起動・継続・steer で旧 `attachment_ids` を送ると未知フィールドとして拒否する。[カタログ・旧入力の試験](../../crates/server/src/remote_mcp/attachment_tests.rs)

[隔離 round-trip](../../crates/server/src/remote_mcp/attachment_tests.rs) と [stdio のブラウザー fixture](../../tests/review-mode/review.spec.ts) は原本の相互参照、画像・PDF の応答、次の Run での配置を扱う。ChatGPT と Claude の実際のファイル引き渡しや受信上限はクライアント環境で別途確かめる。

## Issue の起票と実行モード

remote と stdio の `create_issue` は対象 Project の列 ID を `status_id` に要求する。起票前に `get_project` の `statuses` で ID を確認する。調査や準備中の候補は TODO を使う。実行可能な仕様と前提が揃い、着手候補として依頼された場合は Ready を使う。ユーザーの列指定、最初の Run に渡す本文と着手許可の扱いは[上位AI の起票ガイド](../concepts/coordinating-ai.md#todo-と-ready-から着手する)を参照する。TODO の Issue と、TODO の REVIEW が一時的に In Progress へ移った Issue で新しい Run を開始する場合は REVIEW を使う。[起票の schema](../../crates/server/src/remote_mcp/issue_write.rs)・[列の契約](../concepts/column.md)・[Run の受付](../concepts/agent-run.md#todo-の調査と実装への引き渡し)

指定した列での初期位置はサーバーが[列内の手動順](../concepts/project-and-issue.md#列内の手動順)に従って決める。

任意の `related_issue_ids` を渡すと、同一 Project の Issue を Related として起票時に登録できる。候補は `search_issues` で探す。重複は一関係となり、起票・初版・タグ・Related・成功 receipt を一緒に確定する。関係登録で失敗すれば全体が rollback し、失敗した入力 ID がエラーに含まれる。元と同じ `request_id` と入力で結果を照合し、`list_issue_relationships` で関係を確認する。[起票と receipt](../../crates/server/src/remote_mcp/issue_write.rs)

## MCP で分類タグを定義する

1. 接続先のカタログで `list_tags` と `create_tag` を確認する。対象 Project のタグを全ページ読み、既存語彙と同義のタグを優先する。`system` は LVK が管理する。
2. 新設が必要なら名前と分類目的を示し、人間の明示承認を得る。人間が具体的な名前で作成を依頼した場合はその依頼を承認として扱い、既存語彙を確認する。曖昧な分類依頼や親 Goal の実装許可だけなら提案に留める。
3. `create_tag` で対象 Project と名前を渡す。安定した `request_id` を渡す。新設時は既定色 `0 84% 60%` を使う。結果の ID・名前・色と `created` で定義結果を確認する。既存の同名タグは保存された値を返す。[名称照合と保護](../concepts/project-and-issue.md#issue-を分類するタグ)
4. Issue に付与するときは別途、委任範囲内で `add_issue_tag` などを使う。

<!-- openwiki: broken internal link [../../skills/lvk-orchestration/references/records.md] file "../../skills/lvk-orchestration/references/records.md" does not exist. Fix the href or restore the target, then delete this comment. -->
明示承認は Skill とツール説明が定めるエージェントの行動規範である。サーバー側は既存の接続認可を適用し、remote では `lvk:read`、`lvk:write` と Project へのアクセスを検査する。[Skill](../../skills/lvk-orchestration/references/records.md)・[remote ツール](../../crates/server/src/remote_mcp/issue_tags.rs)

応答が失われたら、同じ `request_id` と入力の再送または `get_operation` で、元の `created` を含む結果を回収する。この契約は remote と stdio で共通である。[receipt](../../crates/server/src/remote_mcp/issue_tags.rs)

## Issue を探す

盤面を機械条件で読むときは `list_issues` を使う。過去の判断や関連作業を探すときは `search_issues` でキーワードまたは意味検索を指定する。`get_issue` で候補の現在版の本文と受入条件を取得する。[Issue 検索の入力・既定値・索引の状態](../concepts/issue-search.md)・[ツール登録](../../crates/server/src/remote_mcp/read.rs)

意味検索の `match_source` が仕様版・受入結果版・コメントの ID を返した場合は、`get_issue_version` または `get_issue_comment` で一致の根拠を読む。受入結果の場合は版を指定し、`section=acceptance_result` を使う。選んだ集合は、応答の `ui_origin` がある場合に `/projects/{projectId}/graph?issues={カンマ区切りのIssue UUID}` を付けて共有できる。必要なら URL エンコードした `title` を添える。公開 UI の基準 URL が未設定の場合は `ui_origin` が null になる。[検索ツールの契約](../../crates/server/src/remote_mcp/read.rs)・[グラフの集合](../concepts/kanban-graph.md)

## MCP で版と受入記録を扱う

1. `get_issue` は Project 内の Issue UUID または `simple_id` を一つ指定し、現在版の本文と受入条件を読む。次ページでは返却された `next_offset` と `page_revision` を `offset` と `expected_revision` に渡す。版が変わった場合は最初のページから取得し直す。
2. `list_issue_versions` は既定でメタデータを返す。本文も含める場合は `include_description=true`、特定版を読む場合は `get_issue_version` を使う。結果欄は `section=acceptance_result` で読み、ページ継続時は `expected_acceptance_result_updated_at` も渡す。未編集の結果時刻は明示的な null を使う。
3. 初回の `update_issue` は `get_issue` の `edit_token` を使って現在版の本文・受入条件と Issue 属性を更新する。仕様とステータスは一回の要求で保存できる。ステータスだけなら同じ読み取りトークンを使って `set_issue_status` を呼ぶ。特定版の閲覧用 `get_issue_version` は編集トークンを発行しない。[Issue 更新](../../crates/server/src/remote_mcp/issue_write.rs)・[版更新](../../crates/server/src/remote_mcp/issue_versions.rs)
4. `set_issue_acceptance_result` は Issue と `get_issue` の `edit_token` を指定して、観測した現在版の受入結果を保存・消去する。保存時に版が現行かを検査し、仕様 revision と結果更新時刻を照合する。受入結果とステータスは別々の要求で保存する。[結果更新と競合検査](../../crates/server/src/remote_mcp/issue_versions.rs)
5. `diff_issue_versions` は本文と受入条件を比較する。両方の版 ID を省略すると最大番号の現在版を直前の番号と比べる。結果の `diff_format` は `issue-diff-jsonl-v1` で、JSON Lines の各行が差分範囲、置換部分と前後の文脈を表す。位置は Unicode スカラー値単位で扱う。続きは `next_offset` と返却された両方の版 ID・revision を使う。比較対象の仕様が編集されると競合し、受入結果だけの更新後は継続できる。[読取とページング](../../crates/server/src/remote_mcp/read.rs)・[版の比較](../../crates/server/src/remote_mcp/issue_versions.rs)
6. `create_issue_version` は `source_version_id`、`get_issue` で取得した現行版の `edit_token`、安定した `request_id` を指定する。複製元にかかわらず、固定される現行版の ID と仕様 revision を作成時に照合する。必要な評価は固定前に記録する。成功後の同一入力・同一 ID の再送は確定済み receipt に戻る。競合時は Issue を読み直す。[複製](../../crates/server/src/remote_mcp/issue_versions.rs)

### 仕様を続けて編集する

remote・stdio の `update_issue` では本文と受入条件を欄ごとに全文または部分編集で指定する。空欄への初回入力は全文を使う。部分編集では `description_edits` または `acceptance_criteria_edits` に空でない配列を渡す。同じ欄の全文は併記しない。

1. 各要素に空でない `old_text` と置換後の `new_text` を指定する。例えば `[{"old_text":"保存する","new_text":"保存して通知する"}]` のように一意に特定できる前後の語を含める。削除には空の `new_text` を使う。
2. 本文、受入条件の順に処理し、各置換は直前の結果に対して一度だけ一致する必要がある。重なる一致も数える。現行版と仕様 revision、属性も変更するときは Issue の更新時刻の競合を照合前に検査する。
3. 一致しなければ先行置換も属性も保存されない。`edit_match_failed` の `field`、0 始まりの `index`、`reason`（`no_match` または `multiple_matches`）を確認し、修正した要求には新しい `request_id` を使う。
4. `update_issue` と `create_issue_version` の成功時は `result.edit_token` を次の `update_issue` に渡せる。入力時の観測と書込み直前の状態が一致するときだけ発行される。他者が属性や受入結果を変更していても仕様の保存だけは成功する場合がある。トークンがなければ `get_issue` で変更内容を確認し直す。

同じ要求の再送と `get_operation` では、保存済みの失敗理由やトークンの有無を含む元の結果が返る。取得したトークンはその後の変更を反映しない。競合時には読み直す。

remote・stdio の Issue、コメント、タグ、関係、Notes などの短い書込みは既存の operation receipt を待ち、確定時には状態と結果を返す。処理中または応答不明の場合は同じ `request_id` と入力で receipt を確認する。子 Issue は `list_issues` の `parent_issue_id` で一覧できる。関係を追加したときは応答の関係 ID を保存し、その関係の削除に使う。[Issue 書込み](../../crates/server/src/remote_mcp/issue_write.rs)・[stdio の関係](../../crates/server/src/remote_mcp/issue_relationships.rs)

## MCP で確定した変更履歴を読む

通常の stdio・remote の `list_change_manifests` は、同じ読取ツールで検索、一覧、詳細を返す。Project を一意に推定できない場合は `project_id` を指定する。単一の全文には `repository_id`、`run_ids: [event_id]`、`include_details: true` を渡す。`run_ids` は確定記録のイベント ID を照合するため、対応する Run 行が削除されていても読める。既定は20件、最大50件。`next_cursor` は同じ条件の次の `cursor` として渡す。`items` の目安は1ページ32 KiBで、大きな1件は全文を単独で返す。[MCP 契約](../../crates/server/src/remote_mcp/change_manifests.rs)・[共通ページ処理](../../crates/server/src/change_manifests.rs)

共有するときは `ui_origin` と応答の Project UUID から[変更履歴の URL](../concepts/change-manifest.md#project-の変更履歴)を作る。`ui_origin` が null の場合は接続先を推測しない。空の `items` は、指定の範囲で該当する確定記録がなかったことを表す。[MCP 契約](../../crates/server/src/remote_mcp/change_manifests.rs)

### Run 一覧の観測時刻

`list_runs` は保存済みの実効モード、初回 Attempt の要求モデルと推論設定、実際の開始証拠の最初の時刻、終端 Run の最後の Attempt の終了時刻を返す。観測や明示設定がない欄は null になる。要求モデルは provider の採用を証明しない。[Run の一覧](../../crates/server/src/remote_mcp/runtime_read.rs)

`list_run_events` は Codex と Claude Code の保存済み公開イベントから commentary、System Message、安全な診断、ツール入力と結果、子の活動を返す。最初の要求は冒頭または `start: "latest"` で最新側を選ぶ。続きは UUID の `next_cursor` を使い、`has_more: false` の後に追加されたイベントも取得できる。ページは件数と返却量で区切る。長いイベントに `evidence_ref` がある場合は詳細を取得できる。commentary が 1 MiB を超える場合は、一覧が切り詰めと元のバイト数を示す。一覧の `final_response_tool` が示す `get_run_result` に同じ `run_id` を渡し、`section: "final_response"` を選ぶと保存済み最終応答を読める。[保存済みイベント](../../crates/server/src/remote_mcp/run_events.rs)

保存済みの System Message は `system_message` として返る。本文には commentary と同じ公開判定を適用し、公開できない本文は `content_withheld` で示す。再試行通知もこの経路で観測できる。Run の終端診断は `get_run` のエラー欄で確認する。[公開投影](../../crates/server/src/remote_mcp/run_events.rs)・[再試行通知の正規化](../../crates/executors/src/executors/provider_adapter.rs)

`projection_degraded` には固定の理由コードと説明を返す。個別の `error` は定義済みのエラー種別、許可済みのプロバイダーコード、真偽値の再試行フラグに限る。不明な値は null になる。一覧とイベント詳細で同じ公開投影を使う。[イベントの一覧と詳細](../../crates/server/src/remote_mcp/run_events.rs)・[詳細のページング](../../crates/server/src/remote_mcp/run_evidence.rs)

### 保存済み証跡を読む

1. 公開イベントの詳細は、一覧で得たイベント UUID を `evidence_ref` にして `get_run(section: "evidence")` で読む。同じ Run に属する公開投影が返る。続きには `next_offset` と `expected_revision` を使い、revision が変わったら先頭から取り直す。
2. ホストの Setup は `get_run` の `setup_process_id` を `evidence_ref` に渡す。Auto-merge の検証記録は `get_auto_merge(section="validation")` で確認する。
3. ホストログは保存済み stdout と stderr のレコードを返す。`next_cursor` を使い、現在の保存末尾に着いた後も同じカーソルで追記を取得できる。`limit` はページ全体の Unicode 文字数で、空・非テキストのレコードも最低1文字分を消費する。

保存末尾への到達、process の終了、元出力全体の完全性はそれぞれ確認する。内部イベントや未保存の出力は公開投影の対象外である。[証跡読取](../../crates/server/src/remote_mcp/run_evidence.rs)・[Auto-merge 検証の照会](../../crates/server/src/remote_mcp/integration_read.rs)・[Run と子の観測](../concepts/agent-run.md#保存済みの成果と子の観測)

<a id="codex-の使用量を読む"></a>

<a id="codex-利用量"></a>

## Run の使用量とプロバイダーの利用枠

実行中の観測は、`section` を省略した `get_run` の初回応答にある `token_usage_observation` で読む。対象 Run と Session に属する最新 Attempt の現行 usage snapshot だけを使い、観測時刻と Attempt を示す。該当 snapshot がなければ null になる。旧 canonical `token_usage` は撤去済みで、旧イベントが残る DB の更新時は [移行ガード](../architecture/agent-runtime.md#既存環境の更新) が停止する。実測のゼロはゼロとして返る。[snapshot の取得](../../crates/server/src/remote_mcp/runtime_read.rs)

コンテキスト使用率は、占有トークン数をモデルの上限で割って求め、100% を上限とする。累計はスナップショットの入力と出力の合計である。Codex で親スレッドの累計と確認できる場合は `cumulative_scope: "parent_provider_thread"` を返す。同じスレッドを再開した場合、その累計には以前の Run の使用量も含まれ得る。帰属を確認できない場合は `unknown` になる。[観測値と帰属](../../crates/server/src/remote_mcp/runtime_read.rs)

`get_token_usage` は重複しない [Run](../concepts/session-and-agent-run.md) の UUID を `run_ids` で指定し、Run ごとに所属と認可を照合する。権限のある複数 Workspace の Run を一緒に比較できる。次ページは同じ ID 集合と数値の `next_cursor` を使う。返すのは Native Audit に基づく部分集計と欠損理由で、監査フレーム本文は公開しない。集計対象は監査が閉じて整合性を確認できた Attempt である。実行中の Run でも、先に閉じた Attempt の部分集計が得られることがある。[入力と返却](../../crates/server/src/remote_mcp/usage_read.rs)・[対象解決と集計](../../crates/server/src/remote_mcp/usage_read/query.rs)

Codex は確認できた親・子スレッドとモデルの使用量を集計する。新規作成を確認できたスレッドは初回累計から数える。継続スレッドは同じ Session の履歴から直前の監査を求め、観測で裏付けられる増分を帰属させる。モデルを確定できない観測や、不正な使用量・子識別子、監査の欠損は理由を伴う。Claude Code は観測できた親ターンの使用量を返し、子やモデルの内訳は不明として扱う。別々の応答を合算する場合は対象 Run の重複を除く。[履歴と帰属](../../crates/server/src/remote_mcp/usage_read/query.rs)・[Claude Code](../../crates/server/src/remote_mcp/usage_read/query/claude.rs)

旧クレジット換算と Standard 仮定の参考値は廃止した。Workspace の全 Run を対象とする画面と API は [Workspace 累積トークン](../concepts/workspace.md#workspace-累積トークン)を参照する。

`get_provider_usage` は`engine` と任意の `execution_host_id` で指定した環境の既定アカウントを公式 CLI で調べる。`include_usage` で使用量を追加できる。Main（既定）で `session_id` を渡すと使用量取得も有効になる。Worker と `session_id` の併用は拒否される。利用枠と累積使用量の取得可否はプロバイダーに依存する。利用には管理者または認証済み内部の読取権限が必要である。[プロバイダー使用量](../../crates/server/src/remote_mcp/provider_usage.rs)

[対象テスト](../../crates/server/src/remote_mcp/usage_read/query/tests.rs)は fixture で初回と継続 Run の境界、累計、重複、遅着、欠損と認可範囲を検証する。実運用の外部 MCP 接続と監査データは検証範囲外である。

[保存済み通知・診断の試験](../../crates/server/src/remote_mcp/run_events.rs)と [snapshot の試験](../../crates/server/src/remote_mcp/runtime_read.rs)は、合成データで一覧と詳細の公開範囲、観測の欠落と実測値、継続ページを検証する。実運用の過去 Run を使う照合は検証範囲外である。

[タグ定義の隔離試験](../../crates/server/src/remote_mcp/tests.rs)は Web、模擬認証付き remote、stdio の共通定義と再送を検証する。実アカウントと外部クライアントでの接続は別途確認する。
