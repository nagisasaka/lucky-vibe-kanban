# 共有 dev の起動と成果物適用

## MCP から適用する

1. 対象の dev に接続し、ビルド済みの backend bundle（`--mode both` でも `candidate/backend`）を指定します。候補の動作・DB 互換性を確認し、適用の承認を得ます。
2. `self_restart` に `bundle`（server 側の絶対パス）を渡します。実行許可が有効な明示設定済み dev が対象です。remote MCP では `lvk:read`、`lvk:runtime:read`、`lvk:runtime:execute` が必要です。運用stdioでも同じscopeが必要です。`LVK_MCP_MEMBER_BEARER_FILE` で認可済みmemberの資格を指定します。通常Workspaceの内部資格では呼び出せません。
3. `accepted: true` は起動処理の受付です。接続が切れた場合も、通常の接続で稼働とリビジョンを確認してから次の操作を判断します。起動ログは `INSTANCE/server.log` に追記されます。

MCP は server に組み込まれたこのディレクトリの `start.sh` を実行します。以後のスクリプト更新は新しい server の bundle に含まれます。

## 旧 self_restart から初回適用する

旧固定キットが動いている dev では、同じ形式の新 backend bundle を旧 `self_restart` に渡します。旧ツールの引数は `project_id`、`bundle`、新しい `request_id`、`purpose`、`no_new_work: true` です。旧ツールの実行権限と作業停止の調整を行い、受付後は通常の接続で新 server を確認します。旧 stdio から実行した場合は、受付後にその Run を終了します。

旧エンジンは既存形式の bundle を取り込み、固定 `launcher.py` でその `server` を起動します。初回も固定キットの差し替えは不要です。初回適用にはこの機能を含むリビジョンの bundle が必要です。旧エンジンは起動時の `launch.json` との一致を要求するため、設定はそのままにします。外部 frontend が無効な旧 dev では backend 単独の bundle を使います。外部配信が有効なら、動作を確認済みの backend 単独または同梱 frontend 付き bundle を指定できます。新 server に接続後は新版の引数を使います。

## 停止中の dev を起動する

MCP に接続できない場合は、リポジトリの正本を直接実行できます。

```sh
deploy/developer/switch/start.sh --instance /absolute/path/to/dev --bundle /absolute/path/to/candidate/backend
```

`--bundle` を省くと現在の選択で起動します。スクリプトは既存の `server.pid` に TERM を送り、終了後に bundle と付属モデル等を新しい `releases/` ディレクトリにコピーし、`current.json` を更新します。同梱の外部 frontend があれば同時に選択します。個別の frontend 選択は [外部 frontend](EXTERNAL_FRONTEND.md) を参照してください。

`launch.json` の環境とポートを使い、スクリプトから新しい server に `exec` します。DB マイグレーションは通常の server 起動処理が担当します。ファイル操作などで途中終了した場合は、ログと実際の選択を確認してください。旧版への復元には現在の DB との互換性確認が必要です。

## 固定Workflow廃止版への切替

ログに `finish_or_cancel_workflow_before_upgrade` が出た場合、追加migrationはロールバックされます。切替前のbundleを再選択し、旧OpenWiki初期生成・再構成の終了または取消、関連Agent・スクリプトの停止、保守画面での公開結果の確定を確認してから新版の起動を再実行します。通常presetの入力待ちや未着手の記録は、writerが停止していれば移行時に破棄されます。

旧版が異常終了した場合は、隔離したDBの写しで切替を試せます。旧保守Workspaceや旧nodeに紐付く `execution_processes.status = 'running'` の記録も判定対象です。実プロセスが終了しているのに移行が止まる場合は、その記録と実際の稼働状況を照合してから切替を再開してください。
