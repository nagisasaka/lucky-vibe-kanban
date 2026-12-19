---
type: architecture
title: Agent Runtime
description: Agent Run の監査、投影、プロセス回収と回復の責任を説明する。
tags: [agent-runtime, audit, persistence, recovery]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-19T15:33:19.960Z
sources:
  - id: openwiki-source-8c2c8577d3d8514bfb82a583
    resource: repo://assets/instructions/workspace/mode.md
  - id: openwiki-source-b79632d9ae9fa9c391fda80a
    resource: repo://crates/db/migrations/20261212000000_converge_agent_runtime.sql
  - id: openwiki-source-d07e13d806905a3241e93c00
    resource: repo://crates/db/migrations/20261217100807_async_answer_commands.sql
  - id: openwiki-source-d20a82e2192a07c687b838cb
    resource: repo://crates/db/src/models/agent_runtime.rs
  - id: openwiki-source-5ef57e2a3d9af0fcdc7694e6
    resource: repo://crates/db/src/models/pending_async_questions.sql
  - id: openwiki-source-ecc273eb56d042264dac6db7
    resource: repo://crates/db/src/models/question_commands.sql
  - id: openwiki-source-1392831d3cfae4a595949bb7
    resource: repo://crates/db/src/ui_changes.rs
  - id: openwiki-source-84cf0d2eb22dd740b65b1d13
    resource: repo://crates/db/tests/agent_runtime_cutover.rs
  - id: openwiki-source-6ffff23a8d503c380522c641
    resource: repo://crates/execution-host/src/manager.rs
  - id: openwiki-source-7edd6cc3ce79abcb2eb4ca72
    resource: repo://crates/executors/src/aph.rs
  - id: openwiki-source-34eb38f162380f4ec17d6e1b
    resource: repo://crates/executors/src/aph/journal.rs
  - id: openwiki-source-bfcf08b9feacd16360e862a4
    resource: repo://crates/executors/src/executors/claude.rs
  - id: openwiki-source-c88a7c6fabdac15166554032
    resource: repo://crates/executors/src/executors/codex/client.rs
  - id: openwiki-source-1a19abe716ab0ea22c6fccd3
    resource: repo://crates/executors/src/instruction_delivery.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-546f1a042d020bee7b54e500
    resource: repo://crates/local-deployment/src/agent_run_port/observation.rs
  - id: openwiki-source-0ea8e6f66bb09597fd8f8766
    resource: repo://crates/local-deployment/src/agent_run_port/remote.rs
  - id: openwiki-source-59b1fdd115916ba3dfd5fa28
    resource: repo://crates/local-deployment/src/agent_run_port/terminal.rs
  - id: openwiki-source-b78d584817b29baaeb046464
    resource: repo://crates/local-deployment/src/agent_runtime_supervisor.rs
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-8fd7f4fe2d73e778cc63c256
    resource: repo://crates/local-deployment/src/process_host.rs
  - id: openwiki-source-a13fe4db1eee073d0a7e2c4d
    resource: repo://crates/server/src/main.rs
  - id: openwiki-source-235c61e44e26d792cb34ab1d
    resource: repo://crates/server/src/remote_mcp/execution_approvals.rs
  - id: openwiki-source-4c140c96da225d4c2b46e7d2
    resource: repo://crates/server/src/remote_mcp/runtime_write_tests.rs
  - id: openwiki-source-162bcfe1ee47c1047ccf7d52
    resource: repo://crates/server/src/routes/agent_runs.rs
  - id: openwiki-source-4d617b0e2fa188c6ad63ae56
    resource: repo://crates/server/src/routes/sessions/questions.rs
  - id: openwiki-source-c82a14245c57e427b0a0b226
    resource: repo://crates/server/src/routes/web_push/worker.rs
  - id: openwiki-source-ed8c84278dba8a1f45af40e9
    resource: repo://crates/server/src/startup.rs
  - id: openwiki-source-7151ac14cb4570c5c04781dd
    resource: repo://crates/services/src/services/agent_runtime.rs
  - id: openwiki-source-7272325fd3387a1cecfd5cbc
    resource: repo://crates/utils/src/process/owned_group.rs
  - id: openwiki-source-f133883544522a7fa5fc57b2
    resource: repo://packages/web-core/src/features/workspace-chat/model/canonicalAgentControls.ts
  - id: openwiki-source-c660f319d4127c632b5eab6a
    resource: repo://packages/web-core/src/features/workspace-chat/model/hooks/useSessionAsyncQuestions.ts
generated: { by: "codex", at: "2026-12-19T15:33:19.960Z" }
---

# Agent Runtime の起動・観測・回復

Agent Runtime は [Session 内の Agent Run](../concepts/session-and-agent-run.md) を実行し、その観測を製品の状態へ変換する。実行中の接続断、画面表示、プロセスの終了は別の事実である。実行や回復の変更時にこのページを読む。操作の受付から内容受入までの区別は[クイックスタート](../quickstart.md#操作の段階)を参照する。

## 再起動時の入口

サーバーは DB 初期化直後、制御受付と Host 観測に先立って残留命令を終了扱いにする。次に既存 Host の所有者と Attempt の再接続を調べ、Setup 待機と既存の OpenWiki 保守 Run を確認してから Auto-merge を監視する。[Deployment 初期化](../../crates/local-deployment/src/lib.rs)・[起動時の順序](../../crates/server/src/main.rs)

## 起動と所有者

`LocalAgentRunPort` は Workspace を検証し、Run と Attempt の予約を永続化する。Setup 待ちでは予約と起動が分かれる。Starting の保存が失敗した場合、provider を先に起動せず耐久状態を再照合する。既存 host の予約が見つかった場合は起動応答の喪失もあり得るため、その host の観測へ戻る。[起動](../../crates/local-deployment/src/agent_run_port.rs)

`agent-process-host` は一つの provider process と Native Audit を所有する独立ホストである。ローカル実行ではサーバーが起動予約と同時に Protocol 3 を記録し、Ready で版と所有者を照合する。認証付き loopback で Projected 形式の観測を購読し、再接続時や取消時には Attach で保存済み cursor 以降を取り込む。サーバーとの接続断だけでは provider の終了を証明できない。[process host](../../crates/local-deployment/src/process_host.rs)

作業指示の未送信を証明できる予約は、非成功の終端と同じ transaction で `released` にし、`launch_requested` を解除する。停止を確認した実プロセスは `exited` にする。PID が空という条件だけでは解放の証拠にならない。死亡を確認した Host の完全な空の v3 journal は、未送信を確認できる場合の一つである。[回復処理](../../crates/local-deployment/src/agent_run_port.rs)・[予約制約](../../crates/db/migrations/20261216000000_released_agent_reservation.sql)

[Worker 実行](../operations/execution-hosts.md#リモート-workspace-の配置と実行)では実行機の [Host 管理処理](../../crates/execution-host/src/manager.rs) が接続と journal 再生を担当する。Main は現割当と Attempt を照合して観測を取り込む。正常終了を初めて保存した処理だけが自動で回収を開始する。保存後に Main が再起動しても、終端の再読込で回収を重ねない。中断した回収は手動で再試行できる。

## 監査と表示の経路

| 経路 | 用途と寿命 |
| --- | --- |
| Native Audit | provider との生の入出力と manifest。再解釈や終了証拠の原資料 |
| Host journal | attempt ごとの意味的イベントと snapshot の再接続用記録。raw delta の複製ではない |
| Canonical | SQLite の event と状態投影。製品が状態や完了を判断するための永続記録 |
| Live | 一時的な表示差分。再接続時に全差分が再送される保証はない |
| Snapshot | usage などの最新値。通知回数をそのまま累積しない |

Run の入力は request の input、attempt の使用量は snapshot の event_json に保存する。UI は最新 attempt の snapshot を native_sequence 順で扱い、canonical cursor を進めない。観測がなければ前の attempt の値を引き継がない。累積使用量と圧縮で減る context 占有量は別に表示する。

非同期質問は attempt ID、message ID、質問の位置から作る質問 ID で識別する。Session、Board、Push、MCP は同じ判定で未回答を抽出する。同名質問への回答は独立する。配送成功の根拠は、質問 ID・Run・Attempt が一致する `agent_run_commands` の `delivered` である。配送命令には初回も明示再送も同じ `question_id` を記録し、個別のコマンド ID を使う。エージェントへ送る本文は質問と回答で構成する。旧形式の本文照合は移行時の質問 ID 補完に限り、既存の受付と配送状態を保全する。[回答の判定](../../crates/db/src/models/pending_async_questions.sql)・[移行](../../crates/db/migrations/20261217100807_async_answer_commands.sql)

Host が非同期 Steer の成功を返した後、会話メッセージと `delivered` を同じトランザクションで確定する。交代済み Attempt への遅着は元の命令の結果だけを確定する。後続の Host イベント反映は独立している。[配送の確定](../../crates/db/src/models/agent_runtime.rs)・[Host 応答処理](../../crates/local-deployment/src/agent_run_port.rs)

Session の画面はサーバーの未回答一覧を使い、ブラウザーには下書きを保持する。回答要求が成功したら、元の Session の取得中の一覧をキャンセルしてキャッシュから対象の質問を除く。その後に取得した一覧で表示を更新する。[Session の未回答一覧](../../packages/web-core/src/features/workspace-chat/model/hooks/useSessionAsyncQuestions.ts)

Host 接続・再接続・死亡 Host の回復は Protocol 3 を使い、Native Audit 済みの frame を `Projected` として渡す。通信の Protocol 1 と `Mapped` は撤去済みである。保存済み Host journal の batch version 1 は保存形式の識別子として扱う。[Host 通信](../../crates/local-deployment/src/process_host.rs)・[復旧](../../crates/local-deployment/src/agent_run_port.rs)

Host journal は checksum、attempt と host の identity、連番を検証する。保存済みの cursor のみを公開し、配信と一時表示に上限を設ける。journal の offset 索引は実行に伴って増えるので、全メモリが一定という保証ではない。[journal](../../crates/executors/src/aph/journal.rs)

DB は host batch の identity を照合し、event、provider session、投影、usage と cursor を transaction 内で更新する。後続の照合や保存に失敗すれば cursor も rollback する。Board の同期も適用された canonical event の transaction に属し、OS の exit を別途 Board 更新に変えてはならない。[永続化](../../crates/db/src/models/agent_runtime.rs)・[Board 投影](../../crates/db/src/models/agent_runtime_kanban.rs)

監査の本体は SQLite 外の asset directory にある。`manifest.json` と `frames.jsonl` は本文を含む生の証拠であり、DB だけのバックアップでは保全できない。エクスポートや共有前に内容とアクセス権を確認する。Workspace 削除は関連する監査の cleanup を伴うため、必要な証拠は削除前に保全する。[保存先](../../crates/utils/src/native_audit.rs)・[bundle 検証](../../crates/executors/src/runtime/native_audit.rs)・[削除](../../crates/workspace-manager/src/workspace_manager.rs)

Workspace表示の再読取通知は、pool所有transactionのcommit完了後に発行する。commit開始後に呼出元が取消されても、完了taskがcommitと通知を続ける。通知は確定状態を読み直す合図であり、書込み成功の代用ではない。[commitと通知](../../crates/db/src/ui_changes.rs)・[UI同期](web-and-sync.md#commit後のui投影とsse)

Agent Runtimeのbroadcastは別のhint経路である。呼出元の取消で即時hintを失っても、永続event・state・保存usageは既存の5秒pollとcursor replayで再読取する。一時Live差分の完全再生を保証するものではない。[DB通知](../../crates/db/src/models/agent_runtime.rs)・[会話stream](../../crates/server/src/routes/agent_runs.rs)

Live と永続 event の通知リングは Run ID ごとに購読中だけ保持される。同じ Run の購読者は同じリングを共有し、最後の購読を解除するとリングも解放される。購読者がいない送信はリングを作らず、再接続は保存済みイベントを cursor で読み直す。[購読の寿命](../../crates/local-deployment/src/agent_run_port.rs)・[会話 stream](../../crates/server/src/routes/agent_runs.rs)

Run の開始・終端などの配送対象は、正本の投影が確定してから [Web Push](../integrations/web-push.md) と [Webhook・MCP Events](../integrations/outbound-events.md) の登録入口に渡す。重複で新規に適用されなかった event は再登録しない。配送キューには Run の再開や終端を決定する権限がない。[公開境界](../../crates/local-deployment/src/agent_run_port.rs)

## 失敗、取消、終端

一時的な DB 競合と、決定的な投影失敗は別に扱う。後者は失敗観測、`projection_degraded`、cursor を原子的に記録し、後続の観測を取り込める。劣化を自動修復の成功と扱わない。Retry の起動入力には attempt ごとに異なる決定的な event ID を使う。投影が劣化した Run は取消以外の制御を拒否し、失敗証拠を保持する。[失敗台帳](../../crates/db/src/models/agent_runtime.rs)・[回復](../../crates/local-deployment/src/agent_run_port.rs)

初回 launch の入力は起動前に監査へ記録する。Codex と Claude Code に実作業を渡すのは、PID を含む `Started` を Host が journal に同期した後である。一方、活動中の制御は provider に送った後で送信 bytes を監査へ追加する。したがって、監査失敗やフレーム不在は「未送信」や「副作用なし」の証拠にならない。再試行前に実行と作業木の状態を確認する。[制御送信](../../crates/local-deployment/src/process_host.rs)

取消は native interrupt と実プロセスの cleanup を伴う。Linux では所有 identity と捕捉した子を照合して停止を確認する。捕捉前に逃れた daemon や強制的な runtime 破棄までの完全な回収保証ではない。[process cleanup](../../crates/utils/src/process/owned_group.rs)・[検証範囲](../../tests/codex-process-cleanup/README.md)

Linux の所有プロセス回収は、未回収の leader をアンカーとして保持し、走査の前後に同一性を確認する。`/proc` 列挙後に非アンカー PID が消滅し、stat 読み取りまたは pidfd の捕捉で `ENOENT` / `ESRCH` が返った場合だけ、その PID を終了済みとして除外する。stat エラーに PID の文脈を付ける前に消滅を分類するため、errno が失われても正常な終了競合を回収失敗と誤認しない。[走査と分類](../../crates/utils/src/process/owned_group.rs)

アンカーの消滅、権限不足、列挙失敗、未知の I/O エラーや読み取れない stat は失敗として扱う。捕捉時の開始時刻・process group・session の一致確認と pidfd による signal は維持し、PID 再利用を終了済みとして除外しない。この共通処理は Run だけでなく Claude の利用枠取得、Codex discovery、PTY の回収にも使われる。利用枠の停止ガードは [provider の利用枠取得](../integrations/agent-providers.md#claude-の利用枠取得と回収失敗)を参照する。

Provider の turn 完了、OS exit、Host Terminal は同じではない。Host は cleanup 後に出力を drain し、監査を閉じて terminal を記録する。exit 0 だけから provider の成功を作らず、後着の成功で取消、監査失敗や非ゼロ終了を上書きしない。通信失敗だけで死亡と決めたり、代替 provider を勝手に起動したりしない。[終端処理](../../crates/local-deployment/src/process_host.rs)

通常の制御は受付時の Attempt を Run のロック取得後に照合する。途中で交代していれば新 Attempt に送らない。取消受理後に Started が届いても開始事実だけを保持し、状態は `Cancelling` のままにする。停止確認後は監査異常を診断に残して `Cancelled` に確定する。未起動を確認できる予約も取消可能である。取消は `Cancelling` を保存して Attempt 監視を起こす。再接続時は監視が同じ Attempt の停止と保存済み観測を調べる。明示的な強制停止は、通常取消が停滞し、対象 Host の同一性を検証できる場合にその Host に限って行う。[監視と強制停止](../../crates/local-deployment/src/agent_run_port/observation.rs)

[正本の保存](../../crates/db/src/models/agent_runtime.rs)では、最新 Attempt を確認し、Host の終端に伴う退出・監査の確定、観測 cursor、状態と Board の同期を同じ transaction で行う。監視は Attempt の終端を確認し、保存失敗時は確定した cursor から再開する。Host 停止時は journal と監査を検証する。取得できない退出コードや正確な時刻は推定せず、停止の確認時点と欠損の診断を残す。質問結果と [外向けイベント](../integrations/outbound-events.md) は確定した個別の事実に従う。

子孫を停止できなければ、停止エラーと PID、ブート ID、開始時刻を復旧の待機に入る前に保存する。再起動後はこれらを観測に使い、同一性や停止を確認できるまで登録解放と終端通知を保留する。復元した PID へシグナルは送らない。journal 自体の I/O 障害では復旧を保留する。journal に停止と監査失敗が記録済みなら、Native Audit を読み取れない場合でもその診断を使う。[死亡 Host の回復](../../crates/local-deployment/src/agent_run_port.rs)

### Codex の子エージェントと親の完了

Codex client は親スレッドと実行中のターンの ID が一致する `turn/completed` で完了結果を受け取る。完了、失敗、中断を対応する結果に反映し、不正な完了フレームや通信終了を成功として扱わない。子の活動や未確定の通知で親の正式な結果を覆すガードは撤去された。[親ターンの判定](../../crates/executors/src/executors/codex/client.rs)

子の開始や対話、完了は表示、監査、[Workspace のトークン集計](../concepts/workspace.md#workspace-累積トークン)に使う。遅着した活動を保存しても確定済みの親 Run は再開せず、重複通知で終端処理を繰り返さない。親の終端後は既存の process host が所有プロセスを回収する。成果の採否と作業ツリーの公開条件は[正式 Integration](../concepts/formal-integration.md)が検査する。[子の観測](../../crates/executors/src/executors/codex/agent_scope.rs)・[DB の投影](../../crates/db/src/models/agent_runtime.rs)・[process host](../../crates/local-deployment/src/process_host.rs)

## 承認と指示配送

制御命令の配送試行は新規命令につき最大1回。同じ要求 ID と入力の再到着は記録済み結果を返し、対象・入力が異なる ID の使い回しは拒否する。起動時は保存済み命令を配送せず、未試行の `pending` は未配送、試行済みの `pending` と `delivering` は配送未確認に分類する。確定済みの `delivered` と `failed`、診断、試行回数は保全する。受理済みの取消は Attempt の状態と停止証拠から回復する。[配送記録](../../crates/db/src/models/agent_runtime.rs)・[制御サービス](../../crates/services/src/services/agent_runtime.rs)・[停止の回復](../../crates/local-deployment/src/agent_run_port.rs)

質問回答・承認・拒否の再操作は有効な対象への新規命令である。対象と先行命令を再取得し、新しい要求 ID と `retry_of` を使う。配送未確認では重複の可能性を表示して明示確認を求める。受付は対象の有効性と先行命令の状態を照合する。SQLite の一時的な書込み競合では、非同期回答・ブロッキング回答・承認・拒否を扱う元の配送タスクが送信権の取得や結果保存を再試行する。送信前は対象がまだ有効かを再確認し、送信後は受け取った結果を保持して DB に保存する。Host 送信の試行は増やさない。結果の確定前に Server が終了した場合は、次回起動時に中断した命令を整理する。[非同期回答](../../crates/server/src/routes/sessions/questions.rs)・[制御の受付](../../crates/db/src/models/agent_runtime.rs)・[単一 Server の運用](../operations/server-container.md#公開配置と永続化)

承認や質問の waiter は provider を所有する host に置く。回答受付、元の native request への配送、実際の操作結果は別の証拠である。取消や接続終了では待機を解放する。[承認](../../crates/local-deployment/src/process_host/approvals.rs)・[Codex client](../../crates/executors/src/executors/codex/client.rs)

LVK は各 Run の現行 developer 指示を合成し、provider の入口から全文を配信する。Codex は `developerInstructions` を使い、再開では同じ本文を `thread/inject_items` から一度適用する。Claude Code は `--append-system-prompt` を使い、再開で古いスナップショットが残らないよう `--system-prompt-snapshot off` を渡す。CLI が受理した LVK 本文は配信イベントに一度記録する。モデルの応答を試す場合は別の検証が必要になる。[Codex の配信](../../crates/executors/src/executors/codex/client.rs)・[Claude の配信](../../crates/executors/src/executors/claude.rs)・[配信記録](../../crates/executors/src/instruction_delivery.rs)

不正な Goal 通知と thread ID がない完了通知はメソッド名で警告する。未対応または不正な server request は拒否し、不正な MCP elicitation は取消応答を返す。[終了と要求](../../crates/executors/src/executors/codex/client.rs)

Codex と Claude の mapper は現行の投影規則で native frame を処理する。過去の監査は当時の mapper 識別子と原本を維持し、履歴には保存された canonical event を使う。過去の規則は Git 履歴で確認できる。質問、承認、usage、最終メッセージを一つの会話本文へ潰さない。Provider 固有の設定と利用可能性は[provider の設定](../integrations/agent-providers.md)を参照する。[adapter](../../crates/executors/src/executors/provider_adapter.rs)

Codex と Claude Code は現行の実効モードを宣言し、過去 Run の別モードに属する LVK の一時指示を失効させる。有効な人間の仕様と権限はこの宣言をまたいで継続する。REVIEW には専用の方針を追加する。GOAL の Objective は [Goal の実行構成](../concepts/agent-run.md#goal-の実行構成)で扱う。[モード指示](../../crates/executors/src/instruction_delivery.rs)

## 既存環境の更新

更新前に新規起動を止める。対象環境の migration 台帳と process registry の `updated_at`、旧 canonical usage、旧 Host、未回収の journal、未確定配送、特殊な再試行・起動衝突、旧設定を確認し、同時点のバックアップを取る。旧 Codex の plan が有効な設定や PLAN permission があれば、従来の実効 mode と権限が確定できる場合だけ現行の execution_mode と独立した権限へ移す。既存 Run の不明な実効 mode は補完しない。

[移行処理](../../crates/db/migrations/20261212000000_converge_agent_runtime.sql) は重複値が一致しない場合や旧形式への依存を検出した場合に更新を中止する。旧 canonical usage、特定不能な回答や起動失敗を推測で補正しない。隔離複製で移行の九つのガード、起動・再起動、保持データと外部キー、Board の rowid、監査原本と journal の移行前後の整合性を確認する。対象環境ごとに照合し、合成 fixture の成功は stable のデータ確認と別に扱う。サーバーと Host は同時に更新し、切り戻す際は整合した DB、監査、journal、設定と対応バイナリをまとめて復元する。

## 検証の入口

DB の batch・reservation 回帰、process host の drain と terminal の回帰、Linux の所有 process cleanup を変更範囲に応じて確認する。これらの fixture は実 provider、全 OS、サーバー強制終了を越える回復の受入を証明しない。[DB tests](../../crates/db/src/models/agent_runtime_reservation_tests.rs)・[host tests](../../crates/local-deployment/src/process_host.rs)

Codex client の `version_check_tests` は 子の通知が遅着する順序と、対応する親の完了・失敗・中断および不正な完了通知を合成通知で検証する。実 Codex の fan-out → wait → 親完了と LVK の成功・成果保存は、候補の server/host を隔離 instance で動かして別に照合する。合成試験だけでは実モデルの動作を証明しない。[対象回帰](../../crates/executors/src/executors/codex/client.rs)・[隔離手順](../../deploy/developer/STAGING.md)

`owned_group` の注入試験は消滅 errno、アンカー、権限・I/O エラーと PID 再利用を区別し、実プロセス fixture は所有 group の回収を確認する。実アカウントの利用枠取得や全 OS の回収成功を証明するものではない。

[GOAL の隔離 fixture](../../tests/review-mode/review.spec.ts) は同一 thread の GOAL → CODE → GOAL → GOAL で受付済みの developer 指示と Objective を確認する。モデルには fixture を使用するため、実モデルの指示遵守は未確認である。
