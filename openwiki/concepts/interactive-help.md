---
type: concept
title: 対話ヘルプ
description: 稼働版の公開 source に基づく質問と版固定読取。
tags: [help, source, mcp, distribution]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-18T13:09:47.571Z
sources:
  - id: openwiki-source-137643156f359f0f06e93cc6
    resource: repo://assets/instructions/workspace/help.md
  - id: openwiki-source-a373f9a8da41f89b1ce1d5bd
    resource: repo://crates/server/src/bundled_source.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-2ac65265d4518e3d0e1d338e
    resource: repo://crates/server/src/remote_mcp/repository_read.rs
  - id: openwiki-source-4936f3b3e77c32b1d6e30fb0
    resource: repo://crates/server/src/repository_read.rs
  - id: openwiki-source-d40201a53108a0c612f229ef
    resource: repo://crates/server/src/routes/help.rs
  - id: openwiki-source-2a0e145e456438352b2e8e59
    resource: repo://packages/web-core/src/shared/components/InteractiveHelp.tsx
generated: { by: "codex", at: "2026-12-18T13:09:47.571Z" }
---

# 稼働版に基づく対話ヘルプ

対話ヘルプは稼働版に対応する公開 source、Wiki と履歴を参照して LVK の一般的な使い方を説明する。質問や会話の確認・取消・削除には Help UI を使う。質問をきっかけに変更が必要になったら、通常の Issue から統合までの流れへ進む。[Help HTTP ルート](../../crates/server/src/routes/help.rs)・[Issue から統合まで](../workflows/task-to-integration.md)・[操作の段階](../quickstart.md#操作の段階)

## 質問と会話

UI のガイドから質問を送ると、既定 coding agent の認証・利用条件が適用される。新規会話は asset directory の help 用 DirectFolder Workspace と Session を使い、Project を作らない。Git 内の作業場所は拒否するため、source 開発では `LVK_INSTANCE_DIR` を checkout 外に置く。[開始](../../crates/server/src/routes/help.rs)

Help は通常の [REVIEW](agent-run.md#実行モードと-plan-の完了) として起動する。初回は Initial、継続は FollowUp である。配布版情報に続く質問本文は、スラッシュで始まる場合も質問として扱う。継続では保存された executor と provider session を使う。受付は回答成功ではなく、実行中、待機、成功、失敗、取消、crash、監査失敗を区別する。画面を閉じても取消せず、削除は終端後に Workspace 削除へ委譲する。[サービス](../../crates/server/src/routes/help.rs)・[画面](../../packages/web-core/src/shared/components/InteractiveHelp.tsx)

REVIEW は強制 read-only sandbox ではない。ヘルプの目的は公開資料の調査・説明に限定し、質問だけで実装、build、deploy、再起動や新 Project 作成を始めない。利用者の Repo や秘密への包括許可にもならない。[Help の指示](../../assets/instructions/workspace/help.md)

## 質問せずに source を確認する

稼働版のソースを直接調べるには、remote MCP の `query_repository` に `source: "lvk"` を指定する。Project ID は不要で、target を省略すると配布 commit を読む。履歴を調べるときは commit を明示する。読取範囲は同梱リポジトリの Git オブジェクトに限られる。[repository reader](../../crates/server/src/repository_read.rs)・[外部 MCP の公開範囲](../integrations/remote-access.md#対話ヘルプと通常-run-の入口)・[固定 head での Git 履歴と日次集計](../operations/workspace-inspection.md#mcp-でリポジトリを調べる)

同梱ソースを利用できないとき、[MCP の応答](../../crates/server/src/remote_mcp/repository_read.rs)はビルドの版が不明、ソースが存在しない、履歴が浅い、版が一致しない、読み取れない、のどれに該当するかを示す。ホストの絶対パスや Git の生のエラーは返さない。検査結果はプロセス単位で保持されるため、同じ Server への再試行では解消しない。

`recovery` が `use_project_repository` で登録済みの Repository を調べる場合は、`source` を省いて `project_id` と `repository_id` を指定する。その内容が稼働版と一致するかは別途確認する。

Workspace の stdio 接続では、同梱 Git を調べるときに確認済みの配布 commit を指定した `git show` や `git log` を使う。[配布ソースの検査](../../crates/server/src/bundled_source.rs)

## 版と配布の検証

Server は既定 `/opt/lvk/source`、または `LVK_SOURCE_PATH` の source を process ごとに検査する。既知の40桁 build revision、非 shallow 履歴、HEAD と binary revision の一致を要求し、欠落・不一致を明示エラーにする。起動時や質問時の fetch/pull は行わない。GitHub の最新 branch や変更中の checkout を稼働 binary と同一視しない。[検査](../../crates/server/src/bundled_source.rs)

配布 image は公開 commit と到達可能な祖先を同梱する。全 branch・tag は保証せず、同梱 source の編集は稼働 binary を変更しない。[同梱と検証手順](../../deploy/server/SOURCE.md)・[Dockerfile](../../Dockerfile)

実 image の受入は、許可された隔離環境で immutable digest、実行 UID、binary revision と source HEAD、祖先の log/diff、認証付き読取を確認する。保持 volume を使う更新、実 provider の質問・継続・取消、実 OAuth/MCP の scope と失敗も別々に確認する。Docker-free fixture や mock browser の成功をこれらの代わりにしない。秘密を証拠へ含めず、所有 test process の停止と cleanup を確認する。[配布検証](../../deploy/server/SOURCE.md)・[ヘルプ fixture](../../tests/help/README.md)

同梱 source の unit fixture は版不一致や shallow 履歴の拒否を検査するが、最終 image や実 provider の成功を証明しない。[tests](../../crates/server/src/bundled_source.rs)
