# LOCAL-555 保存フィルター廃止の適用前確認

LOCAL-460で実証した「仕事を展開する規模と一度に見る規模を分ける」という目的を、上位AIがキーワード検索・意味検索で精査したIssue集合と、LVKのグラフリンクで引き継ぐ。旧方式は機械条件で候補を絞り、専用Runで自然文条件を評価していた。

新規マイグレーションは定義、操作レシート、評価キャッシュの3テーブルと、それらの索引を除去する。評価用ディレクトリやWorkspace・Session・Run履歴はスキーマ変更の対象外。

## 適用対象のインベントリ

稼働中の確認には読み取り専用接続を使う。適用前に旧評価の稼働中Run・予約がないことを確認する。書き込み停止後に旧DBの最終バックアップを取り、元DBと同等のアクセス権で保護し、隔離環境で復元と整合性を検証してから移行する。以下のクエリは旧スキーマが存在する同一スナップショット上で実行する。定義がないProjectも含め、全Projectを集計する。

```sql
SELECT hex(p.id) AS project_id,
       (SELECT count(*) FROM saved_filters f WHERE f.project_id = p.id) AS definitions,
       (SELECT count(*) FROM saved_filter_requests r WHERE r.project_id = p.id) AS receipts,
       (SELECT count(*) FROM saved_filter_semantic_cache c
        JOIN saved_filters f ON f.id = c.filter_id
        WHERE f.project_id = p.id) AS caches,
       (SELECT count(*) FROM saved_filter_semantic_cache c
        JOIN saved_filters f ON f.id = c.filter_id
        WHERE f.project_id = p.id
          AND json_type(c.state_json, '$.pending') = 'object') AS pending
FROM projects p
ORDER BY project_id;

SELECT w.archived, count(DISTINCT w.id) AS workspaces,
       count(DISTINCT s.id) AS sessions, count(DISTINCT r.id) AS runs
FROM workspaces w
LEFT JOIN sessions s ON s.workspace_id = w.id
LEFT JOIN agent_runs r ON r.workspace_id = w.id
WHERE instr(replace(w.container_ref, char(92), '/'), '/saved-filter-evaluations/') > 0
GROUP BY w.archived;

SELECT r.status, count(*) AS runs
FROM agent_runs r
JOIN workspaces w ON w.id = r.workspace_id
WHERE instr(replace(w.container_ref, char(92), '/'), '/saved-filter-evaluations/') > 0
GROUP BY r.status;
```

- 定義・キャッシュ・レシートがあれば、件数を報告し、オーナーと保全先および適用可否を確認する。レシートには過去の入力と結果が含まれ得る。バックアップの閲覧権限は元DBと同等に制限する。評価の予約または稼働中Runがあれば、その識別子と状態を確認し、既存処理が終了してから再集計する。
- `asset_dir()/saved-filter-evaluations`（インスタンス指定時は `$LVK_INSTANCE_DIR/data/saved-filter-evaluations`）の直下をシンボリックリンクをたどらずに列挙し、種別と件数を記録する。子ディレクトリはWorkspace ID名で作成されていた。Workspaceの `container_ref` と、稼働中Run・子プロセスの作業パスとの対応を確認する。
- 評価専用の実行制限も廃止される。旧評価Workspaceは、新規実行に使わず、必要なら履歴を保持できる方法で退役させる。ファイルが必要ならアクセスを制限した保管先へコピーし、件数と元パスを記録する。使用中のプロセスや別用途からの参照がなく、履歴の閲覧と復元に必要な保全が済んだことを確認してから、退役・移動・削除の扱いを決める。

## 旧バイナリへの切り戻し

移行後のDBには旧バイナリが持たないマイグレーション履歴が残るため、そのDBで起動すると `VersionMissing(20261201000000)` になる。旧バイナリへ切り戻す場合は、事前に検証した移行前DBを復元してから起動する。

## 同梱の開発seed

既存の `dev_assets_seed/db.sqlite` をコピーして初回起動すると、`VersionMismatch(20250620212427)` が発生する。独立レビューで基準mainと候補の両方に再現した。隔離試験には新規の一時DBを使う。
