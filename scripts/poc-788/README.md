# LOCAL-788 | Workspace 片方向同期の実測

**Phase 3 には修正採用を推奨する。** 編集者を Execution Host に限定した進捗表示には、Workspace 専用 Git と受領確認済み親からの差分 Bundle を使う。正式な開発履歴は別系統で回収する。毎分追えるのは小さなソース変更で、大容量バイナリの無制限な履歴保持や、進捗 ACK だけでの完了判定は見送る。

## 再現

リポジトリ直下で実行する。Linux、Python 3.11、Git、GNU tar と du、書き込み可能な隣接の Workspace 用ディレクトリ、下記コミットのローカルオブジェクトが必要。

```sh
mkdir -p ../.lvk/local
python3 scripts/poc-788/run.py > ../.lvk/local/788.csv
```

終了コード 0 と標準エラー末尾の `PASS` を確認する。assert 無効化は禁止。乱数 seed は 788。時刻、圧縮、キャッシュ等により数値は変動する。実測の全行は [results.csv](results.csv) に収録した。

- Linux 7.0.0-44-generic x86_64、Xeon Silver 4416+、Git 2.39.5、Python 3.11.2。同一マシン上のローカルファイルで転送を模擬した。毎分 1 tick の想定で待ち時間を省き、順に 1 回ずつ実行した。実ネットワーク、実 Worker、多 Workspace 同時実行、コールドキャッシュの保証は対象外。
- `9638807bd1a6700bb068fa52511b744aeeb937b7` の git archive から dev_assets_seed、.npmrc、deploy/server/.env.example を除いた内容を新規コミット。送受信それぞれ独立に clone し、各側の共通 Git に alpha と beta の linked worktree を作成した。初回対象は各 2,657 ファイルと直下 AGENTS.md、.lvk/local/note の計 5,316 ファイル、67,649,070 B。同一ソース 2 組なので Git 内の重複排除が効く。異種リポジトリ 2 本の初回転送には外挿できない。
- 一時ディレクトリは ../.lvk/local 配下に作り終了時に破棄する。実 Workspace の作業ファイルやインスタンス、ユーザー設定は入力にしない。GC、reset、ストア消去を伴うので、固定の使い捨て fixture 専用とする。

## 測定範囲

各 tick で開発 Git の `ls-files --cached --others --exclude-standard -z` と通常ファイルの列挙結果を突き合わせる。専用 Git の空 index に `update-index --add -z --stdin` で実体を取り込み、write-tree までが scan。前回 tree と異なる時だけ子 commit を作成し、最新 tip から最後の ACK を除外した bundle create までが generate。apply は unbundle、専用 index の read-tree --reset -u、受信実ファイル全体からの tree 再構築と一致確認、ref 更新を含む。初回・全量復旧時は旧ファイルの削除に備え、受信側の現物から適用前 index も再作成する。

- 時間は monotonic の差。CPU は getrusage の自身と終了した子の user + system の合計。rchar、wchar は /proc/self/io の差分（B）。パイプ等を含む論理 I/O の目安で mmap 読み取りや物理ディスク負荷は表せない。CPU と I/O は各行全体。fixture 変更、前後の非干渉検査、独立の完了判定や du は外した。concurrent 行は並行 writer も含む。
- bundle_B は実ファイル長（cut は切断位置）。send_B と recv_B は各専用 Git の du -sB1。開発 Git、作業ファイル、外置き走査 index、転送ファイルを除く。collect 行は両 HEAD の取得、開発 Bundle 作成、展開と mixed reset・SHA 検査。gc 行は送信側の親なし checkpoint 作成と受信側への commit 本文コピー・送信側 GC、続いて受信側 GC。ここだけ bundle_B は共有済み tree を指す commit 本文長。

## 実測と容量判断

時間は ms、CPU は両側の合計。反復行は算術平均、転送は B（平均は丸めた）。

|ケース|走査|生成|適用|CPU|転送|
|---|---:|---:|---:|---:|---:|
|初回|1444.7|1646.7|1256.7|5387.3|16656393|
|無変更|501.5|0.0|0.1|500.7|0|
|両側のソースと管理外ファイルの少数編集|513.6|14.3|452.1|975.2|735|
|未追跡の乱数 16 MiB 追加|1021.1|571.0|802.7|2366.4|16782793|
|追加後の無変更|544.7|0.0|0.0|544.2|0|
|同ファイル維持・テキスト 10 回|565.1|10.4|506.5|1076.8|454|
|乱数全置換 4 回|1028.2|977.8|817.5|2796.8|16782788|
|乱数を削除し 4 KiB × 2000 追加|963.2|588.5|863.2|3125.5|8267348|
|2000 件と両 README を削除|555.7|13.0|565.1|1128.0|466|

- 60 秒間隔なら無変更でも約 0.83 コア%（1 コア換算）、小変更は両側合計約 1.8%。無変更の論理読み書きは約 30.3 / 1.88 MB、連続小変更は約 60.3 / 4.16 MB、乱数全置換は約 93.9 / 71.3 MB。転送ゼロでも全走査は残る。多数同居時には tick を分散し、前回処理中の要求はまとめ、変更検知による走査削減は定期全照合と組み合わせる。
- 小変更 10 回の増加は送信 160 KiB、受信 80 KiB。全置換 4 回では各約 64 MiB 増えた。毎分全置換なら単純外挿で片側約 22.5 GiB/日、転送だけで平均約 2.24 Mbit/s が必要。1 日の連続実測ではない。
- 大量削除後も親から過去の blob に到達でき、送受信は 122.2 / 104.9 MiB。静止中に両側で同一 tree の新しい独立 root に切り替え、reflog 失効と GC で 16.1 / 16.8 MiB に縮小した。計 1.93 秒、CPU 3.00 秒。直後の差分再送も成功した。
- Phase 3 では容量・経過時間で世代を切り替え、旧 ACK と未完了転送を保護し、新 root の検証と永続 ACK 後に旧世代を猶予付きで回収する。PoC の即時 prune は排他・単一受信者の実験限定。大容量・高頻度更新物には上限と別送を設け、除外や未受領を明示する。試験 DB は WAL 等との整合が必要で、静止時のエクスポートを別扱いとする。

## 収束と完了条件

- 初回の追加、few の更新、explicit の削除で直下 AGENTS.md と .lvk/local/note を検査した。alpha と beta の追跡・未追跡ファイルも反映し、gitlink は 0。同期・正式回収の各前後で送信側の両ブランチ名、HEAD SHA、実 index のバイト列が不変だった。試験変更のための add、commit は同期の外で行った。
- head-only では両開発ブランチを進めても進捗転送 0 B。完了判定は失敗し、開発 Bundle を alpha（475 B）だけ回収しても失敗、beta（474 B）も回収して成功した。各受信 worktree は mixed reset で HEAD と index を進め、未コミットの実ファイルは保持した。
- cut は 500 B の半分で unbundle が失敗し、受信ファイルは未適用。最後の ACK から再送して成功。lost-ack は適用済みだが未確認で、同一 tip の再送後に完了。受信専用 Git を消した missing は前提不足で verify が失敗し、ACK 基準を解除して 16,654,694 B の全量で復旧した。切断中に消えた run.sh も受信側から消えた。
- concurrent では別スレッドが約 10 ms ごとにファイルを atomic replace し、走査中にも更新した。さらに race で Bundle 生成後に書き込むと適用 ACK 後の最終照合が失敗した。書き込み停止後の final（496 B）で再照合に成功。複数ファイルの同時点性、書きかけの内容、適用途中のプロセス停止には保証がない。
- Run 終了時は writer を止め、**最新 tip ＝ 適用済み ref ＝ ACK、送受信実ファイルの再走査 tree ＝ 当該 tree、全 Repository の HEAD SHA 一致**をすべて要求する。途中表示は最終適用時刻・未確認・開発履歴未回収を分ける。PoC の ACK はメモリ上で障害注入も明示的。製品では世代、連番、対象リポジトリと期待 SHA を永続化し、古い要求を拒否する。適用先を隔離して検証後に公開し、再接続時は双方の状態を再確認する。無変更時にも受信側喪失を検出できるようにする。

## Diff と変更行数

[Diff stream](../../crates/services/src/services/diff_stream.rs) と [集計](../../crates/local-deployment/src/workspace_diff_stats.rs) は [GitService](../../crates/git/src/lib.rs) で対象ブランチとの merge base を求める。[diff_status](../../crates/git/src/cli.rs) は HEAD から一時 index を作り、実 index を含む status の変更パスに add -A を行い、base との cached diff で rename も検出する。行数は base blob と実ファイルを使い、集計は binary を行数から外し、2 MiB 超などで内容を省略した非 binary の行数は不明になり得る。終了後にブランチ間だけを比較する経路では正式回収が必要。

PoC は単純なファイル名の fixture で同じ一時 index 手順と Git numstat を比較した。Rust の行数関数や UI 自体の試験ではない。

- few では両 worktree とも README +1、未追跡 extra +1、ステージ済み 1 行から実体 2 行に変えた new +2。進捗時も回収後も送受信各 3 件 +4/-0 で一致した。
- ignored では送信側で強制追加してコミットした tracked.pid の実体が一致していても、旧 HEAD の受信側は ignore により 1 件 +1 を見落とした。正式回収後は一致した。除外したリンク escape も送信側だけの差として観測した。
- 毎分の表示は旧 HEAD・旧 merge base・ignore に起因する暫定差を許容し、正式回収後は対象ブランチ基準も揃えて再集計する。対象外パスは明示する。ステージ内訳、競合 index、rebase 内部状態は復元しない。

## 境界

Linux 同士で実行ビットと CRLF のバイト保持を確認した。専用 Git では変換属性を無効化した。静的なファイル・ディレクトリリンクは同期せず、外部を模した sentinel の不変を確認した。.lvk/shared 配下は列挙せず、.git、ignore 対象の未追跡ファイル、代表的な資格情報名、ビルド成果物、試験 DB を除外した。これは既知の fixture 用の選別で、任意の秘密の検出やリンク差し替え競合への防御は未実装。正式 Bundle はコミット履歴をそのまま含む。製品化前に許可範囲と履歴の公開可否を分けて決め、リンクを辿らない隔離読み書きと受信パス検証を行う。除外された追跡ファイルを削除として誤表示しない扱いも必要になる。

Windows/macOS、大小文字衝突、Unicode 正規化、非 UTF-8 パス、ACL、リンク復元、LFS、submodule、sparse checkout、履歴書換えや対象ブランチ更新は未検証。空ディレクトリと時刻は tree 比較の対象外。Phase 3 の初期対象は今回の Linux・通常ファイル・単一 writer 構成を推奨する。
