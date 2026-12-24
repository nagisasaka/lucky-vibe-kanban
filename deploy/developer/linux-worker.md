# Linux Worker を WSL2 Ubuntu で使う

## 実行側の準備

Linux amd64（`uname -m` が `x86_64`）、カーネル 5.6 以上（`uname -r`）が対象。Workspace の保護に `openat2` を使う。WSL2 の Linux 側のホームに、下記の検査済み `lvk-worker` だけをコピーする。実行は一般ユーザーで行える。Docker、Server、ソース、補助バイナリの配置は不要。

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

Linux amd64 のビルド環境で、リポジトリ指定の Rust と Node.js に加えて、musl-gcc、Linux UAPI ヘッダー、GCC、make、Perl、CMake、pkg-config、libclang、binutils を用意する。Debian 系のパッケージ例は `musl-tools linux-libc-dev build-essential perl cmake pkg-config libclang-dev binutils`。リポジトリ直下で実行する。

```sh
rustup target add x86_64-unknown-linux-musl
scripts/build-linux-worker.sh
```

出力は `target/x86_64-unknown-linux-musl/release/lvk-worker`。スクリプトは ELF64・x86-64、動的ローダー（PT_INTERP）と共有ライブラリ依存（DT_NEEDED）の不在、バージョン表示を検査し、サイズと SHA-256 を出力する。標準以外の配置では `CC_x86_64_unknown_linux_musl` と `BINDGEN_EXTRA_CLANG_ARGS_x86_64_unknown_linux_musl`（例 `-isystem /path/to/musl/include`）を指定できる。

## Linux での確認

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
