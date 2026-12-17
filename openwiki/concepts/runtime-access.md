---
type: concept
title: Runtime access
description: 外部 MCP の直接 file・process 操作と権限境界。
tags: [runtime, mcp, authorization, processes, lifecycle]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-17T20:46:44.127Z
sources:
  - id: openwiki-source-8ab39f439cdb152ec09eb06c
    resource: repo://crates/server/src/remote_mcp/environment_files.rs
  - id: openwiki-source-076036ed7bdac82d628d39d1
    resource: repo://crates/server/src/remote_mcp/environment_process.rs
  - id: openwiki-source-6df1cb83d8b8afef79c76b39
    resource: repo://crates/server/src/remote_mcp/environment_search.rs
  - id: openwiki-source-be65ae3f61eba813d7981f61
    resource: repo://crates/server/src/remote_mcp/environment_tests.rs
  - id: openwiki-source-0801a7e5bbcc064c12effc80
    resource: repo://crates/server/src/remote_mcp/environment.rs
  - id: openwiki-source-9e15762bf7a432b7605f8466
    resource: repo://crates/server/src/remote_mcp/issue_write.rs
  - id: openwiki-source-71f837a8aa36443ad9688945
    resource: repo://crates/server/src/remote_mcp/mod.rs
  - id: openwiki-source-f0d8bda1798aaa4d71919d5a
    resource: repo://crates/server/src/remote_mcp/self_restart.rs
generated: { by: "codex", at: "2026-12-17T20:46:44.127Z" }
---

# 実行環境へのアクセス

Runtime Access は認証された外部 MCP client が LVK の OS user 権限でファイルを扱い、既存 program を直接起動・観測・停止する機能である。Agent Run を作らず、OS sandbox でもない。出力は参照データであり、操作の認可や成功の証明ではない。[API](../../crates/server/src/remote_mcp/environment.rs)・[操作の段階](../quickstart.md#操作の段階)

## 設定と権限

[実行ホスト](../operations/execution-hosts.md) の一覧が見えても、ファイル操作やプロセス起動が許可されたとは判断できない。サーバーは接続一覧と runtime 設定を独立に渡す。

| 確認する項目 | 適用範囲 |
| --- | --- |
| ファイルの有効化と許可 root | 直接ファイル API の対象 |
| 実行の有効化と execute scope | プロセス操作の受付 |
| OS の実行ユーザーと環境 | 起動したプログラムが実際に利用できる資源 |

実行を許す接続の保守では、ファイル設定と実行設定を個別に確認する。

`files_enabled` と `execution_enabled` は独立し、既定は両方 ON、直接 file API の roots は `/` である。roots は1〜64個の絶対 directory とし、保存時に canonicalize する。**file roots は直接 file API の範囲であり、起動した program のアクセスを閉じ込めない。** File を OFF にしても program の OS 書込みは禁止されない。[設定](../../crates/server/src/remote_mcp/environment.rs)

全 tool は `lvk:read` と `lvk:runtime:read`、直接変更にはさらに `lvk:write`、起動・停止・self-restart には `lvk:runtime:execute` を要求する。Project を指定した場合は所属も照合する。Project の許可と OS のファイル権限は別々に適用される。共有 device・DB・配置では他の作業への影響を確認し、必要に応じ環境や作業順序を分ける。[tool 定義](../../crates/server/src/remote_mcp/environment.rs)

管理者は Settings → MCP 連携から設定を保存する。API は admin と expected revision を再確認し、設定と audit を同じ transaction に保存する。未保存なら既定を使うが、破損 row や DB 障害を緩い既定値に戻さない。各要求と副作用直前に再照合する。Execution OFF は以後の観測・出力・停止も拒否するが、既存 process を自動 kill しない。[設定 API](../../crates/server/src/remote_mcp/environment_settings.rs)

## ファイルと管理 Workspace

通常の管理 [Workspace](workspace.md) では、各 worktree root と配下の直接書込み・削除、および worktree を含む祖先の削除を拒否する。LVK は既存の DB 配置を一度のクエリで読み、保存された worktree 名（未設定なら Repository 名）から保護パスを組み立てる。worktree が欠損しても同じ配置を保護する。External、DirectFolder、execution-only では Workspace root が保護対象になる。[配置と保護判定](../../crates/server/src/remote_mcp/environment.rs)

worktree 内の編集は担当エージェントに委ね、Agent Run の変更として記録する。通常の管理 Workspace の共通 root にある `AGENTS.md` や `.lvk/local/` は、既存権限で直接編集できる。worktree 外の登録元 Repository や Git 管理情報へのアクセスも、既存のファイル許可 root、scope、OS 権限に従う。[ツール契約](../../crates/server/src/remote_mcp/environment.rs)・[採用時の意図](../../docs/changes/2026-12-04-LOCAL-622-58417540.md)

`query_filesystem` は `list`・`read`・`glob`・`grep` を提供し、`change_filesystem` は `write`・`delete` を扱う。変更時は入力パスと開いた親ディレクトリから求めた実体パスに同じ保護判定を適用する。通常起点の検索では procfs・sysfs への暗黙の降下を抑える。仮想ファイルシステムを明示すると `list`・`glob`・個別 `read` を利用できる。[ファイル実装](../../crates/server/src/remote_mcp/environment_files.rs)・[検索実装](../../crates/server/src/remote_mcp/environment_search.rs)

`query_filesystem` のページ件数は `list` が既定100・上限500件、`glob` と `grep` が既定20・上限50件である。超過した正の `limit` は各上限へ丸める。`glob` と `grep` は項目と除外理由に概算64 KiBの返却予算も持つ。[ページング定義](../../crates/server/src/remote_mcp/environment.rs)

読取は既定 16 KiB、最大 512 KiB で、cursor は inode・metadata・anchor から検出可能な変更を判定する。`grep` はファイルを逐次検索し、追記がある場合も初回の観測範囲内で再開できる。書込みは既存の親の下で UTF-8 の通常ファイルを原子的に作成・置換する。期待 snapshot の比較は best effort である。再帰削除には明示指定が必要で、マウント境界や境界判定の失敗でその枝を残し、相対パスと理由を報告する。他の枝が削除済みの場合がある。[ファイル実装](../../crates/server/src/remote_mcp/environment_files.rs)・[検索実装](../../crates/server/src/remote_mcp/environment_search.rs)

## Process と結果

`run_process` は絶対パスまたはサーバーの PATH で解決する裸の実行名を受け取る。cwd の省略と `null` は `/` を選ぶ。起動時に固定したディレクトリの FD を確認し、管理 Workspace や worktree の対象範囲を拒否する。起動後の cwd とファイルアクセスは OS 権限に従う。[dispatch](../../crates/server/src/remote_mcp/environment.rs)・[起動](../../crates/server/src/remote_mcp/environment_process.rs)

子にはサーバーの `PATH` と `HOME` が設定されている場合だけ引き継ぎ、`LANG=C.UTF-8` を設定する。標準入力は `/dev/null` に接続する。同期の既定は `wait: true` で、起動確定通知と終了・出力観測に一つの最大 30 秒の期限を使う。`wait: false` は起動確定後に返る。`lifetime_seconds` の省略と `null` は無期限で、正の有限値は起動した一 PID の寿命を指定する。起動未確認時は元の `request_id` で `get_operation` を読む。[起動と出力](../../crates/server/src/remote_mcp/environment_process.rs)・[受付期限](../../crates/server/src/remote_mcp/environment.rs)

観測・停止は同 UID と process identity を確認し、PID 1、LVK 自身と祖先を保護する。pidfd によるシグナル送信は一 PID を対象とする。出力は stream ごとに末尾最大 1 MiB を保持する。終了結果は drain 後に確定した順で最新 128 件を保持し、実行中と終了未確認の記録はその上限の対象外である。再起動後の出力は取得不能になる。[process registry](../../crates/server/src/remote_mcp/environment_process.rs)

`stop_process` は対象を確認してシグナルを送り、最大30秒の同期待機中に終了を確認する。期限内に終了を確認できなければ、元の request ID の receipt と `observe_process` で現在の状態を調べる。後続の強制停止で終了しても、終了未確認だった元の receipt は更新しない。[停止の実装](../../crates/server/src/remote_mcp/environment.rs)・[期限と回収](../integrations/remote-access.md#受付と-receipt)

起動 receipt は開始受付であり health や test pass ではない。変更後に結果が確定できない場合は `uncertain` / `outcome: unknown` を維持し、同じ request ID・同じ入力の receipt と実状態を確認する。新しい ID で盲目的に再実行しない。[operation](../../crates/server/src/remote_mcp/operations.rs)・[外部 MCP](../integrations/remote-access.md)

共有 dev の `self_restart` は外部 MCP またはメンバー資格を使う operator stdio から承認済みの `bundle` を渡す。実行設定と必要な読取・実行 scope を検査する。サーバーは明示設定の loopback 開発インスタンスとその `launch.json` を検査する。[認可](../../crates/server/src/remote_mcp/mod.rs)・[起動処理](../../crates/server/src/remote_mcp/self_restart.rs)

起動処理は server に組み込まれた `start.sh` を新しいプロセスセッションで実行する。受付後は [共有 dev の切替手順](../operations/development.md#共有-dev-の分離ビルドと切替)に従い、通常の接続で稼働を確認する。一般の `get_operation` で旧 `self_restart` の保存済み receipt を読む場合は、元の principal と Project を照合し、`lvk:runtime:read` を引き続き要求する。[履歴の認可](../../crates/server/src/remote_mcp/issue_write.rs)

Provider の設定発見、profile override、起動準備と実際の成功は別段階である。CLI と設定 directory は実行 account から利用可能でなければならない。[provider の準備](../integrations/agent-providers.md)

隔離 HTTP・設定 fixture は単一・複数 worktree の境界、欠損時の保護、共有実体の操作、scope、Project、receipt を検査する。実 Auth0、稼働サーバーの再起動、共有 DB、実際の登録元 Repository への操作は検証対象外。[HTTP 試験](../../crates/server/src/remote_mcp/environment_tests.rs)・[設定試験](../../crates/server/src/remote_mcp/environment_settings_tests.rs)
