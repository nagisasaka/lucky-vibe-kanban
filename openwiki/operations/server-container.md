---
type: operation
title: サーバー配置と復元
description: HTTPS 配置、永続化、バックアップと復元。
tags: [server, docker, backup, recovery]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T09:57:16.058Z
sources:
  - id: openwiki-source-b28e4ff9d0efb53d7fe91df4
    resource: repo://.github/workflows/publish-server.yml
  - id: openwiki-source-8037e2358a2c4f9b2c722a11
    resource: repo://AGENTS.md
  - id: openwiki-source-45b0f52ad2567c2d51cd9271
    resource: repo://assets/issue-embedding.json
  - id: openwiki-source-2a4953612d25c7be2b4903e6
    resource: repo://crates/db/migrations/20261127000000_issue_search_fts.sql
  - id: openwiki-source-facfb5f5d170cc73c12e1e1d
    resource: repo://crates/db/tests/wal_recovery.rs
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-deff5e2ff51a6dd28b3276e6
    resource: repo://crates/server/src/issue_embedding/model.rs
  - id: openwiki-source-a13fe4db1eee073d0a7e2c4d
    resource: repo://crates/server/src/main.rs
  - id: openwiki-source-ecab3f77a6fc6483a134391f
    resource: repo://crates/server/src/remote_mcp/issue_search.rs
  - id: openwiki-source-9f045353c7181629a52b5199
    resource: repo://crates/server/src/routes/web_push/vapid.rs
  - id: openwiki-source-c82a14245c57e427b0a0b226
    resource: repo://crates/server/src/routes/web_push/worker.rs
  - id: openwiki-source-f771a8041ae618a5a49437b9
    resource: repo://deploy/developer/STAGING.md
  - id: openwiki-source-417b2b5ecb26c89c1b06df88
    resource: repo://deploy/developer/switch/README.md
  - id: openwiki-source-2758bb34326b1b28e1aa7e73
    resource: repo://deploy/developer/switch/start.sh
  - id: openwiki-source-353b77936aed6c3d486f5cb9
    resource: repo://deploy/developer/updater.py
  - id: openwiki-source-72c47715f7c5cb04796dd198
    resource: repo://deploy/INSTANCE.md
  - id: openwiki-source-83ada096aaf457a8ce0ab3cb
    resource: repo://deploy/server/bundle-source.sh
  - id: openwiki-source-394060232279d0ae0be019c2
    resource: repo://deploy/server/compose.acme.yaml
  - id: openwiki-source-ffb1a00d9048c7ef4369674b
    resource: repo://deploy/server/compose.local.yaml
  - id: openwiki-source-df6b7819295f53fc2381f23d
    resource: repo://deploy/server/compose.yaml
  - id: openwiki-source-7eeb41f97998d7d70a039f45
    resource: repo://deploy/server/fetch-issue-embedding.py
  - id: openwiki-source-b62c808fd8e21e00434e716d
    resource: repo://deploy/server/ffmpeg-smoke.sh
  - id: openwiki-source-62c18d078e22dc3ceaf8bd8e
    resource: repo://deploy/server/FFMPEG.md
  - id: openwiki-source-89d0fb22262f0a0ac1df7d1e
    resource: repo://deploy/server/server.mjs
  - id: openwiki-source-242397ee8799952aff2294c4
    resource: repo://deploy/SQLITE.md
  - id: openwiki-source-bb1ebe868e35e9e500714501
    resource: repo://Dockerfile
  - id: openwiki-source-23775c3de52f3ab95a13cb8b
    resource: repo://README.md
generated: { by: "codex", at: "2026-12-17T09:57:16.058Z" }
---

# サーバーコンテナー運用

標準 server image は local LVK、agent と nginx をサーバーで動かし、browser に HTTPS を提供する。認証は利用者ごとの OS 隔離ではなく、agent と server は同じ実行 user を使う。read-only secret mount は上書きを防ぐが同じ user による読取を防がない。[操作の段階](../quickstart.md#操作の段階)を区別する。[Dockerfile](../../Dockerfile)・[Compose](../../deploy/server/compose.yaml)

| 作業 | 入口 |
| --- | --- |
| 新規配置 | 下の公開配置と証明書の手順、続いて初回認証 |
| 既存の更新 | 停止時に採った整合バックアップと候補の版を確認 |
| 認証が閉鎖された | [認証回復](../concepts/server-access.md#閉鎖と回復) |
| 新版から復帰する | 独立復元で旧版とデータの対応を検証 |

## 公開配置と永続化

versioned image、`LVK_HOST`、証明書と鍵を用意し、配置 directory の Compose と secrets を使う。Compose は host 443 を nginx 8443 に公開し、起動前に証明書と設定を検査する。初回はロックされた状態から [server access の初期設定](../concepts/server-access.md) を行う。health が正常でも認証設定や agent 実行成功の証明ではない。[Compose](../../deploy/server/compose.yaml)・[起動](../../deploy/server/server.mjs)

配置 directory で `LVK_IMAGE` に版固定 image、`LVK_HOST` と `LVK_PUBLIC_URL` に公開先を設定し、`secrets` に対応する証明書と鍵を用意する。Compose project と既存 volume を確認し、`docker compose up -d` で起動する。`docker compose ps` と logs、HTTPS を確認してから初回認証へ進む。設定や証明書に問題があれば修正して再確認し、空 volume で代用しない。

同じインスタンス DB につき稼働する LVK Server は1つとする。更新や切替では旧サービスを停止し、対応する Server プロセスの終了を確認してから同じ DB で起動する。終了を確認できない間は起動を待つ。二重起動の自動検出は保証されない。同じ Server の並行要求、複数の Agent Process Host、別 DB の独立インスタンスはこの前提と両立する。[開発規約](../../AGENTS.md#1-development-policy)・[起動時の制御回復](../architecture/agent-runtime.md#再起動時の入口)

標準の公開 Compose と loopback Compose は `LVK_INSTANCE_DIR=/lvk` を設定する。稼働面を切り替える場合は同じ Compose project と volume を指定し、先に旧サービスを停止する。コンテナー実行ユーザーは UID/GID 10001 で、`/lvk` と `/lvk/data` はそのユーザーが最初から書き込めるよう image に用意される。既存 volume や bind mount を使う場合は実際の所有者を確認する。[公開 Compose](../../deploy/server/compose.yaml)・[loopback Compose](../../deploy/server/compose.local.yaml)・[image の所有権](../../Dockerfile)

| named volume | コンテナーの配置と用途 |
| --- | --- |
| `instance` | `/lvk`。DB・設定・アクセス状態を `data/`、管理 worktree と Project 共有を `runtime/`、接続先を `ports/` に持つ |
| `home` | `/home/appuser`。provider の認証、設定とセッション |
| `repos` | `/repos`。登録する元 Repository |
| `work` | `/var/tmp`。旧配置で保持する worktree、開発 staging や一時領域 |

旧レイアウトから切り替えるときは、停止とバックアップを行い、DB・認証・必要な runtime の保全と旧 worktree の絶対パスの扱いを確認する。[手動切替手順](../../deploy/INSTANCE.md#manual-cutover-from-a-pre-instance-layout) に従い、起動後に既存履歴、認証、原本、Project 共有と新規 worktree を確認する。標準の host updater は書込み可能な `/lvk` named volume を前提とする。設定や volume が旧レイアウトの場合は、先に手動切替を完了する。失敗時は対応する旧 image、設定、volume とデータの組を隔離環境で復元してから再開する。[updater の配置検査](../../deploy/developer/updater.py)

### TLS 証明書の準備と更新

- 持ち込み証明書は `secrets/tls/fullchain.pem` と `secrets/tls/privkey.pem` に配置し、コンテナーの実行ユーザーが読める権限にする。証明書は `LVK_HOST` と構成済み preview ホストを覆い、鍵と一致する必要がある。
- 自動取得を使う場合は同じ配置に `compose.acme.yaml`、`acme.py` と `secrets/tls/` を準備する。ACME の条件と規約を確認して `LVK_ACME_AGREE_TOS=yes` を設定し、必要なら `LVK_ACME_EMAIL` を指定する。検証用 HTTP 80 と HTTPS 443 の到達性を確認し、`docker compose -f compose.yaml -f compose.acme.yaml up -d` を使う。証明書サービスの health を待って LVK が起動する。以後の Compose 操作にも同じファイル指定を使う。
- 更新後は HTTPS で現在の証明書を確認する。サーバーは更新した証明書と鍵を検査して nginx に反映し、バックエンドや Agent を再起動せずに適用する。期限切れ・鍵の不一致・検証失敗時は、既存の対応する組を保全したうえで発行と配備のログを確認する。[ACME Compose](../../deploy/server/compose.acme.yaml)・[発行と更新](../../deploy/server/acme.py)・[検査と再読込](../../deploy/server/server.mjs)

## 配布用イメージのビルド入力

配布 CI は `server` target に完全な Git revision、build kind、release tag と dirty 状態をビルド引数として渡す。frontend stage で固定依存から生成した `dist` を server に組み込む。旧 PostHog・Sentry 用の引数と環境変数は撤去され、OpenWiki 用の送信抑止は引き続きイメージに設定する。[配布 CI](../../.github/workflows/publish-server.yml)・[Dockerfile](../../Dockerfile)

`bundled-source` stage は同じ完全 SHA を公開リポジトリから取得し、全祖先を持つ checkout を `/opt/lvk/source` に組み込む。隔離でイメージを確認する前に、対象 SHA とその履歴を公開元から取得できることを確認する。対象が取得できない場合は正規ビルドがそこで失敗する。公開なしで検査する際は、[開発と検証](development.md#server-の再コンパイルとビルド識別子)にあるネイティブの確認範囲と、コンテナーでの起動・health の結果を別々に記録する。[ソース取得処理](../../deploy/server/bundle-source.sh)・[コンテナーの health](../../deploy/server/healthcheck.mjs)

配布イメージは通常 stdio の `lvk-mcp` と、自動マージ専用の `lvk-auto-merge-mcp` を含む。接続と資格の違いは[外部アクセス](../integrations/remote-access.md#workspace-の-stdio-接続)を参照する。[イメージ定義](../../Dockerfile)

## glibc malloc のしきい値

`runtime-base` は `GLIBC_TUNABLES=glibc.malloc.mmap_threshold=262144:glibc.malloc.trim_threshold=4194304` を設定する。大きな一時割り当ての解放後に動的しきい値が上がり、メモリが arena に残りやすくなるのを抑えるため、mmap を 256 KiB、trim を 4 MiB に固定する。[Dockerfile](../../Dockerfile)

この既定値は `runtime`、`server-tools`、`server-browser`、`server` に継承される。frontend と Rust のビルドステージは別のベースから始まる。配置ごとに値を変える場合は、Compose の `services.lvk.environment` に `GLIBC_TUNABLES` の値全体を指定する。[ステージ定義](../../Dockerfile)・[公開 Compose](../../deploy/server/compose.yaml)

## 配布イメージの SQLite と補助ツール

セルフホスト用 `server` image は `server-tools` → `server-browser` → `server` の継承で `nano` を含み、最終実行 user は `appuser` である。nano は server-tools の apt 一覧に追加され、ビルド用 stage や別の最終 `runtime` target への追加ではない。廃止済み `scripts/local-runner` の不存在ファイルをコピーする行は削除されている。[Dockerfile](../../Dockerfile)

配布候補を隔離環境で確認するときは、image digest と実行 SHA に加え、通常の `appuser` で `nano --version` を確認する。apt で解決する nano の版を Dockerfile が固定しているわけではない。稼働コンテナーへ手動導入して候補の検査に代えない。

サーバー起動ログの `SQLite engine initialized` は、実際の DB pool から取得した `sqlite_version`、`fts5`、`preupdate_hook`、`unlock_notify` を記録する。LOCAL-495 の期待 engine は SQLite 3.54.1 である。host の `sqlite3 --version` や Python の SQLite 版はこの確認の代わりにならない。[起動処理](../../crates/server/src/main.rs)・[依存と互換試験](development.md#sqlite-と-sqlx-の更新互換性検証)

注意: 起動ログは engine と compile options の確認であり、静的リンクの実バイナリ検査、DB データ保持やバックアップ復元の成功を単独では証明しない。旧版との小規模 fixture が成功しても、新しい schema や SQLite 機能を使った後の downgrade は保証されない。以下のバックアップと復元検証を省略しない。

## 意味検索の配布物を確認する

server image は固定リビジョンの Granite 量子化 ONNX、Tokenizer、設定、ONNX Runtime 1.24.4 の CPU ライブラリとライセンスを同梱する。ビルド時に SHA-256 を検証し、実行時は `LVK_EMBEDDING_ASSETS_DIR=/opt/lvk/issue-embedding` から読み込む。配布 CI は候補 image に対してネットワークなし、読み取り専用で `server embedding-smoke` を実行する。これは DB を起動せず有限の 384 次元正規化ベクトルと日英の関連順位を検査する。[Dockerfile](../../Dockerfile)・[資材ピン](../../assets/issue-embedding.json)・[配布 CI](../../.github/workflows/publish-server.yml)・[推論検査](../../crates/server/src/issue_embedding/model.rs)・[CPU arena と索引の互換性](../concepts/issue-search.md#索引の同期と復旧)

## Codex CLI の更新と復帰

server image の Codex CLI は `Dockerfile` の `CODEX_VERSION` で指定し、既定値は `0.177.3` である。共有 dev は launcher の PATH から CLI を選ぶ。適用後は LVK の実行アカウントと PATH で `codex --version` を確認する。[Dockerfile](../../Dockerfile)・[開発版の実行環境](../../deploy/developer/switch/start.sh)

更新時は公式安定版を確定し、旧版と候補版それぞれで `codex app-server generate-json-schema --experimental --out <別々のディレクトリ>` を実行する。利用する要求・通知の差を確認し、必要な修正と対象テストの後、同じ候補版を含む image を隔離検証する。fixture は通信の回帰記録であり配布版との一致条件ではない。[配布テスト](../../deploy/server/release.test.mjs)・[実行基盤](../architecture/agent-runtime.md)・[Codex のモデル一覧互換性](../integrations/agent-providers.md#discovery-と実行)

復帰には検証済み旧 image の digest と対応する設定を選び、切替前に CODEX_HOME を含むデータのバックアップと復元条件を確認する。新版が共有データを変更した場合、image の復帰だけではデータの互換性や復元を保証しない。稼働環境の切替は別途承認と既存手順に従う。

## FFmpeg による媒体変換と候補の検証

`server` は Debian の公式 `ffmpeg` パッケージを `server-tools` の既存 apt 経路で導入する。利用者が録画の切り出しや形式変換に使う汎用 CLI としての同梱で、LVK 本体の動画 API/UI の追加ではない。別 target の `runtime` と dev バンドルはこの変更の対象外である。[Dockerfile](../../Dockerfile)

候補を検証する場合は、Docker を使える隔離環境と候補 image ID を用意する。LOCAL-495 の比較 image と既存 builder/cache を保持し、dev の重いビルドと重ねない。通常の稼働環境や永続 volume を検査に使わない。

1. `server/linux-amd64` の before/after を、同じ context、build args、FROM digest、apt snapshot、npm 解決結果で用意する。before は ffmpeg 追加だけを除く。未公開 SHA を公開 Git から取得する `bundled-source` に渡せない場合の前提と停止条件は[検証手順](../../deploy/server/FFMPEG.md)を参照する。
2. image ID、platform、既定 user、パッケージ版一覧を保存する。追加だけでなく更新・削除も比較し、無関係な差があれば同条件比較として扱わない。非圧縮 image の `.Size` の差を bytes と MiB で記録する。共有 layer を除いたディスク使用量や転送量とは異なる。
3. `AFTER` に候補の不変 image ID を設定し、repository root から次を実行する。既定 user を上書きせず、ネットワーク、host mount、永続 volume、公開 port を使わない。

```bash
docker run --rm -i --network none --read-only \
  --tmpfs /tmp:rw,nosuid,nodev,size=64m --cap-drop ALL \
  --security-opt no-new-privileges --entrypoint /bin/sh "$AFTER" \
  -s < deploy/server/ffmpeg-smoke.sh
```

4. [smoke](../../deploy/server/ffmpeg-smoke.sh) は appuser/UID 10001、ffmpeg/ffprobe の実行、人工 2 秒 FFV1 素材から 1 秒 MPEG-4/MP4 への変換、寸法・長さ・サイズ、全出力の再デコードと SHA-256 読取を確認する。全段階 exit 0 と image ID・ログを対応付ける。失敗時はログを保持して稼働環境へ適用せず、終了した検査の一時素材だけを片付ける。

2026-11-25 の統合依頼では、対象 SHA `3f4d8297127bff5516d2a63ac886c55821c901df` の VPS 隔離実行で appuser の変換・probe・再デコードが成功し、同条件 A/B 増分は **301.13 MiB** と報告された。これは依頼者提供の実測情報であり、この Wiki 更新時に再実行した結果ではない。同条件差と実行記録は旧 Wiki から引き継いだ申告値であり、現行候補の測定値としては扱わない。[実装時の記録](../../deploy/server/FFMPEG.md)にある「未実施」は元の coding Workspace 時点の履歴である。

外部配布前には、候補に入る実版の全依存、著作権・ライセンス表示、対応ソースの保存と提供経路・維持責任を別ゲートで確認する。[配布確認項目](../../deploy/server/FFMPEG.md)は未解決事項を含み、CLI の実行成功やローカル main への統合は配布条件の充足を証明しない。

注意:

- apt 解決版は Dockerfile で固定されていないため、後日の build が同じ package set や容量になるとは限らない。
- この smoke は全 codec、GPU、音声、NewsRoom ワークフローを検証しない。
- source 作業時の `server:check` は 34 passed / 1 failed / 8 skipped と記録されている。この記録は当時の試験結果である。過去の失敗・未実施を pass に読み替えない。

## Provider の実行アカウントを準備する

provider CLI の login は LVK 認証と別である。コンテナー内の実行 account と同じ永続 home／設定 directory で login と status を行い、その後選択 profile の実行を確認する。別 machine の login を server の認証として扱わない。[provider](../integrations/agent-providers.md)

## 更新前のバックアップと復元検証

1. Agent を完了または停止し、Goal とコンテナー外の実 process を確認してから LVK を停止する。停止の要求だけを終了の証拠にしない。
2. 同じ停止期間に instance、home、repos、work の全 volume と custom mount を保全する。SQLite 本体と存在する WAL／SHM、Git repository／worktree metadata、native session と journal を含める。配置 `.env`、Compose、TLS 等の secrets、ACME volume、access key／marker、provider／Git credentials も対応する組として保存する。秘密を含むため private な暗号化先を使う。[volume](../../deploy/server/compose.yaml)
   Web Push 用の管理 VAPID 鍵 `data/web-push-vapid.pem` は、購読を含む主 DB と server-access 鍵に対応する組で保全する。未配信ジョブも復元する場合は、全 writer の停止中に Web Push の `data/jobs.sqlite`、[外向け通知](../integrations/outbound-events.md)の `data/outbound-jobs.sqlite` とそれぞれの sidecar を同時点から保存する。配送ジョブには通知の情報が含まれるため、両方のキューを非公開で保管する。空のキューで復元する場合は両方の DB と sidecar を復元に含めない。起動時に新しいキューが作られ、新規イベントから配送を再開する。[鍵の設定と復旧](../integrations/web-push.md#設定と同意)・[キューの復元](../../deploy/INSTANCE.md#queue-recovery-and-backups)
3. 各 archive の成功、読取・展開可能性と checksum を検証し、Compose project／volume 名、内部 path、image digest、source identity と DB 版を記録する。失敗した archive を復元可能な backup としない。
4. 停止して backup した後は、同じ配置と Compose オプションで `docker compose start` を行う。`docker compose ps` とログ、`docker compose exec lvk node /opt/lvk-server/healthcheck.mjs`、HTTPS、認証、既存データを確認してから通常操作を再開する。更新する場合は選択した image を起動後、ログと小さい agent 実行も確認する。
5. 復元／rollback は対応する旧 image と同時点の全 volume・設定を、同じ内部 path を持つ隔離 recovery deployment へ戻す。元 volume を同時に別 writer に mount しない。DB 整合性、認証、Repo／worktree、会話と小さな agent 実行を確認してから切り替える。migration 済み DB に互換性未確認の旧 binary だけを向けず、確認まで元環境と backup を保持する。[updater の保存と復元](../../deploy/developer/updater.py)

自動 host updater の maintenance gate と rollback は別の管理 transaction である。中断や不明状態はその記録と実環境を確認し、再起動だけで所有権や Goal が解決したと扱わない。[updater](../../deploy/developer/updater.py)


## SQLite WALの配置と復元条件

主DBの標準位置は `$LVK_INSTANCE_DIR/data/db.v2.sqlite` である。標準 Compose では `/lvk/data/db.v2.sqlite` を使う。主DBはWAL・`synchronous=FULL`・busy timeout 5秒を使う。標準の自動checkpointを利用し、BEGIN IMMEDIATEと既存の競合エラー契約は維持する。DBと `-wal` / `-shm` は同一ホストのローカルfilesystemへ置く。Docker volumeやbind mountという名称だけで判断せず、実際のbacking filesystemを確認する。NFS等のネットワークfilesystemは対象外である。[接続設定](../../crates/db/src/lib.rs)・[WAL運用契約](../../deploy/SQLITE.md)

WALでも同時writerは1つで、長いread transactionはcheckpointを妨げる。WALの増大時はreaderと空き容量を調査し、稼働中のsidecarを削除しない。Project exportのpackage SQLiteは主DBとは別の可搬ファイルである。

### WALへの切替を準備する

1. DBを使うserver・補助process・接続元と、配置条件・backup容量を確認する。
2. 使い捨てコピーで実バイナリの `sqlite_version()` / `sqlite_source_id()`、migration、通知と復元を検証する。WAL-reset bug修正済みengineが必要で、依存定義だけでは確認にならない。[回帰入口](development.md#walcommit後通知sseの回帰)
3. 配備承認後、上記の[停止・全体backup](#更新前のバックアップと復元検証)を行う。旧DELETE設定processと新WAL設定processを同じDBへ並走させない。
4. 新版起動時の接続設定でWALへ移行する。切替失敗は起動エラーとして調査し、無制限retryで隠さない。
5. migration・読書き・通知・整合性と通常の認証・healthを確認する。コード統合だけで稼働DBの切替が完了したとは扱わない。

### 整合backupと独立復元

稼働DB本体だけのコピーは、WAL中のcommit済みデータを欠落させる。DB単体の整合snapshotにはSQLite Backup APIを使う。添付や鍵などを含む全体backupは前述の同時点・停止手順に従う。[SQLite 運用](../../deploy/SQLITE.md)

開発版のバックアップと復元確認は operator が別途行う。隔離 WAL fixture は Python SQLite Backup API で WAL 内のコミットを含む単独 DELETE 形式の DB を作り、整合性と外部キーを検査する。復元確認では、バックアップに使う Python SQLite と稼働版に同梱された SQLite の両方の版を確認する。[開発版の起動](../../deploy/developer/switch/README.md)・[WAL fixture](../../crates/db/tests/wal_recovery.rs)

停止volume全体のbackupでは存在するDB sidecarも同時点の組として保存する。標準updaterが収集するnamed volumeと異なり、独自DB bind mountは別の保存・復元手順が必要である。updaterのrollbackはvolume内容と元の `.env` を復元するが、保存した `configuration.tar` 全体を自動復元しない。Compose等の設定復元もoperatorが確認する。[updater](../../deploy/developer/updater.py)

1. 復元先は停止した独立instanceとし、失敗データを先に保全する。backupのcomplete marker・manifestと対応するimage/schemaを確認する。
2. DB、必要data、認証・暗号鍵、起動設定を同じ組で復元する。単独DBを既存DBへ上書きして古いsidecarを残したり、別時点のsidecarを混ぜたりしない。
3. 復元コピーの `PRAGMA integrity_check` が `ok`、`PRAGMA foreign_key_check` が空であることを確認し、必要データ・通知・認証・Repo/worktreeを隔離環境で検証する。
4. 検索機能を持つ版の復元では、停止中の検査用コピーを `contentless_delete` 対応の同梱版相当の SQLite で開き、`INSERT INTO issue_search_fts(issue_search_fts) VALUES('integrity-check');` の成功を確認する。そこから独立 instance を起動し、対応版の MCP の両検索と coverage を確かめる。復元コピーの物理整合性・外部キーの確認に加え、同梱版相当の SQLite で FTS5 の実体を検査する。[FTS5 migration](../../crates/db/migrations/20261127000000_issue_search_fts.sql)・[モデル付き版の復元](development.md#モデルを含む版への更新)・[Issue 検索](../concepts/issue-search.md)
5. 旧版へ戻す場合は旧schemaに対応する切替前backupを使う。Issue 連番化を適用済みの DB を旧バイナリで起動しない。両 SQL の移行と独立復元の確認は [Issue 版と Web Push の移行](development.md#issue-版と-web-push-の移行)を参照する。接続を閉じた独立復元DBで排他的に `PRAGMA journal_mode=DELETE` を実行し、返値と整合性、旧版の隔離読書きを確認してから復帰を判断する。

注意点:

- WAL対応とmigrationの後方互換性は別であり、DELETEへの変更ではschemaは戻らない。自動DB rollbackは行わない。
- 元DBのsidecar削除や稼働DBでの復元試験は手順に含めない。
- [WAL fixture](../../crates/db/tests/wal_recovery.rs)は未checkpoint commitのBackup API復元、process crashとcheckpointを検査する。実Docker volume/plugin、電源断耐久性、全productionデータの復元保証ではない。
