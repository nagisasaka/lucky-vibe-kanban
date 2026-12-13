# Lucky Vibe Kanban（LVK）

**カンバンで作業を計画し、コーディングエージェントを動かして、その変更をレビューする。**

LVKは、Git worktree、複数Session、ローカル統合、
OpenWikiによるリポジトリの記憶を備えたセルフホストの開発環境です。
手元のコンピューターや自分のサーバーで動かし、ノートPCを切断している間も作業を続けられます。
エージェントのアカウント、プロバイダー契約、モデル利用料金は別途必要です。

[English](README.md) · [简体中文](README.zh-CN.md) ·
[ソースコード](https://github.com/nagisasaka/lucky-vibe-kanban) · [Apache-2.0](LICENSE)

## 配布方法

GHCRを通じてDockerイメージのみを配布し、現在の対象はLinux amd64です。
このフォークではnpmパッケージを公開しません。旧npxランチャー、Tauri desktop shell、
上流のCloud・relayは廃止済みです。ブラウザーでLVKサーバーのURLへアクセスします。

公開配置はHTTPSとBasic／Auth0認証を使い、初回はロック状態です。
信頼できるチーム向けで、無制限の公開エージェントサービスではありません。
プロバイダーやアプリの認証はLVKログインとは別です。
データの永続化は、中断したプロセスの自動再開を保証しません。

LVKは利用統計や障害レポートを自動送信しません。診断ログはご自身のインスタンスで確認できます。
問題を報告する場合は、共有する情報を選んで[GitHub Issues](https://github.com/nagisasaka/lucky-vibe-kanban/issues)に投稿できます。

## 利用案内

標準 Compose は LVK の状態を `/lvk` の単一ボリュームに保存します。旧構成を更新する前に[保存先と手動切替手順](deploy/INSTANCE.md)を確認してください。

シェルで `DO_NOT_TRACK` をエクスポートすると、配布の Compose 例を通じて LVK に渡り、サーバーの起動ログに一度だけメッセージが表示されます。この変数が変えるのはメッセージの表示だけです。

- [サーバー導入・証明書・バックアップ・復元](openwiki/operations/server-container.md)
- [初期認証・メンバー・復旧](openwiki/concepts/server-access.md)
- [プロバイダーログイン・profile・MCP設定](openwiki/integrations/agent-providers.md)
- [Issueから統合まで](openwiki/workflows/task-to-integration.md)と[自動マージ](openwiki/concepts/formal-integration.md)
- [リポジトリの記憶と正規Wiki保守](openwiki/operations/openwiki-maintenance.md)

対話式の質問にはHelp画面を使います。
remote MCPでLVKのソースを調べるには、`query_repository` に `source: "lvk"` を指定します。
サーバー上のパスはremote MCPの `query_filesystem`（list、read、glob、grep）と
`change_filesystem`（write、delete）で扱えます。

## Claude WebからSkillとMCP接続先を導入する

配布ファイルが公開mainに反映された後、Claudeの有料プランで
**Customize → Plugins → Add → Add marketplace → Add from a repository** を開き、
`nagisasaka/lucky-vibe-kanban` を登録します。組織の利用制限がある場合は管理者の許可が必要です。
一覧から `lvk-orchestration` を追加し、Skillsに同名Skill、Connectorsに
`https://luckyvibekanban.com/mcp` のLVK接続先が表示されることを確認します。
ZIP作成・アップロード、別リポジトリ、公開ディレクトリへの申請は不要です。
この配布設定は既存の接続先・認証設定を変更しません。表示確認と実接続・認証の成功は別です。

Skill本文の編集元は `skills/lvk-orchestration/SKILL.md` だけです。Claude用と
`plugins/lvk/` 配下のSKILL.mdは、正本と同一内容の配布用生成物です。
正本更新後は `python3 scripts/claude-marketplace.py --sync` を実行し、生成物も同時にコミットします。
Skill更新時はClaude用、OpenAI用（2か所）、`plugins/lvk/` のmanifestのversionを同じ版に上げます。
`python3 scripts/claude-marketplace.py --check --ref HEAD` はコミット済み配布ツリーを検証し、
専用CIも不一致を検出します。利用者のインストール時には生成処理を実行しません。

Marketplaceのsourceはリポジトリルート基準の `./plugins/lvk-orchestration/claude` です。
その中に既存manifest、`.mcp.json`、SKILL.mdが収まり、ルート外リンクは使いません。
仕様根拠：[公式の導入手順](https://support.claude.com/en/articles/13837440-use-plugins-in-claude)、
[Plugin構成](https://claude.com/docs/plugins/build)、
[sourceの解決規則](https://code.claude.com/docs/en/plugins/marketplace-reference)、
[Anthropicの同一リポジトリ内source例](https://github.com/anthropics/knowledge-work-plugins/blob/main/.claude-plugin/marketplace.json)。
CLI validateや配布ツリー検証の成功は、Claude Webでの実インストール成功を意味しません。
公開後のMarketplace登録・Skillとコネクタ表示は人間が確認してください。

## LVKを開発する

UI 翻訳を追加する場合は[翻訳の追加手順](CONTRIBUTORS.md#adding-a-ui-language)を参照してください。

ツールチェーン、セットアップ、ビルド、検証、復旧は[開発ガイド](openwiki/operations/development.md)、
開発時の規則は[AGENTS.md](AGENTS.md)を参照してください。
配布設定は[deploy/server](deploy/server)、イメージの検証・公開は
[publish-server.yml](.github/workflows/publish-server.yml)が担当します。公開と配備は別の操作です。

初回のsource checkoutでは、指定ツールチェーンと`cargo-watch`を用意し、
`pnpm install --frozen-lockfile`、`pnpm run dev`の順に実行します。

READMEは人間がAIの支援を受けて保守します。運用詳細はAIが保守するOpenWikiに集約し、
統合済みsourceと照合します。source・tests・configurationを優先します。
LVKでは別の文書サイトを再作成せず、Wikiで知識を保守します。

## 名前と帰属

製品名は**Lucky Vibe Kanban**、略称は**LVK**です。現在の設定・共有リンクは
`LVK_*`と`.lvk/shared`を使用します。元のVibe Kanbanの保存先、`VK_*`設定、
ネイティブバイナリ名は変更していません。

自動マージの参考コマンドは Repository 単位で LVK の DB に保存し、受付時に値と revision を固定します。未設定は参考コマンドなしです。保存では実行や Git 操作を行わず、過去の Git evidence も保持します。

LVK管理Workspaceの実行用ファイルは、Git管理外の共通rootを入口にします。
`root/.lvk/shared/persistent/` は保持したいデータ、`root/.lvk/shared/cache/` は
再生成できる再利用データです。実体はWorkspaceの外に置き、安定したProject IDで分離します。
同じProjectでは選択Repositoryの組み合わせにかかわらず共有し、別Projectとは共有しません。
明示的なProject関連付けがない場合は共有入口を作りません。Workspace削除でも共有実体は残ります。

実行で書込みが許可される場合、一時生成物は `root/.lvk/local/` に置きます。
同じWorkspaceのSession間で共用し、他Workspaceとは共有しません。Run終了や通常の再起動では残り、
管理Workspaceの実体削除とともに消えます。共有tmp、TTL、周期掃除はありません。
必要な成果は削除前に適切な保持先へ置いてください。readonly実行では既存の制限を守り、
許可済みの一時領域だけを使用します。External／DirectFolderは利用者所有のままで、
管理Workspaceの物理削除保証を適用しません。

添付の所有者・寿命は変更しません。Repository指示書、OpenWiki、外部ツール設定のスコープを維持し、
共有・一時領域のためにRepository内へ `.lvk` リンクやignoreファイルを作る必要はありません。
LVKの再利用するpreview設定は `scripts/ui4-preview.vite.config.mjs` で版管理し、
可変のpreview生成物は `root/.lvk/local/ui4-preview/` に置きます。

LVKは[Easy Vibe Kanban](https://github.com/toby1123yjh/easy-vibe-kanban)と
[Vibe Kanban](https://github.com/BloopAI/vibe-kanban)を基にしています。
両プロジェクトの貢献と履歴を引き継ぎます。[Apache-2.0](LICENSE)ライセンスで、
帰属表示は[NOTICE](NOTICE)を参照してください。
