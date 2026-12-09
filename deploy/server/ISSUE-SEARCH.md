# Issue 検索の配布と検証

LVK は現在の Issue タイトルと選択中の本文をローカル SQLite に索引化する。Project の Export/Import には索引を含めず、Import 先の通常処理で再生成する。物理バックアップには索引も含まれる。復元後は現行の fingerprint で生成済みのベクトルが検索対象になる。

## モデルと実行環境

[取得物の固定値](../../assets/issue-embedding.json)は [IBM Granite Embedding 97M Multilingual R2](https://huggingface.co/ibm-granite/granite-embedding-97m-multilingual-r2) の公式量子化 ONNX、Tokenizer、設定と、[Microsoft ONNX Runtime 1.24.4](https://pypi.org/project/onnxruntime/1.24.4/) の CPU ライブラリを指定する。モデルは Apache 2.0、ONNX Runtime は MIT で配布される。モデルカードとライセンス、ランタイムのライセンスと Third Party Notices を同梱する。

Docker と開発版のバンドルは同じ取得スクリプトで、リビジョンと SHA-256 が一致するファイルを配置する。起動時はローカルファイルを検証し、アーカイブから抽出したネイティブライブラリで ONNX Runtime のセッションを作成する。LVK はそのセッションで CPU 推論を実行し、推論ごとに CPU arena の縮小を指定する。Python は配布物の取得工程でのみ使う。モデルのロードと推論にネットワーク接続や API キーは不要。

直接ビルドした開発サーバーで意味検索を試す場合は、起動前に空の出力先を指定して取得する。

```sh
python3 deploy/server/fetch-issue-embedding.py \
  --pins assets/issue-embedding.json \
  --output /absolute/path/issue-embedding
LVK_EMBEDDING_ASSETS_DIR=/absolute/path/issue-embedding target/debug/server embedding-smoke
```

サーバーは既定で実行ファイルと同じディレクトリの `issue-embedding/` を使用する。直接起動時は検証で指定した `LVK_EMBEDDING_ASSETS_DIR` をサーバーにも渡す。Docker、開発版バンドル、隔離 instance ビルドではビルド・起動処理が配置先を選ぶ。CPU 推論の並列度は使用可能な論理 CPU 数の 4 分の 1 を切り捨て、1〜4 に制限する。必要なら起動環境の `LVK_EMBEDDING_THREADS` に正の整数を指定できる。

## 入力と復旧

1 回の推論は特殊トークン込みで最大 2048 トークン。超過したクエリはエラーを返す。長文は元の UTF-8 の範囲を Tokenizer の位置情報で分割して 128 トークン分を重ね、各 Chunk にタイトルを付ける。境界で BPE のトークン数が変わるため、実際の入力を再計数する。タイトルが分割に必要な余裕を残せない場合、タイトル全体を独立した窓でも索引化し、本文の各窓にはタイトル冒頭を付ける。量子化で入力の組み合わせが出力を変えるため、索引と検索をともに 1 入力ずつ推論する。

設定の「ベクトル検索」から全 Project のベクトル索引を再生成できる。モデル・ランタイムの初期化に失敗した場合はサーバーログで原因を確認し、実行環境または配布物を修復してから起動する。機械条件一覧とキーワード検索は別経路で継続する。異常な FTS 索引を再構築するときは、保守作業として対象 DB とバックアップを確認してから FTS5 の `delete-all` コマンドを `issue_search_fts` に適用する。検索の coverage は索引の復旧に合わせて更新される。

## 配布物の検査

CI は publish 前に、候補イメージでサーバーの `embedding-smoke` をネットワークなし・読み取り専用で実行する。検査は DB とリスナーを初期化せず、実推論で有限の 384 次元 L2 正規化ベクトルが得られることと、英語クエリに対して日本語の関連文書が上位になることを確認する。

```sh
docker run --rm --network none --read-only --cap-drop ALL \
  --entrypoint /usr/local/bin/server IMAGE embedding-smoke
```

開発版の `bundle.py` は同じファイルをバンドルし、実行ファイルによるピン一覧と照合する。起動スクリプトは資材を同梱した成果物を配置する。独立して確認する場合は、バンドルの `server embedding-smoke` をネットワークを遮断した検証環境で実行する。
