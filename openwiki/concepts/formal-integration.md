---
type: concept
title: Auto-merge
description: 固定 source と target の統合、検証、Wiki と公開。
tags: [integration, git, validation, lifecycle, recovery]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-19T15:29:14.903Z
sources:
  - id: openwiki-source-8037e2358a2c4f9b2c722a11
    resource: repo://AGENTS.md
  - id: openwiki-source-cc1351f56c3539955cfb58dd
    resource: repo://assets/instructions/auto-merge/execution.md
  - id: openwiki-source-593894f87a131bec83db3351
    resource: repo://assets/instructions/auto-merge/verification-auto.md
  - id: openwiki-source-83dfc03f42dd457378e16d67
    resource: repo://assets/instructions/auto-merge/verification-full.md
  - id: openwiki-source-f459d5b83f7b847d2122189c
    resource: repo://assets/instructions/auto-merge/verification-skip.md
  - id: openwiki-source-0b9481a1d0ac80453d40dbec
    resource: repo://crates/db/migrations/20261125110000_repository_validation_settings.sql
  - id: openwiki-source-c01fa644be961cb7ee12d2b5
    resource: repo://crates/db/src/models/integration.rs
  - id: openwiki-source-087289bf9433b02740a885c0
    resource: repo://crates/db/src/models/workspace_assignment.rs
  - id: openwiki-source-a63f928e1639ddcd68543253
    resource: repo://crates/git/src/wiki_projection.rs
  - id: openwiki-source-3ec71fa8cd8936e31e523736
    resource: repo://crates/server/src/remote_mcp/integration_read.rs
  - id: openwiki-source-b5eef61c63c11d3fe10b3ccf
    resource: repo://crates/server/src/remote_mcp/launch.rs
  - id: openwiki-source-54244fc34a5fffa34c37581d
    resource: repo://crates/server/src/routes/integration_validation.rs
  - id: openwiki-source-595d5d0308d670e38ef27fbf
    resource: repo://crates/server/src/routes/integrations/admission.rs
  - id: openwiki-source-5720d865d1c837f0e6b7dab7
    resource: repo://crates/server/src/routes/integrations/conversation.rs
  - id: openwiki-source-ed0a56c777e63e94940151b4
    resource: repo://crates/server/src/routes/integrations/issue_archive_body.rs
  - id: openwiki-source-52a5b8641c74d90dc088b2cb
    resource: repo://crates/server/src/routes/integrations/issue_archive_tests.rs
  - id: openwiki-source-0c7c883005a8c160cd795437
    resource: repo://crates/server/src/routes/integrations/issue_archive.rs
  - id: openwiki-source-ecfa47de2e3842c785820c9b
    resource: repo://crates/server/src/routes/integrations/mod.rs
  - id: openwiki-source-b393e75029374eaf9cba5f7d
    resource: repo://crates/server/src/routes/integrations/runtime.rs
  - id: openwiki-source-e000993e074f00ebc0d68cec
    resource: repo://crates/server/src/routes/integrations/support.rs
  - id: openwiki-source-640a4edfdcc7be664fc62f5e
    resource: repo://crates/server/src/routes/shared_storage_http_tests.rs
  - id: openwiki-source-f1f6d741731d4c0b4e9e6cac
    resource: repo://crates/server/src/routes/shared_storage.rs
  - id: openwiki-source-68786e4ae3141d3d011de2cd
    resource: repo://crates/services/src/services/config/versions/v10.rs
  - id: openwiki-source-a972b036f3d3bd2b8d8fc40a
    resource: repo://crates/services/src/services/integration_admission.rs
  - id: openwiki-source-1f6e14c9e5a29c21d57a2e73
    resource: repo://crates/services/src/services/remote_workspace/publication.rs
  - id: openwiki-source-7f008783843cbd408c77fc83
    resource: repo://crates/utils/src/auto_merge.rs
  - id: openwiki-source-e011799ef2537a0cf3151025
    resource: repo://deploy/developer/integration-validation-db-cutover.md
  - id: openwiki-source-db035046d01e3f24722812c8
    resource: repo://packages/web-core/src/features/kanban/ui/IntegrationPanel.tsx
  - id: openwiki-source-ecd1a4d4b154be50d47f9a96
    resource: repo://packages/web-core/src/i18n/locales/ja.json
  - id: openwiki-source-344aff2e68b53276f6be4e40
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/IntegrationValidationSettings.tsx
generated: { by: "codex", at: "2026-12-19T15:29:14.903Z" }
---

# Auto-merge の選択・検証・公開

Auto-merge は一つの Repository の local target に、採用した複数の [Card](card.md) と [Workspace](workspace.md) の commit を統合する操作である。専用 Issue・Workspace・Session を作り、同じ Codex 会話が候補作成、競合修復、検証判断と有効な Wiki 更新を担当する。Host は証拠、writer の収束と Git 公開を確認する。[受付](../../crates/server/src/routes/integrations/admission.rs)・[実行](../../crates/server/src/routes/integrations/conversation.rs)

受付、実行、完了、公開と内容受入は[別の段階](../quickstart.md#操作の段階)である。通常の作業からの操作順は[Issue から統合まで](../workflows/task-to-integration.md)を参照する。

## 進め方

1. 採用したい Workspace の commit と統合先を確認して受け付ける。
2. 専用の候補を作り、固定 SHA に結び付けて検証する。
3. 有効な Wiki の保守を完了し、公開直前に writer と実 target を照合する。
4. Git への適用と receipt を確認してから、Card や専用環境の結果を確認する。結果確認や後続処理の担当者は、完了まで待つか、利用できる場合は既存の MCP Events 購読を確認して必要な通知を監視する。[上位AI の監視手順](coordinating-ai.md#作業の待機とイベントによる監視)

## 採用するものと受付

各 Card について一つの採用 Workspace と expected commit を指定する。受付は Project・Issue の関連、Workspace が実際に持つ Repo と target branch、source HEAD の一致を確認する。DirectFolder は対象外である。採用されるのは固定 Git object であり、未 commit の作業や別 Workspace を暗黙に含めない。[source 検査](../../crates/server/src/routes/integrations/admission.rs)

[リモート Workspace](../operations/execution-hosts.md#リモート-workspace-の配置と実行) は実行・回収・移設が終わってから選ぶ。Main は現割当世代で最後に正常終了した Attempt の正式回収記録を調べる。後続の失敗や取消は選択を変えない。最新の正常終了分が未回収なら、古い記録で代用できない。Worker へ移設した直後も新世代の Run と正式回収が必要になる。

[全 Repository の作業ブランチ](../../crates/services/src/services/remote_workspace/publication.rs) が Main 上で記録の SHA と一致し、採用対象が指定 SHA と一致すれば、Worker の切断中も照合できる。受付時に再同期や回収は行わない。閲覧用の Snapshot から採用コミットを作ることもない。

受付時の target、Issue の現在版と本文、利用可能な Change Manifest 参照、追加指示、検証と Wiki の方針を固定する。同じ request ID の再送は元の選択と設定が一致する場合に既存結果を返す。外部 MCP の `start_auto_merge` は元入力全体の receipt も照合する。専用 worker の `get_auto_merge_context` は固定の採用資料と統合状態を返す。`prepare_wiki` と `publish_auto_merge` は担当 Workspace の最新 CODE Run に束縛される。[受付](../../crates/server/src/routes/integrations/admission.rs)・[外部入口](../../crates/server/src/remote_mcp/launch.rs)

候補は専用 private branch に作る。受付 base と全 source が祖先として残り、期待 SHA と clean な作業木を満たす必要がある。競合の有無によらず同じ担当会話を継続し、旧 checkpoint adoption や source ごとの子 job を前提にしない。[candidate guard](../../crates/server/src/routes/integrations/conversation.rs)

## 検証の選択と証拠

自動マージ画面の「検証方針」で追加検証の範囲を選ぶ。選択はサーバー設定 `integration_validation_mode` に保存される。API や MCP の `start_auto_merge` で `validation_mode` を指定すると、その受付では指定値が優先される。省略または `null` なら受付時のサーバー設定を使う。保存済み設定や Run にモード項目がなければ、旧フラグの値にかかわらず `auto` として読む。[画面](../../packages/web-core/src/features/kanban/ui/IntegrationPanel.tsx)・[設定](../../crates/services/src/services/config/versions/v10.rs)・[受付](../../crates/server/src/routes/integrations/admission.rs)

| `validation_mode` | 担当エージェントが行う追加検証 |
| --- | --- |
| `auto`（初期値） | 採用元の受入結果と Change Manifest を確認する。候補にも有効な検証は繰り返さず、競合修復、共有依存、変更間の相互作用に応じて選ぶ。 |
| `skip` | 追加検証をすべて省略する。 |
| `full` | 受付時に固定した `validation_suggestions` の全コマンドを実行する。対象はこの一覧に限る。 |

参考コマンドは Repository ごとに DB に保存され、ブランチ間で共通である。Repository の「自動マージの検証」でルートから実行する Bash コマンドを追加し、「検証コマンドを保存」を選ぶ。保存だけでは実行されない。設定を解除するには JSON エディタを空にして保存する。保存が競合した場合は下書きを控えてから再読込し、差分を確認して保存し直す。[設定の保存](../../crates/server/src/routes/integration_validation.rs)

全モードで受付時に一覧と revision を固定する。未設定なら空配列を渡す。取得や解析に失敗すると受付はエラーになるため、設定を再読込し、内容や DB の状態を確認してから再度申し込む。[一覧の生成](../../crates/server/src/routes/integrations/support.rs)

`start_auto_merge` の受付結果と `get_auto_merge` の `validation_mode` で確定値を確認できる。生成 Issue の本文は全モードで同じ採用元リンクと commit の一覧になる。LVK は確定した方針を一つだけ実行指示に組み込む。検証の実行と結果判断は担当エージェントが担う。どのモードでも実施内容と結果を報告し、省略は依頼者の指定と自身の判断を区別して理由と残るリスクを示す。[取得結果](../../crates/server/src/remote_mcp/integration_read.rs)・[指示の組み立て](../../crates/services/src/services/integration_admission.rs)・[共通報告](../../assets/instructions/auto-merge/execution.md)

移行を含む候補では、全採用元を統合し競合を解消した後、公開要求の前に全 SQLx 移行番号の重複を機械検査する。重複を見つけた場合は未統合側だけを未使用番号に改番し、参照を更新して再検査する。適用済みの移行履歴を維持する。採番、検査コマンド、再検査条件の正本は[開発規約](../../AGENTS.md#32-generated-types-and-sqlx-metadata)にある。この検査は Auto-merge 担当の作業に含まれる。

## Wiki と公開

文書保守の方式と OpenWiki の生成抑止は受付時に固定する。OpenWiki では、必要な検証を済ませた候補で最初の `openwiki_begin` より前に `prepare_wiki` を呼ぶ。ホストはその時点の clean HEAD をコード基点として保存する。一般文書モードでは既存文書を調べ、必要な変更を候補に含める。無効では追加の文書保守を省く。[受付](../../crates/server/src/routes/integrations/admission.rs)・[Wiki 準備](../../crates/server/src/routes/integrations/conversation.rs)・[文書保守](../operations/openwiki-maintenance.md)

`publish_auto_merge` は候補の HEAD を記録する。担当 Run が終了して writer が収束した後、ホストが候補と必要な Wiki 完了証拠を照合する。Wiki ON の公開 tree はコード SHA の tree を親とし、writer commit から許可された `openwiki/` 成果物だけを取り込む。`openwiki/INSTRUCTIONS.md` とそれ以外のファイルはコード SHA の内容と属性が公開に引き継がれる。実 target が完成候補の祖先であることを検証し、CAS で反映する。分岐時は候補と証拠を保持し、未公開の In Review に止まる。[公開](../../crates/server/src/routes/integrations/runtime.rs)・[Wiki の投影](../../crates/git/src/wiki_projection.rs)

取消と publication intent は DB 上で排他するが、Git の ref・index・files と DB は一つの transaction ではない。中断後は保存済み intent と実 Git を照合する。適用済み候補を推測で再 merge せず、結果不明は回復対象として保持する。公開 intent 後の取消は Git undo ではない。[公開と回復](../../crates/server/src/routes/integrations/runtime.rs)

公開後の Card Done は別の条件付き処理である。採用 Workspace の現在 HEAD が固定 source と異なる、観測不能、または同 Workspace に非終端 Run がある場合、その Card の自動 Done は保留される。公開自体は取り消さない。生成 Issue の Done と専用環境の archive・物理 cleanup は各々の結果を確認する。Wiki の公開証拠には code/Wiki SHA と既存の自動マージ公開記録を使う。[完了](../../crates/db/src/models/integration.rs)・[生成状態](../../crates/db/migrations/20261027090000_generated_issue_status.sql)

初めて公開 receipt を保存したときは、通常公開と適用済み intent の復旧のどちらでも、採用した Workspace の差分統計を再計測する。画面で見る統計の扱いは [Workspace の調査](../operations/workspace-inspection.md)を参照する。[公開 receipt](../../crates/server/src/routes/integrations/runtime.rs)

## 任意の Issue 本文アーカイブと回復

`issue_archive_enabled` は既定 OFF で Wiki 設定と独立する。ON で受付した場合、受付時に採用 Issue の現在版から本文・受入条件・受入結果を固定し、Git 保存用に整形し、候補内の `docs/changes/` に保存する。コメント、会話、添付実体は対象外であり、保存資料は当時の意図であって現在の実装や実行許可の証明ではない。公開時にホストが Archive を組み立てる。OpenWiki を保守した場合は許可成果物の反映結果が Archive の親になる。[設定](../../crates/services/src/services/config/versions/v10.rs)・[準備と検証](../../crates/server/src/routes/integrations/issue_archive.rs)

同じ Issue の控えが既にあっても再マージできる。控えは Git だけで各統合時点の人間の意図を辿るために残し、現在の知識をまとめる Wiki と役割を分ける。[採用仕様](../../docs/changes/2026-11-24-LOCAL-484-5541b8f3.md)

Git 保存用の整形は、LVK 上でのリンク利用を維持しつつ接続先や埋め込み先を控えへ持ち込まないために行う。Markdown のリンクは内外を問わずリンク先を外し、表示名とその強調等を残す。画像は代替文字だけを残す。参照リンクの定義は未使用・重複分も除去する。LVK に保存した原文、採用 snapshot と Wiki 入力は原文を保持する。[本文整形](../../crates/server/src/routes/integrations/issue_archive_body.rs)・[Git 保存境界](../../crates/server/src/routes/integrations/issue_archive.rs)・[採用意図](../../docs/changes/2026-11-24-LOCAL-485-7ca70e30.md)

直書き URL は既存の `LVK_PUBLIC_URL` と解析済みオリジン（スキーム・ホスト・ポート）が一致するものだけを「LVK 内部リンク」に置き換える。外部の直書き URL と山括弧 URL は保持する。ラベル中の内部 URL も置換し、ホスト接頭辞の一致やリクエストの Host ヘッダーでは判定しない。オリジンは受付時に payload へ固定するので、再試行時の環境設定変更で保存計画は変わらない。未設定・解析不能ならオリジン照合のみ省略し、Markdown リンクの整形は行う。[受付](../../crates/server/src/routes/integrations/admission.rs)・[照合](../../crates/server/src/routes/integrations/issue_archive_body.rs)

Git へ書くタイトルと本文には、受付時に固定した登録 Repository の既知ルートの相対化も適用する。候補の worktree 位置から旧 Issue のパスを推定する必要はない。変換範囲は[Change Manifest](change-manifest.md)でも使う既知パスの判定に従う。[受付](../../crates/server/src/routes/integrations/admission.rs)・[Git blob の生成](../../crates/server/src/routes/integrations/issue_archive.rs)・[既知パス](change-manifest.md#git-に記録するパス)

HTML タグやコード中のリンク構文はリテラルを保持する。その中の直書き内部 URL にもオリジン置換を適用する。既存の Git 控えの blob は履歴に残る。[境界の試験](../../crates/server/src/routes/integrations/issue_archive_body.rs)

Issue Archive は `mermaid` フェンスと図のソースを Markdown に保持する。図中の直書き内部 URL にも既存のオリジン置換を適用する。GitHub での閲覧には、GitHub が対応する Mermaid 構文を使う。[アーカイブ整形の試験](../../crates/server/src/routes/integrations/issue_archive_body.rs)・[作図方針](coordinating-ai.md#lvk-文書の図解)

保存計画は固定候補の `docs/changes/` にある YAML フロントマターの `issue_id` UUID で同一 Issue を探す。本文中の ID や表示番号では照合しない。現在の blob が Git 祖先履歴で導入された順序を辿り、直近の控えの本文と採用 snapshot の原文の両方に、固定オリジンと固定ルートによる同じ変換を適用して比較する。旧控えが未整形でも、整形後に等価なら元の blob をそのまま再利用する。フィルター導入だけを本文変更として追記しない。本文に加え、空白だけでない条件と結果も独立した見出しとして比較に含める。結果だけが変わったときも、次の採用時に整形後の記録が異なれば追記する。日付・タイトル・版などメタデータだけの差では既存 blob を再利用する。同一 commit で複数の候補が導入され直近を決められない場合は拒否する。[比較と履歴](../../crates/server/src/routes/integrations/issue_archive.rs)

| 状態 | 保存と次の工程 |
| --- | --- |
| 初回 | 整形済み本文を Markdown として追加する |
| 整形後に直近と等価 | 既存 blob を検証して再利用し、追加 commit なしで公開処理を続ける |
| 整形後に直近と異なる | 同日でも Integration UUID を含む別パスへ新しい整形済み本文を追加し、既存控えは上書き・削除しない |
| さらに以前の本文へ戻る | 整形後に直近と異なる場合、新しい控えとして残す |
| 保存 OFF | 控えを作らず通常の候補工程を進める |

同じ Integration の再試行は保存済み親 SHA、固定採用 snapshot、固定オリジン、固定ルートと Integration ID から同じ計画を復元し、保存済み tree/commit receipt を照合する。後から Issue 本文が変わっても採用版を置き換えず、二重 commit を作らない。追加がなければ公開処理は Archive の親をそのまま使う。真正なパス衝突、symlink、不正な file mode、無関係な index 差分や既存 blob の改変は引き続き拒否する。[保存と回復](../../crates/server/src/routes/integrations/issue_archive.rs)・[回帰試験](../../crates/server/src/routes/integrations/issue_archive_tests.rs)

控えの閲覧では[Markdown メタデータ表示](../operations/workspace-inspection.md#markdown-のメタデータとソース表示)を使える。表示の折りたたみは保存本文や比較規則を変更しない。

中断後は同じ会話を明示的に再開できる。保持された編集・index・過去の失敗を勝手に reset や成功への書換えをせず、現在の operation receipt、writer と Git を確認する。Wiki では過去に監査された同じ所有者の run ID を引き継ぎ、監査欠損や未完了 writer を成功と扱わない。[会話](../../crates/server/src/routes/integrations/conversation.rs)・[Wiki proof](../../crates/server/src/routes/openwiki/completion.rs)

アーカイブ試験は未整形旧 blob の保持、等価・異なる本文、同日追記、OFF、固定オリジン・登録ルートでの再試行、和文パス、Markdown・HTML・コードの境界を扱う。隔離 fixture は実 Git・SQLite を使って競合、drift、取消や receipt 回復を検査するが、実 provider や公開認証済み UI の受入を証明しない。[integration tests](../../crates/server/src/routes/integrations/conversation_tests.rs)
