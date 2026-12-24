---
type: architecture
title: Web と同期
description: Web、Board snapshot と Agent Run stream の同期境界。
tags: [frontend, synchronization, transport, persistence]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-24T17:11:28.787Z
sources:
  - id: openwiki-source-651d1fb6c9e49916a916ab51
    resource: repo://Cargo.toml
  - id: openwiki-source-1392831d3cfae4a595949bb7
    resource: repo://crates/db/src/ui_changes.rs
  - id: openwiki-source-c3430d011f6b81d20e070d7f
    resource: repo://crates/deployment/src/lib.rs
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-162bcfe1ee47c1047ccf7d52
    resource: repo://crates/server/src/routes/agent_runs.rs
  - id: openwiki-source-a9b6d4be264787a78357c9d6
    resource: repo://crates/server/src/routes/config.rs
  - id: openwiki-source-65cd4bfb8846cf29de08f4b3
    resource: repo://crates/server/src/routes/dev_frontend.rs
  - id: openwiki-source-be34c69fae8ed4bac51e242c
    resource: repo://crates/server/src/routes/events.rs
  - id: openwiki-source-4f90d37fb90b7f5198b7b293
    resource: repo://crates/server/src/routes/frontend.rs
  - id: openwiki-source-65c0f36670a161dc05040e69
    resource: repo://crates/server/src/routes/mod.rs
  - id: openwiki-source-bcd989e83d0e0bd2de096f8f
    resource: repo://crates/server/src/routes/workspaces/streams.rs
  - id: openwiki-source-42c7cffe07ec2d2c0ed4cc9d
    resource: repo://crates/server/src/routes/workspaces/workspace_summary.rs
  - id: openwiki-source-f784e0a3f2e0991d602d1bbb
    resource: repo://crates/services/src/services/config/mod.rs
  - id: openwiki-source-db4c22ce97a6cbe3960a88aa
    resource: repo://crates/services/src/services/config/schema.rs
  - id: openwiki-source-b04f793d57fd8b570d4984e3
    resource: repo://crates/services/src/services/diff_stream.rs
  - id: openwiki-source-aefdcbd63774b51cc0942dda
    resource: repo://crates/services/src/services/events/sse.rs
  - id: openwiki-source-107fe9a2c7b3ba6b34968c0c
    resource: repo://crates/services/src/services/events/streams.rs
  - id: openwiki-source-166ba8564893784a428b28d0
    resource: repo://packages/local-web/src/app/entry/AppErrorBoundary.tsx
  - id: openwiki-source-f5c8f8cc45fdf36d98b214ce
    resource: repo://packages/local-web/src/app/entry/Bootstrap.tsx
  - id: openwiki-source-3ecddc0be7b037ea6ab24381
    resource: repo://packages/local-web/vite.config.ts
  - id: openwiki-source-6a6615932d0836983751ed06
    resource: repo://packages/ui/src/components/BuildInfoLabel.tsx
  - id: openwiki-source-ed7fffb17643f4b83bd352a5
    resource: repo://packages/ui/src/components/KanbanIssuePanel.tsx
  - id: openwiki-source-5ac2756548e33cbcc86886e2
    resource: repo://packages/ui/src/components/KeyboardCommandsPlugin.tsx
  - id: openwiki-source-ca7c024c477cc9b4fbb0e1e6
    resource: repo://packages/ui/src/components/markdown-editor-extension.tsx
  - id: openwiki-source-84123960815ca9b2c23d8a0b
    resource: repo://packages/ui/src/components/MarkdownSyncPlugin.tsx
  - id: openwiki-source-0f7befd14d26acffd51e11ce
    resource: repo://packages/ui/src/lib/markdownLinks.ts
  - id: openwiki-source-acf9f436db885ae9d0a398fb
    resource: repo://packages/web-core/src/app/styles/new/index.css
  - id: openwiki-source-d32b3d54fb9362eee85118ce
    resource: repo://packages/web-core/src/features/workspace-chat/ui/AppChatMarkdown.tsx
  - id: openwiki-source-7ffa3a3051962e891da8067e
    resource: repo://packages/web-core/src/features/workspace-chat/ui/DisplayConversationEntry.tsx
  - id: openwiki-source-f0616990372eebb94bc69e6f
    resource: repo://packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx
  - id: openwiki-source-3067458b44ebc894005369e9
    resource: repo://packages/web-core/src/i18n/catalogs.ts
  - id: openwiki-source-52567e2f1ee9b96713013cd4
    resource: repo://packages/web-core/src/i18n/config.ts
  - id: openwiki-source-b15ed7e04d56f51df1b6a6ea
    resource: repo://packages/web-core/src/i18n/languages.ts
  - id: openwiki-source-2cff78a6bd2bc0ffe144fe77
    resource: repo://packages/web-core/src/shared/components/MarkdownEditorActions.tsx
  - id: openwiki-source-2b99b26ebfc4cf2cd93937f0
    resource: repo://packages/web-core/src/shared/components/MarkdownInline.tsx
  - id: openwiki-source-e43fc86a21c713666db8bb2b
    resource: repo://packages/web-core/src/shared/components/MarkdownPreview.tsx
  - id: openwiki-source-36a7e2e9cc92f3ca1e58bb21
    resource: repo://packages/web-core/src/shared/components/MermaidDiagram.tsx
  - id: openwiki-source-10caf2340da819f813f5ea62
    resource: repo://packages/web-core/src/shared/components/WYSIWYGEditor.tsx
  - id: openwiki-source-7e0da77c31130e66a4b635a5
    resource: repo://packages/web-core/src/shared/dialogs/command-bar/EditorSelectionDialog.tsx
  - id: openwiki-source-38ac4aed2e999e223dc98b99
    resource: repo://packages/web-core/src/shared/hooks/useIssueDetail.ts
  - id: openwiki-source-068e77f9ba869ebe312eff93
    resource: repo://packages/web-core/src/shared/hooks/useWorkspaceSessionSync.ts
  - id: openwiki-source-b545013ff8542aa7df74f020
    resource: repo://packages/web-core/src/shared/lib/electric/collections.test.ts
  - id: openwiki-source-e665e0fe8e478ec542e0ace4
    resource: repo://packages/web-core/src/shared/lib/electric/collections.ts
  - id: openwiki-source-d961efd0cd8724e50542d70a
    resource: repo://packages/web-core/src/shared/lib/markdownGrammar.ts
  - id: openwiki-source-962c2abf1ebe2a34b79d4e37
    resource: repo://packages/web-core/src/shared/lib/speechText.ts
  - id: openwiki-source-54f04d02031a43731b138297
    resource: repo://tests/kanban/issue-summary-fetch.mjs
  - id: openwiki-source-a11bdb8ccfcc998d67642a2c
    resource: repo://tests/markdown/isolated.mjs
  - id: openwiki-source-56e5552edb6909ed05a06c3b
    resource: repo://tests/markdown/README.md
  - id: openwiki-source-83f6dac5589f86d65b4628c7
    resource: repo://tests/markdown/roundtrip.test.mjs
generated: { by: "codex", at: "2026-12-24T17:11:28.787Z" }
---

# Web の実行環境と同期

Local Web はブラウザーの shell と共有画面を組み合わせ、[Project と Issue](../concepts/project-and-issue.md) や [Session](../concepts/session-and-agent-run.md) を表示する。画面の取得、保存、実行状態を変更するときに、各データ経路の鮮度と所有者を区別する。受付から内容受入までの区別は[操作の段階](../quickstart.md#操作の段階)を参照する。

## 同期経路の選び方

| 調べる状態 | 読み直す経路 |
| --- | --- |
| カードの順位・本文の鮮度 | Board のサマリーと Issue 詳細クエリ |
| Workspace・ExecutionProcess・Scratch | commit 後の差分、SSE 再接続時の初期 snapshot |
| エージェントのメッセージ・終端 | Agent Run の永続 cursor と state |

## Shell と認証

`packages/local-web` は router、設定と認証 gate を組み立て、`packages/web-core` は共有画面と hook、`packages/ui` は再利用部品を持つ。ブラウザーは現行のサーバーへ接続する。旧 native shell や Cloud relay の名前が残っていても、それらが現在の実行環境を意味しない。[App](../../packages/local-web/src/app/entry/App.tsx)・[システム境界](system.md)

Bootstrap は fetch 補助を登録し、製品 App を `ServerAccessGate` の内側で遅延読込する。fetch 補助は同一 origin の `/api/` に対する変更要求だけへ CSRF を付け、業務 API の 401/423 で認証状態の再確認を促す。最終的な認証は backend の責任である。[Bootstrap](../../packages/local-web/src/app/entry/Bootstrap.tsx)・[fetch 補助](../../packages/local-web/src/app/auth/serverAccess.ts)・[サーバー認証](../concepts/server-access.md)

Bootstrap の `AppErrorBoundary` は配下の描画例外をブラウザーの console に記録し、`CrashScreen` にエラーとコンポーネントスタックを渡す。Vite はローカルの調査に使えるソースマップを生成する。障害報告の扱いは[システム構成](system.md#責任と保存先)を参照する。[エラー境界](../../packages/local-web/src/app/entry/AppErrorBoundary.tsx)・[Vite 設定](../../packages/local-web/vite.config.ts)

`GET /api/info` の現行レスポンスには設定とビルド情報が含まれる。旧テレメトリ用の端末識別子と設定スイッチは削除された。設定は引き続き `PUT /api/config` で保存する。[設定 API](../../crates/server/src/routes/config.rs)・[現行の設定型](../../crates/services/src/services/config/schema.rs)

`remoteApi` は歴史的な名前だが、現在は `/api/local/` を使う。local transport は古い remote host 指定を HTTP と WebSocket の送信前に拒否する。未知の `/api` は SPA の HTML 成功応答にせず 404 とし、通常画面の fallback と区別する。[API](../../packages/web-core/src/shared/lib/remoteApi.ts)・[transport](../../packages/web-core/src/shared/lib/localApiTransport.ts)・[fallback](../../crates/server/src/routes/frontend.rs)

ルーターの HTTP 応答圧縮は、クライアントが gzip を受け入れ、応答が圧縮条件を満たすときに gzip を使う。Brotli はエンコーダーによるメモリ保持を減らすために廃止した。回帰試験は gzip、deflate、br、zstd を同時に提示したときの JSON 応答が gzip になることを検査する。[圧縮レイヤーと試験](../../crates/server/src/routes/mod.rs)・[依存設定](../../Cargo.toml)

## 設定の取得と保存

設定の上書きを防ぐため、Server は設定全体と更新用 UUID を `ConfigSnapshot` として管理する。起動時と保存成功時に版を発行する。ファイル形式の `config_version` やビルドの SHA とは別に扱う。

1. `GET /api/info` の `config` と `revision` を一緒に保持する。
2. `PUT /api/config` に編集後の `config` 全体と編集開始時の `expected_revision` を渡す。Server は書込ロック内で照合と検証を行い、同じディレクトリの一時ファイルを同期して原子的に置換する。成功後にメモリを更新し、確定値と新版を返す。
3. 別項目の保存や再起動でも旧版は 409 になる。下書きを控え、最新設定を取得し直して変更をやり直す。古い下書きに新版だけを付けて再送すると別の変更を失う。

起動時は `config.json` がない場合にだけ初期設定を作る。既存の v10 は読み込んだまま使う。読取不能、形式不正、非対応版で起動が止まったら原本を保全し、権限やエラー位置を確認して有効な v10 を復元してから再起動する。

外部エディターの `<lvk_hostname>` は開くたびにブラウザーの現在のホスト名に展開する。初回アクセスでホスト名を固定しない。Workspace ガイドはコマンドバーから手動で開く。

## UI の表示言語と通知

翻訳辞書は言語タグごとに `locale`、言語名 `name`、5 つの namespace を持つ `translations` を 1 JSON にまとめる。Vite がビルド時にすべての辞書を収集し、同じ集合から i18next の翻訳と設定の言語選択肢を作る。通常の Web dist として配信するため、追加言語もアプリの再ビルドで反映する。[カタログ](../../packages/web-core/src/i18n/catalogs.ts)・[翻訳の追加手順](../../CONTRIBUTORS.md#adding-a-ui-language)

保存設定 v10 は旧列挙値を文字列へ移行する。異常な言語値はその項目を `BROWSER` に戻す。構造検査を通った未対応タグは保存し、設定画面では現在値と実効言語を表示する。UI の照合は Intl で完全一致、文字体系が一致する互換候補、英語の順に解決する。ブラウザー優先順は `BROWSER` で使い、未翻訳や空文字は英語にフォールバックする。[設定型](../../crates/services/src/services/config/schema.rs)・[言語の照合](../../packages/web-core/src/i18n/languages.ts)・[i18next 設定](../../packages/web-core/src/i18n/config.ts)

サーバーホストの OS 通知は廃止された。現在のブラウザー向け通知は購読ごとの言語タグで文面を選ぶ。[Web Push と通知](../integrations/web-push.md)

## 共有 dev の配信世代と稼働 SHA

共有 dev は `developer-runtime` feature と `LVK_DEV_EXTERNAL_FRONTEND=1` の両方がある場合、既存 Rust router から外部 dist を配信する。別の Vite 常駐 service は追加しない。安定版の埋め込み配信と preview2 の HMR はこの選択に切り替えない。[配信入口](../../crates/server/src/routes/frontend.rs)・[外部 dist](../../crates/server/src/routes/dev_frontend.rs)

選択の正本は `LVK_INSTANCE_DIR/current.json` の `frontend` manifest で、実体は `frontend-releases/SHA/` に置く。配信時に世代とファイルパスを検査し、無効な外部選択には 503 を返す。起動時と配信時のファイルハッシュ照合は廃止された。[外部 dist の読み込み](../../crates/server/src/routes/dev_frontend.rs)・[配信応答](../../crates/server/src/routes/frontend.rs)

Vite の base は `/__lvk_frontend/SHA/` である。旧タブの lazy import は、保持済み世代の manifest に載る chunk をその URL で読む。世代付きの未知アセットは 404 を返す。世代付き応答は immutable、通常 URL は no-cache で、`x-lvk-frontend-revision` は配信元の世代を示す。旧 dist の保持と切替手順は [開発運用](../operations/development.md#共有-dev-の分離ビルドと切替)を参照する。[世代付きアセット](../../crates/server/src/routes/dev_frontend.rs)・[配信ヘッダー](../../crates/server/src/routes/frontend.rs)

`/api/info` の `build_info.revision` は実 backend binary の SHA を維持する。外部選択を読める場合だけ `frontend_revision` を追加し、UI の詳細表示に両方を出す。短いラベルは backend SHA のままである。両 SHA の相違は frontend 単独更新で正常に生じる。[情報 API](../../crates/server/src/routes/config.rs)・[表示](../../packages/ui/src/components/BuildInfoLabel.tsx)

注意: 同じ router の Host/Origin・maintenance・API/MCP 認証境界を維持することと、すべての shell asset にログインを要求することは異なる。既存方針で shell asset は公開され、API/MCP は資格情報を要求する。`routes::dev_frontend` の境界試験はこの区別を検査するが、実 Auth0 の接続成功は証明しない。

## Board snapshot と書込み

Board collection はローカル REST snapshot を読む。`electric` というディレクトリ名は Electric transport の使用を意味しない。cache があれば先に表示し、取得を開始する。購読中は30秒ごとに更新し、購読者がいない間は周期取得を止め、再購読時に取得する。初回エラーでも Ready にする経路があるため、Ready は取得成功の証拠ではない。[collection](../../packages/web-core/src/shared/lib/electric/collections.ts)

Mutation 成功後は cache を無効化し、進行中の旧取得を待った後に新しい snapshot を取得する。古い応答で楽観更新を巻き戻さないための順序である。Issue 本文の互換書込みは元の `updated_at` を期待値として渡す。[mutation と refresh](../../packages/web-core/src/shared/lib/electric/collections.ts)・[競合試験](../../packages/web-core/src/shared/lib/electric/collections.test.ts)

Issue の collection は Project と要求パラメーターをキャッシュのキーに使う。Project の再取得では登録中の一覧スコープがそれぞれ最新のサマリーを読む。通常表示とアーカイブ表示でどのサマリーを要求するかは [Kanban board](../concepts/kanban-board.md#issue-一覧と詳細の取得)を参照する。[collection と更新](../../packages/web-core/src/shared/lib/electric/collections.ts)

開いている Issue の本文は Issue ID ごとの詳細クエリが持つ。サマリーの `updated_at` が変わると該当詳細を取り直し、バックグラウンドの取得失敗時は最後に取得した本文を保持する。本文再取得の間も版編集の未保存入力を維持する。[詳細 hook](../../packages/web-core/src/shared/hooks/useIssueDetail.ts)・[一覧と詳細の試験](../../tests/kanban/issue-summary-fetch.mjs)

Kanban の drag 保存は `KanbanDropSync` が直列化する。HTTP 成功は希望順位の成立と同義ではなく、保存後の読取と新鮮な snapshot を待つ。保存失敗、読取失敗、競合を区別し、同期の再試行は書込みを再送しない。[drop 同期](../../packages/web-core/src/features/kanban/ui/kanbanDropSync.ts)・[Issue の順位](../concepts/project-and-issue.md)

表示設定と未送信 draft は業務データの mutation と別の Scratch 状態である。初回取得失敗を空の保存済み draft とみなさない。[Scratch](../../packages/web-core/src/shared/hooks/useScratch.ts)・[Session の draft](../concepts/session-and-agent-run.md)

## commit後のUI投影とSSE

Workspace・ExecutionProcess・Scratchの同期は、書込みtransactionの所有者がcommitを完了した後に同じpoolへ再読取を通知する。WALではcommit前のhookから別接続を読むと旧snapshotになり得るため、LOCAL-497で旧hook駆動配信を置き換えた。汎用outboxや常駐publisherは追加せず、接続ごとに最後に配信した状態を持つ。[通知](../../crates/db/src/ui_changes.rs)・[EventService](../../crates/services/src/services/events.rs)

commit開始前のDML取消はrollbackし、commit開始後は呼出元が取消されても完了taskがcommitと通知を続ける。commitエラーでも確定状態を再読取するため、通知自体は成功や未commit行を表さない。`RETURNING` を使うWorkspace/Scratch作成は結果を最後まで消費してからcommitする。[モデル](../../crates/db/src/models/workspace.rs)・[Scratch](../../crates/db/src/models/scratch.rs)

WebSocketは初回snapshotを読む前に購読し、その後は通知を契機に直列で再読取して前回配信との差分を作る。削除・cascade・filterから外れた行も前回snapshotのキーから除去する。通知をread前に既読化するのでread中のcommitは次のrefreshに残る。DB読取やdecodeの失敗を削除へ変換せずstreamを閉じる。[projection stream](../../crates/services/src/services/events/streams.rs)

`GET /api/events` のSSEは接続・再接続ごとに次を送る。[HTTP adapter](../../crates/deployment/src/lib.rs)・[SSE実装](../../crates/services/src/services/events/sse.rs)

1. `reset` eventの `collections` は `workspaces`、`execution_processes`、`scratch`。clientは対象集合を空にする。
2. 現在のcommit済み行を既存の `json_patch` 形状で送る。空の集合には行patchはない。
3. `ready` で初期配信完了を知らせる。
4. 以後は最後に配信した状態からのcommit後差分を送る。

Scratchは `id` と `payload.type` の組で管理する。既存の `/scratch` patchと削除markerを維持する。resetを無視すると切断中に削除された行が残るため、外部clientもこの契約に対応する。[client契約](../../deploy/SQLITE.md#sseクライアントの再接続契約)

注意点:

- SSEは履歴再生APIではなく、`Last-Event-ID` や中間更新の全件配信は保証しない。遅いclientへの通知は集約し、現在のDBへ収束する。
- 3集合は別々に読むため、全体で同時点のtransaction snapshotとは限らない。読取中のcommitは後続refreshで反映する。
- 通知は同じpoolの書込みと購読を結ぶ。独立serverや外部writer間の同期は保証しない。
- 読取エラーで終了したら、再接続してresetから復元する。Agent Runのdurable cursor契約とは別である。

DELETE/WAL両モードのcommit・rollback・cancel、cascade、初回read前後の削除、再接続、通知集約を[commit回帰](../../crates/services/src/services/events/commit_tests.rs)と[SSE回帰](../../crates/services/src/services/events/sse_tests.rs)で確認する。合成stream試験は実ブラウザーや外部clientの受入を保証しない。

## Workspace 一覧と Session 一覧

Workspace Summary は DB の Run・質問・承認・PR と保存済み差分統計を返す。差分統計は Run に合わせて別に計測する。詳細の差分監視は対象 Workspace とその接続の寿命に従う。[統計の計測と表示](../concepts/workspace.md#一覧と差分の更新)[一覧](../../crates/server/src/routes/workspaces/workspace_summary.rs)・[差分監視](../../crates/services/src/services/diff_stream.rs)

Session 一覧の WebSocket は接続直後と対象 Workspace の commit 後に `Ready` を送る。ブラウザーは host と Workspace の完全一致の一覧キーだけを再取得する。進行中の GET が確定前に始まっていれば完了を待ち、その後に GET し直す。再接続時も同じ初回通知が入る。確実に拒否された commit は Session 通知を省き、成否不明なら確定一覧を読み直す。[接続](../../crates/server/src/routes/workspaces/streams.rs)・[commit 所有者](../../crates/db/src/ui_changes.rs)・[再取得](../../packages/web-core/src/shared/hooks/useWorkspaceSessionSync.ts)

## Agent Run の会話

Agent Run stream は Board snapshot と別の WebSocket 経路を使う。サーバーは Live を先に購読して replay 中の到着を受け止め、永続履歴を attempt 番号と canonical sequence の cursor で送る。Live は耐久 cursor を進めない。履歴の後に state と usage snapshot を送り、通知を逃した場合は周期的な再読取で補う。[stream](../../crates/server/src/routes/agent_runs.rs)

クライアントは cursor から再接続し、重複 event を除く。切断時には一時的な Live 表示を落とし、確定 message の到着で同じ message の差分を収束させる。会話の表示順を Native Audit の sequence と混ぜない。[購読](../../packages/web-core/src/features/agent-runtime/model/useAgentRunCanonicalStream.ts)・[timeline](../../packages/web-core/src/features/agent-runtime/model/canonicalAgentTimeline.ts)・[監査と投影](agent-runtime.md)

Session の画面は最近の Run と活動中 Run を先に表示し、古い履歴を段階的に読む。履歴の取得状態は初回表示と別であり、先頭への移動は履歴取得を待つ。閲覧位置と末尾追従も別に保持し、履歴を読んでいる人を新しい出力で強制的に末尾へ移さない。[Session context](../../packages/web-core/src/features/agent-runtime/model/AgentRunSessionContext.tsx)・[閲覧位置](../../packages/web-core/src/features/workspace-chat/model/useConversationVirtualizer.ts)

承認待ちの表示は元の tool 内容を保持し、質問の ID と選択肢も投影する。画面表示や回答受付は provider 側の実行成功を証明しない。[会話投影](../../packages/web-core/src/features/agent-runtime/model/canonicalAgentConversation.ts)・[質問](../../packages/web-core/src/features/agent-runtime/model/nativeAgentQuestions.ts)・[承認の所有者](agent-runtime.md#承認と指示配送)

## Wiki と画面の寿命

Wiki controller は Workspace と Repository の identity と要求 sequence を検査する。Repository 切替では選択・検索・scroll をリセットし、古い応答が現在の対象を上書きしない。Wiki を開いても chat の composer と timeline は保持され、表示の切替は Agent Run の停止を意味しない。[controller](../../packages/web-core/src/features/wiki/model/wikiViewerController.ts)・[chat 保持](../../packages/web-core/src/pages/workspaces/PreservedChatPanel.tsx)・[表示元の確認](../operations/workspace-inspection.md)

ログの表示・コピーは選択 process の stream を共有する一方、DevServer URL 検出は独立している。ログ画面を離れることは DevServer の停止ではない。[ログ](../../packages/web-core/src/shared/providers/LogsPanelProvider.tsx)・[DevServer](../../packages/web-core/src/pages/workspaces/DevServerControlsContainer.tsx)

## Markdown の閲覧と編集

Issue 本文、コメント、会話、Wiki などの正本は Markdown 文字列である。閲覧では `MarkdownPreview` が react-markdown と GFM で本文を描画し、閲覧側の Lexical 経路は廃止された。日本語の強調と打ち消しは CJK-friendly の文法で扱う。会話の折りたたみ見出しは同じ文法でインライン装飾だけを表示し、[ボードの発話](../concepts/kanban-board.md)は同じ文法から平文を抽出する。[本文レンダラ](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)・[共通文法](../../packages/web-core/src/shared/lib/markdownGrammar.ts)・[インライン表示](../../packages/web-core/src/shared/components/MarkdownInline.tsx)

閲覧面によって許可する操作が異なる。通常のプレビューは HTML をサニタイズする。ファイルや添付を扱う `scoped` 閲覧面では、裸 URL も GFM で認識し、外部遷移は HTTPS に限る。添付はワークスペースの添付パスとして扱い、ローカルリンクの操作は呼び出し側の解決に従う。脚注と本文内の参照は表示面ごとの ID で解決する。[表示とリンク境界](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)

WYSIWYG は Lexical と `@lexical/mdast` で Markdown を取り込み、CJK-friendly の設定で書き出す。対応しないブロックは元の断片を保持する。キー入力した裸 URL は書き出し時に GFM の変換を通し、既存の明示リンクの宛先とコードは維持する。会話の入力欄は plainText の経路を使う。[編集変換](../../packages/ui/src/components/markdown-editor-extension.tsx)・[会話入力](../../packages/web-core/src/features/workspace-chat/ui/SessionChatBoxContainer.tsx)

編集状態が取込直後と同値なら、無編集や Undo から元の文字列を返す。変換に失敗した場合は変更通知と送信を止め、編集欄にエラーを表示する。[同期処理](../../packages/ui/src/components/MarkdownSyncPlugin.tsx)・[編集欄](../../packages/web-core/src/shared/components/WYSIWYGEditor.tsx)・[Issue の版操作](../concepts/issue.md#仕様と受入記録)

編集可能な Markdown 欄では、Redo、チェックリスト、段落・見出し・引用・コードの書式選択、リンクの追加・編集・解除をツールバーから実行できる。表選択時か、選択範囲の端がセル内にある場合、ツールバーのブロック書式とチェックリストは無効になる。リンクの追加・編集は構文上有効な HTTPS URL を受け付ける。既存のローカルリンクは閲覧側の解決経路を使う。会話の plainText 入力にはこれらの操作を出さない。[編集操作](../../packages/web-core/src/shared/components/MarkdownEditorActions.tsx)・[共通エディター](../../packages/web-core/src/shared/components/WYSIWYGEditor.tsx)

表はヘッダーと本文を各1行持つ2列の表として挿入する。同一セルに選択があるときは、Lexical の標準操作で行・列を追加または削除できる。Tab と Shift+Tab でセル間を移動し、最終セルの Tab で表の外へ出る。見出し・リスト・引用・コードなどのルート直下ブロックの末尾では、挿入位置をブロックの直後に移してから標準の表挿入コマンドを実行する。この処理で、元のブロックを分割せず、その後ろに表を置く。[表と書式の操作](../../packages/web-core/src/shared/components/MarkdownEditorActions.tsx)・[隔離 Board 試験](../../tests/markdown/isolated.mjs)

Issue 本文の編集中は、エディター直下の最終段落を除く段落の下余白を `0.25rem` にする。この余白設定は閲覧や表セル、引用、リスト内には適用しない。Markdown を書き出す際は、Issue 本文のルート直下にある子ノードのない段落を省く。省略は段落の変換規則で行い、コードフェンス内の改行と段落内の明示的な改行はそれぞれの規則で保持する。[Issue 本文の接続](../../packages/ui/src/components/KanbanIssuePanel.tsx)・[余白](../../packages/web-core/src/app/styles/new/index.css)・[段落変換](../../packages/ui/src/components/markdown-editor-extension.tsx)

会話の assistant 応答は `scoped` プレビューを使い、閉じた `mermaid` フェンスだけを[共通の図レンダラ](../concepts/issue.md#文書での-mermaid-表示)に渡す。ストリーミング中の未閉鎖フェンスと通常のコードはコード表示になる。図にできない構文はエラーと原文を表示する。描画は原文コピーに使う Markdown を変えない。[assistant 応答](../../packages/web-core/src/features/workspace-chat/ui/DisplayConversationEntry.tsx)・[会話 Markdown](../../packages/web-core/src/features/workspace-chat/ui/AppChatMarkdown.tsx)・[プレビュー](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)

Markdown の閲覧装飾は保存本文を変更しない。引用の明示 marker、目次、ファイルリンクと copy はそれぞれの表示・操作境界で扱う。移送済み Project の本文は旧参照を実行しない literal 表示を使う。[Markdown](../../packages/ui/src/components/MarkdownReadingSurface.tsx)・[ファイルリンク](../../packages/web-core/src/features/workspace-files/model/useChatFileLink.ts)・[移送](../concepts/project-transfer.md)

HTTP 圧縮、Collection の競合試験、会話 projection、履歴と Markdown の fixture はそれぞれ対象を絞った回帰である。Markdown の隔離 Chromium 試験は、新規 SQLite データで実 Board の編集・保存・再読込を通し、実会話ビューに合成イベントを流して Mermaid の完了・履歴再生と原文コピーを確認する。[collection tests](../../packages/web-core/src/shared/lib/electric/collections.test.ts)・[chat tests](../../tests/chat/isolated.spec.ts)・[Markdown tests](../../tests/markdown/README.md)

試験範囲は合成 HTTP/WS、部品 fixture、隔離 Chromium で、実 provider、認証済み製品全体、物理端末の受入は別途確認する。
