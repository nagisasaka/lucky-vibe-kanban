---
type: concept
title: Repository Memory
description: Run の意味記録、Git、Wiki と回復 artifact の境界。
tags: [repository-memory, manifest, openwiki, reconciliation]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-24T17:11:28.787Z
sources:
  - id: openwiki-source-cb3e4a3551187594e70b8e40
    resource: repo://assets/instructions/openwiki/maintenance.md
  - id: openwiki-source-21149aa9001849998cda42a2
    resource: repo://crates/db/src/models/repository_state/manifests.rs
  - id: openwiki-source-625a31e6d7c4d3232d9fe66d
    resource: repo://crates/execution-host/src/source.rs
  - id: openwiki-source-a63f928e1639ddcd68543253
    resource: repo://crates/git/src/wiki_projection.rs
  - id: openwiki-source-3ec71fa8cd8936e31e523736
    resource: repo://crates/server/src/remote_mcp/integration_read.rs
  - id: openwiki-source-0545bff1ae2507a92137efaf
    resource: repo://crates/server/src/remote_mcp/repository_wiki.rs
  - id: openwiki-source-595d5d0308d670e38ef27fbf
    resource: repo://crates/server/src/routes/integrations/admission.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-303d74f74def684d4690dea9
    resource: repo://crates/server/src/routes/workspaces/git.rs
  - id: openwiki-source-27c2433bab843f01a51418b1
    resource: repo://crates/server/src/routes/workspaces/pr.rs
  - id: openwiki-source-110c99f4b05152335c067c71
    resource: repo://crates/services/src/services/openwiki/sync_input.rs
  - id: openwiki-source-8769f7f91e6dd954b9b6bf58
    resource: repo://crates/services/src/services/openwiki/sync_scope.rs
  - id: openwiki-source-6067be8d6f85caa8ac03638f
    resource: repo://crates/services/src/services/repository_memory.rs
generated: { by: "codex", at: "2026-12-24T17:11:28.787Z" }
---

# Change Manifest・Run 完了と Wiki

[Change Manifest](change-manifest.md) は coding Run の目的、変更と判断を伝える記録であり、[Wiki](wiki.md) は統合済み source についての知識である。Session の私的な会話、Git の実際の変更、記録された意図は異なる。現行動作は source・tests・設定で確かめ、Manifest や Notes の理由を裏付けのない実装契約にしない。[型](../../crates/utils/src/repository_memory.rs)・[操作の段階](../quickstart.md#操作の段階)

| 確かめたい事実 | 正本 |
| --- | --- |
| Run が何を変更したか | 固定した Git commit と changed paths |
| 何を意図して変更したか | Run の Change Manifest と採用時の Issue |
| 何を公開したか | 対象 branch、Wiki publication と receipt |

## Run から確定記録へ

通常の成功 coding Run では host が Repo・Workspace・Run と開始 base を固定し、agent の semantic draft に Git から得た changed paths と source commit を結び付ける。draft は目的、要約、振る舞い・構造・不変条件、判断、見送り案、未決点と検証要約を運ぶ。Git identity や対象ファイルをモデルの申告だけで決めない。[完了](../../crates/services/src/services/repository_memory.rs)・[型](../../crates/utils/src/repository_memory.rs)

変更なしでは空の Manifest や余分な commit を作らない。変更があり draft が欠落・不正な場合は原本を保持し、意図・理由・試験が不明と明示した Git-only checkpoint に縮退する。I/O 障害と Git の不整合は完了処理で報告する。DirectFolder、Review、制御 Run などを一律に通常 coding の自動 commit とみなさない。[完了処理](../../crates/services/src/services/repository_memory.rs)・[Workspace](workspace.md)

確定 Manifest は instance DB の `(repository_id, Run ID)` をキーとする不変 record である。同一内容の再送は許し、同じ identity の異なる内容や Workspace 不一致は拒否する。旧 event ファイルを通常読取 fallback としない。[DB model](../../crates/db/src/models/repository_state/manifests.rs)

通常 Run の未完了処理は後続 Run や Push・Force Push・PR 作成時に再実行しない。hook が拒否した変更を修正できるようにするため、Manifest の欠落も許容する。Git 操作前の活動中 Run の確認は残る。[通常 Run の警告](change-manifest.md#通常-run-の終了時に確認すること)を確認する。

任意の `manifest_in_commit_body` は既定 OFF で、ON なら通常 source commit に人が読める意味要約を併記する。DB 正本を commit 本文から再構築する機能ではない。[完了処理](../../crates/services/src/services/repository_memory.rs)・[整形](../../crates/utils/src/repository_memory.rs)

## 統合と Wiki を分ける

通常 Workspace の `openwiki/` は Git 管理ファイルとして扱い、Wiki 単独の変更やソースとの混在も通常の完了・統合の対象にする。正規の Wiki 保守では、固定基点の tree に許可された Wiki 成果物を反映する。[完了処理](../../crates/services/src/services/repository_memory.rs)・[保守](../operations/openwiki-maintenance.md)

[Auto-merge](formal-integration.md) は受付時に source commit と選択 event を固定し、同じ専用会話で候補・検証・有効な Wiki 更新を行う。Host は code SHA、Wiki SHA、完成候補と証拠を照合してから公開する。source 統合、Wiki 完了、Git 公開、receipt と現在の鮮度は別の事実である。

起点 SHA を指定した Sync は選択した Change Manifest を順序付きの単一 JSON 配列に凍結する。ホストは Repository、保守 Workspace、source、target、scope、イベントの識別子と資料の digest を照合する。旧 Run を再開するときは、保存済みの番号付き資料を当時の digest で検証する。全体 Sync や選択結果が空の Sync はソースを調べる。自動マージは受付で固定した採用イベントを参照する。[Sync 入力](../../crates/services/src/services/openwiki/sync_input.rs)・[Auto-merge の受付](../../crates/server/src/routes/integrations/admission.rs)

対象 branch の Git は現在の Wiki 本文と存在の正本である。Sync の結果は該当 Run と Workspace に、正式自動マージの公開は既存の自動マージに記録する。正常な no-op も結果として保持される。`Available` は Wiki の存在を表し、全範囲の鮮度や個別 Manifest の反映完了を保証しない。[Wiki の状態](../../crates/server/src/routes/openwiki.rs)・[Run の公開証拠](../../crates/server/src/remote_mcp/repository_wiki.rs)

## 保存先と回復

Repository ごとに文書保守方式を設定する。OpenWiki 保守で使うリポジトリ固有の指示は Git 管理の `openwiki/INSTRUCTIONS.md` に置く。共通の執筆方針と操作別の指示は LVK の同梱資産から供給する。正規の公開では固定基点にあるユーザーの指示ファイルを保全する。設定と操作手順は [OpenWiki 保守](../operations/openwiki-maintenance.md) を参照する。[保守指示](../../assets/instructions/openwiki/maintenance.md)・[公開 tree](../../crates/git/src/wiki_projection.rs)

確定 Manifest、Wiki の設定・所有者と公開 checkpoint、Run の結果と記録済みの警告イベントは instance DB に置く。旧同期台帳は現行処理から外れ、既存行の物理削除はこの移行に含まれない。固定 Sync 入力は復旧用の管理 tmp に置く。共有 persistent はユーザーが保持する成果物に使う。[path と cleanup](../../crates/utils/src/repository_memory.rs)・[DB state](../../crates/db/src/models/repository_state.rs)

Repo の Wiki lock、短い publication lock は異なる寿命を持ち、モデルの実行中に publication lock を保持しない。公開・照合と後続読取の完了を確認してから管理 artifact を掃除する。中断や失敗では保存された入力と公開記録を照合する。[lock と cleanup](../../crates/utils/src/repository_memory.rs)・[保守の回復](../operations/openwiki-maintenance.md)

読取専用 observer は DB 設定がなければ未設定とし、閲覧だけで管理ディレクトリを作成しない。逆に必要な凍結入力の欠損や破損は成功へ補完しない。[reader](../../crates/db/src/models/repository_state.rs)

通常の source event や backlog の発生は別 Wiki agent の自動起動を意味しない。保存済み owner の回復と、新規の明示保守受付を区別する。初期生成・全面再構成・Sync の受付と中断回復は [OpenWiki 保守](../operations/openwiki-maintenance.md) を参照する。[受付と回復](../../crates/server/src/routes/openwiki.rs)

コミット後の Manifest 保存失敗、固定入力の変更、lock と cleanup は個別の fixture で検査する。これらは live DB の移行や実 provider の受入を証明しない。[Sync tests](../../crates/services/src/services/openwiki/sync_input.rs)・[memory tests](../../crates/services/src/services/repository_memory.rs)
