# 共有 dev の外部 frontend

既存の `developer-runtime` と `LVK_DEV_EXTERNAL_FRONTEND=1` が外部配信を有効にします。
`current.json` の `frontend` が選択した dist を示し、dist は `INSTANCE/frontend-releases/FULL_SHA/` に配置されます。
Vite の base は `/__lvk_frontend/FULL_SHA/` です。旧世代のファイルを残すことで、旧タブもその世代の chunk を参照できます。

## ビルドと選択

`build.py` はクリーンな固定 checkout から `--mode frontend`、`--mode backend`、`--mode both` の成果物を作ります。
`--reason` には対象入力と互換性の判断を書きます。API と UI をまとめて適用する場合は `--mode both` の
`candidate/backend` を [MCP の self_restart](README.md) の `bundle` に渡します。backend 単独の bundle は frontend 選択を保持します。

外部配信を使用中の dev で frontend だけを変える場合は次のように指定します。server は再起動しません。
同じ revision が既に配置されている場合はそのディレクトリを使います。保持済みの dist も同じ指定で選択できます。

```sh
deploy/developer/switch/start.sh --instance "$INSTANCE" --frontend /absolute/path/to/candidate/frontend
```

初めて外部配信を有効にするときは、対応する backend と同梱 dist を用意します。
operator が他の設定を保持して `launch.json.environment.LVK_DEV_EXTERNAL_FRONTEND` に文字列 `"1"` を設定し、
`self_restart` で適用後に通常の接続で配信を確認します。
