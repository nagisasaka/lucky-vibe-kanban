---
type: operation
title: OpenWiki 保守
description: Repository Wiki の受付、所有、生成、検証と公開。
tags: [openwiki, maintenance]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-09T20:16:49.431Z
sources:
  - id: openwiki-source-73a2f1e62857401883667045
    resource: repo://assets/openwiki-instructions.md
  - id: openwiki-source-0545bff1ae2507a92137efaf
    resource: repo://crates/server/src/remote_mcp/repository_wiki.rs
  - id: openwiki-source-231241ac3c842dcd67525890
    resource: repo://crates/server/src/routes/openwiki.rs
  - id: openwiki-source-251033c862e5156391353c53
    resource: repo://crates/server/src/workflow_runtime/bootstrap_tests.rs
  - id: openwiki-source-da8c4a13aea0bac33b3f0a35
    resource: repo://crates/services/src/services/openwiki.rs
  - id: openwiki-source-7277adee5c65e8d79143e722
    resource: repo://crates/services/src/services/openwiki/bootstrap.rs
  - id: openwiki-source-fa966dc92e5b940e2e3155e3
    resource: repo://crates/services/src/services/openwiki/completion.rs
  - id: openwiki-source-6587baa3a468f41830b5e420
    resource: repo://crates/services/src/services/openwiki/inventory.rs
  - id: openwiki-source-0cd94f38cc1a16e284fe2b1c
    resource: repo://packages/web-core/src/features/wiki/ui/WorkspaceWikiPanel.tsx
  - id: openwiki-source-e43fc86a21c713666db8bb2b
    resource: repo://packages/web-core/src/shared/components/MarkdownPreview.tsx
generated: { by: "codex", at: "2026-12-09T20:16:49.431Z" }
---

# OpenWiki の生成・同期・回復

OpenWiki は統合済み source を対象とする repository memory である。[Change Manifest と source checkpoint](../concepts/repository-memory.md) は意味の手掛かりであり、現在の実装は source、tests、設定で検証する。[操作の段階](../quickstart.md#操作の段階)を区別する。単独保守は明示要求で開始し、pending event や再起動だけから新しい writer を自動生成しない。[受付](../../crates/server/src/routes/openwiki.rs)

| 目的 | 入口 |
| --- | --- |
| 既存 Wiki を最新の source に合わせる | 対象 branch を固定して Sync する |
| 初期生成または既存 Wiki を全面再構成する | Bootstrap の Generate と独立 Review を使う |
| 統合する変更に Wiki を含める | Auto-merge の候補上でコード検証の後に更新する |

## 開始と所有

Repository settings で有効化し、local target branch と言語を選ぶ。未解決の source integration や、選択 branch に必要な統合 commit がない場合は開始しない。既存 Wiki は通常 Sync、初期生成は Bootstrap を使う。外部 MCP の Sync は既存 Wiki を対象とし、暗黙に初期生成しない。専用 [execution-only Workspace](../concepts/workspace.md#操作用途と実行所有者) と owner は準備中から保護される。[受付](../../crates/server/src/routes/openwiki.rs)・[存在判定](../../crates/services/src/services/openwiki.rs)

Bootstrap は固定 source に対する生成、独立 review、必要な refinement と host 公開の各段階を分ける。writer は保存された指示と ignore を守り、登録済み OpenWiki integration の lifecycle を完了する。review の完了は指摘がないことと同義ではない。通常 Sync は同じ独立 review を毎回実施する方式ではない。[Bootstrap 契約](../../crates/services/src/services/openwiki/bootstrap.rs)

Generate は writer 操作の監査された完了を必要とする。Refine は操作不要と検証できた場合に変更なしでも完了できるが、開始した操作はいずれも監査された `openwiki_finish` の complete が必要である。既定テンプレートは有効な旧知識と入口リンクを守りながら、読者の目的に沿った構成を許す。[writer 契約](../../crates/services/src/services/openwiki/bootstrap.rs)・[既定指示](../../assets/openwiki-instructions.md)

共通の既定指示は、主要概念を正規名の個別ページで見つけやすくし、概念間の関係をリンクで説明する方針を示す。小さな話題は節で扱え、すべての用語にページを強制しない。ホストは lifecycle、完了証跡、根拠の検証と managed index の契約を引き続き担う。設定画面に保存された指示は既定テンプレートに代わって使われる。リポジトリ内の旧指示ファイルは自動採用されない。[既定指示](../../assets/openwiki-instructions.md)・[writer 契約](../../crates/services/src/services/openwiki/bootstrap.rs)

対象 branch に旧 `openwiki/INSTRUCTIONS.md` がある場合、設定画面から内容を編集欄へ取り込める。未保存の編集がある間は取り込みできず、取り込みだけでは DB に保存されない。保存・解除は Git や公開 Wiki を変更しない。適用と自動マージの選択は [指示設定の境界](../concepts/repository-memory.md#保存先と回復) を参照する。[設定 API](../../crates/server/src/routes/openwiki/management.rs)・[設定画面](../../packages/web-core/src/shared/dialogs/settings/settings/RepositoryWikiFilesSettings.tsx)

既定テンプレートは、構成、処理順序、データフローなどが伝わりやすくなる場合に、統合済みソースで裏付けた GitHub 互換の `mermaid` フェンスを勧める。Workspace の Wiki 本文は共通 Markdown プレビューで表示する。Mermaid フェンスは[図のレンダラ](../concepts/issue.md#文書での-mermaid-表示)に渡し、他のコードブロックはコードとして表示する。[既定作図指示](../../assets/openwiki-instructions.md)・[Workspace の Wiki 表示](../../packages/web-core/src/features/wiki/ui/WorkspaceWikiPanel.tsx)・[Markdown プレビュー](../../packages/web-core/src/shared/components/MarkdownPreview.tsx)

保存済み個別指示を使用する Repository では、アプリ同梱の既定テンプレート更新だけで有効指示は変わらない。設定画面は有効指示の digest と最後に適用した digest を照合し、未適用を表示する。初回の digest が不明で保存済み個別指示がある場合も未適用になる。[指示の選択と表示](../../crates/server/src/routes/openwiki.rs)

全面再構成の Generate では旧版を固定 commit から読み、既存の指示と ignore を引き継いで `update` の強制実行を完了する。対象ページの計画、作成、提出、finish は登録済み lifecycle で進める。ホストが提供する文書索引は探索の手掛かりであり、実装や内容網羅性を証明しない。[全面再構成と索引](../../crates/services/src/services/openwiki/bootstrap.rs)・[索引の形式](../../crates/services/src/services/openwiki/inventory.rs)

## 受付・実行・公開・鮮度

MCP からは `get_wiki_status` で対象 branch、Git 上の source と既存 Wiki を確認し、`sync_wiki` に安定 request ID と期待値を渡す。全体 Sync は現在の source を読み、`from_commit` を指定した Sync はその祖先からの範囲を調べる。応答不明なら同じ入力と request ID の receipt を確認する。受付成功や AgentRun 成功だけでは host の publication 完了にならず、owner、Run、checkpoint と保存結果を照合する。`get_run(section=wiki_result)` で該当 Run の公開根拠を確認する。`Available` は既存 Wiki の存在を表し、過去の成功記録は当時の対象と範囲に属する。[MCP](../../crates/server/src/remote_mcp/repository_wiki.rs)・[receipt](../../crates/server/src/remote_mcp/operations.rs)

自動マージ中の Wiki 更新は同じ候補で code 検証の後に行い、code commit と Wiki commit、最終公開を区別する。変更途中の setup や journal を手で修復して guard を回避せず、所有者の回復経路を使う。[正式 Integration](../concepts/formal-integration.md)

通常終端は既存 Run の購読から処理し、書込前に限り公開ガードの短い競合待ちを行う。書込開始後は保存 checkpoint と Git を照合する。証拠不足では未確定を保持する。起動時は実行中の既存 Sync を再購読し、対象操作時にも前回の予約・writer・公開結果を確認する。停止した writer の再実行は明示的な Sync で行う。正常終了と確認済み中断では所有を解放してから archive を扱う。[終端と再購読](../../crates/server/src/routes/openwiki.rs)・[Git 公開と照合](../../crates/services/src/services/openwiki.rs)

中断後の監査では、同じ所有 Run の正しい再開と終了を確認する。再開前の `next_page` に対する既知の非変異拒否は厳密な引数と監査結果が一致する場合に限って回復でき、未知のエラーや異なる Run は公開証跡として受け入れない。[完了検査](../../crates/services/src/services/openwiki/completion.rs)

## Bootstrap の回帰検証

Generate にだけ `Documentation evidence (Generate):` の補助指示を付ける。Review と Refine は保存済み指示と各 phase の契約を使い、この Generate 専用補助を引き継がない。runner fixture は実 request と Refine prompt に対して、その存在・不在を対称に検査する。[prompt 構築](../../crates/services/src/services/openwiki/bootstrap.rs)・[runner fixture](../../crates/server/src/workflow_runtime/bootstrap_tests.rs)

Bootstrap の公開 fixture は、Generate／Review／必要な Refine を経ても公開が一度だけであることと、公開変更パスが生成 Wiki だけであることを検査する。fixture の一時 `openwiki/INSTRUCTIONS.md` は公開前に復元され、生成ページと一緒には commit されない。writer が指示ファイルや setup を手で戻す手順ではない。[公開検証](../../crates/server/src/workflow_runtime/bootstrap_tests.rs)

Reviewer の provider 設定と writer tool の境界は [Agent providers](../integrations/agent-providers.md#openwiki-の独立-reviewer) を参照する。これらの fixture は隔離された起動・公開契約を検証し、実 provider 応答やライブ Wiki の内容受入を証明しない。
