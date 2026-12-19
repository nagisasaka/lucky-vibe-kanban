---
type: concept
title: Workspace
description: 作業場所、Repository、所有権と履歴の寿命。
tags: [workspace, repository, worktree]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-19T15:29:14.903Z
sources:
  - id: openwiki-source-8037e2358a2c4f9b2c722a11
    resource: repo://AGENTS.md
  - id: openwiki-source-1d8994ba0f7f0acc879a8f2d
    resource: repo://assets/instructions/workspace/tools.md
  - id: openwiki-source-ccd357b1781e6e90e56fd858
    resource: repo://crates/db/src/models/repo.rs
  - id: openwiki-source-12c2e39f5a2cfcb667d93428
    resource: repo://crates/db/src/models/workspace_diff_stats.rs
  - id: openwiki-source-5f083da2f629bcd57e386ad4
    resource: repo://crates/db/src/models/workspace.rs
  - id: openwiki-source-343f68138e6e2d3312d2774c
    resource: repo://crates/local-deployment/src/container.rs
  - id: openwiki-source-6d66be7b3be70d60d66532e4
    resource: repo://crates/local-deployment/src/workspace_diff_stats.rs
  - id: openwiki-source-19967234b114611effc8ff35
    resource: repo://crates/server/src/remote_mcp/board_input.rs
  - id: openwiki-source-3651b7ce4535b584634e8bc8
    resource: repo://crates/server/src/remote_mcp/runtime_read.rs
  - id: openwiki-source-498da2dbf76bb4301140bd25
    resource: repo://crates/server/src/remote_mcp/usage_read/workspace.rs
  - id: openwiki-source-4f90d37fb90b7f5198b7b293
    resource: repo://crates/server/src/routes/frontend.rs
  - id: openwiki-source-24838d7108e2888a7fdc2714
    resource: repo://crates/server/src/routes/local_remote/issue_archive.rs
  - id: openwiki-source-7d4ba91114a7f1fd0e142dac
    resource: repo://crates/server/src/routes/local_remote/issue_archive/tests/split.rs
  - id: openwiki-source-d83950a9a869ea7c9c41259c
    resource: repo://crates/server/src/routes/local_remote/issue_delete.rs
  - id: openwiki-source-c1a5c9bda8d34af222d811c1
    resource: repo://crates/server/src/routes/repo.rs
  - id: openwiki-source-15fe6957ffd50a6292794c19
    resource: repo://crates/server/src/routes/workspaces/archive.rs
  - id: openwiki-source-bdb4dae5722fe76ec5e44001
    resource: repo://crates/server/src/routes/workspaces/create.rs
  - id: openwiki-source-38de6ae4b89edddb12325c18
    resource: repo://crates/server/src/routes/workspaces/links.rs
  - id: openwiki-source-42c7cffe07ec2d2c0ed4cc9d
    resource: repo://crates/server/src/routes/workspaces/workspace_summary.rs
  - id: openwiki-source-b04f793d57fd8b570d4984e3
    resource: repo://crates/services/src/services/diff_stream.rs
  - id: openwiki-source-bc8d5cf786a86cf1dc654e1e
    resource: repo://crates/services/src/services/remote_workspace/placement.rs
  - id: openwiki-source-1f6e14c9e5a29c21d57a2e73
    resource: repo://crates/services/src/services/remote_workspace/publication.rs
  - id: openwiki-source-b0780c07a7ef9f6fc3b5886b
    resource: repo://crates/services/src/services/repo.rs
  - id: openwiki-source-2a2f483b690a2eb00cd79616
    resource: repo://crates/services/src/services/workspace_lifecycle.rs
  - id: openwiki-source-d98456ec60951213ad83559f
    resource: repo://crates/workspace-manager/src/archive_mounts.rs
  - id: openwiki-source-7d5590729f3e0f42d994b0e8
    resource: repo://crates/workspace-manager/src/shared_resources.rs
  - id: openwiki-source-965b490de6f8364cb7695944
    resource: repo://crates/workspace-manager/src/workspace_manager.rs
  - id: openwiki-source-08b3f4dcb1a91c97b6d127f8
    resource: repo://crates/worktree-manager/src/worktree_manager.rs
  - id: openwiki-source-2e5b20d15413ea57cfb12a9e
    resource: repo://packages/web-core/src/features/workspace-chat/ui/WorkspaceTokenSummary.test.tsx
  - id: openwiki-source-3f4f76b473cff31732d54424
    resource: repo://packages/web-core/src/features/workspace-chat/ui/WorkspaceTokenSummary.tsx
generated: { by: "codex", at: "2026-12-19T15:29:14.903Z" }
---

# Workspace と Repository

Workspace は作業場所、branch、接続 Repo と複数の [Session](session.md) を束ねる実施環境である。Issue と関連付けられるが、同一ではない。[操作の段階](../quickstart.md#操作の段階)を区別する。Repo は登録された source と既定設定、WorkspaceRepo はその Workspace で使う Repo と target branch を表す。複数 Repo は共通 root の子 worktree にあり Git 履歴と操作は各 Repo で独立する。root 自体は Git Repo ではない。[Workspace](../../crates/db/src/models/workspace.rs)・[Repo](../../crates/db/src/models/repo.rs)・[接続](../../crates/db/src/models/workspace_repo.rs)

Worktree は LVK 管理の場所、DirectFolder は利用者が選んだ既存ディレクトリを使う。物理削除の可否は kind だけでなく ownership で決まり、External のパス自体はその Workspace の削除対象にしない。ただし[別の管理 Workspace 内にある場合](#管理-workspace-の専用領域)はその親とともに消え得る。DirectFolder は Git root や Repo 内の子 directory を拒否し、通常の自動 commit や Repo Memory の対象にしない。[所有権](../../crates/db/src/models/workspace.rs)・[作成](../../crates/server/src/routes/workspaces/create.rs)

| 作業場所 | 選ぶ場面 |
| --- | --- |
| Worktree | 登録した Repository を Git で分離して作業する |
| DirectFolder | 利用者が所有する既存の Git 外ディレクトリを使う |

通常の管理 Workspace は、Repository が1件の場合も共通 root の子に worktree を用意する。準備や欠損時の復元では、保存済みの worktree 名（未設定なら Repository 名）を使う。共通 root 自体を worktree にしていた旧式の単一 Repository 配置は自動移行を廃止した。旧式配置が残っていれば、その worktree と資料を残したまま準備が失敗し得る。[配置](../../crates/db/src/models/repo.rs)・[準備と復元](../../crates/workspace-manager/src/workspace_manager.rs)・[採用時の意図](../../docs/changes/2026-12-04-LOCAL-622-58417540.md)

上位AIによる直接編集は [Runtime access のファイル境界](runtime-access.md#ファイルと管理-workspace)に従う。

## リモート Workspace

[実行ホスト](glossary.md) に Worker を選ぶと、作業用 worktree とブランチの正本は Worker に置く。Main は独自の worktree を作らず、閲覧用の Snapshot と正式回収したコミットを別々に扱う。[配置・同期・移設の手順](../operations/execution-hosts.md#リモート-workspace-の配置と実行)を参照する。以下の管理パスとファイル監視は Main でローカル実行する場合の説明である。

## 管理 Workspace の専用領域

既定の `worktrees/`、または指定した配置先直下の `.vibe-kanban-workspaces/` は LVK 専用である。指定先の他のフォルダは引き続き使える。設定変更後も管理中の Workspace に記録された作業パスは専用のまま扱う。

**割り当てられたディレクトリは中身ごと廃棄できる。** 必要なデータや他の作業の唯一の Git 履歴を置かない。内部を DirectFolder や Repository として別途登録しても保存は保証されない。外部にある共有領域の実体はこの廃棄範囲に含まれない。

DirectFolder 登録と Repository 登録・初期化には専用領域との重複による追加の拒否や削除待ちを設けない。元の Repository の登録解除は、削除結果を記録するまで紐付けを保つため待機する。削除未確認だけでは解除を禁止しない。解除後に外部 Git 管理情報が自動修復される保証はない。

新規割り当ては同名の衝突を減らすため UUID 先頭の16進8桁と正規化名を使う。既存の4桁パスは移動せず、ブランチ名も変えない。再試行・完全削除の所有確認では接頭辞全体を4桁または8桁で照合する。同名で8桁も一致する衝突は防げない。[配置](../../crates/local-deployment/src/container.rs)・[所有確認](../../crates/server/src/routes/local_remote/issue_delete.rs)

## 操作用途と実行所有者

`interactive` は通常開発、`execution_only` は [正式 Integration](formal-integration.md) や [OpenWiki 保守](../operations/openwiki-maintenance.md) の所有者が確保した実行環境である。用途は kind、ownership、archive と別の軸である。予約中は通常の chat、Git、terminal や変更操作を制限し、所有者専用の入口で制御する。終了後も履歴と owner を残し、process と cleanup の収束を確認してから用途を戻す。blocked や recovery_required を通常編集に解放しない。[用途](../../crates/db/src/models/workspace_usage.rs)・[境界](../../crates/services/src/services/workspace_usage.rs)

Workspace lifecycle は予約・稼働中の Agent Run と process、および自動マージの予約と実行状態を、作業ツリーの削除や archive の前に照合する。OpenWiki では host 側の未完了保守も archive を止める。[writer 判定](../../crates/services/src/services/workspace_lifecycle.rs)・[archive の受付](../../crates/server/src/routes/workspaces/archive.rs)

## 一覧と差分の更新

一覧の Summary は Run・質問・承認・PR と保存済み差分統計を DB からまとめる。ボードの Workspace、サイドバー、チャット欄では同じ保存値を使う。未計測や不明な増減は空のまま扱い、計測済みの 0 と区別する。

対話用 Workspace の差分統計はプロセスの実開始を契機に登録し、稼働中は約15秒ごと、終端時は最後に計測して保存する。同じ Workspace の計測から保存までは直列化し、全体で最大2件を処理する。アイドル時に候補 DB を確認しても、対象がなければ Git を起動しない。短い Run や終端通知の欠落は保存された候補から回収する。実体が削除済みなら前回値を保つ。Auto-merge の公開確定でも採用元を再計測する。[公開後の差分確認](../operations/workspace-inspection.md#ファイル差分と-wiki)[計測と保存](../../crates/local-deployment/src/workspace_diff_stats.rs)・[候補の記録](../../crates/db/src/models/workspace_diff_stats.rs)

移行では開始済みでプロセス終了か Attempt 終端の記録が揃っていない対話用実行を対象にする。到達不能の旧プロセスは、終了が記録されたときの値を最後に保存できる。[移行](../../crates/db/migrations/20261206000001_workspace_diff_stats.sql)

ファイル単位の Git 差分は開いた Workspace 詳細で取得する。

詳細の接続は worktree と Git index の監視を開始して初回差分を読み、変更通知で更新する。監視が弱くなった場合は限定された再照合で回復し、取得が不完全な場合は差分を利用不可として表示する。[一覧](../../crates/server/src/routes/workspaces/workspace_summary.rs)・[監視と再照合](../../crates/services/src/services/diff_stream.rs)・[画面の同期](../architecture/web-and-sync.md#workspace-一覧と-session-一覧)

## Git commit identity

Git author／committer は LVK の actor や provider の identity と別である。新 commit は対象 Repo の有効な Git identity と明示的 override を尊重し、不足時に停止する。利用者の名前を推測したり fallback を設定したりしない。rebase は元 author を保持する。必要なら利用者が対象 Repo で `git config --local user.name` と `user.email` を設定する。[resolver](../../crates/git/src/identity.rs)・[操作](../../crates/git/src/lib.rs)

## 共有領域と寿命

[Project shared storage](repository-shared-storage.md) の persistent/cache は同じ Project の Workspace 間で使い、入口を共通 root に置く。`.lvk/local/` は同じ Workspace の Session 間だけの作業領域で、Run・Session の完了や通常再起動では消えず、管理 Workspace の実体削除で消える。必要な結果は削除前に保持先へ移す。Project 未確定時は共有なしとし、Repository 登録先から推測しない。実機・DB の共有は worktree 分離とは別であり、必要に応じて環境や作業順序を分ける。

### アーカイブの確定順

リモートでは必要なコミットの回収を先に確認する。接続中の Worker での削除処理は Main の論理確定に先立つ。切断中は Worker にファイルが残る。Main の公開済み Snapshot は論理確定後に対象世代だけ削除する。[アーカイブ解除の制約](../operations/execution-hosts.md#アーカイブと削除)も確認する。

Main のローカル作業領域については、Workspace を伴う Issue、Workspace 単体、OpenWiki 単独同期が生成した環境の自動アーカイブは同じ順序で処理する。

1. 全対象を検査し、論理変更を一括確定する。削除する管理パスは `archived=true`、`worktree_deleted=false` で始まる。確定を確認できなければ削除しない。通知は初回の論理遷移に限る。
2. SQLite の書き込み権と接続を返し、Git の排他待ちとディレクトリ削除を一件ずつ行う。この間も別接続で無関係な Issue 更新や Run 記録を確定できる。
3. 削除成功時だけ ID・状態・パスを照合し、個別に `worktree_deleted=true` を保存する。物理削除失敗は警告して次へ進む。結果保存の失敗や確定不明では後続を止め、確定済みの変更は戻さない。

手動操作は結果まで待つ。切断後も処理中は大域排他 `MUTATIONS` と対象の排他を維持するため、別 Workspace の変更や Auto-merge 受付も待つことがある。OpenWiki の自動処理中に Issue の解除を要求しても、排他待ちとなり取消を保証しない。[Issue と自動処理](../../crates/server/src/routes/local_remote/issue_archive.rs)

archive 状態と worktree 物理削除は別の結果であり、削除失敗や filesystem 操作後の DB 失敗では実状態と receipt を確認する。履歴閲覧は worktree を再生成せず、未 commit 内容が削除後に復元される保証はない。明示削除は process や監査ログも削除対象になり得る。[archive](../../crates/server/src/routes/workspaces/archive.rs)・[削除](../../crates/workspace-manager/src/workspace_manager.rs)・[確認手順](../operations/workspace-inspection.md)

管理 Workspace の archive と削除は LVK が管理する Run、実行プロセス、統合や Wiki の書き込みの収束を確認する。管理外のプロセスが worktree を参照していても、それだけでは拒否しない。developer-runtime を使わない debug server では、実際に配信している `dist` が対象の配下にある場合は削除を拒否する。[稼働判定](../../crates/services/src/services/workspace_lifecycle.rs)・[archive の確認](../../crates/server/src/routes/workspaces/archive.rs)・[配信元の保護](../../crates/server/src/routes/frontend.rs)

### 物理削除の再試行

単体 archive は `archived=true` かつ `worktree_deleted=false` の管理 Workspace を、新たな確認で再試行できる。prepare と confirm は管理 root 内の配置、他の登録との重なり、残存 checkout の Git 所有証明を検査する。確認は対象の状態と root の存在・device・inode に結び付き、対象が変われば再確認を求める。既削除済み、External、DirectFolder は再試行の対象外。実体がすでに消失した管理 root も、所有境界を満たせば標準 cleanup で整合できる。[再試行の条件](../../crates/server/src/routes/workspaces/archive.rs)・[所有確認](../../crates/server/src/routes/local_remote/issue_delete.rs)

Linux の標準 cleanup は Git 操作の前に現在の mount namespace を読み、管理 root 自体や配下にある mount point を拒否する。同じ device の bind mount もパスで判定する。検査は実行時点のスナップショットであり、検査後に特権プロセスが mount を追加する競合は対象外となる。削除が失敗した場合、内部ログは段階・パス・原因を記録し、同じ状態での再失敗では Workspace の更新時刻を保持する。[mount 検査](../../crates/workspace-manager/src/archive_mounts.rs)・[削除実装](../../crates/workspace-manager/src/workspace_manager.rs)・[結果の保存](../../crates/server/src/routes/workspaces/archive.rs)

Workspace の作成・アーカイブの通知は、操作時点の Project 所属を使う。作成時の同時紐付けは通知対象となり、後から紐付けても作成通知は遡って発生しない。[外向けイベントの発生条件](../integrations/outbound-events.md#発生時点の契約)

## 共通rootの指示書

LVK は管理共通 root に生成 AGENTS v2 を置き、local・Project共有の条件付き案内と、実際の子Repository一覧をまとめる。共通 root のツール案内では、接続可能な通常 Run から現在の作業ブランチと Repository ごとの比較先を [stdio の `get_workspace({})`](../integrations/remote-access.md#workspace-の-stdio-接続) で取得する方法を示す。既存のv1または既知の旧生成形式は更新するが、利用者独自のroot指示書、symlink、Repository内の指示書は上書きしない。子のAGENTSがある場合はその読み込み参照を生成し、Repositoryごとの指示スコープを維持する。[生成と保護](../../crates/local-deployment/src/container.rs)

Codex/Claudeの起動・再開では共通rootの案内と重複しないように指示を合成する。案内は書込権限を与えず、readonly実行は既に許可された一時領域を使う。詳細は[起動ガイドの境界](card-context-and-llm-wiki.md#現在の-identity-とガイド)を参照する。このリポジトリで別の Workspace のファイルを直接読み書きしたりコマンドを実行したりするときは、ユーザーの明示指示が必要である。[リポジトリの作業規則](../../AGENTS.md)

## Workspace 累積トークン

Workspace 累積トークンは、この Workspace の使用量のうち観測できた分を表示する。Codex は全 Run の検証済み Native Audit を読み、親と子のスレッドを合算する。新規スレッドの初回報告と継続スレッドの基準を区別し、同じ累計の再通知・再接続を重複加算しない。変更のない監査ファイルは集計済みの観測値を再利用する。[集計とキャッシュ](../../crates/server/src/remote_mcp/usage_read/workspace.rs)

折りたたみ中も1行目に合計と状態を表示する。子を使わない Run でも観測が揃えば正常として表示する。一部欠損は観測分と「一部未取得」、取得可能な値がなければ「不明 | 利用量未取得」、読取エラーは取得失敗として示す。入力にキャッシュ分を含め、出力に推論分を含める。推論だけ欠けるときも入力・出力を表示し、推論の明細に欠損を示す。更新時刻は採用した最新観測の時刻である。[表示](../../packages/web-core/src/features/workspace-chat/ui/WorkspaceTokenSummary.tsx)・[集計型](../../crates/db/src/models/workspace_tokens.rs)

<!-- openwiki: broken internal link [../integrations/remote-access.md#codex-利用量] heading anchor "codex-利用量" does not exist in "../integrations/remote-access.md". Fix the href or restore the target, then delete this comment. -->
Codex 以外の観測は既存の保存済みカウンターを使う。明示的に選んだ Run の調査には [外部 MCP のトークン取得](../integrations/remote-access.md#codex-利用量)を使う。

[集計テスト](../../crates/server/src/remote_mcp/usage_read/workspace.rs)と[表示テスト](../../packages/web-core/src/features/workspace-chat/ui/WorkspaceTokenSummary.test.tsx)は、12 Run、継続、重複、欠損、読取失敗と折りたたみ時の状態を確認する。報告されなかった使用量や料金はこれらの試験で確定できない。

worktree の試験は隔離した Git Repository で単一・複数構成の準備、欠損時の復元、旧配置の残存資料の保持を確認する。[配置と復元の試験](../../crates/local-deployment/src/container.rs)
