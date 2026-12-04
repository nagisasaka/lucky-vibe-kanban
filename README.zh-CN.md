# Lucky Vibe Kanban（LVK）

**通过看板规划任务，运行编码代理，并审查代码变更。**

LVK是自托管开发环境，提供Git工作树、多会话、可视化代理工作流、本地整合和OpenWiki仓库记忆。
可以在本机或自己的服务器运行，让代理在笔记本断开连接后继续工作。
代理账户、提供商订阅及模型费用需要单独配置。

[English](README.md) · [日本語](README.ja.md) ·
[源代码](https://github.com/nagisasaka/lucky-vibe-kanban) · [Apache-2.0](LICENSE)

## 发布方式

LVK仅通过GHCR发布Docker镜像，当前平台为Linux amd64，此分支不发布npm包。
旧npx启动器、Tauri桌面外壳及上游Cloud和relay服务已移除，请用浏览器访问LVK服务器URL。

公开部署使用HTTPS及Basic／Auth0认证，首次启动保持锁定。
这是面向可信团队的环境，不是无限制的公共代理服务。
提供商和应用认证与LVK登录相互独立。数据持久化不保证中断进程自动恢复执行。

LVK不会自动发送使用统计或崩溃报告。您可以在自己的实例中查看诊断日志。
如需报告问题，可以自行选择要在[GitHub Issues](https://github.com/nagisasaka/lucky-vibe-kanban/issues)中分享的信息。

## 使用指南

标准 Compose 将 LVK 状态保存在挂载至 `/lvk` 的单个命名卷中。升级旧版部署前，请参阅[实例存储与手动切换步骤](deploy/INSTANCE.md)。

如果在 shell 中导出了 `DO_NOT_TRACK`，Compose 示例会将它传给 LVK，服务器会在启动时记录一次提示。此变量仅控制该提示的显示。

- [服务器部署、证书、备份和恢复](openwiki/operations/server-container.md)
- [初始认证、成员和恢复](openwiki/concepts/server-access.md)
- [提供商登录、profile和MCP设置](openwiki/integrations/agent-providers.md)
- [从Issue到整合](openwiki/workflows/task-to-integration.md)与[自动合并](openwiki/concepts/formal-integration.md)
- [仓库记忆与正规Wiki维护](openwiki/operations/openwiki-maintenance.md)

## 源码开发

工具链、安装、构建、验证和恢复见[开发指南](openwiki/operations/development.md)，
贡献者规则见[AGENTS.md](AGENTS.md)。部署配置位于[deploy/server](deploy/server)，
镜像验证与发布由[publish-server.yml](.github/workflows/publish-server.yml)负责。发布不等于部署。

首次使用源码时，先安装仓库指定的工具链和`cargo-watch`，
然后依次执行`pnpm install --frozen-lockfile`和`pnpm run dev`。

README由人类在AI协助下维护。操作细节由AI维护的OpenWiki负责，并与已整合源码核对。
源码、测试和配置优先。LVK使用Wiki维护知识，不再建设独立文档网站。

## 名称与来源

产品名称为**Lucky Vibe Kanban**，简称**LVK**。当前配置和共享目录使用`LVK_*`和`.lvk/shared`。
原版Vibe Kanban的数据路径、`VK_*`配置和原生二进制名称保持不变。

自动合并的参考命令按仓库存储在 LVK 数据库中，受理时固定命令和 revision。未设置表示没有参考命令；保存不会执行命令或操作 Git，历史 Git evidence 保持不变。

LVK管理的Workspace使用Git管理之外的公共根目录存放运行文件入口。
`root/.lvk/shared/persistent/` 用于保留数据，`root/.lvk/shared/cache/` 用于可再生成的复用数据。
实际存储位于Workspace之外，以稳定的Project ID隔离。同一Project的Workspace共享数据，
不受所选Repository组合影响；不同Project不共享。没有明确Project关联时不创建共享入口。
删除Workspace不会删除Project共享存储。

仅在执行允许写入时，将agent临时产物放入 `root/.lvk/local/`。
同一Workspace的Session共用该目录，其他Workspace不共享。Run结束和普通重启不会清除它，
管理Workspace物理目录删除时一并清除。没有共享tmp、TTL或周期清理，必要成果应提前保留。
readonly执行继续遵守原有写入限制，仅使用已获许可的临时目录。
External／DirectFolder仍归用户所有，不适用管理Workspace的物理删除保证。

附件的所有者和寿命不变。Repository指令、OpenWiki和外部工具配置保留原有作用域。
共享和临时存储不再需要仓库内的 `.lvk` 链接或ignore文件。
LVK可复用的preview配置在 `scripts/ui4-preview.vite.config.mjs` 中版本管理，
可变的preview产物放在 `root/.lvk/local/ui4-preview/`。

感谢[Easy Vibe Kanban](https://github.com/toby1123yjh/easy-vibe-kanban)
和[Vibe Kanban](https://github.com/BloopAI/vibe-kanban)的贡献者，我们保留其贡献与历史。
项目使用[Apache-2.0](LICENSE)许可证，归属说明见[NOTICE](NOTICE)。
