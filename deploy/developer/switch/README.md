# 共有 dev の起動と成果物適用

ホストの operator が対象インスタンスとビルド済み成果物を選び、`start.sh` を実行します。
実行中の dev から独立した端末やサービス管理環境で実行してください。スクリプトは起動先の server に
`exec` するため、起動後の出力と終了状態はそのまま実行元で確認します。

## 既存 dev への適用

1. 既存の運用に沿って必要なデータ保全と候補の動作・DB互換性の確認を行い、適用の承認を得ます。
2. リポジトリの `deploy/developer/switch/start.sh` を対象の `INSTANCE/switch/start.sh` に配置します。
   既存の `launch.json`、`server.pid`、`current.json`、データと以前の成果物を保持します。
3. 次のコマンドで候補を適用します。既存の dev が通常終了時に管理中の preview を停止する場合も、そのまま適用を続けます。
4. 起動後は通常の手段でログと接続先を確認します。停止した preview が必要なら、operator が通常の入口から起動します。

```sh
INSTANCE=/absolute/path/to/dev
BUNDLE=/absolute/path/to/candidate/backend
install -m 755 deploy/developer/switch/start.sh "$INSTANCE/switch/start.sh"
"$INSTANCE/switch/start.sh" --bundle "$BUNDLE"
```

配置先の親が既定のインスタンスです。リポジトリから直接実行する場合は `--instance "$INSTANCE"` を指定します。
`--bundle` なしでは現在の選択で起動します。既存の server がいれば `server.pid` の PID に TERM を送り、
終了を待ってから次へ進みます。

`--bundle` は server、agent-process-host、vibe-kanban-mcp と付属するモデル等を新しい `releases/` の
ディレクトリにコピーし、`current.json` を更新します。同梱の外部 frontend があれば同時に選択します。
`launch.json` の環境とポートを使って起動し、DB マイグレーションは server の通常の起動処理が担当します。
個別の frontend 選択は [外部 frontend](EXTERNAL_FRONTEND.md) を参照してください。

通常のプロセス・ファイル操作に失敗した場合はそのエラーで終了します。途中まで進んだ場合は、
operator が選択と稼働状態を確認し、必要に応じて手動で復元します。旧版を使う場合は現在の DB
スキーマとの互換性を確認してください。バックアップ・動作確認・復元は operator の作業です。
