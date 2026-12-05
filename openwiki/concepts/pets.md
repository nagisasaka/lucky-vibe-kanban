---
type: concept
title: Pet
description: Sidebar Pet の形式、安全な取込、保存と帰属。
tags: [pets, sprites, security, persistence, attribution]
verified:
  - by: openwiki/0.9.0
    at: 2026-12-05T19:11:57.275Z
sources:
  - id: openwiki-source-91c0084d6f10928dd2a0ccbe
    resource: repo://crates/db/migrations/20261201140000_pet_images.sql
  - id: openwiki-source-d20a82e2192a07c687b838cb
    resource: repo://crates/db/src/models/agent_runtime.rs
  - id: openwiki-source-190ea4aff3773f72dcf4935b
    resource: repo://crates/local-deployment/src/lib.rs
  - id: openwiki-source-012ce7fe1c8b0c888971f427
    resource: repo://crates/server/src/routes/pet_images.rs
  - id: openwiki-source-42c7cffe07ec2d2c0ed4cc9d
    resource: repo://crates/server/src/routes/workspaces/workspace_summary.rs
  - id: openwiki-source-90a2a35d8d7168bc3a592d51
    resource: repo://crates/services/src/services/pet_images.rs
  - id: openwiki-source-72c47715f7c5cb04796dd198
    resource: repo://deploy/INSTANCE.md
  - id: openwiki-source-1285123801a8b473da2dd17f
    resource: repo://packages/web-core/src/features/kanban/ui/usePendingAsyncQuestions.ts
  - id: openwiki-source-72cc5d6937055777a10186c1
    resource: repo://packages/web-core/src/features/pets/format.ts
  - id: openwiki-source-b917b710d762eaf81a4328c9
    resource: repo://packages/web-core/src/features/pets/PetSprite.tsx
  - id: openwiki-source-cbfe71b82135aa5496989f7e
    resource: repo://packages/web-core/src/features/pets/SidebarPet.tsx
  - id: openwiki-source-1147dc1b899e3c2e4aeb03ea
    resource: repo://packages/web-core/src/features/pets/usePetApproval.ts
  - id: openwiki-source-6a174a6648f527d717aac5b8
    resource: repo://packages/web-core/src/features/pets/zip.ts
  - id: openwiki-source-5b956d3d9d7f17c236d42ebb
    resource: repo://packages/web-core/src/pages/kanban/ProjectUtilities.tsx
  - id: openwiki-source-6559800b59b62e086689d27d
    resource: repo://packages/web-core/src/pages/workspaces/RightSidebar.tsx
  - id: openwiki-source-235a3eb75f22fdecdbd66a8f
    resource: repo://packages/web-core/src/shared/components/EnvironmentPanel.tsx
generated: { by: "codex", at: "2026-12-05T19:11:57.275Z" }
---

# Pet の形式・安全な取込・保存と帰属

Pet は Kanban と Workspace の共通 EnvironmentPanel に表示する装飾である。Session 数に応じて Pet を増やすのではなく、既存の環境観測と対象内の未解決承認、ボードの未回答ノンブロッキング質問から表示状態を選ぶ。素材の作成・取込や表示を変更するときに読む。[Sidebar](../../packages/web-core/src/features/pets/SidebarPet.tsx)・[操作の段階](../quickstart.md#操作の段階)

取込に失敗した場合は ZIP のエラーを読み、設定の選択結果を確認する。表示が期待と異なる場合は、先に画面の対象範囲と現在の観測を確認する。

## 形式と再生

`pet.json` は `id`、`displayName`、`description`、ローカル `spritesheetPath` を必要とする。未知 version や独自の frame・state 配置は拒否する。元 manifest は未知 metadata も含めて保持し、再生には検証済み field を使う。[形式](../../packages/web-core/src/features/pets/format.ts)・[library](../../packages/web-core/src/features/pets/library.ts)

| 版 | version | atlas | 配置 |
| --- | --- | --- | --- |
| v1 | 省略または1 | 1536×1872 px | 8×9、192×208 px セル |
| v2 | 明示2 | 1536×2288 px | 8×11、同じセル寸法 |

静止 PNG/WebP の header と browser decode の両方で寸法を検査し、アニメーション画像は拒否する。v2 は使用セルの画素と未使用セルの透明性を検査する。旧 v1 は寸法と decode の互換基準を維持する。構造検査は絵の意味や品質の承認ではない。[画像検証](../../packages/web-core/src/features/pets/format.ts)

九状態の frame timing は固定である。v2 の追加2行は16方向の静止視線で、上を0度として時計回りに22.5度刻みで選ぶ。idle/waiting 中にマウスが Pet 本体へ入ったときだけ追従を開始し、その時点から10秒で通常 animation に戻る。画面へ入っただけでは開始せず、ポインタ移動では期限を延長しない。Pet へ再進入すると新しい10秒を開始する。中心付近では通常 animation を表示し、画面外への離脱、blur、pointercancel、touch で追従を止める。非表示 tab、reduced motion、未ロード画像では追従しない。活動状態とクリック反応が優先し、failed と waving はクリック反応よりも優先する。[timing と方向](../../packages/web-core/src/features/pets/format.ts)・[再生](../../packages/web-core/src/features/pets/PetSprite.tsx)

Visible 中の HTTP 失敗は failed で最優先する。次に対象内の承認待ち、またはボードの同じ Project に回答可能な未回答ノンブロッキング質問があれば waving、そうでなければ fresh な正の running Session 数で running、それ以外は idle になる。古い・非表示・欠損は通信断の証拠ではない。idle の一定時間後は waiting になり、クリックや window 移動に応じた表示は既存の behavior が所有する。[状態](../../packages/web-core/src/features/pets/petStatus.ts)・[動作](../../packages/web-core/src/features/pets/usePetBehavior.ts)

## 承認待ちの表示範囲と正本

操作できる未解決の承認が一件でもあれば、既存の一体を `waving` にする。[Kanban board](kanban-board.md) では表示 Project に属する Workspace、[Workspace](workspace.md) 画面では表示中の Workspace だけが対象である。通常のブロッキング入力待ち、レビュー待ち、Integration の復旧待ちを承認待ちに混ぜない。複数承認の一部だけが解消した場合は手振りを維持する。[画面スコープ](../../packages/web-core/src/features/pets/usePetApproval.ts)

承認待ちの正本は既存の Workspace summary の `has_pending_run_approval` であり、Pet 専用の監視や新しい音声通知は作らない。DB は Session の最新 Run と最新 Attempt の未解決 `approval_requested` を調べる。Run と Attempt が活動中で投影が current であり、後続の同一承認の解決イベントも解決コマンドもないことを必要とする。終端・取消・古い Attempt・劣化投影を操作可能な承認とは扱わない。[承認判定](../../crates/db/src/models/agent_runtime.rs)・[summary](../../crates/server/src/routes/workspaces/workspace_summary.rs)

ボードでは、同じ Project の回答可能な未回答ノンブロッキング質問も手振り条件に加える。既存の承認待ちとの OR 条件であり、質問が全て解消しても承認が残れば手振りを続ける。質問の正本は既存 Run 観測の snapshot で、音声設定に依存せず、別 Project の質問を含めない。Workspace 画面のスコープにこの Project 質問集約は加えない。[質問表示と復元の契約](kanban-board.md#未回答のノンブロッキング質問に気づく)・[条件の合成](../../packages/web-core/src/features/pets/usePetApproval.ts)

対象内の質問と承認の両方が解消すると環境観測による表示へ戻る。確認済み接続断の `failed` は承認待ちより優先する。`failed` や `waving` の間は視線追従・クリックが表示を上書きせず、復帰後に通常操作を再開できる。同梱 Rabbit とインポート Pet の既存アニメーションを使い、非表示設定とサイドバーの寿命も維持する。[優先順位](../../packages/web-core/src/shared/components/EnvironmentPanel.tsx)・[再生制御](../../packages/web-core/src/features/pets/PetSprite.tsx)

## ZIP 取込と保存

1. 「ホストとペット」でローカル ZIP を選ぶ。root または package folder に `pet.json` が一つ必要である。
2. archive 名、実展開量、manifest、画像 header・decode・版別 atlas を検証する。成功前に upload しない。
3. 画像を Pet 専用 API に保存し、返された画像 ID と選択、元 manifest、package の license text などを UI preferences に保存する。
4. scratch writer の成功応答を確認して選択を確定する。失敗時は元の選択を保ち、エラーを確認して再試行する。

ZIP は8 MiB、32 entries、実展開合計12 MiB、単一 file 8 MiB、manifest 16 KiB、license 64 KiB、保存 Pet 12体を上限とする。実出力量と利用可能な圧縮 size に対する比率も検査し、絶対 path、traversal、backslash、URL と大文字小文字を無視した重複名を拒否する。filesystem 抽出、manifest URL の取得やコード実行は行わない。ZIP の構造解釈は `fflate` が担当し、独自 CRC・Unix 属性検査を保証しない。[ZIP](../../packages/web-core/src/features/pets/zip.ts)・[取込](../../packages/web-core/src/features/pets/library.ts)

画像の管理情報は `pet_images`、ファイルは `$LVK_INSTANCE_DIR/data/pets/` に保存する。UI preferences Scratch は画像 ID を参照する。画像の登録後に設定保存が失敗すると未参照画像が残り得る。Pet の削除は設定の参照を外す。画像欠損や不正な v2 は同梱 Rabbit を表示し、選択 metadata を保持する。[画像保存](../../crates/services/src/services/pet_images.rs)・[表示と設定](../../packages/web-core/src/features/pets/SidebarPet.tsx)

既存の設定に参照された旧画像だけを migration が記録する。次の起動で旧 cache の画像を検証して新しい保存先へコピーし、画像 ID は保つ。欠損や不整合がある画像はログで確認でき、未移行の記録は次の起動で再確認される。旧 cache のファイルは保持する。[移行 SQL](../../crates/db/migrations/20261201140000_pet_images.sql)・[起動時移行](../../crates/services/src/services/pet_images.rs)

通知で使う Pet は、選択を保存したアカウントが通知の受取人と一致する場合に採用する。更新前の選択はサイドバーで引き続き使える。通知に出す場合は設定で選択し直してアカウントを結び付ける。未関連付け時の通知アイコンは LVK のクローバーになる。[Pet 選択](../../packages/web-core/src/features/pets/SidebarPet.tsx)・[通知運用](../../deploy/INSTANCE.md#browser-web-push)

## 同梱素材と検証

同梱 LVK Rabbit v1.1.0 は Masato Fujino の CC BY 4.0 素材である。固定 source、license、checksum、無改変範囲と素材・renderer の検査記録は [ATTRIBUTION](../../packages/public/pets/lvk-rabbit/ATTRIBUTION.md) にある。利用者が取込む素材はこの帰属の対象や自動再配布物ではない。

[Pet の試験手順](../../tests/pets/README.md)は browser decode、ZIP、版互換、状態・方向と画面配置を検査する。承認スコープ、複数承認、接続断優先、Pet 進入と10秒の期限はブラウザ回帰で確認し、未解決承認の正本条件は DB の `workspace_approvals_require_actionable_unresolved_events` で確認する。隔離ブラウザ fixture の HTTP は mock を使う。Rust fixture は旧参照の移行と再オープン後の読み出しを検査する。実認証、実機、利用者の素材、連続再生の人手受入は別途確認する。

[質問表示fixture](../../tests/kanban/async-question-attention.mjs)は未回答・部分回答・最終回答と既存承認との共存を扱う。HTTP fixtureであり実providerへの回答配送は検証しない。
