# 廃止スキーマの移行検証

LOCAL-648では `20261210000000` でWorkflow専用6表とorchestration専用9表を退役させる。旧版の保守が未確定の場合は移行を中断し、旧版で終端と公開結果の確定後に再実行できる。

`crates/db/tests/project_transfer.rs` の `workflow_retirement_preserves_project_package_and_publication` は旧版のDBに生成Issue、Workspace、通常Run・会話、Manifest、旧親、公開checkpointを作成する。保守中の移行拒否、終端後の移行、移行前後のProject transfer内容と公開記録の一致を検証する。`crates/db/tests/retire_upstream_schema.rs` は以前の移行を含めてfreshとupgradeのschema、FK、integrity、移行失敗からの再実行を検証する。

```sh
node scripts/dev-cargo.mjs test -p db --test project_transfer --test retire_upstream_schema
```

`verify_snapshot.py` はLOCAL-516で取得した隔離snapshotと同時点の `migrate_compat` の比較に使用した検証器である。LOCAL-516時点の記録を以下に示す。

## 2026-11-26 の初回実装検証（原子性修正前）

基準mainは`345045186390deaa1dbfde6ea2be3e3374d40fae`。
読み取り専用backup由来の隔離snapshotと空DBを正規migratorで移行し、最終SQLの
SHA384/適用receipt一致、両schema一致、FK違反0、integrity=okを確認した。
現行95テーブルの全行hashと件数、sqlite_sequenceが一致し、agent_events 180,305件、
workflow_runs 7件、node_executions 43件、workflow_attempts 2件を保全した。
表は106→97、索引は293→259、trigger 65・view 1は維持。

SQLx生成/検査、型生成/検査、frontend型検査、対象Rust回帰294件とWorkflow frontend
119件が成功。DB回帰にはProject transfer、添付FK、Workspace更新と撤去migrationを含む。
旧保存フィルター移行テストは、廃止表まで永久保持を要求しないよう対象migration版までの
検証に限定して再確認した。ファイルログとGit branch rename/rollbackも成功。

web-core scoped lintには変更前から同一の未使用binding 4エラーとeffect cleanup 1警告が残る。
UI scoped lintは成功。SQLx checkはunused query警告を伴って成功した。
全backend Clippy、ブラウザlifecycle/実GUI、実エージェント・外部サービスE2Eは未実施。
既存WALテストに含まれる小規模な時間計測は性能比較の根拠に採用していない。
稼働DBの変更、main統合、push、配備、再起動は行っていない。
