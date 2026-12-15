---
type: integration
title: Webhook と MCP Events
description: 共通の発火条件、管理者による送信先設定、外部 MCP の本人購読と配送の検証。
tags: [notifications, webhook, mcp]
---

# Webhook と MCP Events

外部システムで事実を受け取る場合はインスタンス管理者が Webhook を設定する。対応する上位 AI で監視する場合は [外部 MCP](remote-access.md) に接続し、利用者本人として購読する。どちらも JSON の HTTP POST を受ける。通知から LVK を操作する権限は生じない。[操作の段階](../quickstart.md#操作の段階) に沿って完了や公開を判断する。ブラウザーへの [Web Push](web-push.md) は別に設定する。

## 発生時点の契約

[共通イベントの定義](../../crates/db/src/domain_events.rs) は19種。正本を書き込む際に情報を確定し、コミット成功後に両経路へ渡す。失敗、読み取り、履歴の再生、同じ操作の receipt の再取得では発火しない。全 Project 設定でも発生時点で所属の決まったものに限る。作成時の同時紐付けは対象になり、後付けでは過去の発生を遡らない。

Workspace に関する事実は、[対象1件の所属](../../crates/db/src/models/workspace_membership.sql) を Issue リンクと Integration 履歴から確認する。複数の Project が競合する場合やリンク先の Issue と Project が一致しない場合は対象外。MCP では配送のたびに DNS 解決の前後で閲覧権限を確認し、発生時の Project・Issue との対応が変わっていればその配送を終了する。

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
| `question.expired` | 未回答のまま回答不能になった単位ごとに `kind` と `question_ids` |
| `approval.requested` | 承認要求。`kind` は approval、`approval_id` を含む |
| `approval.resolved` | 明示的な承認または拒否の保存。要求と同じ項目に `approved` を加える。実行結果や自動拒否から推定しない |
| `auto_merge.succeeded` | 公開後の後処理も含めて成功確定。復旧による成功を含む |
| `auto_merge.failed` | 未公開の停止または照合が必要な状態への遷移。明示キャンセルは除外 |

並び順、タグ、担当者、受入結果、過去版だけの変更では [Issue 更新](../../crates/server/src/routes/local_remote/issue_events.rs) は出ない。アーカイブ解除にも専用イベントはない。

[Run と質問の判定](../../crates/db/src/models/agent_runtime_events.rs) は正本に適用された遷移に従う。自動再試行中のエラー報告は終端に含めない。確定後の明示再試行は同じ Run でも新しい Attempt と結果の `event_id` を持つ。started の再発行はない。質問の `kind` は blocking_specification または async_specification。PLAN は実行モードで区別する。ネイティブ一括は isBlocking が false でも既存の get_question に合わせて blocking_specification に分類する。async_specification は個別に回答を送れる質問を指す。単独とネイティブ一括回答では要求 ID が1つ。個別回答可能な非同期質問は1要求分の全 ID をまとめる。近接した別要求とは結合しない。各 ID は `get_question` の `question_id` に渡せる。

Codex のネイティブ質問では、入力の監査記録と `SubmitInput` の受付だけでは回答済みにならない。[ホスト](../../crates/executors/src/executors/codex/client.rs) が元の要求に対して回答を含む JSON-RPC 応答の書き込みとフラッシュに成功したときに `question.answered` が成立する。空の応答、期限切れ、送信失敗は `question.expired` になる。

キャンセル開始後でも、終端または Attempt 交代までに正本に適用したネイティブ質問は要求ごとに `question.requested` を発行する。回答結果も同じ範囲で取り込み、未解決のまま残った質問だけを終端または交代時に失効させる。[Web Push](../../crates/server/src/routes/web_push/worker.rs) は送信直前にも回答可能かを確認し、キャンセル中の質問は送らない。

ホストが停止した場合は[監視と取消のどちらが先でも](../../crates/local-deployment/src/agent_run_port.rs)、ホストと子プロセスの停止を確認し、Attempt とホストの識別情報、ジャーナルと Native Audit を検証してから保存済みのカーソルに続く記録を再生する。正式な終端がなくても検証できた回答結果は有効で、Run 自体は未終端なら Crashed になる。送信成功から結果の永続化までにホスト自体が異常終了した場合は到達を判定できず、受付から成功を推定しない。Codex 内での回答の利用までは保証しない。

非同期回答は予約だけでは確定しない。同じホスト応答に送信成功と Run 終端が含まれる場合は、先に回答メッセージを記録する。別経路から先に終端や Attempt の交代を記録した場合は、元の Attempt で送信中の回答だけ失効判定を保留する。成功メッセージまたは配送成功の記録があれば `question.answered`、閉じた質問に成功の記録がなく配送が失敗・中断で終われば `question.expired` を一度確定する。Run 終端自体は待たせない。回答元の切断後も開始済みの処理を続ける。再起動時に成功の記録が残っていない送信は中断として照合するため、実際のプロバイダーへの到達は判定できない。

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

[各試行の認可](../../crates/server/src/outbound/mcp/delivery.rs) はメンバーの有効性、認証設定とリソース、対象の存在、所属、閲覧範囲、購読期限を送信時にも調べる。現在の外部 MCP では有効なメンバーに全 Project が見える。Workspace の所属変更や削除で対象を確認できなければ送らない。採用元一覧から閲覧できなくなった Issue を除く。登録時のアクセストークンの自然失効だけでは配送は止まらない。書き込みや承認は従来通り別の認可を受ける。

**接続解除の検知には限界がある。** 明示解除、LVK 上のメンバー無効化・削除、認証設定の revision 変更など観測できる失効は以後の配送に反映する。認証設定を変更した場合は再購読が必要。外部での OAuth 連携解除や IdP 側の無効化が LVK に伝わらない場合、既に付与した TTL の満了まで最長7日間、配送が続き得る。即時停止が必要なら先に解除する。失効の判定に定期清掃を待たない。

### 署名付きの受信

本文は `eventId`、`name`、`timestamp`、`cursor`（null）、`data` から成る。`name` と `timestamp` は共通の種別と発生時刻。`eventId` は1購読への配送ごとの UUID で再送時も同じ。`data.event_id` は共通の論理 ID。重複を取り除くときは別購読をまとめて消さないようにする。

[署名処理](../../crates/server/src/outbound/mcp/callback.rs) は Standard Webhooks に従う。購読を X-MCP-Subscription-Id で引き、webhook-id（eventId と同値）、webhook-timestamp（署名時の Unix 秒）、受信した生の本文をピリオドで連結する。鍵を復号して HMAC-SHA256 を計算し、webhook-signature の `v1,<Base64>` と定数時間で比較する。JSON の再整形を挟まない。時刻の許容差と重複の検査も受信側で行う。試行ごとに署名し直す。鍵変更後5分間は直前の鍵の署名も空白区切りで併記する。MCP 本文の上限は256 KiB。

## 配送と障害時の扱い

[HTTP クライアント](../../crates/server/src/outbound/http_client.rs) は宛先ごとにホスト名とポートを検査する。管理者設定では localhost、プライベート LAN、Docker 内のサービスへ HTTP/HTTPS を許容する。公開宛は HTTPS に限る。MCP は公開 HTTPS 専用。宛先登録と配送で DNS の全結果を確認し、実接続には検査済みのアドレスを固定する。TLS のホスト名検証は維持する。プロキシ、リダイレクト、HTTP ライブラリーの自動再試行は使わない。リンクローカル、予約アドレス、URL のユーザー情報、フラグメント、制御文字や空白は拒否する。空白は %20 に符号化する。

URL と認証ヘッダー、署名鍵はインスタンスの `access.key` で AES-256-GCM 暗号化し、用途と設定 ID に結び付ける。ローカルの未設定環境では最初の保存時に鍵を作成する。バックアップ時はデータとともに鍵を保護する。失われた鍵で既存設定の復号はできない。ジョブには送信先の ID、世代、配送 ID と発生時の事実が入る。Issue タイトルを含むため `data/outbound-jobs.sqlite` も非公開で管理する。

正本のコミット後、Run の書き込みロックを解放し、ローカルの観測と終端の連絡を進めてから、確定したイベントを[共通の入口](../../crates/server/src/routes/web_push/worker.rs)に渡す。Web Push と外向け通知はそれぞれ同時8バッチまで、1バッチ1秒を上限に並行して登録する。正本処理は登録や HTTP の完了を待たない。登録枠の不足、宛先照会や登録の失敗、タイムアウトはログに残す。コミット後の中断も含め、登録できなかった通知は失われ得る。再生成はしない。重複や順序の逆転があり得る。

[配送ワーカー](../../crates/server/src/outbound/worker.rs) は Web Push と同じ Apalis を使う。SQLite の書き込み競合を分離するため、Web Push は `data/jobs.sqlite`、汎用 Webhook と MCP Events は `data/outbound-jobs.sqlite` に保存する。汎用と MCP のキューにはそれぞれ同時4件の送信枠があり、Web Push の枠とは独立する。

- 1試行は DNS と認可の確認を含め10秒まで。2xx で受領完了。汎用は非2xx と通信障害を失敗として再試行する。MCP の再試行は通信障害、タイムアウト、一時的な内部障害、408、429、5xx。MCP の 410、413 などの恒久エラーは当該配送だけを終了する。同じ購読の次のイベントは引き続き配送する。購読を止めるには `events/unsubscribe` を使う。
- 初回込み最大6試行、初回失敗から60分以内。待ち時間の基準は順に10、40、160、640、2560秒で各回に±20%のジッターを加える。次の予定が期限以降なら終了する。試行回数、初回失敗、次の時刻を Apalis のジョブに保持する。停止中に予定時刻を過ぎたジョブは回復後に上限と期限、設定と認可を再確認する。
- HTTP 開始前に1回分と復旧時の待ち時間を確保する。応答の記録前に異常終了した場合はその試行も消費し、初回なら予約時刻を保守的な起点にする。Apalis の claim 回復などを含む基盤の上限は25回。配送試行の上限は増えない。
- MCP の解除・失効・旧世代・閲覧権限の喪失は正常な打ち切り。鍵ファイルの読み取り障害や DB 障害は一時障害として扱う。現行の暗号文の復号失敗、署名鍵の形式不正、本文の 256 KiB 超過は当該配送の恒久失敗とし、再試行しない。購読は維持するが、破損が続けば後続の配送も失敗する。
- 最終失敗は配送 ID、経路、固定の理由などをログに残し終端にする。成功、打ち切り、失敗したジョブは既存の Apalis 清掃で削除する（稼働中は毎時）。期限切れの MCP 購読と旧鍵を5分ごとに清掃する。DLQ、無期限の履歴、手動再送はない。

## 検証と実機への引き継ぎ

[両経路の試験](../../crates/server/src/outbound/worker/tests.rs) は隔離 SQLite、Apalis、ループバックの HTTP 受信先を通す。[外部 MCP の試験](../../crates/server/src/remote_mcp/events/tests.rs) は模擬 JWKS と受信側を使用し、署名検証と後続の MCP 読み取りを確認する。模擬の受信側はプログラムで次の読み取りを選ぶため、実際の AI の判断や Work の自動更新は確認できない。

実機検証には別途許可された隔離インスタンス、試験専用の IdP とアカウント、公開 HTTPS で到達可能な外部 MCP、イベント利用を許可したプラグイン環境が必要。[対応環境](https://developers.openai.com/plugins/build/mcp-events) の Web の Work、デスクトップの Cloud を選択した Work、dots は結果を分けて記録する。

1. 試験用 Project と2件の Issue を用意し、外部 MCP の OAuth を接続する。対象クライアントの種類、版、時刻、19種の発見と検証 POST の成否を記録する。秘密、署名や本文をログに残さない。
2. Project 全体と2件の個別購読を設定し、1件の再登録と解除後に重複範囲と残る購読を確認する。同じ発生に対する管理者 Webhook の `event_id` と MCP の `data.event_id`、タイトルの開示差を突き合わせる。
3. 購読者自身が試験 Run を開始し、質問と完了から人手の再指示なしに新しい処理が始まるかを記録する。質問 ID での取得、Attempt の照合、結果の読み取りを確かめる。自動マージは専用の破棄可能な Repository で実行が許可された場合に限り、同じ方式で開始した操作と結果の ID、後続判断を照合する。
4. コメントを1件だけ追加する目的を伝え、本人への通知後に同じ目的の再投稿がないことを確認する。通知自体に行動指示を含めない。本人の操作も通常どおり通知される。[共通の判断方針](../../skills/lvk-orchestration/SKILL.md#receiving-mcp-events) を参照する。
5. クライアントの実際の `ttlMs` と返却された期限を記録する。特に null 要求で7日間が付与された時、更新リクエストの有無、新しい期限と旧期限をまたぐ配送を観測する。null 要求が発生しなければその条件は未確認とする。アクセストークンの自然失効、明示解除、接続解除、メンバー無効化の結果と検知遅延を分けて記録し、試験用購読を解除する。
6. 応答を制御できる試験用受信先では、MCP の配送に一度だけ 410 を返す。当該配送の再試行がなく、次に発生した別イベントが同じ購読 ID で届くことを確認する。汎用 Webhook では 410 の後に同じ配送の再試行を確認する。
