---
type: operation
title: OpenWiki 保守
description: Repository Wiki の受付、所有、生成、検証と公開。
tags: [openwiki, maintenance]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-25T12:48:54.116Z
sources:
  - id: openwiki-source-011958f4bffc1a787c2aa476
    resource: repo://assets/instructions/auto-merge/general.md
  - id: openwiki-source-9bf2ea5ae8e18bf3ad0e9d19
    resource: repo://assets/instructions/openwiki/authoring-guidelines.md
  - id: openwiki-source-9b482ba85408307bb44c5da1
    resource: repo://assets/instructions/openwiki/initialize.md
  - id: openwiki-source-cb3e4a3551187594e70b8e40
    resource: repo://assets/instructions/openwiki/maintenance.md
  - id: openwiki-source-7b85a50cbbd049469a2623de
    resource: repo://assets/instructions/openwiki/rebuild.md
  - id: openwiki-source-a63f928e1639ddcd68543253
    resource: repo://crates/git/src/wiki_projection.rs
  - id: openwiki-source-0545bff1ae2507a92137efaf
    resource: repo://crates/server/src/remote_mcp/repository_wiki.rs
  - id: openwiki-source-595d5d0308d670e38ef27fbf
    resource: repo://crates/server/src/routes/integrations/admission.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-79cca50cc03fbe39bcd5a22c
    resource: repo://crates/server/src/routes/openwiki/completion.rs
  - id: openwiki-source-94b3d302470e0bb983b2b66a
    resource: repo://crates/server/src/routes/openwiki/maintenance_tests.rs
  - id: openwiki-source-fa966dc92e5b940e2e3155e3
    resource: repo://crates/services/src/services/openwiki/completion.rs
  - id: openwiki-source-a2aa8cef2bdada18779e5370
    resource: repo://crates/services/src/services/openwiki/management.rs
  - id: openwiki-source-110c99f4b05152335c067c71
    resource: repo://crates/services/src/services/openwiki/sync_input.rs
  - id: openwiki-source-3bef0d0bfd4066b26b945f6c
    resource: repo://crates/services/src/services/wiki/openwiki.rs
  - id: openwiki-source-0cd94f38cc1a16e284fe2b1c
    resource: repo://packages/web-core/src/features/wiki/ui/WorkspaceWikiPanel.tsx
  - id: openwiki-source-e43fc86a21c713666db8bb2b
    resource: repo://packages/web-core/src/shared/components/MarkdownPreview.tsx
  - id: openwiki-source-356ecdff44076964061792a9
    resource: repo://packages/web-core/src/shared/dialogs/settings/settings/RepositoryWikiFilesSettings.tsx
  - id: openwiki-source-dc6f4c4cab2e3c0c257312d5
    resource: repo://tests/openwiki/generation_live.py
generated: { by: "codex", at: "2026-12-25T12:48:54.116Z" }
---

# OpenWiki の生成・同期・回復

OpenWiki は統合済み source を対象とする 知識ベースである。[Change Manifest と source checkpoint](../concepts/change-manifest.md) は意味の手掛かりであり、現在の実装は source、tests、設定で検証する。[操作の段階](../quickstart.md#操作の段階)を区別する。単独保守は明示要求で開始し、pending event や再起動だけから新しい writer を自動生成しない。[受付](../../crates/server/src/routes/openwiki.rs)

| 目的 | 入口 |
| --- | --- |
| 公開済みの本文を読む | [Kanban board と Workspace の Wiki 閲覧](workspace-inspection.md#公開済みの-wiki-を読む) |
| 既存 Wiki を最新の source に合わせる | 対象 branch を固定して Sync する |
| 欠落 Wiki を初期生成する | Repository settings の Initialize Wiki から Codex Goal を開始する |
| 既存 Wiki を全面再構成する | Repository settings の Rebuild から Codex Goal を開始する |
| 統合する変更に Wiki を含める | Auto-merge の候補上でコード検証の後に更新する |

閲覧時は元リポジトリの対象ブランチの先端を一度だけ解決し、同じコミットで Wiki の有無を判定して本文を読む。生成を抑止している場合の生成物一覧と本文の走査範囲は `openwiki/` に限る。これにより、Wiki 外のファイル名が Wiki の検査規則に合わなくても閲覧できる。[参照元の決定](../../crates/server/src/routes/openwiki.rs)・[生成物一覧](../../crates/services/src/services/openwiki/management.rs)・[本文](../../crates/services/src/services/wiki/openwiki.rs)

## 開始と所有

Repository settings の文書保守方式は「無効」「OpenWiki」「一般文書」から選ぶ。単独の Initialize、Rebuild、Sync を使う場合は OpenWiki を選び、local target branch と言語を確認する。一般文書では Auto-merge に既存文書の必要な更新を任せる。未解決の source integration や、選択 branch に必要な統合 commit がない場合は開始しない。通常 Sync と外部 MCP の Sync には既存 Wiki が必要である。欠落時は設定画面で Initialize Wiki を選ぶ。専用 [execution-only Workspace](../concepts/workspace.md#操作用途と実行所有者) と owner は準備中から保護される。[受付](../../crates/server/src/routes/openwiki.rs)・[存在判定](../../crates/services/src/services/openwiki.rs)

初期生成と全面再構成は固定 source 上で通常の Codex Goal を各1本予約する。設定の言語と対象ソースの指示を使い、保守 Workspace の owner に Run ID を結び付けて終端を購読する。調査・生成・内容レビュー・修正の進め方は担当に任せる。固定 Workflow による旧 Generate、Review、Refine は退役した。[予約と所有](../../crates/server/src/routes/openwiki.rs)・[Goal の条件](../../crates/services/src/services/openwiki.rs)

初期生成は `openwiki_begin` の `init`、全面再構成は `update` と `force=true` を使う。開始した writer 操作は、同じ所有 Run の再開を含めて追跡され、source drift のない `openwiki_finish` の complete を要する。両操作は `openwiki/quickstart.md` の存在も検査する。[Goal の条件](../../crates/services/src/services/openwiki.rs)・[完了証跡](../../crates/services/src/services/openwiki/completion.rs)・[公開時の検査](../../crates/server/src/routes/openwiki.rs)

執筆には同梱の OpenWiki Skill と共通ガイドラインを使う。対象ソースに Git 管理の `openwiki/INSTRUCTIONS.md` があれば、リポジトリ固有の指示をそこから読む。設定画面で編集する Wiki ファイルは `.openwikiignore` である。[保守指示](../../assets/instructions/openwiki/maintenance.md)・[設定画面](../../packages/web-core/src/shared/dialogs/settings/settings/RepositoryWikiFilesSettings.tsx)

共通ガイドラインは、構成や処理順序が伝わりやすくなる場合に、統合済みソースを根拠に GitHub 互換の `mermaid` フェンスを使うよう勧める。Workspace は共通 Markdown プレビューで描画する。[執筆方針](../../assets/instructions/openwiki/authoring-guidelines.md)・[Markdown プレビュー](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)

全面再構成の準備は作業ツリーから旧生成物を除去し、人間管理の指示と ignore を保全する。旧版を参照する場合は固定 commit の Git オブジェクトを読む。writer は現行のソースを根拠に知識を引き継ぎ、廃止ページを整理する。[生成範囲と旧版の参照](../../crates/services/src/services/openwiki/management.rs)

## 受付・実行・公開・鮮度

MCP からは `get_wiki_status` で対象 branch、Git 上の source と既存 Wiki を確認し、`sync_wiki` に安定 request ID と期待値を渡す。全体 Sync は現在の source を読み、`from_commit` を指定した Sync はその祖先からの範囲を調べる。応答不明なら同じ入力と request ID の receipt を確認する。受付成功や AgentRun 成功だけでは host の publication 完了にならず、owner、Run、checkpoint と保存結果を照合する。`get_run(section=wiki_result)` で該当 Run の公開根拠を確認する。`Available` は既存 Wiki の存在を表し、過去の成功記録は当時の対象と範囲に属する。[MCP](../../crates/server/src/remote_mcp/repository_wiki.rs)・[receipt](../../crates/server/src/remote_mcp/operations.rs)

単独 Sync で選んだ Change Manifest がある場合、保守 Workspace ごとに `tmp/openwiki-sync/<Workspace UUID>/manifests.json` に配列を固定する。公開前に Repository、保守 Workspace、source、対象 branch、同期範囲と資料の内容をダイジェストで照合する。空の選択では資料ファイルを必要としない。必要な資料の欠損や不一致では公開を止め、所有 Run と同期範囲を確認する。終了処理が管理用の一時資料を片付ける。自動マージでは受付で固定した採用イベントを参照する。[同期入力](../../crates/services/src/services/openwiki/sync_input.rs)・[受付](../../crates/server/src/routes/integrations/admission.rs)

初期生成・再構成・Sync の公開親は保守開始時に固定した source commit である。ホストはその tree から公開候補を組み立て、許可した `openwiki/` 成果物の追加・変更・削除を反映する。`openwiki/INSTRUCTIONS.md` と `openwiki/` 外のファイルには固定基点の内容・属性を使う。Auto-merge で OpenWiki を使う際は、保守開始前に `prepare_wiki` が記録したコード SHA が投影基点になる。[公開 tree](../../crates/git/src/wiki_projection.rs)・[単独保守の公開](../../crates/services/src/services/openwiki.rs)[正式 Integration](../concepts/formal-integration.md)

通常終端は既存 Run の購読から処理し、書込前に限り公開ガードの短い競合待ちを行う。書込開始後は保存 checkpoint と Git を照合する。証拠不足では未確定を保持する。起動時は既存の保守 Run を照合し、所有者が一致する継続中の Run を再購読する。対象操作時にも前回の予約・writer・公開結果を調べる。判明した状態に応じ、Repository settings で明示的に保守操作を選ぶ。正常終了と確認済み中断では所有を解放してから archive を扱う。[終端と再購読](../../crates/server/src/routes/openwiki.rs)・[Git 公開と照合](../../crates/services/src/services/openwiki.rs)

中断後の監査では、同じ所有 Run の正しい再開と終了を確認する。Auto-merge では同じ所有者と Session の Run を順に照合する。未送信を証明して `released` となった Attempt は停止確認を満たすが、writer の監査証拠には使わない。実行済みの Attempt には開始・停止の記録と監査を要求し、実行の重なりを拒否する。停止確認が不足している間は Workspace の cleanup を保留する。[writer の停止と監査](../../crates/server/src/routes/openwiki/completion.rs)

再開前の `next_page` に対する既知の非変異拒否は厳密な引数と監査結果が一致する場合に限って回復でき、未知のエラーや異なる Run は公開証跡として受け入れない。[完了検査](../../crates/services/src/services/openwiki/completion.rs)

## 完了と公開の回帰検証

初期生成の隔離 fixture は Git 公開と生成 Issue の Done を照合する。全面再構成で `quickstart.md` が欠ける場合は Git を更新せず、生成 Issue を In Review にする。実モデルの隔離 fixture は通常 Goal の一時停止と続行、保護ファイルの保全、旧ページと Claim の退役、取消時の Git 保持を検査できる。[サーバー fixture](../../crates/server/src/routes/openwiki/maintenance_tests.rs)・[実モデル fixture](../../tests/openwiki/generation_live.py)

隔離 fixture が検査する範囲は、指定されたシナリオの実行・公開契約である。実リポジトリの内容受入は生成結果を確認して判断する。
