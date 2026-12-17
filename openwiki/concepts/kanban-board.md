---
type: concept
title: Kanban board
description: Project の Issue を状態別に表示し、Run 観測をカード更新と音声で共有するボード。
tags: [kanban, board, project]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:57:16.058Z
sources:
  - id: openwiki-source-d4b59302fe37af3fa1b0f2c4
    resource: repo://crates/db/src/models/active_question_attempts.sql
  - id: openwiki-source-672c8da0d18c56b60df745a2
    resource: repo://crates/db/src/models/board_tag.rs
  - id: openwiki-source-5ef57e2a3d9af0fcdc7694e6
    resource: repo://crates/db/src/models/pending_async_questions.sql
  - id: openwiki-source-3d5de3bbc96079ee456ed0f5
    resource: repo://crates/server/src/routes/board_run_events.rs
  - id: openwiki-source-496a1d78c71cc3e2a3bd24b5
    resource: repo://crates/server/src/routes/board_run_observations.sql
  - id: openwiki-source-1ffb01d1ba3953937e0771bf
    resource: repo://crates/server/src/routes/local_remote.rs
  - id: openwiki-source-4d617b0e2fa188c6ad63ae56
    resource: repo://crates/server/src/routes/sessions/questions.rs
  - id: openwiki-source-92cb09ac7279f8310b0dd21e
    resource: repo://packages/local-web/src/routes/_app.projects.%24projectId.tsx
  - id: openwiki-source-5e4c1802d2c1ee81cad7ac45
    resource: repo://packages/ui/src/components/IssueWorkspaceCard.tsx
  - id: openwiki-source-acf9f436db885ae9d0a398fb
    resource: repo://packages/web-core/src/app/styles/new/index.css
  - id: openwiki-source-fd4f99568f51e2e5788058d5
    resource: repo://packages/web-core/src/features/kanban/model/runObservationPolling.ts
  - id: openwiki-source-fa9be7983cc21002d2346ef7
    resource: repo://packages/web-core/src/features/kanban/model/runSpeechQueue.ts
  - id: openwiki-source-e0c2de9e01617a8949b78360
    resource: repo://packages/web-core/src/features/kanban/ui/KanbanContainer.tsx
  - id: openwiki-source-2706dbba10a20a516c29675e
    resource: repo://packages/web-core/src/features/kanban/ui/RunSpeechProvider.tsx
  - id: openwiki-source-461fe232dcc20677a51fbe76
    resource: repo://packages/web-core/src/features/kanban/ui/RunSpeechToggle.tsx
  - id: openwiki-source-1285123801a8b473da2dd17f
    resource: repo://packages/web-core/src/features/kanban/ui/usePendingAsyncQuestions.ts
  - id: openwiki-source-04002561a004e06b93652c94
    resource: repo://packages/web-core/src/features/kanban/ui/useRunObservationIssueRefresh.ts
  - id: openwiki-source-1a337d16d294c4dc710f105d
    resource: repo://packages/web-core/src/pages/kanban/KanbanIssuePanelContainer.tsx
  - id: openwiki-source-4da1fcbefae4945006795406
    resource: repo://packages/web-core/src/pages/kanban/ProjectKanban.tsx
  - id: openwiki-source-66793fe227221fe9c587db67
    resource: repo://packages/web-core/src/pages/kanban/ProjectRightSidebarContainer.tsx
  - id: openwiki-source-1edfb1d37d8d6beca6619dea
    resource: repo://packages/web-core/src/shared/components/SearchableTagDropdownContainer.tsx
  - id: openwiki-source-4f5acbe99dd0d72515b7e82b
    resource: repo://packages/web-core/src/shared/components/ui-new/containers/SharedAppLayout.tsx
  - id: openwiki-source-06199fac94fe2f7f1f9bd1b2
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/SpeechSynthesisSettingsSection.tsx
  - id: openwiki-source-0ad0f63c3eed1e5f4164b0ec
    resource: repo://packages/web-core/src/shared/hooks/useProjectIssueParams.ts
  - id: openwiki-source-e665e0fe8e478ec542e0ace4
    resource: repo://packages/web-core/src/shared/lib/electric/collections.ts
  - id: openwiki-source-a7576c2af3663c39efa0974d
    resource: repo://packages/web-core/src/shared/lib/speechSynthesis.ts
  - id: openwiki-source-962c2abf1ebe2a34b79d4e37
    resource: repo://packages/web-core/src/shared/lib/speechText.ts
  - id: openwiki-source-d8f00c11851f6c7290b971b1
    resource: repo://packages/web-core/src/shared/providers/remote/ProjectProvider.tsx
  - id: openwiki-source-6393181e558dceee5ef998cc
    resource: repo://tests/kanban/run-speech-lifetime.mjs
  - id: openwiki-source-eece9c51da74bcdb3fe07f45
    resource: repo://tests/speech-synthesis/settings.spec.ts
generated: { by: "codex", at: "2026-12-17T09:57:16.058Z" }
---

# Kanban board

Kanban board は [Project](project.md) の [Issue](issue.md) を [Column](column.md) に並べる主画面である。仕事を選び、状態と順序を確認するときに使う。[操作の段階](../quickstart.md#操作の段階)

[Card](card.md) の移動は共有 Issue の状態や順位を変更する。表示 filter と実行状態は別であり、表示列だけから処理の完了や統合を判定しない。自動状態同期や archive の詳細は [Project と Issue](project-and-issue.md) にある。

Project の route は Kanban 画面を開き、Board API はその Project の Issue と status を取得する。[画面入口](../../packages/local-web/src/routes/_app.projects.$projectId.tsx)・[Board API](../../crates/server/src/routes/local_remote/board_api/mod.rs)

| したいこと | 入口 |
| --- | --- |
| 普段の仕事を開く | Issue 一覧から Card を選び、詳細で現在の本文を読む |
| 表示中の仕事を絞る | 検索、メンバー、タグ、アーカイブなどの表示条件を使う |
| 実行や人からの回答待ちを確認する | Card の Workspace 行と Run 観測を見る |
| 画面を見ずに進捗を受け取る | スピーカーをオンにする |

状態や並び順はボードで操作する。Project のビュー切替から、Issue 間のつながりには[カンバングラフ](kanban-graph.md)、確定した記録と記録時の Diff には[変更履歴](change-manifest.md#project-の変更履歴)を開く。[ビュー切替](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)

## Issue 一覧と詳細の取得

通常のボードは Project の非アーカイブ Issue、選択中の Issue、直接の親子・関連 Issue のサマリーを取得する。カンバングラフ、アーカイブ表示、ボード検索では全スコープを要求できる。既存Workspaceで列ポリシーを調べる場合は選択 Issue だけを読むスコープを使う。カードの本文プレビューは先頭512文字までである。[スコープの選択](../../packages/web-core/src/shared/hooks/useProjectIssueParams.ts)・[一覧 SQL](../../crates/server/src/routes/local_remote.rs)

詳細パネルと複製は Issue ID から正本の本文を取得する。MCP からタイトル・現在本文や意味を検索するときは、一覧と別の [Issue 検索](issue-search.md) の契約を使う。カード表示から詳細を先読みする必要はない。[詳細 API](../../crates/server/src/routes/local_remote.rs)・[複製](../../packages/web-core/src/pages/kanban/ProjectKanban.tsx)・[Board API](../../crates/server/src/routes/local_remote/board_api/mod.rs)

## 起票とタグ付与の復旧

起票と複製はサーバーが確定した Issue を受け取ってから一覧を更新する。手動順の盤面ではサーバーが所属列の先頭順位を決める。[列内順位の契約](project-and-issue.md#列内の手動順)・[作成処理](../../packages/web-core/src/shared/providers/remote/ProjectProvider.tsx)

[分類タグ](project-and-issue.md#issue-を分類するタグ)を新規定義すると、タグ選択欄は作成 API が返した実 ID を使って選択または付与する。すでに選択済みのタグはそのまま保持する。Issue を起票するときは作成応答を受け取ってから選択済みのタグを付与する。[タグ選択](../../packages/web-core/src/shared/components/SearchableTagDropdownContainer.tsx)・[起票フォーム](../../packages/web-core/src/pages/kanban/KanbanIssuePanelContainer.tsx)

一部のタグ付与が失敗すると、復旧画面に作成済み Issue の番号が表示される。番号ボタンで一覧の反映前でもその Issue の詳細を開ける。「再試行」は同じ Issue へ失敗したタグだけを付与する。同じ Issue とタグへの付与を再送すると、サーバーは既存の関連 ID を返す。[復旧画面](../../packages/web-core/src/pages/kanban/KanbanIssuePanelContainer.tsx)・[詳細への引き渡し](../../packages/web-core/src/pages/kanban/ProjectRightSidebarContainer.tsx)・[関連の保存](../../crates/db/src/models/board_tag.rs)

## 表示する仕事を絞り込む

ボードの検索やタグなどの条件で、その画面に表示する仕事を選ぶ。過去の Issue をキーワードや意味から探し、選出した集合を共有する手順は [Issue 検索](issue-search.md) と[カンバングラフ](kanban-graph.md)を参照する。[ボードの表示条件](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)

## Run 観測によるカード更新

表示中のボードは音声がオフでも、その Project の既存 Run 観測 API を購読する。音声とカード更新は `RunObservationHub` のカーソル付きポーリングを共有し、音声切替で二重購読を起動しない。`RunSpeechProvider` が Hub を提供し、カード側は詳細パネルや loading の再マウントより上の `ProjectKanbanLayout` で購読する。[共有観測](../../packages/web-core/src/features/kanban/model/runObservationPolling.ts)・[カード側の寿命](../../packages/web-core/src/pages/kanban/ProjectKanban.tsx)

カード側は実行開始、新たな入力・承認待ち、終了を含む観測ページごとに最大1回、Issue 一覧を再取得する。`starting`、commentary、同じ待機状態の再通知、観測済み attempt の待機解除では直前の一覧を維持する。再取得はサーバーが canonical イベントと同じトランザクションで確定した状態と順位を読み直す処理である。列の移動には Run の実開始や関連 Run の状態などの条件がある。TODO の REVIEW と復帰は [Agent Run](agent-run.md#todo-の調査と実装への引き渡し)を参照する。カードの Workspace に保存済みの差分統計があれば、変更ファイルと増減行数も表示する。[差分統計](workspace.md#一覧と差分の更新)[更新の契機](../../packages/web-core/src/features/kanban/model/runObservationPolling.ts)・[状態同期](../../crates/db/src/models/agent_runtime_kanban.rs)

初期ベースラインは追加取得せず、再接続や非表示からの復帰のベースラインでは取りこぼしを補うため1回取得する。非表示タブではカード側の購読を外し、音声オフなら観測を止める。音声オンならその購読は続く。ボード離脱や Project 切替で以前の購読を終了する。[表示状態と購読](../../packages/web-core/src/features/kanban/ui/useRunObservationIssueRefresh.ts)

30秒周期のフォールバックでは購読中の一覧スコープを更新する。約1秒の Run 観測と Issue サマリー取得は別の通信であり、音声オフでも表示中のボードに観測通信は発生する。一覧の追加取得は上記の遷移・再接続・可視化復帰で行う。音声の活動状態・未回答の判定にも同じ観測応答を使う。[一覧同期](../../packages/web-core/src/shared/lib/electric/collections.ts)・[音声直前の確認](../../packages/web-core/src/features/kanban/ui/RunSpeechProvider.tsx)

## 未回答のノンブロッキング質問に気づく

未回答で回答可能なノンブロッキング質問がある Workspace 行は、背景を4秒周期で淡く明滅させる。作業の継続と人への問いかけを同時に伝えるため、掌・ステータス・非ブロック Run の三点リーダーとは独立した表示である。同じ Issue の他の行やカード全体は明滅させない。動きを減らす設定では淡い静的背景を使う。[行表示](../../packages/ui/src/components/IssueWorkspaceCard.tsx)・[背景と低モーション](../../packages/web-core/src/app/styles/new/index.css)

正本は既存の Run 観測 API が返す `pending` snapshot である。`needs_async_answer` が真の項目を `workspace_id` で集約し、その Workspace に一件でも残れば表示する。複数 Run・Session の一部だけに回答しても残りがあれば継続し、最後の質問が解消されると解除する。同じ Project の未回答状態は [Pet の手振り](pets.md#承認待ちの表示範囲と正本)にも渡す。[集約](../../packages/web-core/src/features/kanban/ui/usePendingAsyncQuestions.ts)・[行への接続](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)

サーバーは対象 Project の活動中 Run と最新 Attempt に属する Codex の `async_questions` を確認する。schema version 1・配列形式・文字列の message ID・空でない title を満たす質問を回答可能とする。回答済みの判定は [質問 ID による照合](../architecture/agent-runtime.md#監査と表示の経路) を Session と共用し、確定済み回答、配送済みコマンド、同じ attempt の対応する後続 user event を除外する。通常の入力待ち・承認待ちは `needs_async_answer` を真にしないため、既存の音声用 pending と視覚的な質問表示を混同しない。[回答可能性](../../crates/server/src/routes/board_run_events.rs)

行と Pet は `RunObservationHub` の snapshot を受動購読する。専用ポーリングや音声キューを正本とする別ストアは追加しない。表示中ボードの既存購読が音声オフでも動き、再読み込み・再接続の基準snapshotから未回答の現況を復元する。取得失敗や最後の能動購読の終了時はsnapshotを空にし、古い質問表示を保持し続けない。[観測の寿命](../../packages/web-core/src/features/kanban/model/runObservationPolling.ts)

## Run の進捗を音声で聞く

音声切替は、複数の [Workspace](workspace.md) で動く [Run](agent-run.md) を個々の画面で見張らずに把握するための機能である。ボード右上のスピーカーをオンにすると、その Project に属する新着 Run イベントを Issue 番号付きで読む。表示中の Workspace だけに対象を絞らない。ボードを開いた時点と Project 切替時はオフで、オン／オフは保存しない。音声・速度・読み上げる内容の選好は別途ブラウザに保存する。[画面への接続](../../packages/web-core/src/features/kanban/ui/KanbanContainer.tsx)

1. `speechSynthesis` を利用できるブラウザで対象 Project のボードを開く。非対応の場合は切替が無効になる。
2. スピーカーを押す。共有観測の基準位置が未確立なら接続中となり、取得後にオンになる。有効中のスピーカーアイコンは緑色で、ミュート中は灰色になる。既にカード更新の観測が動いていれば、最後に配信したカーソルへ参加し、接続を増やさない。初回接続に失敗した場合はオフのままなので、接続状態を確認して再操作する。
3. 開始、成功・失敗・停止、回答待ちの短い定型文と、agent が人へ送った commentary を聞く。「結果と要対応だけ」を選んだ場合は開始と commentary を除く。ボード発話の言語は、解決した音声の正規化済み言語、ブラウザ優先言語、`ja-JP` の順で決まる。
4. オフにすると再生中の発話と待ち行列を即時に止める。再度オンにしても既に観測済みの履歴は読み返さない。共有カーソルへの参加のため、操作の最大約1秒前に発生してまだ観測していないイベントが読まれる場合はある。ボードを離れた場合も購読と発話を停止する。

[音声切替](../../packages/web-core/src/features/kanban/ui/RunSpeechToggle.tsx)は Provider の状態を表示する。購読と発話キューは Project ごとの [RunSpeechProvider](../../packages/web-core/src/features/kanban/ui/RunSpeechProvider.tsx) が所有し、[SharedAppLayout](../../packages/web-core/src/shared/components/ui-new/containers/SharedAppLayout.tsx) が画面内の再マウントより上に配置する。詳細の開閉、画面幅変更、loading、同一ボード内のページ再マウントでオン状態を失わない。別 Project、ボード離脱、新しいタブは別の寿命であり、新規ボードはオフになる。サーバーに音声キューや別モデルによる要約は設けない。

ボードは `navigator.mediaDevices` に対応するブラウザで、Project の音声 Provider の寿命に合わせて `devicechange` を購読する。通知が届いたときに読み上げが有効なら、手動オフと同じ処理で発話を即時に取り消し、待ち行列を破棄してミュートする。接続中やミュート中の通知には反応しない。マイクやカメラの変更も対象になり、再接続後も再開にはボタン操作が必要である。API が使えない環境でも、音声合成が利用できれば手動切替を使える。[通知の購読](../../packages/web-core/src/features/kanban/ui/RunSpeechProvider.tsx)・[キューの停止](../../packages/web-core/src/features/kanban/model/runSpeechQueue.ts)

### 並行 Session の識別と Markdown

開始通知は同時実行数にかかわらず「LOCAL-482 セッション1の作業を Codex が開始しました」のように番号と agent 名を読む。中間応答は同じ Workspace 内に他の活動中 Session がある場合だけ「セッションN」を付け、agent 名を付けない。終了も本人を除いた残りの Session で判定し、残りゼロなら Issue 番号だけを読む。失敗と停止は成功とは異なる定型文のままである。[発話ラベル](../../packages/web-core/src/features/kanban/model/runSpeechQueue.ts)

番号は Workspace 内の初回開始を示す保存済み canonical イベントの順序から導出する。タブ順や現在の同時実行数では採番せず、終了済み Session を順位に残し、同じ Session の次 Run や再開でも再利用する。開始前に失敗した launch は終端イベントを採番の基点にする。他の活動中 Session 数は同じ Workspace 内で本人を除いて重複を除くため、他 Workspace や同じ Session の複数 Run を加算しない。活動判定は既存の非終端状態の規則を使う。[番号と活動状態](../../crates/server/src/routes/board_run_events.rs)

発話直前に共通処理が Markdown を構文解析して平文にする。日本語の強調と打ち消しは[閲覧と共通の文法](../architecture/web-and-sync.md#markdown-の閲覧と編集)で解析する。強調は本文、リンクは表示名、インラインコードは囲みを除いた内容を読む。コードの `a * b`、`C++`、エスケープされたリテラル記号を一律削除せず、語の境界には空白を補う。本文を解析した後で発話元ラベルを付けるため、本文先頭の見出しやリストも Markdown として解釈できる。画面・ログ・保存済み本文は書き換えない。[Markdown 平文化](../../packages/web-core/src/shared/lib/speechText.ts)・[発話生成](../../packages/web-core/src/shared/lib/speechSynthesis.ts)

### 音声・速度・読み上げる内容を選ぶ

設定の「音声合成」は、ブラウザ優先言語に合う公開音声を実際の名前と言語で表示する。`navigator.languages`、続いて `navigator.language` から最初の有効な言語を選び、同じ基本言語の音声を地域・提供元をまたいで残す。アプリの表示言語で候補を絞らない。Androidなどの `ja_JP` は `ja-JP` に正規化する。特定ベンダーの音声が存在するとは仮定しない。

候補が複数なら「ブラウザの既定」と各音声を選べる。一件なら選択欄の代わりに音声名を表示し、自動使用する。ゼロ件なら候補がないことを表示し、ブラウザ既定へフォールバックする。一覧は `voiceschanged` による遅延読み込みと `languagechange` に追従する。速度の初期値は1.0×、読み上げる内容は「すべて」であり、速度は0.5〜2.0×を0.1刻みで選べる。[設定画面](../../packages/web-core/src/shared/dialogs/settings/settings/SpeechSynthesisSettingsSection.tsx)

選好は `speech-synthesis-preferences` として localStorage に保存する。保存音声が一時的に存在しなくても選好を消さない。一件の候補は保存値より優先し、複数候補では保存値と一致する音声を使う。それ以外はブラウザ既定へ戻す。音声は URI・名前・言語の組で識別する。別タブの変更も次の発話生成時に読み直し、現在の音声と速度を適用する。速度の体感はブラウザと音声エンジンに依存する。[保存と発話生成](../../packages/web-core/src/shared/lib/speechSynthesis.ts)

「結果と要対応だけ」は終了・失敗・停止・回答待ちを残し、開始・中間報告を除く。イベントの状態更新と重複排除は継続し、キューの排出時と共有観測で有効性を確認した後の発話直前に最新モードを確認する。除外した待機分は破棄し、後で「すべて」に戻しても過去分を再生しない。読み始めた発話はモード切替では中断しない。[内容の選別](../../packages/web-core/src/features/kanban/model/runSpeechQueue.ts)

試聴とボードは共通の発話生成処理で音声・速度を解決する。音声もブラウザ優先言語も得られない場合だけ、試聴はアプリ表示言語、ボードは `ja-JP` を使う。「試聴」は固定文を現在の音声・速度でブラウザの発話列へ追加し、ボードをオンにしない。試聴や設定画面を閉じる操作は、ボードの発話を cancel せず、ボード内の待ち行列も破棄しない。内容モードにかかわらず試聴できる。非対応ブラウザでは試聴とボード切替を無効にする。[試聴](../../packages/web-core/src/shared/lib/speechSynthesis.ts)

### 読み上げ順序と古いイベント

ブラウザの待ち行列は同時に一つだけ発話する。優先度は次のとおりで、同じ優先度では到着順を保つ。

| 優先度 | 内容 | 未再生分の扱い |
| --- | --- | --- |
| 高 | 回答待ち・終了 | 回答済みの待機通知は除去する。終了時は同じ Run の古い開始・中間・待機通知を除去する |
| 中 | 開始 | 未再生のまま終了した場合は終了だけを読む |
| 低 | commentary | Run ごとに最新一件を残す。終了済み Run の未再生分を除去する |

開始・中間と回答待ちは発話可能になった後に送った共有観測の活動中 Run と未回答一覧で確かめる。終端は確定 event を受けた時点から順番を待てる。発話生成・送信の同期例外は完了として扱い、次の候補の処理を続ける。古い世代や重複の callback は現在のキューを動かさない。明示的なオフは即時停止する。[待ち行列](../../packages/web-core/src/features/kanban/model/runSpeechQueue.ts)

### Canonical イベントからの取得

`GET /api/projects/{project_id}/run-observations` は既存の [Agent Runtime](../architecture/agent-runtime.md) の canonical イベントを Project と Issue の関連で絞り込む。`after` のない初回取得は同一 SQLite snapshot の最新位置を基準とし、過去の本文を送らない。cursor が基準以上なら観測イベント SQL を省き、基準 cursor と空のイベント列を返す。未回答と活動中 Run は同じ snapshot で取得する。新着がある場合は Project 内の対象行を最大256件選び、そのページに現れる Workspace の Session に集計を絞る。途中のページは最後の処理対象行、読み切ったページは基準位置を cursor とする。[取得 API](../../crates/server/src/routes/board_run_events.rs)

読み上げ用の Session 番号は Workspace 内の各 Session の初回 canonical 開始順で決まり、開始前に失敗した Session は終端イベントで順位付けする。終了済み Session も順位に残る。イベントの遅着メタデータは同じ snapshot 内で検索する。部分索引は provider メタデータと旧回答の候補だけを索引付けし、監査の envelope を保持する。[観測 SQL](../../crates/server/src/routes/board_run_observations.sql)・[部分索引](../../crates/db/migrations/20261126030000_board_run_observation_indexes.sql)

ブラウザは応答の後に約1秒間隔で次の取得を行う。接続エラー後は cursor を捨てて新しい基準位置を取得するため、切断中の履歴を読み返さない。[ポーリング](../../packages/web-core/src/features/kanban/model/runObservationPolling.ts)

commentary の分類は provider が明示した情報に基づく。Codex は `phase=commentary`、Claude Code は同じ root メッセージに対応する `tool_use` 終了理由を使う。Claude の未確定本文は候補として保持し、対応する確定通知が来るまで読まない。過去の表示には保存済みの canonical event を使う。旧 mapper での再投影は撤去済みである。[provider adapter](../../crates/executors/src/executors/provider_adapter.rs)

注意点:

- 思考、ツール入出力、最終応答本文は音声対象に含めない。終了通知は成果の内容受入や Git 公開を意味しない。
- Claude の終了理由を受け取る前に切断した場合、誤読を避けるため未確定本文は読み上げない。
- 再接続後は新着から再開する。切断中の報告を取り戻す機能ではない。

[キュー試験](../../packages/web-core/src/features/kanban/model/runSpeechQueue.test.ts)、[接続試験](../../packages/web-core/src/features/kanban/model/runObservationPolling.test.ts)、[切替試験](../../packages/web-core/src/features/kanban/ui/RunSpeechToggle.test.tsx)、[音声設定ブラウザ試験](../../tests/speech-synthesis/settings.spec.ts)、[ボード寿命ブラウザ試験](../../tests/kanban/run-speech-lifetime.mjs)と API・adapter の試験は分類、順序、再接続、Project 分離、選好のライブ反映、旧イベント非再生と試聴の独立を扱う。ボード寿命試験は自動ミュート、手動再開、通知リスナーの解除、API 未提供時の手動操作とライト・ダークの配色も検査する。音声とメディアデバイスはモックであり、Windows で Bluetooth 機器を切断したときの通知、実音声の聴取、端末の音声品質、Music Duck を伴う停止の根本原因は実機確認の範囲に残る。

[カード更新ブラウザ試験](../../tests/kanban/run-observation-refresh.mjs)は mock HTTP・音声・visibility を使い、ミュート中の開始と終了、待機入りと再通知、音声切替時の単一観測、復帰と通信回数を確認する。30秒タイマーは登録を確認して発火を抑え、周期動作は[一覧同期単体](../../packages/web-core/src/shared/lib/electric/collections.test.ts)の fake timer で扱う。実 provider の開始から表示までの時間や実データ規模での観測 SQL 負荷は未計測である。

[質問表示ブラウザfixture](../../tests/kanban/async-question-attention.mjs)と[SQLite fixture](../../tests/kanban/async-question-snapshot.py)は部分回答・最終回答、音声OFF、再接続、Project分離、低モーションと回答可能性を扱う。fixture成功はproviderへの実質問配送や実音声聴取を証明しない。

[一覧ブラウザ試験](../../tests/kanban/issue-summary-fetch.mjs)は HTTP を模擬し、表示スコープ、本文の遅延取得と再取得を確認する。観測 SQL の回帰は cursor・複数ページ・遅着を扱い、長期運用の絶対応答時間は保証しない。
