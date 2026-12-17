# LOCAL-795 第2版 rev.3 の検証記録

対象は Linux 上の Phase 2。仕様の版 ID は `11d6c90e-2115-4989-9d72-80d611fddcbc`。以下は開発時の確認結果で、正式な受入判断は別途行う。

## rev.3 の対象回帰試験

独立レビュー Run `96a9788b-ec83-4e2d-8ae0-b80bc57fbebe` の合意済み4件を確認した。Linux の隔離環境で Worker 6件、サーバー14件、Codex 利用枠モデル7件、ブラウザ試験2本が成功した。フロントエンドの型検査と lint も成功した。

| 指摘 | 確認した結果 |
| --- | --- |
| ② MCP の指示 | 署名認証済みの模擬 Worker から `list_models` と `get_provider_usage` に最上位の `pre_call_instructions` と `post_call_instructions` を返した。Main の設定が空なら両キーはなく、設定時は説明に Main の事前指示、結果に Main の事後指示だけが入った。テキストと構造化結果は一致し、入れ子の同名キーと `untrusted` を維持した。 |
| ③ 通信番号 | 登録直後と接続中の両方で、チャレンジ前に双方の版と更新案内を返し、Main のログに不一致を記録した。前後のホスト一覧は同じで警告欄はなく、現接続の Bearer は有効だった。 |
| ⑤ WSS 上限 | エスケープとマルチバイト文字を含む JSON 全体が 1 MiB なら送信し、1 バイト超過で同じ ID の `unavailable` を返した。実 Worker と模擬 CLI でモデル照会を保留中に利用枠応答を上限超過させ、利用枠だけが失敗し、モデル取得成功後も接続 ID が変わらなかった。 |
| ⑥ Codex 利用枠 | API を模擬し、実行ホスト画面で `result.status = unavailable` は「取得不可」、古い観測は「期限切れ」となり旧残量を表示しないことを確認した。共通の利用枠表示でも取得失敗と期限切れを区別した。試験用の翻訳初期化順の不備は製品変更前にも再現し、試験側を修正して再実行した。 |

リポジトリ直下で次を実行する。前提は下記 rev.2 の再現手順と同じ。

```sh
node scripts/dev-cargo.mjs test -p execution-host --bin lvk-worker --test worker
node scripts/dev-cargo.mjs build --bin lvk-worker
LVK_TEST_WORKER="$PWD/target/debug/lvk-worker" node scripts/dev-cargo.mjs test -p server --lib -- execution_hosts interaction_settings --include-ignored
node --test tests/codex-quota/model.test.mjs
node tests/execution-hosts/browser.mjs
node tests/codex-quota/browser.mjs
pnpm run ui:check && pnpm run web-core:check && pnpm run local-web:check
pnpm run ui:lint && pnpm run local-web:lint
```

①の管理者判定は受付時のまま、④の数値検査も変更していない。Codex の使用率101%を UI が残量に換算しないことはモデル試験で確認した。権限変更との競合と MCP での101%の受け渡しは今回再現していない。実プロバイダー、外部 IdP、実 Main からブラウザまでの通し試験、全ワークスペース試験は今回未実施。

## rev.2 の結果（以下は前回の記録）

以下の件数と確認内容は rev.2 時点のもの。数値検査の記載は実際の試験範囲に修正した。

2026-12-17 の最終確認で対象の Rust 試験は93件成功した。内訳は共有計測と Worker が22件、サーバーが30件、アクセス制御が24件、CLI 関連が17件。実プロバイダーへの照会1件を除外した。下記 D の9件のモデル試験とブラウザ試験はすべて成功した。Rust ワークスペースの全テストは実施していない。

バックエンドの型検査、SQLx の再生成と検査、生成型の照合、フロントエンドの型検査・lint・翻訳検査・ビルド、変更した Rust の書式検査、`git diff --check` は成功した。追加の全体検査で残った問題は末尾に記載する。

## 再現手順

リポジトリ直下で実行する。指定の Rust ツールチェーン、Node.js、pnpm、Python 3、OpenSSL、Playwright の Chromium が必要。依存関係は `pnpm install --frozen-lockfile` で用意する。テストごとに専用のインスタンスを使う。実アカウントや稼働中の Main は不要。

```sh
# A  共有計測、Worker、停止後の更新
node scripts/dev-cargo.mjs test -p execution-host -- --include-ignored

# B  登録・認証・HTTPS 受付・競合、Web と MCP、実 Worker 2台
pnpm --dir packages/local-web run build
node scripts/dev-cargo.mjs build --bin server --bin lvk-worker
LVK_TEST_WORKER="$PWD/target/debug/lvk-worker" node scripts/dev-cargo.mjs test -p server --lib -- \
  execution_hosts resource_observation provider_usage plugin_tool_catalog \
  auth0_jwt_access_layer_reaches_real_mcp_tools model_catalog_uses_neutral \
  model_tools_share_catalog executor_config --include-ignored --skip claude_catalog_fixture
node scripts/dev-cargo.mjs test -p server-access --lib

# C  CLI アダプタと既定プロファイル
node scripts/dev-cargo.mjs test -p executors --lib -- \
  host_query next_run_defaults_tests executors::claude::auth::tests account_usage_tests

# D  ブラウザ、実 Main との結合
node --test tests/resource-observation/model.test.mjs
node tests/host-pet/browser.mjs
node tests/execution-hosts/browser.mjs
node tests/execution-hosts/live.mjs
```

B の `claude_catalog_fixture` は親テストから環境を用意して呼ぶ子プロセス専用。B の HTTPS は一時証明書を用いたループバック上の TLS と、テストビルド限定のハンドラー・模擬割当で検証する。受け付けた要求をハンドラー内で待機させ、状態変更後に同じ要求が正常終了し、新規要求の可否だけが変わることを見る。D の `browser.mjs` は API を模擬する。`live.mjs` は一時ディレクトリに実 Main と Worker を起動し、ブラウザはループバックの Main へ、Worker はテスト用 TLS 終端経由で接続する。

## 受入条件別の確認

1. **登録と共有（A・B・D）**　未登録の一覧は Main のみ。管理者が発行したトークンの期限は発行時刻から600秒で、DB の値は SHA-256 ダイジェスト。2接続の SQLite で同時消費の成功は1件。再使用・期限切れ・重複鍵を拒否し、登録失敗時は消費をロールバックした。メンバーは閲覧でき、発行・失効・管理者用の利用枠照会は拒否された。実 Worker 2台の ID とフィンガープリントを照合。秘密鍵は各 Worker の `$LVK_INSTANCE_DIR/data/worker/identity.json` に置き、親ディレクトリ0700・ファイル0600と権限緩和時の拒否を確認した。同じ OS ユーザー内の隔離は対象外。
2. **WSS と HTTPS（A・B・D）**　両経路で証明書の信頼・接続先名を検査。別実装で用途文字列、通信番号の4バイトビッグエンディアン、Host ID の16バイト、チャレンジ32バイトの署名を検証した。別鍵・改ざん・再使用・認証未完了・通信番号違いで現接続を維持。99回目までA、100〜199回目はA/B、200回目はB/Cのみ。重複・古い報告・時間経過で世代が進まず、Worker が最新値を送ることを確認した。別ホスト、Workspace・割当世代・Run・Attempt・操作の不一致、資格情報の流用は拒否。明示切断・タイムアウト・置換・失効で旧2世代は使えず、世代交代を含め受付済み要求は完了した。失効処理中にブラウザ側の処理を破棄し、署名応答と新規 HTTPS 受付を競合させても失効を維持した。実ファイルの転送・再開は対象外。
3. **Heartbeat と資源（A・B・D）**　初回と30秒ごとの送信・ACK、双方向の90秒境界を仮想時刻で確認。計測失敗時は不明値を送信し、重複・古い番号で期限を延ばさない。SQLite の preupdate hook で200回の報告と重複・古い報告による行変更は0件。Linux 実測と模擬カウンタ、最終値の過去表示、Main 再起動後の未観測を確認した。異なる物理機やすべての cgroup 構成では未検証。
4. **切断時の独立性（A・B）**　切断時に保留中の照会を解放し、オフライン中は新規照会を拒否。再接続後は明示的な新規照会だけが届いた。旧接続の署名・応答・Heartbeat・切断通知を遅らせても現接続は維持され、他の Worker と Main は利用できた。実ネットワークの長時間断や NAT 機器を通す試験は未実施。
5. **Agent 情報（B・C・D）**　2台の CLI 呼び出し記録で接続・Heartbeat・通常一覧時の起動は0件。指定先のみを照会し、未導入・未認証・非対応・取得失敗・認証済みを区別した。旧版を模した応答、利用枠失敗後のモデル・認証照会、Claude Code の `get_usage` と `skip_behaviors=true` を確認。テスト用の秘密値や生出力を結果に含めない。実サービスの最新 CLI と実契約の利用枠は未確認。共通アダプタの版制約撤去は LOCAL-796 に残す。
6. **UI と Remote MCP（B・D）**　日英・明暗・モバイルとデスクトップで管理者警告、登録・照会・失効、HTML を含む文字列のテキスト表示を確認。制御文字と長すぎる文字列を拒否し、通常の文字列を保持した。資源観測では CPU 使用率101%と負の `memory_total_bytes` を拒否し、CPU 使用率100%を許可した。数値全般の項目別範囲検査は行っていない。MCP は `list_execution_hosts` の一覧と単一対象照会、対象なしの状態照会拒否、Worker 由来の `content_trust: "untrusted"` を検査。`list_models` と `get_provider_usage` は Worker 指定、Main 指定、対象省略を比較した。利用枠の認可・既存 Session の解決・Worker と Session の併用拒否を確認。`get_resource_observation` は追加引数を拒否し Main を即時計測した。外部 IdP や公開 MCP サービスには接続していない。
7. **互換性と更新（A・B）**　異なる製品版の相手と通信番号一致時は接続し、不一致時は双方の版と更新案内を表示して拒否。Worker を停止して別 inode の実行ファイルに差し替え、同じ Host ID・鍵・作業ディレクトリ内のファイルを保ったまま再認証した。差し替えは同一ビルドで実施し、別リリース間の実更新や無停止更新は未確認。
8. **記録とログ（A・B・D）**　登録、認証成功・失敗、接続置換、登録失効のイベントを捕捉。既知の登録トークン・各世代の Bearer・秘密鍵を検査対象の出力に含めないことを確認した。外部のプロキシやログ収集サービスの設定は検査していない。ファイル転送・リモート Run・stdio 中継を試験の前提にしていない。

## 試験中に修正した点と残る制約

- ローカル認証で一般 API が Bearer を無視して管理者として処理できたため、保護された一般 API で Bearer を拒否した。D の実 Main で401を確認した。
- 実行ホストを MCP に渡す経路をランタイム設定と分離した。実行ホスト一覧が使える場合も、無効にしたランタイム設定は引き続き取得できない。B の JWT 試験で確認した。
- ログ捕捉を子プロセスに隔離し、実測を必要とする試験同士が計測枠を奪わないようにした。試験用 HOME とインスタンスも分離し、Main の既存の利用枠照会間隔を守って再試験した。接続・認証の5試験は独立した一時ディレクトリで5回繰り返し、全25回成功した。
- `pnpm run backend:lint` は変更対象外の既存 Clippy 指摘で失敗した。対象パッケージに絞っても既存の `merge_read.rs`、`usage_read.rs` などで指摘が残る。`node scripts/check-unused-i18n-keys.mjs` の未使用キーは変更前からある `common.integrationPanel.notScheduled` の1件だった。
- 追加の `node tests/resource-observation/full-app.mjs` は現行の英語ログイン画面に日本語ラベルを期待し、ラベルを一時的に合わせると Basic 認証と資源 API は通ったが、旧ヘッダーの `resource-summary` を見つけられなかった。旧試験は変更せず、D の実アプリで未登録時の現行 `environment-metrics` の表示を確認した。旧試験固有の画面遷移やバックグラウンド時のポーリングは今回未確認。
