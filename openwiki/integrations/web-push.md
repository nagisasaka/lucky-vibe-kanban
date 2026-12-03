---
type: integration
title: Web push
description: browser ごとの同意、配送、失敗と会話への復帰。
tags: [notifications, web-push]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-03T15:30:27.708Z
sources:
  - id: openwiki-source-fb97b52f99c4e6667bfbcfa7
    resource: repo://crates/server/src/routes/web_push.rs
  - id: openwiki-source-1fcc985ac0ed67ee96a70723
    resource: repo://crates/server/src/routes/web_push/project.sql
  - id: openwiki-source-9f045353c7181629a52b5199
    resource: repo://crates/server/src/routes/web_push/vapid.rs
  - id: openwiki-source-10897c55284ee23ee2d4e388
    resource: repo://packages/local-web/src/app/auth/pushReturn.ts
generated: { by: "codex", at: "2026-12-03T15:30:27.708Z" }
---

# Web Push と通知

Web Push は認証済みの利用者が Project とブラウザーごとに登録する任意の通知である。準備、未着の調査、通知から [Agent Run](../concepts/agent-run.md) へ戻るときに読む。実行状態と成果の確認には[操作の段階](../quickstart.md#操作の段階)を使う。[配送](../../crates/server/src/routes/web_push.rs)

## 設定と同意

1. サーバーの公開 HTTPS オリジンを `LVK_PUBLIC_URL` に設定し、Push サービスへの外向き HTTPS を用意する。オリジンを VAPID の既定 subject に使う。別の連絡先が必要なら `LVK_WEB_PUSH_SUBJECT` に有効な HTTPS URL または `mailto:` を設定し、サーバーを再起動する。
2. 手動鍵を使う既存インスタンスでは `LVK_WEB_PUSH_PRIVATE_KEY_FILE` を維持する。未指定なら、利用可能な初期設定でサーバーが `data/web-push-vapid.pem` に P-256 鍵を作り、公開鍵の識別子を DB に記録する。登録済みの環境で鍵が欠損、破損または置換された場合、設定画面でエラーを確認して元の鍵を復元する。鍵は DB と server-access 鍵と同じ時点の組で保全する。[VAPID 設定](../../crates/server/src/routes/web_push/vapid.rs)・[配置手順](../../deploy/INSTANCE.md#browser-web-push)
3. Android Chrome ではサイトを開き、iOS/iPadOS ではホーム画面へ追加してそこから開く。ログインし、設定の「通知」で対象 Project と受信端末を選んで登録し、ブラウザー／OS の許可を与える。別端末も個別に登録する。鍵を切り替えたときは各ブラウザーを再登録する。[設定画面](../../packages/web-core/src/shared/components/web-push/WebPushSettings.tsx)

購読は owner と Project に結び付け、登録情報を封印して保存する。イベントを OFF にすると対象の未完了ジョブは終了扱いになり、再有効化はその時点以後の対象を扱う。不要な端末は登録解除できる。既に Push サービスまたは OS が受け取った通知は撤回できない場合がある。ブラウザー通知と、サーバーホストの OS 通知は別の設定を持つ。[購読管理](../../crates/server/src/routes/web_push.rs)・[OS 通知](../../crates/services/src/services/notification.rs)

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

Outbox の登録は Run・質問の正本コミット後にワーカーが行う。登録処理が失敗しても起動、質問保存・回答、終端の正本処理は継続する。ログの `Web Push registration unavailable` を確認し、保存先や Outbox の障害を解消する。再起動を含む次の正常な走査は直近1時間で現存する正本を再評価する。購読、イベントの有効化、Workspace の関連付けより前のイベントは対象外で、保存済みのイベントキーは同じジョブの再登録を抑止する。[登録ワーカー](../../crates/server/src/routes/web_push.rs)・[正本の読取](../../crates/server/src/routes/web_push/project.sql)

配送直前に購読と権限、Attempt、質問や承認の有効性を再確認する。回答済みまたは Run 終端で失効した非同期質問の未送信通知は抑止される。一時障害は限度付きで再試行し、期限切れ endpoint は削除する。TTL はサービスへの保持要求で、配送保証や回答期限とは独立する。送信と受信の間で応答が失われる場合に備え、Service Worker も配送タグで重複を抑える。[送信判定](../../crates/server/src/routes/web_push.rs)・[Service Worker](../../packages/public/lvk-push-sw.js)

ロック画面の文面は日本語または英語の汎用文で、質問やコマンドの本文は LVK 内で読む。通知をタップすると、必要に応じて認証を経て対象 Session／Run と質問・承認を開く。回答や失効が先に起きた場合は現在の状態を表示する。[通知先](../../packages/web-core/src/shared/components/web-push/pushTarget.ts)・[認証からの復帰](../../packages/local-web/src/app/auth/pushReturn.ts)

実機確認は同意済み端末と隔離 HTTPS 環境で行い、ロック、タブ閉鎖、通知タップ、再登録、通信断と省電力を区別して記録する。Apple の subject が拒否された場合は明示設定を確認し、旧署名の再利用期間が終わってから新規イベントで再試行する。[実機手順](../../deploy/INSTANCE.md#mobile-verification)

Rust とブラウザーの fixture は移行、正本の障害分離、同意、質問の失効と復帰を検査する。Push ベンダーへの実配送と OS の動作は実機で別途確認する。[通知テスト](../../crates/server/src/routes/web_push.rs)・[画面試験](../../tests/review-mode/review.spec.ts)
