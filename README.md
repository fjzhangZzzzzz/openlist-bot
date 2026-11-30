# OpenList Bot

基于 [z-mio/Alist-bot](https://github.com/z-mio/Alist-bot) 二次开发的 OpenList 影视资源检索与下载前端。采用 Rust 编写，集成 PanSou 中文资源检索并提交离线下载。

## 项目亮点

本 fork 面向个人影视库流程，提供从中文检索、人工挑选到提交 115 离线下载的轻量工作台：

- **Rust 高性能**：内存占用从 Python 版本的 ~50MB 降至 **8MB 以下**，类型安全且无 GIL 限制。
- **OpenList 服务账号**：使用受限普通账号，不向浏览器发送 OpenList 凭据。
- **网盘搜索集成**：集成 PanSou，支持中文影视资源检索。
- **离线下载提交**：人工选定单条磁力链接后，由 115 Open 提交下载。
- **结果核对**：查看本应用提交任务的状态；不以任务状态代替实际落盘检查。
- **工程化优化**：采用 `tracing` 日志系统、`YAML` 配置管理，`tokio` 异步运行时与 `reqwest` 连接池。

## 功能命令

| 命令 | 说明 |
|:---:|:---|
| `/search <关键词>` | 检索影视资源并选择候选 |
| `/download` | 将选中的单条磁力链接提交到 115 Open |
| `/tasks` | 查询本应用提交任务的状态 |
| `/help` | 查看支持的操作 |

## 部署方式

### 家庭流媒体检索工作台

项目内置中文网页入口，支持手机和电脑，不加载外部字体、脚本或 CDN。生产服务关闭 Telegram Bot，只启用 Web 工作台。

### 家庭流媒体下载专用构建

网页服务端只开放资源搜索、离线下载提交和本应用任务状态查询。每次下载只接收一个磁力链接、一个部署配置的媒体类型 ID，以及 `inbox` 或 `videos` 目标；服务端从配置映射路径和对应账号，不接受客户端提交任意目录。`inbox` 与 `videos` 可使用不同的 OpenList 普通账号。媒体标签、目标路径、账号凭据、搜索源和身份代理均由部署环境配置。

只保留资源搜索、单条磁力下载提交和本应用任务状态查询。服务端拒绝存储浏览、文件信息、文件管理、缓存刷新、配置修改及上传操作；直接调用 API 也受同一限制。OpenList 账号应由管理员分别限制在指定的 inbox 或正式媒体库根目录，并仅授予提交离线下载和查询任务所需权限。

网页支持 `/search`、`/download`、`/tasks` 和 `/help`；普通文字直接作为搜索词。不触发 SmartStrm、Jellyfin 扫描或下载后自动整理。

1. 编译：`cargo build --release`。
2. 生成登录密码哈希：`./target/release/openlist-bot hash-password`，按提示输入至少 12 字符的密码。
3. 如需二级密码，再运行一次生成命令，使用另一组密码。
4. 在 `config.yaml` 中添加：

   ```yaml
   web:
     bind: "127.0.0.1:8080"
     username: "admin"
     password_hash: '$argon2id$...这里填写生成的完整哈希...'
     secondary_password_hash: null # 可选：填写第二个密码的完整哈希
     cookie_secure: true
   ```

   也支持明文登录密码：将 `password_hash` 替换为 `password: "your-password"`，不需要生成哈希。两项必须且只能配置一项。明文配置文件应仅允许管理员读取（例如 `chmod 600 config.yaml`）。

5. 启动程序，将 HTTPS 反向代理指向 `127.0.0.1:8080`，通过代理地址登录。
   仅本机/可信内网 HTTP 调试时，设置 `cookie_secure: false` 后访问 `http://127.0.0.1:8080`；HTTP 下启用 Secure Cookie 将无法保持登录。
   Docker 中设置 `web.bind: "0.0.0.0:8080"` 并添加端口映射，见 Compose 示例。

网页资源编译进二进制，不需要 Node.js 或单独的前端服务器。更改网页文件后需要重新编译。
本地 Docker 构建：`docker build -t openlist-bot:web .`；镜像内生成哈希：
`docker run --rm -it openlist-bot:web ./openlist-bot hash-password`。

安全与会话行为：

- 登录密码支持明文 `password` 或 Argon2id `password_hash`；二级密码使用 Argon2id 哈希。会话 Cookie 为 HttpOnly、SameSite=Strict，可启用 Secure。
- 可设置 `web.trusted_proxy_ip`，仅从该准确对端地址信任 `X-Forwarded-Email`，用于反向认证代理已完成的 OIDC 会话。可信代理模式不生成本地 Web 会话 Cookie；直接访问仍使用本地用户名和密码。不得将服务端口暴露到可由非可信客户端伪造来源地址的网络。
- 可设置绝对路径 `web.task_ids_file` 持久化最近 100 个提交任务及其媒体类型、检索关键词、资源标题、目标路径和目录核对结果；文件以临时文件原子替换，Unix 权限为 `0600`。未配置时任务历史仅驻留内存，重启后清空。旧格式任务 ID 仍可读取。
- 配置二级密码后，删除、新建目录、上传、提交下载、刷新缓存和修改设置均逐次验证二级密码。
- 每个连接来源 IP 每分钟最多 10 次登录/二级密码验证；不信任转发 IP 头。反向代理后的用户共享该代理的限额，适合私人使用。
- 会话最长 8 小时；退出登录或重启服务后失效。账号或密码修改后需重启。
- 对话只保留在当前页面，刷新/关闭后清空。任务由 OpenList 继续执行；打开任务列表后每 30 秒更新，页面关闭后没有浏览器后台推送。
- 任务卡标题使用媒体类型、检索关键词和资源标题；旧记录退回显示 OpenList 任务名。结束的任务可手动刷新其配置目标目录；结果只列目录可见项，不将其自动归因于任务，也不据此判定下载完整或自动重试。
- 管理接口仅允许同源请求；文件名和搜索结果按文本渲染，不执行上游 HTML。OpenList/PanSou Token 不发送给浏览器。
- `config.yaml` 应只允许服务运行账号读写；网页设置会写回该文件，挂载时保留写权限。
- 本实例的网页上传使用串行锁，并强制刷新目录后检查重名；Telegram、其他客户端或其他实例写入 OpenList 不受该锁协调，不能视为跨客户端的原子禁止覆盖保证。

### 方案一：Docker 部署（推荐）

本项目支持 GitHub Packages (GHCR) 自动构建。部署前需要先获取并修改配置文件：

1. **下载示例配置文件**：
   ```bash
   wget https://raw.githubusercontent.com/Gm-aaa/openlist-bot/master/config.example.yaml -O config.yaml
   ```
2. **编辑 `config.yaml`**：
   根据文件内的注释填入你的 Token 和服务器地址。
3. **启动容器**：
   ```bash
   docker run -d \
     --name openlist-bot \
     -v $(pwd)/config.yaml:/app/config.yaml \
     -v $(pwd)/logs:/app/logs \
     --restart always \
     ghcr.io/gm-aaa/openlist-bot:latest
   ```

### 方案二：手动编译部署

1. **环境要求**：Rust 1.75+（推荐使用 [rustup](https://rustup.rs/)）
2. **克隆项目**：
   ```bash
   git clone https://github.com/Gm-aaa/openlist-bot.git
   cd openlist-bot
   ```
3. **编译项目**：
   ```bash
   cargo build --release
   ```
4. **配置文件**：
   ```bash
   cp config.example.yaml config.yaml
   # 编辑 config.yaml 填入你的 Token 和地址
   ```
5. **运行**：
   ```bash
   ./target/release/openlist-bot
   ```

## 配置指南

详细配置项说明请参考 [config.example.yaml](./config.example.yaml)。

### 关键配置获取路径：
- **Telegram Bot Token**: [@BotFather](https://t.me/BotFather)
- **OpenList Token**: 登录 OpenList -> 设置 -> 概览 -> API

## 开发计划 (Roadmap)

### 已实现功能
- [x] 适配 OpenList API 存储管理与交互式文件浏览
- [x] 网盘搜索 (PanSou) 集成
- [x] 离线下载：支持磁力/链接一键提交至 OpenList 离线下载
- [x] 配置管理：支持 YAML 配置文件与交互式修改配置项
- [x] Docker 支持：支持 GHCR 自动构建与多架构部署方案
- [x] **文件管理增强**：支持在 `/browse` 中直接删除文件/文件夹、新建文件夹、上传文件
- [x] **通知系统**：离线下载完成/失败后通过机器人自动推送通知

### 计划实现功能
- [ ] **字幕搜索集成**：支持中文字幕搜索功能（拟集成多个字幕库 API）
- [ ] **多用户权限管理**：更细粒度的管理员/成员使用权限控制

## 注意事项

- **安全性**：切勿将包含真实 Token 的 `config.yaml` 提交到公开仓库（项目已预设 `.gitignore`）。
- **代理**：如果你的服务器无法直接访问 Telegram API，请在 `config.yaml` 中配置 `proxy`。

## 致谢

感谢 [z-mio/Alist-bot](https://github.com/z-mio/Alist-bot) 提供的灵感和基础架构。

## 开源协议

MIT License


## Web 界面本地预览

运行 `node scripts/preview-web.mjs`，然后打开 <http://127.0.0.1:18180/>。
预览仅监听本机，使用内存中的示例数据，不读取本地配置，也不连接 OpenList 或 Telegram。
无需登录即可体验文件浏览、筛选与批量删除、资源搜索、下载任务和设置。示例数据在服务重启后重置。
前端文件修改后刷新浏览器即可查看。可用 `PREVIEW_PORT` 环境变量更改端口。

Web 工作台使用独立的文件、搜索和任务视图；目录支持面包屑与浏览器前进/后退。
任务更新保留当前分页，搜索结果及筛选在页面内切换时保留；刷新整个页面会重置这些临时状态。
快捷命令仍可使用，命令结果会进入相应功能页。删除操作直接作用于网盘原文件，请核对确认窗口中的路径与文件名。


## 下载后自动刷新 OpenList、SmartStrm 和 Emby

配置 `post_download` 后，Bot 监听 OpenList 新增的成功离线下载。它先强制刷新下载目录，再运行 SmartStrm 任务，确认任务日志记录生成完成且目录读取无错误后，才向 Emby 提交媒体库扫描。相同目录合并刷新，扫描期间新完成的下载由下一批处理。启动时已有的历史任务不会触发。

```yaml
post_download:
  path_prefix: "/media/downloads"
  organize_by_code: false
  smartstrm_task_log: "/app/smartstrm-tasks/115.log"
  emby_url: "http://emby:8096"
  # emby_merge_root: "/media/strm"  # 可选，填写 Emby 容器内的媒体库路径
  emby_api_key_file: "/run/secrets/emby_api_key"
```

- `path_prefix` 填 SmartStrm 对应的 OpenList 下载目录，包含其子目录。适用于直接保存到目标存储的离线下载。某些下载工具会另外创建异步转存任务，需要以转存完成为准。
- OpenList 和 SmartStrm 复用现有凭据。Emby 在管理后台的「API 密钥」页面创建专用 Key，把值放进仅服务账号可读的文件。远程 Emby 地址使用 HTTPS。
- 按 Compose 示例只读挂载 SmartStrm 任务日志目录和 Emby 密钥文件，重建 Bot 容器后生效。Webhook 成功响应只表示受理。Bot 等待任务日志最多 10 分钟。日志没有请求 ID，应避免从多个入口同时触发同名任务。
- 串行刷新遇到错误时停止，具体错误见 Bot 容器日志。
- 执行 `docker exec openlist-bot ./openlist-bot test-post-download-refresh` 可实际刷新目录、运行 SmartStrm 并提交 Emby 扫描。
- 版本记录见 [version.md](./version.md)。

### 按番号归档

将 `post_download.organize_by_code` 设为 `true`，Bot 在 OpenList 报告下载成功后、触发 SmartStrm 之前移动网盘源视频。该功能适用于直接保存到目标目录的离线下载。Bot 根据任务起始时间及文件名识别新下载，再检查同番号的源目录，将确认的版本放入 `<下载根>/<番号>/<番号> - <版本>.<扩展名>`。文件名冲突时追加数字，保留各版本。分段视频和带匹配字幕或 NFO 的作品需要人工处理。源文件移动后会验证目标文件，仅清理本次归档后确认已经为空的旧源目录。源目录仍有其他文件时会保留。SmartStrm 会从归档后的路径生成。

归档范围由 `path_prefix` 限定，开启后仍需重建 Bot 容器。历史下载不会自动批量移动。可以在容器内用 `./openlist-bot organize-downloads ABC-123` 预览指定番号的移动数量，追加 `--apply` 才移动实际文件。

### 在 Emby 合并海报

启用按番号归档后，可配置 `post_download.emby_merge_root` 为同一批媒体在 Emby 容器内的绝对路径。Bot 会等 Emby 扫描完成，再检查本次下载涉及的番号；用户视图已经是一张海报的作品会跳过。旧版本仍分散且 Emby 显示多张海报时，Bot 会核对播放版本及元数据，调用 Emby 的合并版本接口，并确认最终保留全部播放版本。标记为分段或元数据冲突的作品留待人工判断。继续使用已有 Emby API Key。

手动执行 `./openlist-bot group-emby-versions ABC-123` 会扫描 Emby 并尝试合并指定番号，适用于补处理单个作品。

## 仅联动 SmartStrm

在 Web「下载与搜索设置」或 Telegram「下载设置」中配置以下两项，也可直接编辑 `config.yaml`：

```yaml
smartstrm:
  enabled: true
  webhook_url: "http://smartstrm:8024/webhook/你的密钥?task=115"
```

从 SmartStrm「系统设置 → Webhook」复制地址，追加 `?task=115`（已有查询参数则追加 `&task=115`）。
`task` 是已有的 SmartStrm 任务名；Bot 会移除地址中的此参数，并发送 `{"event":"a_task","task":{"name":"115"}}`。
任务沿用 SmartStrm 中的现有设置。跨容器访问时，两个容器必须在共同 Docker 网络中。

每 30 秒检查 OpenList 下载完成列表，仅新增的成功任务会触发，同轮多个完成任务合并为一次扫描。
启动时仅记录历史任务；失败下载不触发，失败后重试成功可以触发。此联动在仅运行 Web 时同样有效。
Webhook 请求超时为 15 秒，失败最多尝试 3 次；发生响应丢失时重试可能重复触发扫描。
检查的是当前 OpenList 账号的全部离线下载任务，包括通过其他入口提交的任务。
Web / Telegram 保存后下轮轮询生效；手动编辑 YAML 后需重启。Webhook 地址含密钥，不应公开。

可在容器内运行 `docker exec openlist-bot ./openlist-bot test-smartstrm-webhook` 测试配置；
此命令会实际触发一次指定的 SmartStrm 任务，但不会启动 Telegram 机器人。
