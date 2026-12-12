---
type: operation
title: 開発と検証
description: source 開発、検証、cache と復旧の境界。
tags: [development, testing]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-12T14:40:51.515Z
sources:
  - id: openwiki-source-21cc2c4c9c881a800c33a448
    resource: repo://.github/actions/cargo-checks-common-setup/action.yml
  - id: openwiki-source-8037e2358a2c4f9b2c722a11
    resource: repo://AGENTS.md
  - id: openwiki-source-16e6e7418602542c69565bde
    resource: repo://Cargo.lock
  - id: openwiki-source-0b9481a1d0ac80453d40dbec
    resource: repo://crates/db/migrations/20261125110000_repository_validation_settings.sql
  - id: openwiki-source-10d17e1bff4912c80336fdf4
    resource: repo://crates/db/migrations/20261126010000_retire_upstream_schema.sql
  - id: openwiki-source-8ff026416c1ccba314848fa7
    resource: repo://crates/db/migrations/20261126020000_remove_duplicate_indexes.sql
  - id: openwiki-source-cdadb78bc2d07ca51761cc25
    resource: repo://crates/db/migrations/20261126030000_board_run_observation_indexes.sql
  - id: openwiki-source-165dc49c4cb09f48d247e817
    resource: repo://crates/db/migrations/20261201000000_remove_saved_filters.sql
  - id: openwiki-source-aaff0d54f55624d2d38d871b
    resource: repo://crates/db/migrations/20261204000000_number_issue_versions.sql
  - id: openwiki-source-ae01a42a343574c064bd9ecf
    resource: repo://crates/db/migrations/20261206000001_workspace_diff_stats.sql
  - id: openwiki-source-88f6885d7fcaf0caea401b4b
    resource: repo://crates/db/migrations/20261207000000_unassigned_workspace_receipts.sql
  - id: openwiki-source-8598078d2f30df491491b230
    resource: repo://crates/db/migrations/20261210000000_retire_fixed_workflows.sql
  - id: openwiki-source-5c2565a649f8be059d306209
    resource: repo://crates/db/src/lib.rs
  - id: openwiki-source-7b783ec1a704bf9dadb9c003
    resource: repo://crates/db/src/migration_compat.rs
  - id: openwiki-source-1392831d3cfae4a595949bb7
    resource: repo://crates/db/src/ui_changes.rs
  - id: openwiki-source-fae3a091236252ff51c38cd5
    resource: repo://crates/db/tests/duplicate_indexes.rs
  - id: openwiki-source-deed913a29de3b85e0f77fb6
    resource: repo://crates/db/tests/project_transfer.rs
  - id: openwiki-source-aedbfc456ce90f354cc07d19
    resource: repo://crates/db/tests/retire_upstream_schema.rs
  - id: openwiki-source-b32329ab5b5881417948073f
    resource: repo://crates/db/tests/sqlite_runtime.rs
  - id: openwiki-source-facfb5f5d170cc73c12e1e1d
    resource: repo://crates/db/tests/wal_recovery.rs
  - id: openwiki-source-01f541b4ef43a9a25097e1a3
    resource: repo://crates/mcp/src/bin/lvk_mcp.rs
  - id: openwiki-source-d4130322a85c68ce2ddc220a
    resource: repo://crates/server/build_metadata.rs
  - id: openwiki-source-f72d699e94c301e4e47d097c
    resource: repo://crates/server/build.rs
  - id: openwiki-source-7b198a3d484dee341fe67f44
    resource: repo://crates/server/Cargo.toml
  - id: openwiki-source-5b20a61dbf36c0c143a466eb
    resource: repo://crates/server/src/lib.rs
  - id: openwiki-source-f0d8bda1798aaa4d71919d5a
    resource: repo://crates/server/src/remote_mcp/self_restart.rs
  - id: openwiki-source-1da98d53f13225e176263ea5
    resource: repo://crates/services/src/services/events/commit_tests.rs
  - id: openwiki-source-a53e873add0c351084f14f9e
    resource: repo://crates/services/src/services/events/sse_tests.rs
  - id: openwiki-source-04193b9256d313950f1b6be0
    resource: repo://crates/sqlite-test-init/src/lib.rs
  - id: openwiki-source-7d788a7c8b1c5bf5122bab53
    resource: repo://crates/utils/src/assets.rs
  - id: openwiki-source-06fe728b6644f76e4e63a8f4
    resource: repo://crates/utils/src/instance.rs
  - id: openwiki-source-f771a8041ae618a5a49437b9
    resource: repo://deploy/developer/STAGING.md
  - id: openwiki-source-be93997623f6f900b78dd099
    resource: repo://deploy/developer/switch/build.py
  - id: openwiki-source-bf1c49e27a5579a9fdbab2e9
    resource: repo://deploy/developer/switch/bundle.py
  - id: openwiki-source-6c34da0ea16f48ea0096fb57
    resource: repo://deploy/developer/switch/EXTERNAL_FRONTEND.md
  - id: openwiki-source-696c9278ff376ffa7004ec3f
    resource: repo://deploy/developer/switch/frontend_bundle.py
  - id: openwiki-source-417b2b5ecb26c89c1b06df88
    resource: repo://deploy/developer/switch/README.md
  - id: openwiki-source-2758bb34326b1b28e1aa7e73
    resource: repo://deploy/developer/switch/start.sh
  - id: openwiki-source-6dc3f97222d590fbb8686593
    resource: repo://deploy/developer/switch/test_split_build.py
  - id: openwiki-source-9a2448089c324db117f10024
    resource: repo://deploy/developer/switch/test_start.py
  - id: openwiki-source-72c47715f7c5cb04796dd198
    resource: repo://deploy/INSTANCE.md
  - id: openwiki-source-242397ee8799952aff2294c4
    resource: repo://deploy/SQLITE.md
  - id: openwiki-source-bb1ebe868e35e9e500714501
    resource: repo://Dockerfile
  - id: openwiki-source-5b54a58d1b51cd490b0e7162
    resource: repo://package.json
  - id: openwiki-source-b7793decf9d7c9ba48e57e0f
    resource: repo://rust-toolchain.toml
  - id: openwiki-source-6b8120d95640edd862b2bff6
    resource: repo://scripts/check-i18n.mjs
  - id: openwiki-source-4460e7b365a8c7784f4bcfd6
    resource: repo://scripts/check-unused-i18n-keys.mjs
  - id: openwiki-source-ae4646e3b19ea3f8d3ca0476
    resource: repo://scripts/dev-cargo-freshness.test.mjs
  - id: openwiki-source-8ea6c46d63953a7104f5dd97
    resource: repo://scripts/dev-cargo.mjs
  - id: openwiki-source-934f1cc67f10f765aeed70ed
    resource: repo://scripts/dev-cargo.test.mjs
  - id: openwiki-source-bfd53bb2381141e59ae3273f
    resource: repo://scripts/ui4-preview.py
  - id: openwiki-source-9fd4c837532f131cfd6055af
    resource: repo://scripts/ui4-preview.vite.config.mjs
  - id: openwiki-source-b820c5131475718dff8a9627
    resource: repo://tests/schema-retirement/verify_snapshot.py
  - id: openwiki-source-e433d5ca645048f1043ca4a3
    resource: repo://tests/sqlite-upgrade/run.py
generated: { by: "codex", at: "2026-12-11T22:03:40.894Z" }
---

# 開発と検証

[操作の段階](../quickstart.md#操作の段階)を区別し、[README](../../README.md) を開発の入口とする。実行対象は [package.json](../../package.json)、[Cargo workspace](../../Cargo.toml)、各試験の README で確認する。Node は 20 以上、pnpm は 10.13.1 が指定され、Rust は [toolchain](../../rust-toolchain.toml) に固定される。`pnpm run dev` はローカル Web と backend を起動し、backend watch は server と agent-process-host を扱う。

| 作業 | 入口 |
| --- | --- |
| 新しい checkout で開発を始める | [README の導入](../../README.md#develop-lvk)を確認し、固定 toolchain で依存を入れる |
| 変更の回帰を確かめる | 下の検証選択と Cargo test の隔離を使う |
| 候補を他環境で動かす | [隔離 instance と staging](../../deploy/developer/STAGING.md)の手順を使う |
| 既存データを新版へ切り替える | DB の更新検証と[停止バックアップ](server-container.md#更新前のバックアップと復元検証)を確認する |

## 正式初回公開前の互換性

正式初回公開前の開発では、仮想的な外部利用者向けの互換レイヤーを作らず、廃止する API やスキーマなどを取り除く際は実際の利用側も新仕様へ更新する。既存のユーザーデータ、必要な移行経路、セキュリティとデータ整合性は保全する。[開発方針の正本](../../AGENTS.md#1-development-policy)

極端な例外への対応を設計する際は、通常利用のインターフェースと内部実装に加わる複雑さを評価する。極端な例外を扱うという理由だけで通常経路を複雑にしない。[開発方針の正本](../../AGENTS.md#1-development-policy)

## 検証の選択

`pnpm run check` は frontend 型検査と backend check、`pnpm run lint` は lint と Clippy、`pnpm run backend:test` は Rust workspace tests を実行する。`pnpm run web-ui:e2e` は Web UI の browser tests、`pnpm run server:check` は配布 kit の Node tests である。特定変更には対象の focused tests を加え、fixture の成功を実 provider、実認証、配備済み環境の受入と混同しない。[scripts](../../package.json)・[システム境界](../architecture/system.md)

POSIX の LVK source 開発は `node scripts/dev-cargo.mjs check --workspace` などの入口を使う。checkout の target と利用可能な共有 build cache を分け、競合する profile／wrapper 設定は拒否する。共有 cache の削除は他の checkout に影響し得るため、利用状況を確認する。[入口](../../scripts/dev-cargo.mjs)・[試験](../../scripts/dev-cargo.test.mjs)

Agent の状態や監査の変更は [runtime](../architecture/agent-runtime.md)、ボード上での相談は [Kanban Graph](../concepts/kanban-graph.md)、実環境の更新と復元は [server 運用](server-container.md) を参照する。既存の試験記録は対象 SHA と実施範囲を確認し、今回の実行結果として再利用しない。


### Cargo testのDB隔離

`pnpm run backend:test` は `node scripts/dev-cargo.mjs test --workspace` を通る。入口の `test` は親環境のinstanceや一時領域から保存先を導出せず、実 `/tmp` に毎回専用ディレクトリを作る。`LVK_INSTANCE_DIR`、その配下の `data/db.v2.sqlite` を指す `DATABASE_URL`、`TMPDIR`・`TMP`・`TEMP`、`SQLX_OFFLINE=true` を子processに設定する。[入口](../../scripts/dev-cargo.mjs)

Cargoの `[env] force=true` も上書きできるよう、同じ値をコマンド限定設定の `force=true, relative=false` で渡す。実効設定をJSONで取得して値と属性を照合し、取得失敗・不一致・scalar/tableの競合があればテスト起動前に停止する。グローバル設定、親process、通常の `run`/`build` の環境は書き換えない。[隔離回帰](../../scripts/dev-cargo.test.mjs)

1. 指定toolchainと依存を用意し、対象checkout内で実行する。別checkoutの入口を呼ぶと拒否される。
2. SPA fallbackを含む標準suiteの前に `pnpm --dir packages/local-web run build` で実frontendを作る。build scriptのplaceholderだけでは前提を満たさない。
3. `pnpm run backend:test` を実行する。特定crateだけなら同じ入口の `test -p <crate>` を使う。隔離設定の検査が失敗した場合は診断された競合を確認し、raw Cargoで同じ安全性があると仮定して迂回しない。
4. 終了コードと対象SHAを記録する。入口はCargoの終了・signal結果を伝え、その後に所有instanceのidentityを照合して片付ける。通常のtargetとbuild cacheは保持する。

注意: cleanupはディレクトリのdevice/inode・実体パスが一致する場合だけ行い、差替えや削除失敗は警告して残す。強制終了などでcleanupできない場合は、所有者とprocess終了を確認してから対象だけを整理する。test入口の隔離はOS sandboxではなく、raw Cargoや直接のtest binary実行に同じ環境を自動設定するものではない。

[小規模回帰](../../scripts/dev-cargo.test.mjs)は親fixture不変、forced Cargo設定、成功/失敗cleanupとsignal伝達を扱う。[実DBService fixture](../../crates/db/tests/test_instance.rs)は `LVK_TEST_PARENT_INSTANCE` が指定された使い捨て親fixtureで実DBパスと親DB不変を照合する。変数未指定の標準suiteではこの追加照合を行わない。稼働DBを親fixtureとして使わない。

SQLite を使うテストハーネスは開発依存の `sqlite-test-init` をリンクする。起動時の処理は SQLite の初期化前にプロセス共通のメモリ使用量集計を無効にし、設定に失敗したら診断を出して停止する。集計用の共通ロックで並列テストが待つ時間を減らすための設定である。通常の製品バイナリにはこの初期化を組み込まない。SQLite を直接使う統合テストを追加するときは、既存のハーネスに合わせてリンクし、初期化と並行実行の前提を維持する。[テスト用初期化](../../crates/sqlite-test-init/src/lib.rs)・[回帰テスト](../../crates/db/tests/sqlite_runtime.rs)

### 未使用翻訳キーの検査

対応言語を追加するときは[翻訳の追加手順](../../CONTRIBUTORS.md#adding-a-ui-language)に従い、言語タグ名の JSON を 1 ファイル追加する。 `pnpm run i18n:check` はファイル名とタグ、5 namespace、英語原本と日本語の完全性、補間、オブジェクト衝突と各言語の複数形を検査する。部分訳と英語へのフォールバックの仕組みは[表示言語](../architecture/web-and-sync.md#ui-の表示言語と通知)を参照する。検査ロジックの回帰は `pnpm run i18n:test`、画面への登録は `pnpm -C packages/local-web build` 後の言語選択で確認する。[辞書検証](../../scripts/check-i18n.mjs)・[回帰](../../scripts/check-i18n.test.mjs)

標準 `pnpm run lint` は ESLint と Clippy に続いて `check-unused-i18n-keys.mjs` を実行する。この検査は英語 locale の末端キーと TypeScript／React・schema metadata の参照を照合し、未使用候補があれば失敗する。`node scripts/check-unused-i18n-keys.mjs --list` は調査用で、候補があっても exit 0 になるため lint 成功の代用にはしない。[検査](../../scripts/check-unused-i18n-keys.mjs)・[実行順序](../../package.json)

動的 prefix、複数形、shortcut などの参照を許容する保守的な検査であり、到達可能性の完全な証明ではない。削除前に参照を確認し、対応する locale 間の整合を保つ。

OpenWiki 関連の fixture 期待値は現在の provider 設定と起動ガイド・公開契約に照合する。テスト成功は実 provider やライブ Wiki の受入を証明しない。[OpenWiki 保守の起動](../integrations/agent-providers.md#openwiki-保守の起動)・[Wiki 保守](openwiki-maintenance.md)

## 保存先と runtime の境界

開発入口は最終 `target/` を checkout に置き、checkout の直上にある Workspace 共通 root の `.lvk/shared/cache/lvk-dev-cargo-build` を中間生成物に使う。Project共有入口がなければ checkout 内に戻す。祖先を探索せず、旧Repository内の共有リンクも使わない。`cargo clean` は共有中間物も削除するため、この入口では禁止する。[入口](../../scripts/dev-cargo.mjs)

コンパイル時は checksum freshness を使うが、build script の file input は mtime の影響を受ける。共有 build-dir は外部 build script や compile 時の source path の安全性を保証しない。稼働中の debug frontend が読む staging source を保持する。[隔離開発と staging](../../deploy/developer/STAGING.md)

server と CLI は同じインスタンス root を使う。直接起動では OS の LVK 用データディレクトリが既定で、Linux は `$XDG_DATA_HOME/lucky-vibe-kanban` または `~/.local/share/lucky-vibe-kanban` を使う。絶対パスの `LVK_INSTANCE_DIR` で指定できる。開発用の分離指定は、別名を介した既定インスタンスとの重なりも拒否する。OS ユーザーのファイル権限はこの設定で変わらない。[root の解決](../../crates/utils/src/instance.rs)・[プラットフォーム別の場所](../../deploy/INSTANCE.md)

`data/` は DB・設定・添付等、`runtime/` は worktree・共有領域・実行記録、`ports/` は接続先の検出に使う。`lvk-mcp` は明示した接続先と資格ファイルを使う。`ports/` から MCP 接続先を推定する旧手順は廃止した。Workspace の子は既定で親の `LVK_INSTANCE_DIR` を継承せず、管理 stdio は [loopback 接続情報](../integrations/remote-access.md#workspace-の-stdio-接続)を受け取る。[データ](../../crates/utils/src/assets.rs)・[ポート検出](../../crates/utils/src/port_file.rs)・[子環境](../../crates/executors/src/env.rs)

ソース開発の watcher は checkout の正規化パスの SHA-256 を使い、`~/.lvk-dev/<hash>` を選ぶ。別の専用 root を使う場合は `LVK_DEV_INSTANCE_DIR` を指定する。親 server の `LVK_INSTANCE_DIR` は引き継がない。既存の共有 dev は保持した明示 root を使う。[watcher の起動](../../scripts/dev-cargo.mjs)・[共有 dev の切替](../../deploy/developer/switch/README.md)

### 既存preview補助の配置

再利用するVite設定は `scripts/ui4-preview.vite.config.mjs` にあり、旧 `.lvk/preview/` から移した。可変のconfig・fixture・Vite cacheは共通rootの `.lvk/local/ui4-preview/` に置く。Viteは設定ファイル自体、local/shared、Git、秘密・DB系ファイルを配信denyに含める。[Vite設定](../../scripts/ui4-preview.vite.config.mjs)

`python3 scripts/ui4-preview.py` はLVKの管理DevServerから使う既存の専用preview launcherである。localの `config.json` に `instance`、`binary_sha256`、`backend_source_revision` が必要で、instanceはpreview配下に収まり既存のfixture DBを持つ必要がある。`target/debug/server` のhashとbackend source差分、fixtureの `bin/codex`・`bin/claude`、localhostの18444/18446が空いていることを検査してから起動する。占有processは停止しない。[launcher](../../scripts/ui4-preview.py)

launcher は preview 専用の instance と認証・接続設定を server と Vite に渡す。終了時は両方の子に停止を求め、各子を最大 8 秒待った後、残る子を終了させる。共有 dev の通常終了で管理中の preview が止まる場合がある。必要な preview は適用後に通常の入口から起動する。[preview の起動と終了](../../scripts/ui4-preview.py)・[共有 dev の起動手順](../../deploy/developer/switch/README.md)

## 共有 dev の分離ビルドと切替

共有 dev は Vite dist と Rust backend を別々にビルド・選択できる。外部 dist の配信と稼働 SHA の読み方は [Web と同期](../architecture/web-and-sync.md#共有-dev-の配信世代と稼働-sha)にある。成果物は [Workspace](../concepts/workspace.md) 共通ルートの `.lvk/local/` に置く。

| mode | ビルドと選択 |
| --- | --- |
| `frontend` | Vite dist を生成する。適用時は稼働中の backend を保持する |
| `backend` | Rust の server・agent-process-host・lvk-mcp・lvk-auto-merge-mcp をビルドする。適用時は現在の frontend 選択を保持する |
| `both`（既定） | 同じ固定 checkout から Rust と Vite dist を生成して一組にする。API や共有型の変更を同時に適用するときに使う |

新規 frontend 成果物はディレクトリを `0700`、通常ファイルと `frontend.json` を `0600` で用意する。backend の実行ファイルは `0700`。旧 mode の frontend を同梱するときは manifest とハッシュを照合し、新規コピーにだけ新しい mode を適用する。切替時に同一 revision の frontend が配備済みなら既存世代を再利用するため、その mode は移行されない。旧成果物が管理 Workspace の削除を妨げた場合は、[物理削除失敗時の手順](workspace-inspection.md#物理削除に失敗したとき)を参照する。[frontend packager](../../deploy/developer/switch/frontend_bundle.py)・[backend bundle](../../deploy/developer/switch/bundle.py)・[配備世代の選択](../../deploy/developer/switch/start.sh)

1. レビュー済みでクリーンな固定 checkout、locked dependencies、指定 toolchain を準備する。`python3 deploy/developer/switch/build.py --source /absolute/pinned-checkout --output /absolute/Workspace/.lvk/local/candidate --mode both --reason "対象 SHA と互換性の判断"` で候補を作る。mode は表に従って選ぶ。成功時に完成候補名へ変更し、失敗した `.pending-*` は診断に使う。[ビルド実装](../../deploy/developer/switch/build.py)
2. operator は隔離試験と DB 互換性を確認し、適用の承認を得て、必要なデータ・設定・旧成果物を保全する。対象の `server.pid`、`launch.json`、`current.json` を把握する。[SQLite の保全と独立復元](server-container.md#整合backupと独立復元)
3. 稼働中の新版 dev へ remote MCP またはメンバー資格の operator stdio で接続し、`self_restart` に server 側の絶対パス `bundle` を渡す。backend と both のどちらも `candidate/backend` を指定する。対象と権限は [Runtime access](../concepts/runtime-access.md#process-と結果)を参照する。旧固定キットの dev には下記の初回移行を使う。[MCP の起動手順](../../deploy/developer/switch/README.md)
4. `accepted: true` は起動処理の受付を表す。組み込みの `start.sh` は `server.pid` のプロセスに TERM を送り、終了を待つ。候補を `releases/` に配置し、同梱 dist があれば一緒に選択する。続いて `launch.json` の環境とポートで server に `exec` する。DB migration は通常の server 起動処理が行う。起動ログは `INSTANCE/server.log` に追記される。[起動スクリプト](../../deploy/developer/switch/start.sh)・[独立した起動処理](../../crates/server/src/remote_mcp/self_restart.rs)
5. 接続が切れた場合は再接続し、通常のログと接続で稼働を確認する。対象の backend と frontend の revision、通常の UI・API・WebSocket・MCP を照合する。frontend のみを変えた場合は PID と backend revision も確認する。

停止中など MCP に接続できない場合はリポジトリの正本を直接使う。対象 dev の `INSTANCE` を指定して `deploy/developer/switch/start.sh --instance "$INSTANCE" --bundle /absolute/candidate/backend` を実行する。`--bundle` を省くと現在の選択で起動する。外部配信を設定済みの dev で frontend のみを適用する場合は `deploy/developer/switch/start.sh --instance "$INSTANCE" --frontend /absolute/candidate/frontend` を使う。`current.json` の frontend が切り替わり、server の PID は維持される。保持済み dist も同じ方法で選択できる。[起動手順](../../deploy/developer/switch/README.md)・[外部 frontend 運用](../../deploy/developer/switch/EXTERNAL_FRONTEND.md)

旧専用エンジンの事前判定・dry-run・切替ロック・receipt・preview 生存保証・自動バックアップと復元は廃止された。通常のファイル操作やプロセス操作が失敗すると、そのエラーが出る。途中まで進んだ場合は operator が PID、ログ、`current.json` と DB の状態を調べ、保全した設定と成果物から手動で復元する。新しい schema を適用済みなら、旧版を起動する前に対応するデータの復元と互換性を隔離環境で確認する。[起動手順と失敗時の扱い](../../deploy/developer/switch/README.md)・[独立復元](server-container.md#整合backupと独立復元)

`build.json` は入力 SHA、判断、コマンド、ビルド時間、実バイナリ hash と補助バイナリの由来を残す。Cargo が再利用した補助バイナリの元コンパイル commit は `original_build_revision` に不明として記録する。[ビルド記録](../../deploy/developer/switch/build.py)

### モデルを含む版への更新

モデル付き backend bundle は固定モデル、Tokenizer、CPU ランタイム、ライセンスを含む。bundle を作る工程で資材と実行ファイルのピンを照合する。`start.sh` はモデル付き bundle を配置し、起動時に `LVK_EMBEDDING_ASSETS_DIR` をその資材に設定する。[bundle の作成](../../deploy/developer/switch/bundle.py)・[起動スクリプト](../../deploy/developer/switch/start.sh)

適用前に旧 release、外部 dist、`launch.json` と `current.json`、移行前の整合 backup を保全する。起動後は通常の接続と索引生成後の MCP 検索 coverage を確認する。復元する場合は、対応する DB・設定・成果物を一緒に戻し、独立復元上で FTS と検索を確認する。[Issue 検索](../concepts/issue-search.md)・[独立復元時の FTS 検査](server-container.md#整合backupと独立復元)

### 初回移行と復旧の境界

旧固定キットが稼働する dev からの初回移行は、旧版の正式な `self_restart` を使う。旧エンジンは既存形式の bundle を受け取り、固定 `launcher.py` から候補の server を起動する。固定キットの差し替えは不要で、以後の起動スクリプトは新版 server の bundle に含まれる。[旧版からの初回適用](../../deploy/developer/switch/README.md#旧-self_restart-から初回適用する)

1. 新しい `self_restart` を含むリビジョンの format 1 backend bundle を用意する。旧エンジンは稼働時の `launch.json` との一致を要求するため、初回移行では設定を保持する。旧 dev で外部配信が無効なら backend 単独を選び、有効なら確認済みの同梱 frontend 付き bundle も選べる。
2. 旧ツールの実行権限を確認し、新規作業を開始しないよう調整する。旧 `self_restart` に `project_id`、server 側の絶対パス `bundle`、新しい `request_id`、`purpose`、`no_new_work: true` を渡す。旧 stdio から呼んだ場合は受付後にその Run を終了する。
3. 通常の接続で新 server の稼働とリビジョンを確認する。次回からは新版の `bundle` だけを渡す。

新版 dev で初めて外部配信を有効にする場合は、`developer-runtime` の backend と同梱 dist を `--mode both` で用意する。起動設定の認証、暗号鍵、instance、port を保持して `launch.json.environment.LVK_DEV_EXTERNAL_FRONTEND` に文字列 `"1"` を設定し、上記の新版 `self_restart` で適用する。通常の接続で配信を確認し、埋め込み版を開いたままのタブはリロードする。[外部配信の初回設定](../../deploy/developer/switch/EXTERNAL_FRONTEND.md)

frontend の復元では保持済み `frontend-releases/OLD_SHA` を `--frontend` に渡す。旧世代 URL を使うタブも同じ dist を参照するため、利用が続く世代と復旧用の世代を保全する。backend の復元では旧版に対応する DB と設定を先に確認する。[保持世代の配信](../architecture/web-and-sync.md#共有-dev-の配信世代と稼働-sha)・[起動手順](../../deploy/developer/switch/README.md)

[start.sh の隔離 smoke](../../deploy/developer/switch/test_start.py) は、旧 server と管理 preview の終了後の起動、旧データの保持、frontend 単独選択時の PID 維持を検証する。実 Auth0 と共有 dev の適用は実環境で別途確認する。

## モバイル向け built preview

built preview は実行中の backend に接続する frontend のビルド結果を確認する。通常の HMR 開発とは別の経路である。[スクリプト](../../scripts/start-web-preview.sh)

1. 既存 backend を起動する。既定の接続先は `127.0.0.1:4021` で、変更する場合は `BACKEND_PORT` を指定する。
2. `pnpm run local-web:preview` を実行する。frontend は既定で port 4030、`HOST=0.0.0.0` で待ち受ける。必要に応じて `FRONTEND_PORT` と `HOST` を指定する。
3. 表示された URL に接続する。出力は `dist-preview` に作られ、Cargo に埋め込む assets とは分かれる。
4. source を変更したらコマンドを停止して再実行し、再ビルドする。HMR はない。

注意: port は 1〜65535 の整数で、frontend と backend に同じ値は使えない。指定した frontend port が使用中なら strict port により起動に失敗する。

## Project key の互換 migration

通常の server 起動は互換 migration を選択する。明示的な保守実行が必要な場合は、認可済みの既存 DB とその保全を確認し、[バックアップと復元](server-container.md) の手順に従う。互換選択の仕組みは [システム境界](../architecture/system.md) を参照する。

1. 対象 DB の正しいパスと操作権限を確認する。ツールに既定の DB 接続先はない。
2. リポジトリ root で `SQLX_OFFLINE=true DATABASE_URL=sqlite:<認可済みの既存DBパス> cargo run -p db --bin migrate_compat` を実行する。成功時は migration が適用され、接続 pool が閉じられる。[実行入口](../../crates/db/src/bin/migrate_compat.rs)
3. エラーの場合は対象と checksum を確認し、履歴を手修正せず原因を調査する。[互換選択](../../crates/db/src/migration_compat.rs)

注意: 互換版の適用後、raw `cargo sqlx migrate run` は元の SQL しか知らず checksum 不一致となる。旧 server も互換 checksum を拒否するため、単純な旧版への切り戻しはサポートされない。`_sqlx_migrations` の手修正で回避しない。[保守資料](../../crates/db/migration_compat/README.md)

## Issue 版と Web Push の移行

`20261204000000` は採用版の UUID と本文・受入記録を保ち、採用版を最大番号にして名前と旧現在版 revision 欄を削除する。`20261204000001` は旧 Push 配送を廃棄し、購読・同意・管理鍵識別子を保持する。[Issue 版の移行](../../crates/db/migrations/20261204000000_number_issue_versions.sql)・[配送の移行](../../crates/db/migrations/20261204000001_web_push_apalis.sql)

1. 共有 dev への適用前に全 writer を止め、主 DB と sidecar、鍵、設定、対応する旧成果物を同じ復元点として保全する。別の停止中 instance に復元できることを確認する。[バックアップと独立復元](server-container.md#整合backupと独立復元)
2. 空 DB と、基点まで適用した代表データを含むコピーに、候補 server の通常起動または `migrate_compat` で移行を適用する。使い捨ての `LVK_INSTANCE_DIR` と HOME・XDG を指定し、継承した保存先・接続設定を外し、待受を loopback にする。`migrate_compat` には隔離先を指す `DATABASE_URL` を明示する。[移行入口](../../crates/db/src/bin/migrate_compat.rs)・[起動入口](../../crates/server/src/main.rs)
3. 台帳で両番号と SQL の checksum が一致し、再起動・再実行で変化しないことを確認する。FK と integrity、採用版の ID、本文と連番、購読・鍵・設定を比較する。切替失敗から旧版へ復帰する場合は、移行前の整合 DB・鍵・設定を対応する旧成果物と一緒に復元する。旧バイナリで移行済み DB を起動しない。

## 廃止スキーマを含むDBの更新検証

通常起動と明示移行は同じ正規の migration 入口を使う。旧 DB では `20261126010000` が退役した Preview、上流 Task、旧 DB ログ、[Arena](../architecture/workflow-runtime.md#旧-arena-の移行) と scheduler を除去する。当時の `20261126020000` は完全重複索引5本を削除して同じキー・照合・順序の UNIQUE 索引を残した。現行スキーマの索引回帰は存続テーブルの4組を比較する。`20261126030000` は [Run 観測](../concepts/kanban-board.md#canonical-イベントからの取得)用の部分索引を追加する。[退役](../../crates/db/migrations/20261126010000_retire_upstream_schema.sql)・[重複索引](../../crates/db/migrations/20261126020000_remove_duplicate_indexes.sql)・[観測索引](../../crates/db/migrations/20261126030000_board_run_observation_indexes.sql)

退役移行は外部キーで参照される表の必要な列だけを置き換え、参照元のない `node_executions` を再構築する。SQLite では表の削除で CASCADE と SET NULL が働くため、参照される表を残すことが有効データを守る。SQLx は外部キーの整合を確認した変更と適用台帳を同じトランザクションで確定する。[退役 SQL](../../crates/db/migrations/20261126010000_retire_upstream_schema.sql)・[台帳失敗の回帰](../../crates/db/tests/retire_upstream_schema.rs)

旧 upstream スキーマだけを検証する `verify_snapshot.py` は、固定 Workflow の表が残る当時の移行範囲を前提とする。旧手順を再現するには `20261210000000` より前の対応する migrator を使う。[比較対象リストと行指紋](../../tests/schema-retirement/verify_snapshot.py)

1. 対応する `migrate_compat` をビルドし、認可済みの整合バックアップを隔離先に用意する。入力は退役移行 `20261126010000` の直前（`20261125110000`）までの移行が適用済みのスナップショットとし、そのコピーのパスを渡す。検証器は入力の適用台帳全体を移行後の `20261126010000` 未満の台帳と照合する。[台帳の照合](../../tests/schema-retirement/verify_snapshot.py)
2. `python3 tests/schema-retirement/verify_snapshot.py --snapshot <隔離snapshot> --directory <空の隔離先> --migrator target/debug/migrate_compat` を実行する。スクリプトは snapshot のコピーと新規 DB の両方を移行し、schema・現行行の指紋・台帳・FK・整合性を照合する。
3. `node scripts/dev-cargo.mjs test -p db --test retire_upstream_schema --test duplicate_indexes` で、台帳書込失敗後のロールバックと再適用、UNIQUE、FK と索引の利用を確認する。失敗時は旧版と一致するバックアップを保全し、適用済み台帳を手編集する前提で進めない。

注意

- 行指紋の比較には `status` が含まれる。入力に `awaiting_arena` があると、[規定どおりの `failed` への変換](../architecture/workflow-runtime.md#旧-arena-の移行)でも `current data changed: <テーブル名>` で検証器が失敗する。このメッセージだけではデータ破損を判定できない。隔離コピーの移行前後で、期待した状態変換とそれ以外の差分を確認する。[行指紋の照合](../../tests/schema-retirement/verify_snapshot.py)

### 固定 Workflow を含む DB の切替検証

`20261210000000` の対象と切替条件は [固定 Workflow の退役](../architecture/workflow-runtime.md#切替条件と保全) を参照する。

1. 保存済み公開と旧 writer の収束を旧版で照合し、現用 DB と対応する旧成果物の整合バックアップを作る。作業時は [バックアップと独立復元](server-container.md#整合backupと独立復元) の境界を守る。
2. 直前の移行まで適用された代表データの隔離コピーと空 DB で、同じ候補の migrator を使う。FK と integrity、専用15表の消滅、通常履歴と公開記録、空 DB とアップグレード後の schema を比較する。切替条件の拒否時は旧版の所有者と公開状態を調べる。
3. `node scripts/dev-cargo.mjs test -p db --test project_transfer workflow_retirement_preserves_project_package_and_publication` で、未収束の旧 writer と公開状態の拒否、終端結果・移送内容・公開記録の保持を確認する。[移送回帰](../../crates/db/tests/project_transfer.rs)

これらの fixture は隔離データを検査する。実インスタンスの切替や長期負荷は別の確認を要する。

### 保存フィルター廃止を含む版への更新

保存フィルターの旧方式は、Project の共有条件で絞った Issue を専用 Run で評価していた。現在は [Issue 検索](../concepts/issue-search.md)と、上位AI が選出した集合の[カンバングラフ](../concepts/kanban-graph.md)リンクを使う。前進移行 `20261201000000` は定義・操作レシート・評価キャッシュの 3 表と付随索引を除去する。Workspace・Session・Run 履歴や評価ディレクトリはこの移行の範囲外である。[廃止 SQL](../../crates/db/migrations/20261201000000_remove_saved_filters.sql)・[旧スキーマ](../../crates/db/migrations/20261123000000_saved_filters.sql)・[採用時の意図](../../docs/changes/2026-12-01-LOCAL-555-e9c9c35d.md)

1. 旧スキーマの読み取り専用接続で、全 Project の `saved_filters`、`saved_filter_requests`、`saved_filter_semantic_cache` の件数を確認する。キャッシュは定義の ID に結合して Project を求め、`json_type(state_json, '$.pending') = 'object'` で旧評価予約を集計する。評価 Workspace の `container_ref` と Session・Run の状態を照合して稼働評価がないことを確認する。残存データがあれば所有者と保全方法を決める。
2. `$LVK_INSTANCE_DIR/data/saved-filter-evaluations` の直下をリンクを辿らずに調べ、Workspace ID・履歴と照合する。稼働処理の終了と履歴・ファイルの保全を確認してから、別途退役を判断する。
3. 書き込み停止後の移行前 DB を元 DB と同等の権限で保護し、隔離した復元先で整合性と対応する旧版からの読取りを確認する。新候補への移行と復帰をこのコピーで検証する。旧版への復帰には照合済みの移行前バックアップを使う。移行後の適用台帳には旧バイナリが持たない版が含まれる。[整合 backup と独立復元](server-container.md#整合backupと独立復元)
4. 合成データでの回帰には `node scripts/dev-cargo.mjs test -p db --lib migration_compat` を使う。廃止前の 3 表に行を入れ、移行後にそれらが消えること、Issue・タグ・関係などの行と FTS 結果の保持、外部キー・整合性、再適用を検査する。[移行テスト](../../crates/db/src/migration_compat.rs)

隔離 fixture は実インスタンスの保存データや旧評価の状態を証明しない。既知の旧開発 seed の移行チェックサム不一致から独立して検証するため、fixture は正規移行で初期化した一時 DB を使う。

## SQLite と SQLx の更新・互換性検証

未適用の Workspace 差分統計 `20261206000001` は、実開始済みで終了記録が揃っていない対話用 Run を候補に戻す。続く `20261207000000` は MCP receipt の Project を任意にし、元 principal・request ID と保存結果を保持する。更新前の適用台帳を確認し、両移行の順序、既存行・receipt と外部キーの整合を隔離コピーで照合する。旧版への切戻しには対応する移行前 backup が必要であり、移行後の新規書込みの復旧は別途扱う。[差分統計](../../crates/db/migrations/20261206000001_workspace_diff_stats.sql)・[receipt](../../crates/db/migrations/20261207000000_unassigned_workspace_receipts.sql)

LOCAL-495 は SQLite 自体を更新するため、SQLx 0.9.1 と libsqlite3-sys 0.40.0 を [Cargo.lock](../../Cargo.lock) に固定した。サーバーが使用する同梱 SQLite の期待値は 3.54.1 で、FTS5・preupdate hook・unlock notify は [runtime 試験](../../crates/db/tests/sqlite_runtime.rs)で検査する。検索機能や WAL 化はこの変更に含めない。[SQLite の検証入口](../../crates/db/tests/sqlite_runtime.rs)

Rust は `nightly-2026-03-06`、CI の sqlx-cli は 0.9.1 を使う。依存を更新する際は [toolchain](../../rust-toolchain.toml)、[Dockerfile](../../Dockerfile)を一組として確認する。SQL query metadata は `pnpm run prepare-db` で生成し、`pnpm run prepare-db:check` で照合する。既存の metadata を手で調整して型差分を隠さない。

SQLx 0.9 の動的 SQL は、識別子の allowlist・引用と値の bind を維持して `AssertSqlSafe` を適用する。この型は入力を自動的に無害化する仕組みではない。[動的 query](../../crates/db/src/models/design_note_read.rs)を変更するときも、SQL の生成元を確認する。migration の API 追従は埋め込み SQL と LF/CRLF の既知 checksum を選択する既存境界を維持する。[互換 migration](../../crates/db/src/migration_compat.rs)

LOCAL-495時点ではDELETE journalと既存通知hookを維持した。その後のLOCAL-497で、[DBService](../../crates/db/src/lib.rs)の主DB接続はWAL・`synchronous=FULL`へ移り、busy timeoutは5秒を維持する。通常・migration用・after-connect付きpoolを[runtime試験](../../crates/db/tests/sqlite_runtime.rs)で検査する。UI通知は[commit後の再読取](../architecture/web-and-sync.md#commit後のui投影とsse)へ置換した。

次の旧新比較driverはLOCAL-495の同一schema比較を前提とし、全行とmigration receiptの完全一致を要求する。後続migrationを含む候補にはそのまま適用できない。WALをDELETEへ戻すだけでschema互換にはならず、旧版復帰は切替前backupの独立復元で確認する。[driverの前提](../../tests/sqlite-upgrade/run.py)・[WAL復元条件](server-container.md#sqlite-walの配置と復元条件)

旧版と新版の実 DBService を比較する場合は、稼働 DB ではなく次の隔離 fixture を使う。[fixture 手順](../../tests/sqlite-upgrade/README.md)

1. 旧版・新版の固定 checkout に `tests/sqlite-upgrade/sqlite_upgrade_fixture.rs` を一時的に `crates/db/tests/` へコピーし、それぞれの toolchain で `node scripts/dev-cargo.mjs test -p db --test sqlite_upgrade_fixture --no-run` を実行する。
2. 生成した二つの実行ファイルを指定し、`python3 -B tests/sqlite-upgrade/run.py --old /absolute/old-test --new /absolute/new-test` を実行する。driver の期待版は旧3.46.0・新3.54.1であり、任意の旧版を受け付ける汎用ツールではない。
3. driver の結果、実行ファイル hash と対象 SHA を保存する。旧→新→旧の読み書き、全テーブルと migration receipt、integrity/FK、双方向 Project export/import、Python SQLite Backup API による独立 DELETE 形式の backup と復元後の再接続を確認する。Project import は ID を再割当てし、`extension_metadata` を除外する既存契約に従う。
4. 一時コピーした Rust fixture を削除する。driver は一時 instance と package を終了時に掃除する。失敗時は出力を保持し、実 DB の migration 履歴を手修正して試験を通さない。

注意: fixture の存在は実行成功の証明ではない。小規模な代表データの互換性は、全 production データ、添付実体、将来の schema・SQLite 機能や拡張、Docker 配布、実機切替を保証しない。Python の SQLite とサーバーにリンクされた SQLite は別である。配備と rollback は [サーバー配置と復元](server-container.md)の整合 backup と版対応の確認に従う。

### WAL・commit後通知・SSEの回帰

稼働DBを使わず、上記のCargo test入口で使い捨てinstanceを作る。DB設定とengineの回帰は `node scripts/dev-cargo.mjs test -p db --test sqlite_runtime`、checkpoint・process crash・Python Backup APIの独立DELETE復元は `node scripts/dev-cargo.mjs test -p db --test wal_recovery` で確認する。[runtime](../../crates/db/tests/sqlite_runtime.rs)・[復元fixture](../../crates/db/tests/wal_recovery.rs)

`node scripts/dev-cargo.mjs test -p db ui_changes::tests` はpool分離、commit拒否、呼出元取消とDML rollbackを扱う。`node scripts/dev-cargo.mjs test -p services services::events` はDELETE/WAL両方の実モデル書込み、cascade、通知集約、SSE初期read前後の削除、再接続と読取失敗回復を扱う。[通知fixture](../../crates/db/src/ui_changes.rs)・[commit fixture](../../crates/services/src/services/events/commit_tests.rs)・[SSE fixture](../../crates/services/src/services/events/sse_tests.rs)

標準 `backend:test` はこれらを含む。既定ignoredの隔離実機専用試験は実行されないため、suite成功と未実施を区別する。小規模DELETE/WAL比較は本番throughputや電源断耐久性、実Docker volume、外部SSE clientの受入を保証しない。

## 開発用 Cargo の用途選択

開発入口の `--purpose` は subcommand より前に置く。既定の `preview` は最適化なしの開発ビルド、`dev` は最適化した開発 server、`stable` は配布向け profile の確認に使う。例えば `node scripts/dev-cargo.mjs --purpose dev build` とする。`dev` と `stable` は compile 操作に release profile を使う。[入口](../../scripts/dev-cargo.mjs)

注意: `--release`、`-r`、`--profile` を直接指定できない。`CARGO_INCREMENTAL`、`CARGO_BUILD_INCREMENTAL`、設定済み `build.incremental` も値にかかわらず拒否される。競合設定を解除して入口を使うか、別の設定を維持する場合は意図的に raw Cargo を使う。

### server の再コンパイルとビルド識別子

server の build script は checkout と明示されたビルド識別子、frontend の `dist` を入力として追跡する。同じ checkout で入力が同じなら Cargo の鮮度判定が働く。作業ツリーの `.env` 読み込みと毎回の再コンパイル用の目印は廃止された。[build script](../../crates/server/build.rs)・[開発入口](../../scripts/dev-cargo.mjs)

隔離 instance の正式ビルドは対象 revision と dirty 状態を明示し、記録した `build.json` とバイナリを対応づける。直接 Cargo を使うと Git の情報は build script の実行時に取得される。Cargo が同じ成果物を再利用すると、表示される Git revision や dirty 状態が以前の値のままになる場合がある。[隔離ビルドの識別情報](../../deploy/developer/STAGING.md)・[識別子の解決](../../crates/server/build_metadata.rs)

開発入口は `dist` が無いとき、Cargo が入力の時刻を記録する前に仮の HTML を配置する。埋め込まれた実アセットを確認するときは、先に `pnpm --dir packages/local-web run build` を実行する。Docker の配布ビルドは frontend stage で生成した `dist` を使う。[仮 HTML の配置](../../scripts/dev-cargo.mjs)・[配布ビルド](../../Dockerfile)

`node --test scripts/dev-cargo-freshness.test.mjs` は、共有 cache で checkout を A → B → A と切り替えた時のアセット、同一入力での `Fresh server`、明示 revision の変更と `dist` の更新を小さな fixture で確認する。実配布イメージの起動は[コンテナの検証](server-container.md#配布用イメージのビルド入力)を参照する。[回帰テスト](../../scripts/dev-cargo-freshness.test.mjs)

試験の記録や fixture は対象の動作を検証するもので、実機・実 provider・配備環境の成功を保証しない。
