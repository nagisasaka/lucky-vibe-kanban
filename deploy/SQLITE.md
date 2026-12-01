# SQLite WAL の配置・バックアップ・復元

主DB `db.v2.sqlite` は WAL、`synchronous=FULL`、busy timeout 5秒を使用します。
標準の自動checkpoint（通常1000ページ）を利用し、BEGIN IMMEDIATEと既存の競合エラー契約を維持します。
主DBの標準位置は `$LVK_INSTANCE_DIR/data/db.v2.sqlite` で、Compose では `/lvk/data/db.v2.sqlite` です。
旧構成からは[インスタンスの手動切替手順](INSTANCE.md)を使います。
Project exportのSQLite packageは主DBとは別の可搬ファイルです。

## 配置条件

DBとその `-wal` / `-shm` は同一ホストのローカルファイルシステムに置きます。
Docker named volumeやbind mountという名称だけでは保証になりません。実際のbacking filesystemを確認してください。
NFS等のネットワークファイルシステムにDBを配置する運用は対象外です。
WALでもwriterは同時に1つで、busy/lockedがなくなる保証はありません。
長いread transactionはcheckpointを妨げ、WALと必要空き容量を増やします。
WALサイズの増加だけを理由に稼働中の `-wal` / `-shm` を削除してはいけません。

## 切替前の確認

1. 同一DBを利用するserver、補助processと接続元を特定し、配置条件とバックアップ用空き容量を確認します。
2. 使い捨てコピーで、採用バイナリの `sqlite_version()` / `sqlite_source_id()`、migration、通知、backup/restoreを検証します。
   WAL-reset bug修正版を含むSQLiteが必要です。依存定義だけで実バイナリの検証を代用しません。
3. 配備承認後、既存の停止・排他・バックアップ手順で全writerを停止します。
   稼働中の旧DELETE設定processと新WAL設定processを並走させません。
4. 新版起動時の主DB接続設定でWALへ移行します。journal切替失敗は起動エラーとして扱い、手動の無制限retryはしません。
5. 起動・migration・読書き・通知・整合性を確認します。起動成功だけでは受入完了になりません。

## バックアップ

稼働中DBファイル単体のコピーでは、WAL内のコミット済みデータが欠落します。
DBを整合snapshotにするにはSQLite Backup APIを使用します。添付等との整合性も必要な全体backupは、既存の停止手順を優先してください。

開発版の切替kitは停止確認後にPython SQLite Backup APIを使い、WALのコミット済みデータを単独DBへ取り込み、
DELETE形式、integrity/FK checkとmanifestを検証します。
Python側SQLiteはRust同梱SQLiteとは別の実体です。両方のversionと生成したbackupの独立復元を確認してください。
詳細は[開発版切替手順](developer/switch/README.md)を参照してください。

停止済みvolume全体を保存する方式では、存在するDB sidecarも含めて同一時点のdataを保全します。
コピー後に別時点の `-wal` / `-shm` を混ぜたり、元DBのsidecarを削除したりしてはいけません。
標準Composeのupdaterはnamed volumeを収集します。独自の書込みDB bind mountは自動収集されないため、
別途、停止・保存・独立復元を確認した手順が必要です。updaterのrollbackが復元するのはvolume内容と元の`.env`です。
保存された`configuration.tar`全体の自動復元は行わないため、Compose等の設定復元も確認してください。

## 復元と旧版へのロールバック

復元先は停止した独立instanceとし、復元前の失敗データを保全します。
backupのcomplete marker / manifestを確認し、DB・必要data・認証/暗号鍵・起動設定を既存契約どおり復元します。
既存DBの上に単独DBだけを上書きして古いsidecarを残してはいけません。
復元したコピーで `PRAGMA integrity_check` と `PRAGMA foreign_key_check`、必要データと通知を検査します。

旧版に戻す場合は、旧版が読めるschemaの切替前backupを使用します。
WAL対応そのものとmigrationの後方互換性は別です。journalをDELETEに戻してもschemaは戻りません。
整合backupを独立復元したDBに対し、接続を閉じた状態から排他的に `PRAGMA journal_mode=DELETE` を実行し、
返値と整合性を確認したうえで旧版の隔離起動試験を行います。
その試験が成功するまで、稼働環境の旧版復帰を安全と判断しません。自動DB rollbackは行いません。

## SSEクライアントの再接続契約

`GET /api/events` はSSE transportと既存の`json_patch`の行単位patch形状を維持します。
接続・再接続のたびに次の順序で配信します。

1. `reset` event: `{"collections":["workspaces","execution_processes","scratch"]}`。
   クライアントは対象3集合のローカル状態を空にし、新しいsnapshotの組立てを開始します。
2. 現在のcommit済み行を既存`json_patch` eventで配信します。空の集合には行patchはありません。
3. `ready` eventで初期snapshotの配信完了を示します。
4. 以後は最後に配信した状態からのcommit後差分を配信します。

`scratch`は従来どおり`/scratch`へのpatchで、`id`と`payload.type`の組で管理してください。
削除markerも既存形状を維持します。`reset`を無視すると切断中に削除された行が残るため、
外部クライアントもこの初期化処理に対応する必要があります。

これは履歴の再生APIではありません。`Last-Event-ID`による再開や各中間更新の全件配信は保証しません。
遅いクライアント向けにはcommit通知を集約し、最後に配信した状態と現在のDBとの差分へ収束させます。
読取りエラーで接続が終了した場合も、新しい接続でresetから再同期してください。
各集合の読取りは別に行うため、3集合全体が同一時点のtransaction snapshotであるとは限りません。
読取り中のcommitは後続のrefreshで反映します。
