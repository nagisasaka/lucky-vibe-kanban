# Linux Worker を amd64・ARM64 で使う

## 実行側の準備

Linux カーネル 5.6 以上（`uname -r`）の amd64（`uname -m` が `x86_64`）と ARM64（`aarch64`）が対象。Workspace の保護に `openat2` を使う。実行先の Linux のホーム（WSL2 では Linux 側）に、CPU に合った検査済み `lvk-worker` だけをコピーする。実行は一般ユーザーで行える。Docker、Server、ソース、補助バイナリの配置は不要。

Git、利用する Agent CLI とログイン、開発ツール、信頼する CA をこのユーザーの環境に用意し、Main に HTTPS・WSS で接続できることを確認する。登録するとチームがこのユーザーの権限と CLI 利用枠を使えるため、信頼する環境だけを登録する。

## 初回登録と起動

コピー先で SHA-256 をビルド結果と照合する。

```sh
sha256sum ./lvk-worker
chmod +x ./lvk-worker
./lvk-worker --version
./lvk-worker --help
```

Main の「設定」→「ホストとペット」→「実行ホスト」→「Worker を登録」で一時トークンを発行する。次の URL を実際の Main に置き換え、起動後に標準入力からトークンを渡す。私設 CA は登録コマンドの末尾に `--ca trusted.pem` を指定する。指定した PEM が OS の信頼ストアに代わり HTTPS と WSS の両方で使われる。

```sh
./lvk-worker register https://main.example.org
./lvk-worker run
```

Host ID と鍵の指紋を Web UI と照合し、`Worker connected` とオンライン表示を確認する。以後は `./lvk-worker run` だけで起動できる。停止は Ctrl+C または SIGTERM。

保存先の既定は `~/.local/share/lvk-worker/`。秘密鍵を含む `data/worker/identity.json` を共有しない。複数台、別ディスク、既存登録の継続利用では登録時と起動時に同じ専用の絶対パスを指定する。例として `export LVK_INSTANCE_DIR="$HOME/lvk-worker-b"` を使える。Main や他の Worker と共用しない。

## バックグラウンドと更新

```sh
nohup ./lvk-worker run > worker.log 2>&1 &
worker_pid=$!
```

ログは標準出力と標準エラーに出る。常駐や異常終了時の再起動は必要に応じて systemd 等で管理する。更新時は新しい処理の開始を控え、Agent Run やスクリプトの完了を待つ。上記と同じシェルでは次のように停止して差し替える。

```sh
kill -TERM "$worker_pid"
wait "$worker_pid"
# 終了を確認し、検査済みの新版を ./lvk-worker.new に置く
chmod +x ./lvk-worker.new
mv ./lvk-worker.new ./lvk-worker
./lvk-worker run
```

同じユーザー・保存先で再登録せずに接続し、Host ID と Workspace を確認する。Main と Worker の通信番号は一致させる。

## 開発用バイナリの作成

Linux amd64 上でリポジトリ指定の Rust と Node.js、GCC、make、Perl、CMake、pkg-config、libclang、binutils を用意する。Debian 系の共通パッケージ例は `build-essential perl cmake pkg-config libclang-dev binutils`。以下はリポジトリ直下で実行する。

### amd64

Debian 系では `musl-tools linux-libc-dev` を追加する。

```sh
rustup target add x86_64-unknown-linux-musl
scripts/build-linux-worker.sh  # 引数 amd64 も可
```

出力は `target/x86_64-unknown-linux-musl/release/lvk-worker`。標準以外の配置では `CC_x86_64_unknown_linux_musl` と `BINDGEN_EXTRA_CLANG_ARGS_x86_64_unknown_linux_musl`（例 `-isystem /path/to/musl/include`）を指定できる。

### ARM64 クロスビルド

ARM64 用の musl と Linux UAPI ヘッダーを含むクロス GCC と ar を用意する。[musl.cc の aarch64-linux-musl-cross.tgz](https://musl.cc/aarch64-linux-musl-cross.tgz)（GCC 11.2.1 20211120）の展開先を使う例を示す。

```sh
export PATH="/path/to/aarch64-linux-musl-cross/bin:$PATH"
rustup target add aarch64-unknown-linux-musl
scripts/build-linux-worker.sh arm64
```

出力は `target/aarch64-unknown-linux-musl/release/lvk-worker`。既定の `aarch64-linux-musl-gcc` と `aarch64-linux-musl-ar` は `CC_aarch64_unknown_linux_musl` と `AR_aarch64_unknown_linux_musl` で変更できる。SQLite の bindgen は GCC の `-print-sysroot` で得たディレクトリ直下の `include` を使う。配置が異なる場合は `BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_musl` で ARM64 用のヘッダーを指定する。AWS-LC 用の `linux/random.h` もクロス GCC から参照できるようにする。

### ビルド時の検査

両方とも Release 成果物に対し、ELF64、対象 CPU（x86-64 または AArch64）、動的ローダー（PT_INTERP）と共有ライブラリ依存（DT_NEEDED）の不在を検査し、サイズと SHA-256 を出力する。`--version` は amd64 のみ実行する。ARM64 成果物はビルド時に実行せず、QEMU も不要。

## amd64 での回帰確認

```sh
export LVK_TEST_WORKER="$PWD/target/x86_64-unknown-linux-musl/release/lvk-worker"
node scripts/dev-cargo.mjs test -p execution-host --lib
node scripts/dev-cargo.mjs test -p lvk-worker --test worker
# 結合試験用の Main と CLI fixture は tests/execution-hosts/PHASE3.md に従って準備する
node tests/execution-hosts/live.mjs
node tests/execution-hosts/phase3.mjs --no-browser
node tests/execution-hosts/phase3.mjs --source
```

結合試験は一時インスタンスで実際の Worker・APH・stdio MCP を使い、Agent CLI は模擬する。WSL2 実機では同じ SHA-256 のファイルを使い、実 CLI による Run と MCP 呼び出し、通信断後の再接続、停止・差し替え後の再開を別途確認する。

## ARM64 Linux での実動作確認

上記の初回登録と起動の手順で SHA-256 を照合し、ARM64 版の単体配置で Main への接続を確認する。この Worker を指定して Agent Run を開始し、stdio MCP の `get_workspace` で登録した Host ID を確認する。実行中に `lvk-worker __aph` と `lvk-worker __mcp` が同じ実行ファイルの別プロセスであることを確認する。

実機・仮想化・エミュレーションの別、OS・カーネル、SHA-256、Main の版、実 CLI・模擬 CLI の別、各結果と未検証事項を記録する。
