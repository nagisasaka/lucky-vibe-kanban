---
type: integration
title: Web push
description: browser ごとの同意、配送、失敗と会話への復帰。
tags: [notifications, web-push]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T12:09:38.765Z
sources:
  - id: openwiki-source-5ef57e2a3d9af0fcdc7694e6
    resource: repo://crates/db/src/models/pending_async_questions.sql
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-4d617b0e2fa188c6ad63ae56
    resource: repo://crates/server/src/routes/sessions/questions.rs
  - id: openwiki-source-fb97b52f99c4e6667bfbcfa7
    resource: repo://crates/server/src/routes/web_push.rs
  - id: openwiki-source-41801e26dd95561c76eac7ea
    resource: repo://crates/server/src/routes/web_push/payload.rs
  - id: openwiki-source-9f045353c7181629a52b5199
    resource: repo://crates/server/src/routes/web_push/vapid.rs
  - id: openwiki-source-c82a14245c57e427b0a0b226
    resource: repo://crates/server/src/routes/web_push/worker.rs
  - id: openwiki-source-10897c55284ee23ee2d4e388
    resource: repo://packages/local-web/src/app/auth/pushReturn.ts
generated: { by: "codex", at: "2026-12-17T12:09:38.765Z" }
---

# Web Push と通知

Web Push は認証済みの利用者が Project とブラウザーごとに登録する任意の通知である。準備、未着の調査、通知から [Agent Run](../concepts/agent-run.md) へ戻るときに読む。実行状態と成果の確認には[操作の段階](../quickstart.md#操作の段階)を使う。[配送](../../crates/server/src/routes/web_push.rs)

## 設定と同意

1. 端末がアクセスできる HTTPS と Push サービスへの外向き HTTPS を用意する。「通知」の詳細設定で管理者が VAPID subject を有効な HTTPS URL または `mailto:` に保存できる。空なら `LVK_PUBLIC_URL` の公開 HTTPS オリジンを使う。連絡先の変更後も鍵と端末登録は維持する。Apple では署名の1時間の再利用期間が残る場合がある。[連絡先の設定](../../crates/server/src/routes/web_push.rs)・[配布時の手順](../../deploy/INSTANCE.md#browser-web-push)
2. `data/web-push-vapid.pem` の管理鍵と主 DB の公開鍵識別子を同じ時点の組で保全する。既存登録がある場合、欠損・破損・置換は自動再生成で解決せず、元の鍵を復元する。旧環境で別の鍵を指定していた場合は、停止中に公開鍵識別子を照合して移行する。[鍵の検査](../../crates/server/src/routes/web_push/vapid.rs)・[手動鍵の移行](../../deploy/INSTANCE.md#upgrade-an-instance-that-previously-used-a-separate-vapid-key)
3. Android Chrome ではサイトを開き、iOS/iPadOS ではホーム画面へ追加してそこから開く。ログインし、設定の「通知」で対象 Project と受信端末を選んで登録し、ブラウザー／OS の許可を与える。別端末も個別に登録する。鍵を切り替えたときは各ブラウザーを再登録する。[設定画面](../../packages/web-core/src/shared/components/web-push/WebPushSettings.tsx)

購読は owner と Project に結び付け、登録情報を封印して保存する。イベントの設定変更や登録解除後、worker は配送直前に現行の購読を照合する。既に受け取った通知の撤回は端末側の状態に依存する。[購読管理](../../crates/server/src/routes/web_push.rs)・[再照合](../../crates/server/src/routes/web_push/worker.rs)

## 配送と復帰

| 通知の設定 | 発生源 | TTL・Urgency |
| --- | --- | --- |
| 開始 | Host が記録した実プロセス開始 | 30 分・normal |
| 成功 | Run の正常終端 | 12 時間・normal |
| 失敗 | 失敗、異常終了、監査失敗 | 12 時間・high |
| キャンセル | Run の取消終端 | 1 時間・normal |
| ブロッキング質問 | 回答待ちに入る質問。PLAN の質問も含む | 12 時間・high |
| 非同期質問 | Run を止めずに答えられる質問・質問バッチ | 12 時間・high |
| 実行承認 | 実行の承認待ち | 12 時間・high |

Run・質問・承認の対象 event は正本 commit 後に[外向け通知](outbound-events.md#配送と障害時の扱い)と共通の入口で受け取り、独立した登録枠で Apalis へ渡す。キューは主 DB と外向け通知のファイルから分かれた `data/jobs.sqlite` に保存する。旧配送行と投影は移行時に廃棄し、購読、同意、管理鍵の識別子を保持する。再起動は保存済みのジョブを引き継ぎ、登録に失敗した過去の event を主 DB から走査し直さない。キューの準備や登録が失敗しても Run と質問の正本は継続する。[キュー](../../crates/server/src/routes/web_push/worker.rs)・[移行 SQL](../../crates/db/migrations/20261204000001_web_push_apalis.sql)

配送直前に購読と権限、Attempt、質問や承認の有効性を再確認する。回答済み、取消中、終端後または前の Attempt の質問は、回答可能な対象から外れていれば未送信通知を抑える。ケアが必要な過去の要求を受け取る外向け通知とは用途が異なる。一時障害は初回を含め最大3回、発生から1時間の範囲で試行し、期限切れ endpoint は削除する。TTL はサービスへの保持要求で、配送保証や回答期限とは独立する。送信と受信の間で応答が失われる場合に備え、Service Worker も配送タグで重複を抑える。[送信判定](../../crates/server/src/routes/web_push.rs)・[Service Worker](../../packages/public/lvk-push-sw.js)

ロック画面の文面にはイベント名、Issue の番号とタイトルを表示する。イベント名は購読単位で保存した言語の辞書を使い、一致しなければ英語を使う。質問やコマンドの本文は LVK 内で読む。通知をタップすると、必要に応じて認証を経て対象 Session／Run と質問・承認を開く。回答や失効が先に起きた場合は現在の状態を表示する。非同期質問の判定には、Session と同じ[配送成功の記録](../architecture/agent-runtime.md#監査と表示の経路)を使う。[通知先](../../packages/web-core/src/shared/components/web-push/pushTarget.ts)・[認証からの復帰](../../packages/local-web/src/app/auth/pushReturn.ts)

実機確認は同意済み端末と隔離 HTTPS 環境で行い、ロック、タブ閉鎖、通知タップ、再登録、通信断と省電力を区別して記録する。Apple の subject が拒否された場合は明示設定を確認し、旧署名の再利用期間が終わってから新規イベントで再試行する。[実機手順](../../deploy/INSTANCE.md#mobile-verification)

Rust とブラウザーの fixture は移行、正本の障害分離、同意、質問の失効と復帰を検査する。Push ベンダーへの実配送と OS の動作は実機で別途確認する。[通知テスト](../../crates/server/src/routes/web_push.rs)・[画面試験](../../tests/review-mode/review.spec.ts)
