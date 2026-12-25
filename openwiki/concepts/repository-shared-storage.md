---
type: concept
title: Project shared storage
description: Project共有persistent/cacheとWorkspace localの配置、所有権、寿命と移行境界。
tags: [project, storage, workspace, lifecycle]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T03:33:29.159Z
sources:
  - id: openwiki-source-ee3402376158b058c61f2bca
    resource: repo://assets/project-shared-readme.md
  - id: openwiki-source-5f083da2f629bcd57e386ad4
    resource: repo://crates/db/src/models/workspace.rs
  - id: openwiki-source-a3956271cbf62ae0786e7fc7
    resource: repo://crates/executors/src/env.rs
  - id: openwiki-source-209cf31759691c1167d30e1b
    resource: repo://crates/git/tests/git_ops_safety.rs
  - id: openwiki-source-343f68138e6e2d3312d2774c
    resource: repo://crates/local-deployment/src/container.rs
  - id: openwiki-source-8ab39f439cdb152ec09eb06c
    resource: repo://crates/server/src/remote_mcp/environment_files.rs
  - id: openwiki-source-f1f6d741731d4c0b4e9e6cac
    resource: repo://crates/server/src/routes/shared_storage.rs
  - id: openwiki-source-19419edea1d312cc9f07ef2d
    resource: repo://crates/utils/src/path.rs
  - id: openwiki-source-0b2eb3f83fc86f6a66a94a46
    resource: repo://crates/utils/src/shared_storage.rs
  - id: openwiki-source-7d5590729f3e0f42d994b0e8
    resource: repo://crates/workspace-manager/src/shared_resources.rs
  - id: openwiki-source-72c47715f7c5cb04796dd198
    resource: repo://deploy/INSTANCE.md
generated: { by: "codex", at: "2026-12-25T03:33:29.159Z" }
---

# Project shared storage

Project shared storage は同じ [Project](project.md) の [Workspace](workspace.md) 間で使う Git 外の保持領域である。成果物の保存先、一時生成物の寿命、cache の整理や旧配置からの移行を判断するときに読む。[操作の段階](../quickstart.md#操作の段階)

LOCAL-426 は、同じ Repository を別 Project に登録したときの意図しない共有を避けるため、共有の所有者を Project にそろえた。一時生成物は Workspace の寿命に合わせるため local に分離した。Project 間 cache 共有、多段の共有設定、新しい掃除サービスは導入していない。[採用時の意図](../../docs/changes/2026-11-25-LOCAL-426-083a63dc.md)

一時ファイル、再生成可能な中間物、保持すべき成果物の順に、必要な寿命を判断してから置き場所を選ぶ。

## 配置と寿命

LVK 管理 Workspace は、各 Repository の外にある非 Git の共通 root を入口にする。共有実体は instance の `runtime/project-shared/<Project UUID>/` にあり、表示名や選択 Repository の組合せに依存しない。[配置](../../crates/utils/src/path.rs)・[生成](../../crates/workspace-manager/src/shared_resources.rs)

| 入口 | 範囲と用途 | 寿命 |
| --- | --- | --- |
| `root/.lvk/shared/persistent/` | 同じ Project の Workspace 間で保持したい成果物・設定 | Workspace の物理削除後も残る |
| `root/.lvk/shared/cache/` | 同じ Project の Workspace 間で再生成できる中間物 | Workspace の物理削除後も残る |
| `root/.lvk/local/` | 同じ Workspace の複数 Session で使う一時出力・試験DB・ログ | 管理 Workspace の実体削除で消える |

local は他の Workspace とは共有しない。Run・Session の完了や通常再起動では消さず、TTL や周期掃除もない。archive という論理状態と実体削除は別である。残す必要のある結果は実体削除前に適切な保持先へ移す。[Workspace の削除境界](workspace.md#共有領域と寿命)・[案内](../../crates/utils/src/path.rs)

共有 tmp はない。[添付原本](issue-collaboration.md#添付と通知) はインスタンスの data にあり、Issue または Workspace が所有する。確定 Change Manifest と Wiki 設定は Repository ごとに DB で管理する。システムの復旧journalや内部tmp/cacheを利用者向け共有領域と混同しない。[Change Manifest](change-manifest.md)・[README](../../README.md)

## Project文脈と実行権限

Project は保存済み Workspace 関連付けまたは Integration の明示的な実行文脈から決める。関連付けの候補が一つに決まらない場合は共有なしとし、Repository の登録先から推測しない。Project 未確定でも管理共通 root の local は利用できる。明示的な Project を持つ OpenWiki の関連付けは維持する。[文脈解決](../../crates/db/src/models/workspace.rs)・[準備](../../crates/local-deployment/src/container.rs)

新規・再開時の準備は LVK 管理の共通 root を対象にする。External／DirectFolder の利用者所有ディレクトリにはこの配置を生成せず、管理 Workspace の分離・物理削除保証を適用しない。既存の通常ディレクトリや別の symlink と衝突すれば上書きせず失敗する。[所有権と準備](../../crates/local-deployment/src/container.rs)・[リンク検査](../../crates/workspace-manager/src/shared_resources.rs)

Project が確定した Workspace の共有準備では、`root/.lvk/shared/README.md` が存在しないときに同梱の固定アセットを配置する。同名のエントリがあれば、そのまま保持する。[配置処理](../../crates/workspace-manager/src/shared_resources.rs)・[固定アセット](../../assets/project-shared-readme.md)

上位AIが Runtime MCP で共有データを扱うときは、`runtime/project-shared/<Project UUID>/` 以下の実体の絶対パスを指定する。共通 root の共有リンクには直接ファイル API の symlink 制約が適用される。実体へのアクセスにも、既存のファイル許可 root、scope、OS 権限が適用される。[実行権限](runtime-access.md)

local と共有領域の利用案内は、実行に書込みが許可される場合に限る。readonly・reporting・意味推論は既存の保護rootと実行制限を維持し、案内のために権限を広げない。共有rootを知っていることは書込許可やOS sandboxの証明ではない。[起動境界](../../crates/local-deployment/src/agent_run_port.rs)・[実行権限](runtime-access.md)

## cache容量の確認と整理

容量とcache削除は Project 設定にある。API は `GET /api/projects/{project_id}/shared-storage` と `DELETE /api/projects/{project_id}/shared-storage/cache` で、Repository 単位の操作ではない。persistent と旧 tmp は削除APIの種類として受け付けない。[API](../../crates/server/src/routes/repo.rs)・[許可する種類](../../crates/utils/src/shared_storage.rs)

1. 対象 Project を確認し、共有cacheを使用する作業を終了させる。削除は同じ Project の全 Workspace に影響する。
2. Project 設定で容量を取得し、必要なら手動で更新する。読取失敗や欠損はゼロ容量と見なさない。
3. cache削除を選び、確認表示の Project と対象を照合して実行する。
4. 成功後は返された容量を確認する。失敗時も一部が削除済みの場合があるため、再取得して実状態を確認する。

server は Project 内の活動中Run、未収束process、Wiki準備・保守を確認して削除を拒否する。この確認はその時点の状態であり、後からの起動や外部ツールとの排他ロックではない。filesystem操作はリンクを辿らず、rootや対象の差替えを拒否する。[活動検査](../../crates/server/src/routes/shared_storage.rs)・[filesystem検査](../../crates/utils/src/shared_storage.rs)・[確認UI](../../packages/web-core/src/shared/dialogs/settings/settings/SharedStorageSettings.tsx)

## 旧配置からの移行

<a id="repository-shared-storage"></a>

旧配置では子 Repository に共有リンクを置いていた。現行の準備は共通 root だけを管理する。子 Repository 内の `.lvk/shared/` や `.lvk/attachments/` は利用者のファイルとして扱い、旧リンクの解除や Git の除外規則の追記を行わない。既存の ignore 規則は引き続き有効である。[共有の準備](../../crates/workspace-manager/src/shared_resources.rs)・[Git の試験](../../crates/git/tests/git_ops_safety.rs)

旧データの整理は、利用経路の切替と必要な保持物を確認した後の明示的な運用である。インスタンスの切替では Project の persistent を新しい runtime の対応位置に保全し、保持した旧 worktree のリンクを再確認する。[インスタンス切替](../../deploy/INSTANCE.md)採用Issueにある特定環境の削除判断を、全利用者のpersistent自動削除へ一般化しない。この実装やWikiの更新は、稼働環境の切替・旧共有実体の削除完了を意味しない。

LVK本体の再利用するpreview設定は `scripts/ui4-preview.vite.config.mjs` に移し、可変出力は共通rootのlocalに置く。検証コマンド設定はLOCAL-503によるRepositoryのDB設定を維持する。他の利用者Repositoryの任意の `.lvk` 設定やGit履歴を一括削除しない。[開発手順](../operations/development.md)・[検証設定](formal-integration.md#検証の選択と証拠)

共有領域の単体試験は Project 分離、local、Project 変更時の共有リンク、固定 README の配置と同名ファイルの保持を扱う。隔離 HTTP 試験は cache 操作と Repository 検証設定を、ブラウザ fixture は表示・確認・失敗を扱う。検証範囲は隔離環境まで。[共有領域の単体試験](../../crates/workspace-manager/src/shared_resources.rs)・[隔離HTTP試験](../../crates/server/src/routes/shared_storage_http_tests.rs)・[ブラウザfixture](../../tests/shared-storage/browser.mjs)
