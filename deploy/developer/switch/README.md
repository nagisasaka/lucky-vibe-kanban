# 開発版の成果物切替と自己再起動

開発者専用です。安定版image更新・停止済みserverの復旧とは別の入口です。
外側で対象選択、build、migration互換性試験、新規作業停止を済ませます。
engineはSQL収集・migration審査・buildを行わず、migrationは新serverのstartupが実行します。
自動DB rollbackはありません。live環境への導入・切替には別途承認が必要です。

共有 dev の外部 dist と個別 SHA・切替は [フロント／バックエンド分離](EXTERNAL_FRONTEND.md) を参照してください。以下は既存の埋め込み bundle 契約です。

## 配置と正本

```text
INSTANCE/
  launch.json                 # 唯一の永続起動設定、0600
  current.json                # 原子的に置換するrelease選択（秘密なし）
  server.pid
  switch/                     # operatorが配置する固定kit、sourceにリンクしない
    launcher.py
    start.sh
    start_binary.py
    start_support.py
    process_drain.py
  releases/RELEASE_ID/         # 通常current + previous、切替中のみcandidate追加
    server
    agent-process-host
    vibe-kanban-mcp
    issue-embedding/          # 対応する版の固定モデル・CPUランタイム
  data/                       # DB、認証、必要設定・添付等
  runtime/                    # Workspace、Agentのcwdは各Workspace
  switch-operations/UUID/      # 永続request/snapshot/result/log、最新backup
```

`launch.json`は `{"port":4020,"environment":{"PATH":"/usr/local/bin:/usr/bin:/bin", ...}}`
という形です。operatorが既存の必要な起動環境（認証・暗号鍵・HOME等の**参照**を含む）を
明示して保持します。HOMEや認証ディレクトリをbundleへ丸ごとコピーしません。
launcherはinstance、loopback、port、絶対agenthost、bundle優先PATHを設定し、instanceをcwdにします。
起動設定へ秘密を含む場合もあります。0600で保持しログ・報告へ出さないでください。
毎回run.pyを書き換えません。停止中でも外部terminalから次で起動できます。

```bash
python3 /absolute/INSTANCE/switch/launcher.py /absolute/INSTANCE
```

`current.json`は `{"release":"/absolute/INSTANCE/releases/ID","manifest":BUNDLE_MANIFEST}`。
releaseはcopy先だけを参照し、元source、frontend、target出力へのfallbackはありません。
Agent host明示pathが欠落すると起動は失敗し、別のhostへfallbackしません。
OS runtime libraries、Python3、Git、選択provider CLI等は運用環境の互換性固定済み依存です。
provider CLIやユーザー認証をbundleへ無差別に収集しません。

## buildとbundle作成（切替engineの外側）

```bash
pnpm install --frozen-lockfile
pnpm --dir packages/local-web run build
CARGO_BUILD_JOBS=2 node scripts/dev-cargo.mjs --purpose dev build -p server -p local-deployment -p mcp \
  --bin server --bin agent-process-host --bin vibe-kanban-mcp \
  --features server/developer-runtime
python3 deploy/developer/switch/bundle.py \
  --server /absolute/checkout/target/release/server \
  --agent-host /absolute/checkout/target/release/agent-process-host \
  --mcp /absolute/checkout/target/release/vibe-kanban-mcp \
  --output /absolute/new-bundle
```

常用devはrelease最適化＋line-tables-only、strip=none / split-debuginfo=offで行情報を実行ファイルに保持します。bundleはdebug sidecarを必要としません。previewは専用instance入口から未最適化devを使います。

`developer-runtime`はdebug profileでもfrontendとutilsのSoundAssets/ScriptAssetsの
RustEmbed `debug-embed`を有効にします。通常の開発時外部frontend参照と区別します。
`runtime-payload`はDB/listener/認証の初期化前に終了する検査コマンドです。
serverは実際のasset bytesが埋込みであることとhash一覧を返します。
kitは3実行ファイル、`bundle.json` と対応版の固定モデル資材を検査し、symlink、欠落、hash/権限不一致を拒否します。
モデル付きbundleには `issue-embedding/` と `issue_embedding` のハッシュ一覧が入り、serverが報告する固定値と照合します。
配布物の取得とオフライン推論の確認方法は [Issue 検索の配布と検証](../../server/ISSUE-SEARCH.md) を参照してください。
manifestの`format:1`、`files`（3実行ファイルのSHA256）、`assets`（frontend/sounds/scriptsのSHA256）を
コピー済みpayloadと照合します。manifest宣言だけをembeddedの証明にはしません。
起動後はindex.htmlとJS/CSSをHTTPでhash照合します。画像等も埋込みprobeで検査しますが、
既存の予約済みMCP routeと衝突する/mcp/*画像URL等の配信は切替healthの対象にしません。
この検査は選択した実行ファイルを実行するため、外部で検証済みの信頼するbundleだけを渡してください。

## CLIとMCP

```bash
/absolute/INSTANCE/switch/start.sh \
  --bundle /absolute/new-bundle --dry-run
/absolute/INSTANCE/switch/start.sh \
  --bundle /absolute/new-bundle --request-id UUID
/absolute/INSTANCE/switch/start.sh \
  --status --request-id UUID
```

同期CLIとMCPは同じengineです。CLIのinstanceは配置先switch/の親から解決し、
隔離fixture等で必要な場合だけ`--instance`で明示します。CLIの`--async`は受付だけを返します。
`--dry-run`は現時点のhash・容量見積り・停止計画を読み取りで返します。
対象の子孫と停止対象外の子孫を`stop_plan`、停止時に再確認が必要な条件を`warnings`に表示します。
実切替では稼働中にcandidateをrelease領域へcopyし、hash・権限・全runtime起動・embedded payloadを検査します。
その後はコピー先だけを参照します。切替lock内でidentity、listener、hash、idleを再照合して停止し、
整合backup→current原子切替→固定launcher起動→health/identity/DB検査→永続receiptへ進みます。

```json
{
  "project_id":"11111111-2222-4333-8444-555555555555",
  "request_id":"8bf3990b-9ec8-4ec9-9027-fdf035bb58d2",
  "purpose":"外部互換性試験済みbundleへの開発版切替",
  "bundle":"/absolute/new-bundle"
}
```

remote MCPの専用`self_restart`は稼働server自身のPID/start/boot/cwd、解決済instance/data、起動port、
currentと起動設定hashを非公開pipeで渡します。operation snapshotは監査記録であり恒久設定ではありません。
停止直前にworkerがlistener/identity/hashを独立に再検証します。
初回preflightが切替対象instanceの外部利用者またはそのdata利用者でbusyの場合だけ、30秒待って1回再確認します。対象serverの子孫の自然終了は待たず、成果物検査後の停止処理で終了させます。
identity/hash/config/権限等の拒否、停止直前の新しいbusy、SIGTERM以降の失敗は再試行しません。待機と理由は永続receiptのstageとbusy-recheck.jsonへ記録します。
stdioの`self_restart`は既存のローカルOS UID/instance所有者の信頼境界で独立engineへ直接委任し、永続受付を返します。HTTP経路やOAuth principalは使いません。受付後は担当Codex Runを終了し、再接続後に同じproject_id/request_idの`get_self_restart_operation`で確認してください。受付は切替成功を意味しません。
`LVK_SELF_RESTART_ENGINE/CONFIG`は不要です。engineは`INSTANCE/switch/start_binary.py`固定です。
remote MCPはプログラム実行設定のON、Project認可、runtime read/execute scope、OAuth principal ownershipを確認します。
新remote入口はengineにも実行設定の再確認を要求します。stdioはengineで実行設定とproject/Workspace bindingを確認し、OS UIDとprojectでownerを分けます。両channelとも待機後と停止直前に実行設定を再確認します。
旧serverのremote入口にはこの再確認要求がないため、新kitのみで旧remote入口が同じ安全契約になるとは扱いません。下記の旧serverからの初回導入では新stdio入口を使います。
region/grant形式は廃止され、読書rootは自己再起動の許可条件には使いません。
対象は実行中の開発instanceとその固定kit/configurationに限定します。
汎用`run_process`の自己再起動禁止は変わりません。権限を本kitから作成・拡大しません。

### 停止対象と独立プレビュー

開発用切替では、実行中の作業を含め、対象serverと所有を確認した子孫を停止します。
PID/start・UID・親子edgeを照合し、pidfdに固定した対象へsignalを送ります。
継承環境を消した子孫や対象の別session/groupも、親子関係から捕捉します。

別の正規化済みinstanceと独自のdataを持つ子は、独立sessionまたは管理DevServerの独立groupを
確認できれば、その子孫を含めて除外します。切替対象と別instanceでgroupを共有する場合や、
所属・記録・対象dataの利用を安全に確認できない場合は、停止手順を失敗として扱います。

管理DevServerで [preview launcher](../../../scripts/ui4-preview.py) を使う場合、リポジトリのdev scriptと
Worktreeのlocal wrapperは最後のlauncherまで`exec`を使います。対応した管理serverが起動したlauncherは、
PIDとgroupを引き継いだままpreview環境でexecし、serverとViteのログをWorkspace localの
`.lvk/local/ui4-preview/preview.log`に出します。管理serverの終了処理はこのlauncherを保全し、
再起動後も元のDevServer記録からstatusと明示stopを使えます。起動時のexec区間だけ`start.lock`を
共有取得し、切替の停止判定と競合しないようにします。再起動後のstopは登録時のboot/startを
照合したlauncherへTERMを送り、終了を確認します。旧managerや旧launcherで既に起動したプロセスは
この登録を持たないため、初回適用時は対応managerでlauncherを起動し直す必要があります。

fork中に対象を取り落とさないよう、serverと停止対象の子孫をSIGSTOPしてtreeを確定します。
捕捉済みの同一processは親変更後もpidfdで追います。凍結した対象子孫にSIGKILLを送り、
共通10秒以内に全pidfdのexitを確認します。server本体の終了はSIGTERMと60秒上限で確認します。
失敗時はこの処理がSTOPした生存processをCONTして、backup/cutoverを中断します。

graceful shutdown中に新たな対象子孫を観測した場合も、backup/cutoverを中断します。
終了直後に親から離れる未観測processの完全捕捉は`/proc`だけでは保証できません。
切替対象instanceの外部利用者とdata reader/writerを停止前・停止後に確認し、
対象子孫のexit、listener消失、対象instance/data FD不在を確認してからbackupへ進みます。
zombieは実行・FDを持たない終了済みprocessとして扱います。

signal前の対象と除外はoperationの`child-stop.json`へ記録します。停止後の復旧は同じoperationの
結果と実データを照合します。稼働binaryのSHAと固定kit各scriptのSHAは別々に記録します。

受付processの終了はpidfdで待ち、新session・独立I/Oのworkerが切替lockを保持します。
固定sleepや呼出元の生存には依存しません。新serverへlock FDは渡しません。
復帰後は`get_self_restart_operation`へ同じproject_id/request_idを指定します。
`get_operation`は受付監査であり完了証明ではありません。
同一ID・同一入力は既存結果、入力違いID再利用・別ID並行要求は拒否します。
現在の実行設定/Project/read scopeと元principal所有を結果取得時にも確認します。
CLIでMCP所有operationを見る場合だけ、保護されたrequestのownerを`--owner`で指定します。

### 切替条件の内訳

| 条件 | 扱いと理由 |
| --- | --- |
| 過去の失敗・中断・未完了・読めないoperation | 新しいIDの受付で参照しません。元のIDの照会と復旧資料は保持します。 |
| dry-runで子孫が存在する | 計画と注意を表示します。停止やlock取得を行いません。 |
| 確認済みの別instance | その子孫を含め停止対象外です。別instanceが切替対象のdataを利用していれば、書き込み停止を確認できないため実行は失敗します。 |
| host maintenance marker、supervisor socketの存在 | engineの受付条件から外します。ホストの保守経路は別系統で、engineは実PID、listenerとdata利用を直接確認します。 |
| `--no-new-work`と理由の記入 | CLIとMCPの旧引数を互換入力として受け付けます。チェックボックスや理由文だけで物理停止は確認できません。 |
| operator/stdio/remoteの認可、設定と受付元 | OS UIDと設定ファイルの保護、MCPのscope・Project/Workspace binding・実行設定・結果所有者を確認します。 |
| 稼働instance、PIDとプロセス群の同一性 | listenerと起動設定、boot/start・実体・hash、親子関係とgroupの境界を照合します。対象または他instanceへの影響を確定できない停止は失敗します。 |
| 実行中の切替、同一IDの再送 | backend/両側/frontendの実行は同一`start.lock`で直列化します。previewのexec区間とも排他します。同じIDと入力は既存結果を返し、入力違いを拒否します。 |
| 成果物と切替に必要な容量 | bundle、埋め込みpayload、frontend manifest・依存・hash、固定kitと既存releaseを照合します。必要容量は候補・設定・新backupの実データ量から見積もります。 |
| 停止、退避、移行、起動結果 | pidfdの終了、対象DB利用、backupのintegrity/FK・manifest、起動後のlistener・health・DBを確認します。実際の失敗は該当段階に記録します。 |

### 初回導入とstdio委任

bundleの対象ファイルはmanifestで決まり、固定`switch/` kitはoperatorが別途更新します。
30秒再確認とstdio直接受付を使うには、レビュー・main統合・新bundleの隔離検証後に、
別途承認されたoperator作業で、対象instanceと進行中operationがないことを確認してください。
現kitを復旧用に保持し、同じrevisionの`launcher.py`、`start_binary.py`、`start_support.py`、
`process_drain.py`、`start.sh`を整合して配置します。実行中workerのkitは置換せず、
source symlinkで代用しません。launch/current/dataや既存認証情報を上書き・コピーする手順ではありません。

261のstdioにはself_restartがありません。新しいstdio binaryを明示するMCP起動設定で
Codex側stdio processを起動し直す必要がありますが、LVK serverの先行再起動は不要です。
instanceは既存の`LVK_INSTANCE_DIR`、接続先は`MCP_HOST`/`MCP_PORT`（既存port discoveryも可）を使い、
設定済みloopback/portとkitのlaunch設定が一致する必要があります。tool引数でinstance/engine/ownerは変更できません。
既存stdio同様、これは同一OSユーザーの信頼するローカル実行です。OAuth principalやBearer scopeを
持つと偽装せず、OAuth専用/mcpを迂回するHTTP adapterも追加しません。
stdioは共通engineの正式CLIへ`--async`で委任し、永続受付だけを返します。
engineは既存runtime設定の`execution_enabled`、projectの存在、Workspace contextがある場合は
そのProjectリンクを既存DBから読取確認します。contextにprojectがあればstdio側でも一致を確認します。
global stdioでcontextがない場合は、既存global discovery同様に明示projectを使います。
operator CLIの既存権限モデルは変更せず、remoteは従来のOAuth scope・project許可と設定確認を維持します。
stdio結果のownerはOS UIDとprojectから決まるinstance内namespaceです。remoteのissuer/subject由来ownerとは
区別し、別channelのreceiptを自分の成功として読んだり、そのrequest IDを流用したりしません。

初回も、旧261serverを動かしたまま新kitと新stdioを正規導入した後、Codexへ明示承認済みbundleの
`self_restart`を依頼できます。上位AIの新remote MCPによる再起動を前提にしません。
受付後は担当Codex Runを終了して子孫/writerを収束させ、復帰後に同じproject/request IDの
`get_self_restart_operation`を使います。stdio processだけを終了しても担当Runやhostが残ればbusyは解消しません。
30秒後も切替対象instance/dataの外部利用者がbusyなら未切替で停止します。設定失効、unknown結果、権限拒否を成功と扱わず、自動再送もしません。
Codexの既存MCP設定では`mcp_servers.vibe_kanban.command`を、保持した検証済み新bundleの
`vibe-kanban-mcp`絶対pathにします。旧serverが設定したPATHは旧releaseを先頭にするので、
単にcommandをbasenameのままにして新bundleを置くだけでは切り替わりません。
既存の同一UID・instance/loopback/portを使い、認証情報やHOMEを別場所へコピーしません。
新しい通常Codex Runでstdioを再生成し、まずtools/listでself_restartと結果取得toolの露出を確認します。
新stdioのMCPクライアントへの配置・設定再読込/stdio process再生成と、LVK serverの再起動は別操作です。
この導入自体にも別途承認が必要で、source変更やbundle buildだけで稼働環境へ反映されたとは扱いません。

### モデル付き bundle の初回切替

旧kitは `issue-embedding/` を含むbundleを `Unexpected bundle payload` で拒否します。
切替前に、対応版の `start.sh`、`start_binary.py`、`start_support.py`、`launcher.py`、
`process_drain.py`、`frontend_bundle.py`、`frontend_switch.py` を固定 `switch/` に揃えます。
operatorは対象instanceを同定し、切替workerの不在を確認します。旧kitと旧release、launch/current、選択中のdistを
復旧用に保持してから上記の配置手順を使います。新kitで完全なbundleのdry-runを行い、その後は
`--request-id UUID` で切り替えます。
APIとUIを合わせる場合は、同一SHAのfrontendを含む `--mode both` のbundleを使います。

起動後のPython SQLiteによるintegrity/FK検査と、復元した検索索引の検査をそれぞれ実施します。
Python SQLite 3.40.1は `contentless_delete` を扱えないため、FTSの実体検査にはLVKと同版のSQLiteを使います。
整合backupを独立instanceへ復元し、対応するLVKでMCPのキーワード検索と意味検索を実行して
coverageを確認します。旧版へ復帰する場合は、候補を停止し、失敗時点のdataとoperationを保全した上で、
新schema適用前の完成済みbackupと、保持した旧kit・旧release・launch/current・distを一組として復元します。
旧kitの復旧には配置前に保存したものを使います。切替operationの保存kitは受付時のkitです。

### 旧契約からの移行

旧CLIの`--config/--binary/--agent-host/--source/--frontend/--frontend-mode/--manifest/--sha/--retain-worktree`、
旧MCPの対応fieldは新契約では受理しません。`--instance/--bundle`（MCPはbundle）へ明示移行します。
旧`switch.json`を自動解釈せず、旧run.pyをAST書換えしません。
既存operation結果の所有・状態照会は同じ永続形式です。旧要求への新入力での再実行はしません。

初回legacy移行だけは**外部terminalのoperator作業**です。本変更は自動的にlive移行しません。
1. 新bundleを隔離検証し、固定kitと単一launch.jsonの内容をレビューします。旧起動設定・依存worktreeを保持します。
2. 新規作業を止め、既存の承認済み停止手順で旧PID/start/boot/listenerを確認して停止します。
3. SQLite backup APIでWAL込みのDBと必要data・旧起動設定を整合backupし検証します。唯一の既存backupを先に消しません。
4. instanceのrelease領域に検証済みbundleをcopyし、初期currentをそのmanifestとcopy先で作成します。
   固定kitと0600のlaunch.jsonへ必要環境を移します。旧run.py/switch.jsonは復旧資料として保持し、起動の正本には使いません。
5. 外部terminalから固定launcherで起動し、health/UI/API/Agenthost/Agent内MCPとWorkspace cwdを確認します。
6. build元を隠した隔離試験で独立性を証明した後、旧worktree保全例外をoperatorが解消します。
   稼働参照やcleanup ownershipを確認せず旧worktreeを削除・archiveしてはいけません。
以後はbundle指定だけで切替でき、scriptの編集は不要です。移行途中は旧serverへ新MCP契約を期待しません。

## 保持と失敗復旧

停止後backupの対象はdata/、launch/current、固定kitです。runtime/worktrees、target、node_modules、
共有cache、Git全体、HOMEは対象外です。data symlinkは拒否します。
SQLite backup APIでWALのcommit済データを単独DBへ取り込み、integrity/FK/manifest/fsyncを確認します。
成功したreleaseはcurrent+previousの2世代を保持します。切替中のcandidateと過去の失敗・中断に対応するreleaseは別に残ります。
最新の成功backupを保持し、次の切替成功までは旧backupを残します。容量見積りは新たに置く候補とbackupに対して行います。
成功した切替だけが、通常の世代保持を超えたreleaseと過去の成功backupを整理します。
失敗・中断に対応するrelease、backup、receipt/manifest/logは次の切替後も保持します。

`switch-operations/UUID`のrequest/selection/launch-selection/result、worker/launch PID、保護log、
settings/data/data-manifest/backup-completeを確認します。complete markerなしのbackupは完成扱いしません。
終了した失敗・中断（`failed` / `interrupted`）は元のrequest IDで結果を確認できます。
別のrequest IDは記録を残したまま受付可能です。実行中の排他は`start.lock`が担います。
同じIDの再送は既存結果を返します。元のIDを照会し、workerがlockを既に失っていれば`interrupted`に確定します。
operatorはprocess/listener、migration後DB、backupの実状態を確認し、復旧方針を決めてください。
自動SIGKILL・DB rollback・旧binaryへの復帰はしません。新serverが診断用に残る場合もあります。

共有環境に影響する操作は関係者と調整します。

## 検証

```bash
python3 -m unittest discover -s deploy/developer/switch -p test_switch.py -v
python3 -m unittest discover -s deploy/developer/switch -p test_process_drain.py -v
python3 -m unittest discover -s deploy/developer/switch -p test_busy_recheck.py -v
CARGO_BUILD_JOBS=4 node scripts/dev-cargo.mjs test -p server --features developer-runtime --lib remote_mcp::environment
LVK_TEST_MCP_BINARY=/absolute/checkout/target/debug/vibe-kanban-mcp python3 -m unittest discover -s deploy/developer/switch -p test_stdio_restart.py -v
```

C/SQLite fixtureはlive DB・実認証・実モデルを使いません。production MCP routerの隔離testは
呼出元processをengineで停止して、再接続先から同じreceiptを取得します。
実bundle検証は`test_real_server.py --bundle /absolute/bundle --source /absolute/repository`。
sourceは試験用の過去schema構築にだけ使い、起動設定へ入りません。
Python SQLiteが3.42未満なら試験用環境にpysqlite3-binaryが必要です。
health/asset hash成功と実Auth0・browser UI操作・実課金Agentの検証は区別してください。

Git Skillは依頼された原文に固定同期しています。その旧「configured engine/configuration」という記述は
ここでいう固定kit/launch.jsonに対応します。新MCP fieldへSkill原文を改稿してはいません。
リリース直前のlive plugin版再照合は別工程です。
