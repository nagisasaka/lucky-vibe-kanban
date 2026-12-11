---
type: concept
title: Auto-merge
description: 固定 source と target の統合、検証、Wiki と公開。
tags: [integration, git, validation, lifecycle, recovery]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-11T17:08:26.153Z
sources:
  - id: openwiki-source-124913f65e422092e3ffbd4a
    resource: repo://assets/skills/auto-merge/SKILL.md
  - id: openwiki-source-0b9481a1d0ac80453d40dbec
    resource: repo://crates/db/migrations/20261125110000_repository_validation_settings.sql
  - id: openwiki-source-a63f928e1639ddcd68543253
    resource: repo://crates/git/src/wiki_projection.rs
  - id: openwiki-source-54244fc34a5fffa34c37581d
    resource: repo://crates/server/src/routes/integration_validation.rs
  - id: openwiki-source-78a6214fe2492356b1050071
    resource: repo://crates/server/src/routes/integration_validation/tests.rs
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
  - id: openwiki-source-b393e75029374eaf9cba5f7d
    resource: repo://crates/server/src/routes/integrations/runtime.rs
  - id: openwiki-source-e000993e074f00ebc0d68cec
    resource: repo://crates/server/src/routes/integrations/support.rs
  - id: openwiki-source-640a4edfdcc7be664fc62f5e
    resource: repo://crates/server/src/routes/shared_storage_http_tests.rs
  - id: openwiki-source-f1f6d741731d4c0b4e9e6cac
    resource: repo://crates/server/src/routes/shared_storage.rs
  - id: openwiki-source-e011799ef2537a0cf3151025
    resource: repo://deploy/developer/integration-validation-db-cutover.md
  - id: openwiki-source-344aff2e68b53276f6be4e40
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/IntegrationValidationSettings.tsx
generated: { by: "codex", at: "2026-12-11T17:08:26.153Z" }
---

# Auto-merge の選択・検証・公開

Auto-merge は一つの Repository の local target に、採用した複数の [Card](card.md) と [Workspace](workspace.md) の commit を統合する操作である。専用 Issue・Workspace・Session を作り、同じ Codex 会話が候補作成、競合修復、検証判断と有効な Wiki 更新を担当する。Host は証拠、writer の収束と Git 公開を確認する。[受付](../../crates/server/src/routes/integrations/admission.rs)・[実行](../../crates/server/src/routes/integrations/conversation.rs)

受付、実行、完了、公開と内容受入は[別の段階](../quickstart.md#操作の段階)である。通常の作業からの操作順は[Issue から統合まで](../workflows/task-to-integration.md)を参照する。

## 進め方

1. 採用したい Workspace の commit と統合先を確認して受け付ける。
2. 専用の候補を作り、固定 SHA に結び付けて検証する。
3. 有効な Wiki の保守を完了し、公開直前に writer と実 target を照合する。
4. Git への適用と receipt を確認してから、Card や専用環境の結果を確認する。

## 採用するものと受付

各 Card について一つの採用 Workspace と expected commit を指定する。受付は Project・Issue の関連、Workspace が実際に持つ Repo と target branch、source HEAD の一致を確認する。DirectFolder は対象外である。採用されるのは固定 Git object であり、未 commit の作業や別 Workspace を暗黙に含めない。[source 検査](../../crates/server/src/routes/integrations/admission.rs)

受付時の target、Issue の現在版と本文、利用可能な Change Manifest 参照、追加指示、検証と Wiki の方針を固定する。同じ request ID の再送は元の選択と設定が一致する場合に既存結果を返す。外部 MCP の `start_auto_merge` は元入力全体の receipt も照合する。専用 worker の `auto_merge_action` は割り当て済み Workspace と Run に束縛される。[受付](../../crates/server/src/routes/integrations/admission.rs)・[外部入口](../../crates/server/src/remote_mcp/launch.rs)

候補は専用 private branch に作る。受付 base と全 source が祖先として残り、期待 SHA と clean な作業木を満たす必要がある。競合の有無によらず同じ担当会話を継続し、旧 checkpoint adoption や source ごとの子 job を前提にしない。[candidate guard](../../crates/server/src/routes/integrations/conversation.rs)

## 検証の選択と証拠

参考検証コマンドは Repository ごとの単一設定として LVK の DB に保存する。ブランチや checkout に依存しない。これは host が強制実行する計画ではなく、担当者が差分、リスク、同じ SHA の既存証拠とユーザーの指示から検証を選ぶための参考情報である。未設定は参考コマンドなしを表し、`skip_validation`、検証実行や成功判定とは独立している。[設定 API](../../crates/server/src/routes/integration_validation.rs)・[採用仕様](../../docs/changes/2026-11-25-LOCAL-503-b7671556.md)

新規受付は一回の DB 読取りでコマンドと revision を取得し、payload に組として固定する。その後の設定変更や解除は受付済み・再開対象の入力を書き換えない。新しい evidence は `repository:<Repository ID>:validation-settings:<revision>` で出所を識別する。旧 payload の revision 欠落と `<commit>:.lvk/integration-validation.json` 形式の evidence はそのまま保持する。[受付](../../crates/server/src/routes/integrations/admission.rs)・[参考値の読取り](../../crates/server/src/routes/integrations/support.rs)・[履歴保持試験](../../crates/server/src/routes/integration_validation/tests.rs)

`verify` は expected clean SHA に対する管理 script を開始し、request ID、process、command、前後 SHA と結果を残す。同じ ID と同じ入力の再送は新しい process を起動しない。実施と省略を分け、判断者・理由・残リスクを記録する。自己申告は host 実行の代わりにならず、exit 0 も意味的な網羅性の証明ではない。旧 SHA の pass を修復後の候補上の実行と呼ばない。[検証と証拠](../../crates/server/src/routes/integrations/conversation.rs)

組み込みの自動マージ指示では、候補の修復後に試験の入力、依存、fixture、環境と統合境界を比較する。影響する試験を選んで再実行し、影響がないため省く場合は元の SHA、証拠の参照、比較根拠と残リスクを省略記録に残す。競合のない統合でも、採用変更が接する経路を確認する。全 Workspace の check、全ターゲットの厳格 lint、backend:test は原則としてリリース前に行い、影響を局所化できない統合では理由を記録して検証を広げる。[組み込み指示](../../assets/skills/auto-merge/SKILL.md)

候補 SHA に失敗が残る場合、ホストは後続に同じコマンドの成功、または対象をカバーする理由付き省略が記録されていることを確認する。この判定は Wiki 準備と公開の両方で使う。[証拠の照合](../../crates/server/src/routes/integrations/conversation.rs)

### 設定の編集と競合

設定画面は `GET /api/repos/{id}/integration-validation` で DB の `content` と `revision` を読み、編集開始時の revision を保持して保存する。保存は同じ endpoint へ `PUT {"expected_revision":"<読込時の版>","content":"<JSON文字列>"}` を送る。JSON エディタを空にすると明示的な `content: null` によって未設定へ戻す。保存・取得だけではコマンド実行、Git 操作、Integration 開始は発生しない。[設定 UI](../../packages/web-core/src/shared/dialogs/settings/settings/IntegrationValidationSettings.tsx)・[API](../../crates/server/src/routes/integration_validation.rs)

| 設定状態 | revision と保存 |
| --- | --- |
| 一度も保存していない | revision は `0`、content は null |
| 保存済み | UUID revision を持ち、一つの条件付き INSERT/UPDATE で同時編集を検出する |
| 解除済み | content は null になるが新しい revision を保持し、解除前の古い編集を拒否する |
| 競合 | 409 を返す。下書きを控え、現在設定を再読込してから編集する |

`commands` は1〜32個の非空文字列で、`true`、`:`、`exit 0` だけのコマンドと余分な JSON キーを拒否する。content の上限は1 MiBである。保存結果が不明なら、未保存と決めつけず DB の現在値を再読込して確認する。[入力検証と条件付き保存](../../crates/server/src/routes/integration_validation.rs)

### 旧ファイルからの一度限りの切替

旧ファイル正本と通常の読書きは LOCAL-503 で廃止した。起動時探索、暗黙取込み、恒久 fallback、二重書込みはない。migration は空の `repository_validation_settings` テーブルを作り、設定値は自動移行しない。Repository 単位を選んだ理由は、保持すべきブランチ別設定差がないという採用 Issue のユーザー判断である。[migration](../../crates/db/migrations/20261125110000_repository_validation_settings.sql)・[採用仕様](../../docs/changes/2026-11-25-LOCAL-503-b7671556.md)

稼働環境への取込みは、承認された切替・バックアップと migration 適用後に一度行う。採用元 commit・blob・SHA-256 を照合し、GET が revision `0` かつ content null の場合だけ条件付き PUT で取り込む。既存 revision があれば上書きせず切替記録と照合する。GET と設定 UI で読戻し、採用元、返却 revision、時刻と実行者を記録する。具体的な採用元と手順は[LOCAL-503 切替手順](../../deploy/developer/integration-validation-db-cutover.md)を参照する。この手順の存在は稼働 DB への取込み完了を意味しない。

設定はインスタンス DB の保全対象である。Project の可搬 package は Repo 設定を保持しない。ほかの利用者 Repository の旧ファイルや Git 履歴は変更しない。LOCAL-426 は共有領域を [Project 単位](repository-shared-storage.md)へ変更し、preview 開発設定を `scripts/ui4-preview.vite.config.mjs` へ移した。参考検証設定の所有者は引き続き Repository であり、Project cache の削除は DB 設定や受付済み revision を変更しない。[切替範囲](../../deploy/developer/integration-validation-db-cutover.md)

## Wiki と公開

Wiki ON では、コード検証後の固定 SHA に対して `prepare_wiki` が検証証拠と保守指示を固定する。担当は同じ候補で OpenWiki を実行し、コード SHA と Wiki writer SHA を公開要求に添える。Wiki OFF では、採用元から取り込んだ Wiki や指示ファイルも検証済み候補に含まれ、そのコード SHA から公開する。[準備と要求](../../crates/server/src/routes/integrations/conversation.rs)・[Wiki 保守](../operations/openwiki-maintenance.md)

公開要求の受付後、ホストは担当 Run と writer の収束、Wiki 完了証拠、候補と検証を確認する。Wiki ON の公開 tree はコード SHA の tree を親とし、writer commit から許可された `openwiki/` 成果物だけを取り込む。`openwiki/INSTRUCTIONS.md` とそれ以外のファイルはコード SHA の内容と属性が公開に引き継がれる。実 target が完成候補の祖先であることを検証し、CAS で反映する。分岐時は候補と証拠を保持し、未公開の In Review に止まる。[公開](../../crates/server/src/routes/integrations/runtime.rs)・[Wiki の投影](../../crates/git/src/wiki_projection.rs)

取消と publication intent は DB 上で排他するが、Git の ref・index・files と DB は一つの transaction ではない。中断後は保存済み intent と実 Git を照合する。適用済み候補を推測で再 merge せず、結果不明は回復対象として保持する。公開 intent 後の取消は Git undo ではない。[公開と回復](../../crates/server/src/routes/integrations/runtime.rs)

公開後の Card Done は別の条件付き処理である。採用 Workspace の現在 HEAD が固定 source と異なる、観測不能、または同 Workspace に非終端 Run がある場合、その Card の自動 Done は保留される。公開自体は取り消さない。生成 Issue の Done と専用環境の archive・物理 cleanup は各々の結果を確認する。Wiki の公開証拠には code/Wiki SHA と既存の自動マージ公開記録を使う。`get_auto_merge` は `section=validation` で検証を取得できる。[完了](../../crates/db/src/models/integration.rs)・[生成状態](../../crates/db/migrations/20261027090000_generated_issue_status.sql)

## 任意の Issue 本文アーカイブと回復

`issue_archive_enabled` は既定 OFF で Wiki 設定と独立する。ON で受付した場合、受付時に採用 Issue の現在版から本文・受入条件・受入結果を固定し、Git 保存用に整形し、候補内の `docs/changes/` に保存する。コメント、会話、添付実体は対象外であり、保存資料は当時の意図であって現在の実装や実行許可の証明ではない。アーカイブ準備は検証・Wiki 準備前に行い、その commit を検証対象 SHA とする。[設定](../../crates/services/src/services/config/versions/v10.rs)・[準備と検証](../../crates/server/src/routes/integrations/issue_archive.rs)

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
| 整形後に直近と等価 | 既存 blob を検証して再利用し、追加 commit なしで候補検証・Wiki へ進む |
| 整形後に直近と異なる | 同日でも Integration UUID を含む別パスへ新しい整形済み本文を追加し、既存控えは上書き・削除しない |
| さらに以前の本文へ戻る | 整形後に直近と異なる場合、新しい控えとして残す |
| 保存 OFF | 控えを作らず通常の候補工程を進める |

同じ Integration の再試行は保存済み親 SHA、固定採用 snapshot、固定オリジン、固定ルートと Integration ID から同じ計画を復元し、保存済み tree/commit receipt を照合する。後から Issue 本文が変わっても採用版を置き換えず、二重 commit を作らない。追加がない場合のコード検証 SHA はその候補自身である。真正なパス衝突、symlink、不正な file mode、無関係な index 差分や既存 blob の改変は引き続き拒否する。[保存と回復](../../crates/server/src/routes/integrations/issue_archive.rs)・[回帰試験](../../crates/server/src/routes/integrations/issue_archive_tests.rs)

控えの閲覧では[Markdown メタデータ表示](../operations/workspace-inspection.md#markdown-のメタデータとソース表示)を使える。表示の折りたたみは保存本文や比較規則を変更しない。

中断後は同じ会話を明示的に再開できる。保持された編集・index・過去の失敗を勝手に reset や成功への書換えをせず、現在の operation receipt、writer と Git を確認する。Wiki では過去に監査された同じ所有者の run ID を引き継ぎ、監査欠損や未完了 writer を成功と扱わない。[会話](../../crates/server/src/routes/integrations/conversation.rs)・[Wiki proof](../../crates/server/src/routes/openwiki/completion.rs)

アーカイブ試験は未整形旧 blob の保持、等価・異なる本文、同日追記、OFF、固定オリジン・登録ルートでの再試行、和文パス、Markdown・HTML・コードの境界を扱う。隔離 fixture は実 Git・SQLite と管理 command を使って競合、drift、取消や receipt 回復を検査するが、実 provider や公開認証済み UI の受入を証明しない。[integration tests](../../crates/server/src/routes/integrations/conversation_tests.rs)

設定試験は隔離 SQLite で読戻し・競合・解除・受付済み payload と旧 evidence の保持を検証する。HTTP と模擬 API のブラウザ fixture は別の専用 runner を用い、稼働 DB の切替完了や実運用の受入は証明しない。[検証範囲](../../tests/integration-validation-settings/README.md)

Project cache 操作と検証設定の合成境界は [隔離HTTP試験](../../crates/server/src/routes/shared_storage_http_tests.rs)が扱う。Cargo test の親instanceからの隔離は[開発と検証](../operations/development.md)を参照する。
