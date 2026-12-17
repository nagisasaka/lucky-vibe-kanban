---
type: integration
title: Webhook と MCP Events
description: 共通の発火条件、管理者による送信先設定、外部 MCP の本人購読と配送の検証。
tags: [notifications, webhook, mcp]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T12:09:38.765Z
sources:
  - id: openwiki-source-39ab130db28c21d6102b9dda
    resource: repo://crates/db/src/domain_events.rs
  - id: openwiki-source-63b7648f6dae41d05171e4b0
    resource: repo://crates/db/src/models/agent_runtime_events.rs
  - id: openwiki-source-d20a82e2192a07c687b838cb
    resource: repo://crates/db/src/models/agent_runtime.rs
  - id: openwiki-source-7e8d8bf761ee84c8c410b7bc
    resource: repo://crates/db/src/models/workspace_membership.sql
  - id: openwiki-source-c88a7c6fabdac15166554032
    resource: repo://crates/executors/src/executors/codex/client.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-59b1fdd115916ba3dfd5fa28
    resource: repo://crates/local-deployment/src/agent_run_port/terminal.rs
  - id: openwiki-source-a3884a658960cd7ab85081e5
    resource: repo://crates/server/src/outbound/mcp/delivery.rs
  - id: openwiki-source-2d23e8226985898007c0bc52
    resource: repo://crates/server/src/outbound/mcp/mod.rs
  - id: openwiki-source-322b2e9793f4b280b28f0785
    resource: repo://crates/server/src/outbound/worker.rs
  - id: openwiki-source-c82a14245c57e427b0a0b226
    resource: repo://crates/server/src/routes/web_push/worker.rs
generated: { by: "codex", at: "2026-12-17T12:09:38.765Z" }
---

# Webhook と MCP Events

外部システムで事実を受け取る場合はインスタンス管理者が Webhook を設定する。対応する上位 AI で監視する場合は [外部 MCP](remote-access.md) に接続し、利用者本人として購読する。どちらも JSON の HTTP POST を受ける。通知から LVK を操作する権限は生じない。[操作の段階](../quickstart.md#操作の段階) に沿って完了や公開を判断する。ブラウザーへの [Web Push](web-push.md) は別に設定する。

## 発生時点の契約

[共通イベントの定義](../../crates/db/src/domain_events.rs) は19種。正本を書き込む際に情報を確定し、コミット成功後に両経路へ渡す。失敗、読み取り、履歴の再生、同じ操作の receipt の再取得では発火しない。全 Project 設定でも発生時点で所属の決まったものに限る。作成時の同時紐付けは対象になり、後付けでは過去の発生を遡らない。

Workspace の所属は[閲覧時と共通の規則](../../crates/db/src/models/workspace_membership.sql)で発生時に確定する。Issue リンクがなくても Integration 履歴から一意に決まれば対象になる。無所属、Project 間の競合、リンク先の Issue と Project の不一致は対象外。後日の付替えや削除で過去の事実を変更しない。

汎用 Webhook の本文と MCP Events の `data` は次の項目を共有する。

- `schema_version` は整数の 1。`event_type` は下表の名前、`event_id` は一つの発生を識別する UUID、`occurred_at` は UTC の RFC 3339、`project_id` は Project の UUID。同じ発生なら宛先、購読、試行をまたいでも `event_id` が一致する。
- 該当時の `issue` は `project_id`、`issue_id`、`simple_id`（例 LVK-42）、`status_id`、`status`（列の kind または custom）、`archived` を持つ。汎用 Webhook にだけ `title` を加える。採用元一覧の各要素にも同じ規則を適用する。Issue のない Workspace では `issue` を省略する。
- Run 関連の共通項目は `workspace_id`、`session_id`、`run_id`、`run_attempt_id`、`execution_mode`、`run_status`。モードを取得できない場合は `unknown`。質問と承認にもこれらを含める。ID は質問と承認で文字列、その他の対象は UUID。
- 本文、会話、質問文、選択肢、入力、回答、コマンド、ソースコード、失敗の詳細、認証情報は含めない。後で回答済みになっても要求の発生は残る。現在の状態と詳細は既存の API または MCP で確認できる。

| イベント | 発火条件と追加項目 |
| --- | --- |
| `issue.created` | Issue 作成確定。自動生成される管理 Issue を含む |
| `issue.updated` | 実際に変わった項目名を `changed_fields` に列挙。対象は `title`、`priority`、`target_date`、`parent_issue_id`、現行版の `description` と `acceptance_criteria` |
| `issue.status_changed` | 列の変更。変更前は `previous_status_id`、変更後は `issue.status_id`。上の更新と同時なら独立した2件 |
| `issue.archived` | アーカイブへの遷移 |
| `issue.comment_added` | コメント追加1件に `comment_id` を1つ。コメントだけでは updated は出ない |
| `workspace.created` | 作成時の所属確定。`workspace_id` |
| `workspace.archived` | アーカイブへの遷移。`workspace_id` |
| `session.created` | Session 作成。`workspace_id`、`session_id` |
| `run.started` | Run で最初に実プロセスの開始を記録した時だけ |
| `run.succeeded` | 成功確定 |
| `run.failed` | 失敗確定。crashed、audit_failed を含む |
| `run.cancelled` | キャンセル確定。キャンセル要求の時点では出ない |
| `question.requested` | 元の要求ごとに1件。`kind` と空でない `question_ids` |
| `question.answered` | 回答の配送成立。`kind` と `question_ids`。予約だけでは出ない |
| `question.expired` | 質問ごとに未回答で終了した明示的な記録がある場合に1件。`kind` と `question_ids` |
| `approval.requested` | 承認要求。`kind` は approval、`approval_id` を含む |
| `approval.resolved` | 明示的な承認または拒否の保存。要求と同じ項目に `approved` を加える。実行結果や自動拒否から推定しない |
| `auto_merge.succeeded` | 公開後の後処理も含めて成功確定。復旧による成功を含む |
| `auto_merge.failed` | 未公開の停止または照合が必要な状態への遷移。明示キャンセルは除外 |

並び順、タグ、担当者、受入結果、過去版だけの変更では [Issue 更新](../../crates/server/src/routes/local_remote/issue_events.rs) は出ない。アーカイブ解除にも専用イベントはない。 明示的な親の変更・解除は通知する。親の削除に伴う子の参照解除と、管理 Issue の内部処理による列移動は通知しない。通常 Issue の自動列移動や自動マージ自体の結果は通知する。

[Run と質問の判定](../../crates/db/src/models/agent_runtime_events.rs) は正本に適用された遷移に従う。自動再試行中のエラー報告は終端に含めない。確定後の明示再試行は同じ Run でも新しい Attempt と結果の `event_id` を持つ。started の再発行はない。質問の `kind` は blocking_specification または async_specification。PLAN は実行モードで区別する。ネイティブ一括は isBlocking が false でも既存の get_question に合わせて blocking_specification に分類する。async_specification は個別に回答を送れる質問を指す。単独とネイティブ一括回答では要求 ID が1つ。個別回答可能な非同期質問は1要求分の全 ID をまとめる。近接した別要求とは結合しない。各 ID は `get_question` の `question_id` に渡せる。

Codex のネイティブ質問では、[ホスト](../../crates/executors/src/executors/codex/client.rs) が回答を含む JSON-RPC 応答を書き込み、フラッシュした成功記録が `question.answered` の根拠になる。未回答を示す空の応答を正常に送った場合は `question.expired`。受付や入力の監査記録だけでは判断しない。書き込みエラーや結果保存前の停止で配送成否が不明ならどちらも発行しない。Codex 内での回答の利用までは保証しない。

キャンセル中も、対象 Attempt の終端または交代までに正本に適用した質問要求と個別結果、承認要求と明示的な承認・拒否を取り込む。Run 終了、取消、Attempt 交代、配送失敗から質問失効を合成しない。未回答の確認には正本を使う。[Web Push](../../crates/server/src/routes/web_push/worker.rs) は送信直前にも回答可能か確認し、キャンセル中の質問は送らない。

[通常監視と復旧](../../crates/local-deployment/src/agent_run_port.rs) は同じ Attempt の確定処理を使う。取消受理後に開始を観測しても初回の `run.started` を保持し、停止確認までは Cancelling。停止または未起動を確認したら監査異常を診断に残し、終端は `run.cancelled` のみ。取消未受理で監査破損なら AuditFailed、停止後に有効な記録末尾まで検証して正式終端がなければ Crashed。いずれも `run.failed` になる。復旧時に正本と検証済みのホストジャーナルにある個別結果は有効。監査ファイル単独で通知を復元しない。

非同期回答の `question.answered` は、元の質問に紐付く命令の最初の配送成功を確定した後に、共通の経路で一度だけ発行する。回答の受付や未確定の送信は通知の条件に含めない。回答元の切断後も開始済みの処理を続ける。Run の終端は未確定の回答を待たない。先に送信を開始した回答は、終端後でもその結果を元の質問に反映できる。[配送と確定](../architecture/agent-runtime.md#監査と表示の経路)

[自動マージ](../../crates/db/src/models/integration.rs) の両イベントは操作の `auto_merge_id` と重複のない `source_issues`、次の3項目を持つ。個別購読は採用元で照合し、管理 Issue を対象にしない。個別と Project 全体のどちらにも閲覧可能な採用元一覧が届く。再開後の新たな結果は同一操作でも別の発生として扱う。

| status | published | needs_reconciliation | 意味 |
| --- | --- | --- | --- |
| blocked | false | false | 未公開で停止 |
| recovery_required | null | true | 公開結果が不明 |
| recovery_required | true | true | 公開済みで後処理に失敗 |
| succeeded | true | false | 最終成功 |

公開記録だけでは成功にならない。要照合時には再実行を決める前に `get_auto_merge` で確認する。採用元の一致だけでは開始者を識別できない。

## 管理者が設定する Webhook

設定の Webhook で、表示名、送信先 URL、有効状態、全 Project または一つ以上の Project、受け取るイベントを選んで保存する。複数の宛先は独立している。全 Project には今後の Project も含まれる。URL は LVK サーバーから到達できるものを使う。コンテナー内の localhost はそのコンテナー自身を指す。

認証なし、または HTTP ヘッダー1組を選べる。Authorization や任意の API キー用ヘッダーを利用できる。Host、接続制御、Content-* や Proxy-*、改行、空値は指定できない。汎用 Webhook に署名は付かない。名前とホスト名は管理画面に表示されるため、これらには秘密を入れない。

[設定 API](../../crates/server/src/outbound/admin.rs) はブラウザー向け管理者認証に従う。GET /api/webhooks で宛先一覧と選択肢を返し、POST で追加する。PUT /api/webhooks/{id} で置き換え、DELETE で削除する。保存例は次の通り。

```json
{
  "name": "開発用集計",
  "enabled": true,
  "project_ids": null,
  "events": ["run.succeeded", "run.failed"],
  "url": "http://collector:8080/events",
  "auth": { "mode": "remove" },
  "revision": null
}
```

- 指定 Project の場合は `project_ids` に UUID の配列を渡す。イベントは1件以上。登録済み設定の更新には直近の `revision` が必要で、競合時は読み直す。
- 更新で `url` を null にすると保持する。`auth.mode` は remove で認証なし、keep で保持、replace で `name` と `value` を設定する。認証付きの URL 変更時は認証を再入力するか除去する。一覧や保存結果には URL の origin と認証の有無だけを返し、パス、クエリー、認証値は返さない。
- URL、認証、フィルター、有効状態の実変更でその宛先の世代が変わる。削除と同様に、旧世代の待機中・再試行中のジョブは次の処理時に破棄される。表示名の変更だけなら続行する。既に送信に入ったリクエストと設定変更の順序は保証しない。

## 外部 MCP の本人購読

[OpenAI の MCP Events ガイド](https://developers.openai.com/plugins/build/mcp-events) に沿い、既存の Streamable HTTP の `initialize` で `capabilities.events` を返す。認証済みの外部 `/mcp` だけで提供する。既存のツールは Events を使わない接続でも利用できる。[MCP 拡張 beta](https://github.com/modelcontextprotocol/ext-events/blob/main/specification/beta/events/events.mdx) の新しいプロトコル向け discovery や全配送方式への対応は含まない。[T3 Code の利用報告](https://github.com/pingdotgg/t3code/discussions/19534) と [実装提案](https://github.com/pingdotgg/t3code/pull/41141) は購読から次の処理へつなぐ参考例であり、LVK の相互運用実績とは区別する。

1. 既存の OAuth `lvk:read` で `events/list` を呼ぶ。各イベントは webhook のみを宣言する。購読引数と本文はそれぞれ `inputSchema` と `payloadSchema` で確認できる。
2. `events/subscribe` の params に下記の形で指定する。実際の秘密にはクライアントが生成した24～64バイトのランダム鍵を標準 Base64 にして whsec_ を付ける。
3. LVK は署名付きの `{"type":"verification","challenge":"…"}` を送る。受信側は署名を検証し、同じ challenge を JSON オブジェクトで2xx 応答する。応答は8 KiB まで。同じ主体・URL の成功を5分間再利用する。ホストごとの検証は1分間に120件まで。検証に失敗した新規購読は有効にならない。
4. 応答の `id` が購読 ID、`refreshBefore` が実際の失効日時。履歴再生はなく `cursor` は null、`truncated` は false。同じ購読を再度 subscribe すると期限を更新する。`events/unsubscribe` には同じ name、arguments、delivery の mode と url を指定する。解除を繰り返してもよい。

```json
{
  "name": "question.requested",
  "arguments": {
    "project_id": "bd8eae63-e031-4f70-a625-778c86299e06",
    "issue_id": "00111111-e031-4f70-a625-778c86299e06"
  },
  "delivery": {
    "mode": "webhook",
    "url": "https://receiver.example/events",
    "secret": "whsec_<base64>"
  },
  "ttlMs": 3600000
}
```

[購読の単位](../../crates/server/src/outbound/mcp/mod.rs) は本人（メンバー、issuer、subject、取得できた OAuth クライアント識別子）、URL、種別、必須の Project と任意の単一 Issue の組。Issue を省略すると当該 Project 全体になる。複数 Issue は個別登録する。重なる全体購読や別 URL の購読も別々に届く。別の本人による更新・解除、配列、Workspace や Session の絞り込み、条件の部分更新はできない。

新規も更新も `ttlMs` 省略は24時間、正の有限値は指定期間と7日間の短い方、明示的な null は7日間を付与する。更新のたびに付与し直せる。期限切れや解除後の再登録で古い配送は復活しない。更新には有効なトークンが必要。更新処理はクライアントと認可サーバーが担い、LVK はトークンを購読に保存しない。

[各試行の認可](../../crates/server/src/outbound/mcp/delivery.rs) は DNS 解決と接続先の安全確認の後、署名・送信直前に1回行う。購読、世代、期限、メンバー、認証設定とリソース、発生時の Project の閲覧権限、確認済み URL との一致を調べる。現行の外部 MCP では有効なメンバーに全 Project が見える。発生時の所属や採用元一覧は再構成しない。個別購読自体が削除された場合は送らない。登録時のアクセストークンの自然失効だけでは配送は止まらない。書き込みや承認は別の認可を受ける。

**接続解除の検知には限界がある。** 明示解除、LVK 上のメンバー無効化・削除、認証設定の revision 変更など観測できる失効は以後の配送に反映する。認証設定を変更した場合は再購読が必要。外部での OAuth 連携解除や IdP 側の無効化が LVK に伝わらない場合、既に付与した TTL の満了まで最長7日間、配送が続き得る。即時停止が必要なら先に解除する。失効の判定に定期清掃を待たない。

購読を使う上位AI が引き継ぎ、複数 Issue の結果報告や依頼終了時の解除を行う手順は [上位AI の監視](../concepts/coordinating-ai.md#作業の待機とイベントによる監視)を参照する。

### 署名付きの受信

本文は `eventId`、`name`、`timestamp`、`cursor`（null）、`data` から成る。`name` と `timestamp` は共通の種別と発生時刻。`eventId` は1購読への配送ごとの UUID で再送時も同じ。`data.event_id` は共通の論理 ID。重複を取り除くときは別購読をまとめて消さないようにする。

[署名処理](../../crates/server/src/outbound/mcp/callback.rs) は Standard Webhooks に従う。購読を X-MCP-Subscription-Id で引き、webhook-id（eventId と同値）、webhook-timestamp（署名時の Unix 秒）、受信した生の本文をピリオドで連結する。鍵を復号して HMAC-SHA256 を計算し、webhook-signature の `v1,<Base64>` と定数時間で比較する。JSON の再整形を挟まない。時刻の許容差と重複の検査も受信側で行う。試行ごとに署名し直す。鍵変更後5分間は直前の鍵の署名も空白区切りで併記する。MCP 本文の上限は256 KiB。

## 配送と障害時の扱い

[HTTP クライアント](../../crates/server/src/outbound/http_client.rs) は宛先ごとにホスト名とポートを検査する。管理者設定では localhost、プライベート LAN、Docker 内のサービスへ HTTP/HTTPS を許容する。公開宛は HTTPS に限る。MCP は公開 HTTPS 専用。宛先登録と配送で DNS の全結果を確認し、実接続には検査済みのアドレスを固定する。TLS のホスト名検証は維持する。プロキシ、リダイレクト、HTTP ライブラリーの自動再試行は使わない。リンクローカル、予約アドレス、URL のユーザー情報、フラグメント、制御文字や空白は拒否する。空白は %20 に符号化する。

URL と認証ヘッダー、署名鍵はインスタンスの `access.key` で AES-256-GCM 暗号化し、用途と設定 ID に結び付ける。ローカルの未設定環境では最初の保存時に鍵を作成する。バックアップ時はデータとともに鍵を保護する。失われた鍵で既存設定の復号はできない。ジョブには送信先の ID、世代、配送 ID と発生時の事実が入る。Issue タイトルを含むため `data/outbound-jobs.sqlite` も非公開で管理する。

正本のコミット後、Run の書き込みロックを解放し、確定したイベントを[共通の入口](../../crates/server/src/routes/web_push/worker.rs)に渡す。Web Push と外向け通知はそれぞれ同時8バッチまで、1バッチ1秒を上限に並行して登録する。正本処理は登録や HTTP の完了を待たない。登録枠の不足、宛先照会や登録の失敗、タイムアウトはログに残す。コミット後の中断も含め、登録できなかった通知は失われ得る。再生成はしない。重複や順序の逆転があり得る。

[配送ワーカー](../../crates/server/src/outbound/worker.rs) は Web Push と同じ Apalis を使う。SQLite の書き込み競合を分離するため、Web Push は `data/jobs.sqlite`、汎用 Webhook と MCP Events は `data/outbound-jobs.sqlite` に保存する。汎用と MCP のキューにはそれぞれ同時4件の送信枠があり、Web Push の枠とは独立する。

- 1試行は DNS と認可の確認を含め10秒まで。2xx で受領完了。汎用は非2xx と通信障害を失敗として再試行する。MCP の再試行は通信障害、タイムアウト、一時的な内部障害、408、429、5xx。MCP の 410、413 などの恒久エラーは当該配送だけを終了する。同じ購読の次のイベントは引き続き配送する。購読を止めるには `events/unsubscribe` を使う。
- Apalis のジョブ試行上限は初回込み6回。ジッター付き指数バックオフを使う。待機中はワーカーの枠を使う。停止時の試行消費と再開は Apalis の回復規則に従う。実際の POST 回数や再開時刻は保証しない。独自の経過時間上限は設けない。
- MCP の解除・失効・旧世代・閲覧権限の喪失は破棄する。禁止宛先と署名対象の本文の 256 KiB 超過は当該配送を打ち切る。他の準備失敗（DB、鍵の取得や復号など）は有限再試行とする。いずれも失敗時には POST しない。
- 配送失敗は配送 ID、経路などをログに残し、URL・本文・秘密は記録しない。成功、打ち切り、失敗したジョブは既存の Apalis 清掃で削除する（稼働中は毎時）。期限切れの MCP 購読と旧鍵を5分ごとに清掃する。DLQ、無期限の履歴、手動再送はない。

## 検証と実機への引き継ぎ

[両経路の試験](../../crates/server/src/outbound/worker/tests.rs) は隔離 SQLite、Apalis、ループバックの HTTP 受信先を通す。[外部 MCP の試験](../../crates/server/src/remote_mcp/events/tests.rs) は模擬 JWKS と受信側を使用し、署名検証と後続の MCP 読み取りを確認する。模擬の受信側はプログラムで次の読み取りを選ぶため、実際の AI の判断や Work の自動更新は確認できない。

実機検証には別途許可された隔離インスタンス、試験専用の IdP とアカウント、公開 HTTPS で到達可能な外部 MCP、イベント利用を許可したプラグイン環境が必要。[対応環境](https://developers.openai.com/plugins/build/mcp-events) の Web の Work、デスクトップの Cloud を選択した Work、dots は結果を分けて記録する。

1. 試験用 Project と2件の Issue を用意し、外部 MCP の OAuth を接続する。対象クライアントの種類、版、時刻、19種の発見と検証 POST の成否を記録する。秘密、署名や本文をログに残さない。
2. Project 全体と2件の個別購読を設定し、1件の再登録と解除後に重複範囲と残る購読を確認する。同じ発生に対する管理者 Webhook の `event_id` と MCP の `data.event_id`、タイトルの開示差を突き合わせる。
3. 購読者自身が試験 Run を開始し、質問と完了から人手の再指示なしに新しい処理が始まるかを記録する。質問 ID での取得、Attempt の照合、結果の読み取りを確かめる。自動マージは専用の破棄可能な Repository で実行が許可された場合に限り、同じ方式で開始した操作と結果の ID、後続判断を照合する。
4. コメントを1件だけ追加する目的を伝え、本人への通知後に同じ目的の再投稿がないことを確認する。通知自体に行動指示を含めない。本人の操作も通常どおり通知される。[共通の判断方針](../../skills/lvk-orchestration/SKILL.md#receiving-mcp-events) を参照する。
5. クライアントの実際の `ttlMs` と返却された期限を記録する。特に null 要求で7日間が付与された時、更新リクエストの有無、新しい期限と旧期限をまたぐ配送を観測する。null 要求が発生しなければその条件は未確認とする。アクセストークンの自然失効、明示解除、接続解除、メンバー無効化の結果と検知遅延を分けて記録し、試験用購読を解除する。
6. 応答を制御できる試験用受信先では、MCP の配送に一度だけ 410 を返す。当該配送の再試行がなく、次に発生した別イベントが同じ購読 ID で届くことを確認する。汎用 Webhook では 410 の後に同じ配送の再試行を確認する。
