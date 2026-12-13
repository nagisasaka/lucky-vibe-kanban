---
type: architecture
title: Agent Runtime
description: Agent Run の監査、投影、プロセス回収と回復の責任を説明する。
tags: [agent-runtime, audit, persistence, recovery]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-13T10:51:04.997Z
sources:
  - id: openwiki-source-b79632d9ae9fa9c391fda80a
    resource: repo://crates/db/migrations/20261212000000_converge_agent_runtime.sql
  - id: openwiki-source-706d3e4ab2b931252207b0e2
    resource: repo://crates/db/src/models/agent_runtime_reservation_tests.rs
  - id: openwiki-source-d20a82e2192a07c687b838cb
    resource: repo://crates/db/src/models/agent_runtime.rs
  - id: openwiki-source-1392831d3cfae4a595949bb7
    resource: repo://crates/db/src/ui_changes.rs
  - id: openwiki-source-84cf0d2eb22dd740b65b1d13
    resource: repo://crates/db/tests/agent_runtime_cutover.rs
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-bfcf08b9feacd16360e862a4
    resource: repo://crates/executors/src/executors/claude.rs
  - id: openwiki-source-22b82518475034ade38104e6
    resource: repo://crates/executors/src/executors/codex.rs
  - id: openwiki-source-c88a7c6fabdac15166554032
    resource: repo://crates/executors/src/executors/codex/client.rs
  - id: openwiki-source-1a19abe716ab0ea22c6fccd3
    resource: repo://crates/executors/src/instruction_delivery.rs
  - id: openwiki-source-788fa2f6f1a3d449a1a9efe4
    resource: repo://crates/local-deployment/src/agent_run_port.rs
  - id: openwiki-source-b78d584817b29baaeb046464
    resource: repo://crates/local-deployment/src/agent_runtime_supervisor.rs
  - id: openwiki-source-8fd7f4fe2d73e778cc63c256
    resource: repo://crates/local-deployment/src/process_host.rs
  - id: openwiki-source-5d78398344c565f028fc5984
    resource: repo://crates/local-deployment/src/process_host/journal.rs
  - id: openwiki-source-a13fe4db1eee073d0a7e2c4d
    resource: repo://crates/server/src/main.rs
  - id: openwiki-source-162bcfe1ee47c1047ccf7d52
    resource: repo://crates/server/src/routes/agent_runs.rs
  - id: openwiki-source-7bfc4f09216ae8ed82449315
    resource: repo://crates/server/src/routes/sessions/pending_async_questions.sql
  - id: openwiki-source-c1ce58d503769272032b437a
    resource: repo://crates/server/src/routes/sessions/question_commands.sql
  - id: openwiki-source-7272325fd3387a1cecfd5cbc
    resource: repo://crates/utils/src/process/owned_group.rs
  - id: openwiki-source-630402d061002575990cdcf9
    resource: repo://tests/review-mode/review.spec.ts
generated: { by: "codex", at: "2026-12-13T10:51:04.997Z" }
---

# Agent Runtime の起動・観測・回復

Agent Runtime は [Session 内の Agent Run](../concepts/session-and-agent-run.md) を実行し、その観測を製品の状態へ変換する。実行中の接続断、画面表示、プロセスの終了は別の事実である。実行や回復の変更時にこのページを読む。操作の受付から内容受入までの区別は[クイックスタート](../quickstart.md#操作の段階)を参照する。

## 再起動時の入口

サーバーは永続化されたプロセスの所有者を再接続で調べてから、直接実行コマンドを照合する。次に Setup 待機を照合し、既存の OpenWiki 保守 Run を確認してから自動マージの監視を起動する。起動時に画面やメモリ上の監視がない場合は、所有者の登録と再接続結果から調べる。[起動時の順序](../../crates/server/src/main.rs)

## 起動と所有者

`LocalAgentRunPort` は Workspace を検証し、Run と Attempt の予約を永続化する。Setup 待ちでは予約と起動が分かれる。Starting の保存が失敗した場合、provider を先に起動せず耐久状態を再照合する。既存 host の予約が見つかった場合は起動応答の喪失もあり得るため、その host の観測へ戻る。[起動](../../crates/local-deployment/src/agent_run_port.rs)

`agent-process-host` は一つの provider process と Native Audit を所有する独立ホストである。サーバーは起動予約と同時に Protocol 2 を記録し、Ready で版と所有者を照合する。認証付き loopback で Projected 形式の観測を購読し、再接続時や取消時には Attach で保存済み cursor 以降を取り込む。サーバーとの接続断だけでは provider の終了を証明できない。[process host](../../crates/local-deployment/src/process_host.rs)

未起動を確認した予約の `not_started` と、実プロセスの `exited` は別である。terminal 投影時、host identity、PID、cursor、監査などが存在しない予約だけが同じ transaction で `not_started` になる。PID が空という条件だけでは不十分であり、古い terminal 予約を migration が自動修復するわけでもない。[予約制約と trigger](../../crates/db/migrations/20261212000000_converge_agent_runtime.sql)

## 監査と表示の経路

| 経路 | 用途と寿命 |
| --- | --- |
| Native Audit | provider との生の入出力と manifest。再解釈や終了証拠の原資料 |
| Host journal | attempt ごとの意味的イベントと snapshot の再接続用記録。raw delta の複製ではない |
| Canonical | SQLite の event と状態投影。製品が状態や完了を判断するための永続記録 |
| Live | 一時的な表示差分。再接続時に全差分が再送される保証はない |
| Snapshot | usage などの最新値。通知回数をそのまま累積しない |

Run の入力は request の input、attempt の使用量は snapshot の event_json に保存する。UI は最新 attempt の snapshot を native_sequence 順で扱い、canonical cursor を進めない。観測がなければ前の attempt の値を引き継がない。累積使用量と圧縮で減る context 占有量は別に表示する。

非同期質問は attempt ID、message ID、質問の位置から作る質問 ID で識別する。Session、Board、Push、MCP は同じ判定で未回答を抽出する。同名質問への回答は独立する。配送済みコマンドまたは対応する後続 user event の末尾を、質問 ID とコマンド UUID で照合する。末尾はバイト単位で比較し、回答に NUL や Unicode を含んでも配送を認識できる。後続メッセージの検索は同じ attempt の user message に限り、部分インデックスを使う。配送失敗や未確定の予約は、追加の配送証拠が得られるまで保全する。[回答の照合](../../crates/server/src/routes/sessions/pending_async_questions.sql)

Host 接続・再接続・死亡 Host の回復は Protocol 2 を使い、Native Audit 済みの frame を `Projected` として渡す。通信の Protocol 1 と `Mapped` は撤去済みである。保存済み Host journal の batch version 1 は保存形式の識別子として扱う。[Host 通信](../../crates/local-deployment/src/process_host.rs)・[復旧](../../crates/local-deployment/src/agent_run_port.rs)

Host journal は checksum、attempt と host の identity、連番を検証する。保存済みの cursor のみを公開し、配信と一時表示に上限を設ける。journal の offset 索引は実行に伴って増えるので、全メモリが一定という保証ではない。[journal](../../crates/local-deployment/src/process_host/journal.rs)

DB は host batch の identity を照合し、event、provider session、投影、usage と cursor を transaction 内で更新する。後続の照合や保存に失敗すれば cursor も rollback する。Board の同期も適用された canonical event の transaction に属し、OS の exit を別途 Board 更新に変えてはならない。[永続化](../../crates/db/src/models/agent_runtime.rs)・[Board 投影](../../crates/db/src/models/agent_runtime_kanban.rs)

監査の本体は SQLite 外の asset directory にある。`manifest.json` と `frames.jsonl` は本文を含む生の証拠であり、DB だけのバックアップでは保全できない。エクスポートや共有前に内容とアクセス権を確認する。Workspace 削除は関連する監査の cleanup を伴うため、必要な証拠は削除前に保全する。[保存先](../../crates/utils/src/native_audit.rs)・[bundle 検証](../../crates/executors/src/runtime/native_audit.rs)・[削除](../../crates/workspace-manager/src/workspace_manager.rs)

Workspace表示の再読取通知は、pool所有transactionのcommit完了後に発行する。commit開始後に呼出元が取消されても、完了taskがcommitと通知を続ける。通知は確定状態を読み直す合図であり、書込み成功の代用ではない。[commitと通知](../../crates/db/src/ui_changes.rs)・[UI同期](web-and-sync.md#commit後のui投影とsse)

Agent Runtimeのbroadcastは別のhint経路である。呼出元の取消で即時hintを失っても、永続event・state・保存usageは既存の5秒pollとcursor replayで再読取する。一時Live差分の完全再生を保証するものではない。[DB通知](../../crates/db/src/models/agent_runtime.rs)・[会話stream](../../crates/server/src/routes/agent_runs.rs)

Live と永続 event の通知リングは Run ID ごとに購読中だけ保持される。同じ Run の購読者は同じリングを共有し、最後の購読を解除するとリングも解放される。購読者がいない送信はリングを作らず、再接続は保存済みイベントを cursor で読み直す。[購読の寿命](../../crates/local-deployment/src/agent_run_port.rs)・[会話 stream](../../crates/server/src/routes/agent_runs.rs)

Run の開始・終端などの配送対象は、正本の投影が確定してから任意の [Web Push](../integrations/web-push.md) publisher に渡す。重複で新規に適用されなかった event は再登録しない。配送キューには Run の再開や終端を決定する権限がない。[公開境界](../../crates/local-deployment/src/agent_run_port.rs)

## 失敗、取消、終端

一時的な DB 競合と、決定的な投影失敗は別に扱う。後者は失敗観測、`projection_degraded`、cursor を原子的に記録し、後続の観測を取り込める。劣化を自動修復の成功と扱わない。Retry の起動入力には attempt ごとに異なる決定的な event ID を使う。投影が劣化した Run は取消以外の制御を拒否し、失敗証拠を保持する。[失敗台帳](../../crates/db/src/models/agent_runtime.rs)・[回復](../../crates/local-deployment/src/agent_run_port.rs)

初回 launch の入力は起動前に監査へ記録する。一方、活動中の制御は provider に送った後で送信 bytes を監査へ追加する。したがって、監査失敗やフレーム不在は「未送信」や「副作用なし」の証拠にならない。再試行前に実行と作業木の状態を確認する。[制御送信](../../crates/local-deployment/src/process_host.rs)

取消は native interrupt と実プロセスの cleanup を伴う。Linux では所有 identity と捕捉した子を照合して停止を確認する。捕捉前に逃れた daemon や強制的な runtime 破棄までの完全な回収保証ではない。[process cleanup](../../crates/utils/src/process/owned_group.rs)・[検証範囲](../../tests/codex-process-cleanup/README.md)

Linux の所有プロセス回収は、未回収の leader をアンカーとして保持し、走査の前後に同一性を確認する。`/proc` 列挙後に非アンカー PID が消滅し、stat 読み取りまたは pidfd の捕捉で `ENOENT` / `ESRCH` が返った場合だけ、その PID を終了済みとして除外する。stat エラーに PID の文脈を付ける前に消滅を分類するため、errno が失われても正常な終了競合を回収失敗と誤認しない。[走査と分類](../../crates/utils/src/process/owned_group.rs)

アンカーの消滅、権限不足、列挙失敗、未知の I/O エラーや読み取れない stat は失敗として扱う。捕捉時の開始時刻・process group・session の一致確認と pidfd による signal は維持し、PID 再利用を終了済みとして除外しない。この共通処理は Run だけでなく Claude の利用枠取得、Codex discovery、PTY の回収にも使われる。利用枠の停止ガードは [provider の利用枠取得](../integrations/agent-providers.md#claude-の利用枠取得と回収失敗)を参照する。

Provider の turn 完了、OS exit、Host Terminal は同じではない。Host は cleanup 後に出力を drain し、監査を閉じて terminal を記録する。exit 0 だけから provider の成功を作らず、後着の成功で取消、監査失敗や非ゼロ終了を上書きしない。通信失敗だけで死亡と決めたり、代替 provider を勝手に起動したりしない。[終端処理](../../crates/local-deployment/src/process_host.rs)

### Codex の子エージェントと親の完了

Codex client は親スレッドと実行中のターンの ID が一致する `turn/completed` で完了結果を受け取る。完了、失敗、中断を対応する結果に反映し、不正な完了フレームや通信終了を成功として扱わない。子の活動や未確定の通知で親の正式な結果を覆すガードは撤去された。[親ターンの判定](../../crates/executors/src/executors/codex/client.rs)

子の開始や対話、完了は表示、監査、[Workspace のトークン集計](../concepts/workspace.md#workspace-累積トークン)に使う。遅着した活動を保存しても確定済みの親 Run は再開せず、重複通知で終端処理を繰り返さない。親の終端後は既存の process host が所有プロセスを回収する。成果の採否と作業ツリーの公開条件は[正式 Integration](../concepts/formal-integration.md)が検査する。[子の観測](../../crates/executors/src/executors/codex/agent_scope.rs)・[DB の投影](../../crates/db/src/models/agent_runtime.rs)・[process host](../../crates/local-deployment/src/process_host.rs)

## 承認と指示配送

承認や質問の waiter は provider を所有する host に置く。回答受付、元の native request への配送、実際の操作結果は別の証拠である。取消や接続終了では待機を解放する。[承認](../../crates/local-deployment/src/process_host/approvals.rs)・[Codex client](../../crates/executors/src/executors/codex/client.rs)

通常起動は Run と Repository の identity を使い、必要時の詳細ガイドを準備する。継続時の固定指示は Session ごとの受付 receipt と契約の一致により省略される場合があり、不明時や契約変更時は全文へ戻る。CLI の受付はモデルが内容を読んで従った証明ではない。[環境](../../crates/executors/src/env.rs)・[指示配送](../../crates/executors/src/instruction_delivery.rs)・[ガイド](../../crates/utils/src/agent_guides.rs)

Codex の指示縮約は CLI の版ではなく、同じ native thread と受付 receipt、契約の一致に基づく。版は initialize の user agent から観測するが機能制限には使わない。[Codex client](../../crates/executors/src/executors/codex/client.rs)

不正な Goal 通知と thread ID がない完了通知はメソッド名で警告する。未対応または不正な server request は拒否し、不正な MCP elicitation は取消応答を返す。[終了と要求](../../crates/executors/src/executors/codex/client.rs)

Codex と Claude の mapper は現行の投影規則で native frame を処理する。過去の監査は当時の mapper 識別子と原本を維持し、履歴には保存された canonical event を使う。過去の規則は Git 履歴で確認できる。質問、承認、usage、最終メッセージを一つの会話本文へ潰さない。Provider 固有の設定と利用可能性は[provider の設定](../integrations/agent-providers.md)を参照する。[adapter](../../crates/executors/src/executors/provider_adapter.rs)

Codex と Claude Code は今回の実効モードを開始・再開時に宣言する。以前の別モードに属する LVK の一時指示は失効し、同じモードの現行指示と有効な人間の仕様・権限は継続する。Codex の固定指示の配信判定には実効モードとモード方針が含まれる。モードや方針が変わると全文を再配信でき、同一モードの有効な方針は縮約時も維持される。[指示の構成](../../crates/executors/src/instruction_delivery.rs)・[再開時の配信](../../crates/executors/src/env.rs)

Codex の GOAL 方針は、[Goal の実行構成](../concepts/agent-run.md#goal-の実行構成)を定める LVK の developer 指示である。実効モードが GOAL のときに共通のモード指示経路で配送され、Objective は別に渡る。同じ thread で CODE に移ると、モード宣言によって以前の GOAL 方針は失効する。GOAL に戻ると方針を再配信し、契約が一致する GOAL の継続では短い宣言で現行方針の適用を確認できる。[指示の構成](../../crates/executors/src/instruction_delivery.rs)・[Codex の配送設定](../../crates/executors/src/executors/codex.rs)

## 既存環境の更新

更新前に新規起動を止める。対象環境の migration 台帳と process registry の `updated_at`、旧 canonical usage、旧 Host、未回収の journal、未確定配送、特殊な再試行・起動衝突、旧設定を確認し、同時点のバックアップを取る。旧 Codex の plan が有効な設定や PLAN permission があれば、従来の実効 mode と権限が確定できる場合だけ現行の execution_mode と独立した権限へ移す。既存 Run の不明な実効 mode は補完しない。

[移行処理](../../crates/db/migrations/20261212000000_converge_agent_runtime.sql) は重複値が一致しない場合や旧形式への依存を検出した場合に更新を中止する。旧 canonical usage、特定不能な回答や起動失敗を推測で補正しない。隔離複製で移行の九つのガード、起動・再起動、保持データと外部キー、Board の rowid、監査原本と journal の移行前後の整合性を確認する。対象環境ごとに照合し、合成 fixture の成功は stable のデータ確認と別に扱う。サーバーと Host は同時に更新し、切り戻す際は整合した DB、監査、journal、設定と対応バイナリをまとめて復元する。

## 検証の入口

DB の batch・reservation 回帰、process host の drain と terminal の回帰、Linux の所有 process cleanup を変更範囲に応じて確認する。これらの fixture は実 provider、全 OS、サーバー強制終了を越える回復の受入を証明しない。[DB tests](../../crates/db/src/models/agent_runtime_reservation_tests.rs)・[host tests](../../crates/local-deployment/src/process_host.rs)

Codex client の `version_check_tests` は 子の通知が遅着する順序と、対応する親の完了・失敗・中断および不正な完了通知を合成通知で検証する。実 Codex の fan-out → wait → 親完了と LVK の成功・成果保存は、候補の server/host を隔離 instance で動かして別に照合する。合成試験だけでは実モデルの動作を証明しない。[対象回帰](../../crates/executors/src/executors/codex/client.rs)・[隔離手順](../../deploy/developer/STAGING.md)

`owned_group` の注入試験は消滅 errno、アンカー、権限・I/O エラーと PID 再利用を区別し、実プロセス fixture は所有 group の回収を確認する。実アカウントの利用枠取得や全 OS の回収成功を証明するものではない。

[GOAL の隔離 fixture](../../tests/review-mode/review.spec.ts) は同一 thread の GOAL → CODE → GOAL → GOAL で受付済みの developer 指示と Objective を確認する。モデルには fixture を使用するため、実モデルの指示遵守は未確認である。
