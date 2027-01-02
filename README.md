# 小宇工具箱开源版（XiaoyuToolbox-OSS）

[![Release](https://img.shields.io/github/v/release/TerryYu12/XY-Toolbox-OSS?label=Release&color=blue)](https://github.com/TerryYu12/XY-Toolbox-OSS/releases/latest)
[![Build & Release](https://github.com/TerryYu12/XY-Toolbox-OSS/actions/workflows/build-release.yml/badge.svg)](https://github.com/TerryYu12/XY-Toolbox-OSS/actions/workflows/build-release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

Windows 桌面轻量实用工具合集：划词翻译、系统 OCR、剪贴板历史、Winapp2 智能磁盘清理、Clash 节点测速与 IP 质量审计、AI 权威天梯榜单、OpenAI 与 Antigravity 桌面端账号切换管家、Epic 每周喜加一。

基于 **Rust + Slint 原生窗口 + 内置本地 8790 服务 + 系统托盘常驻** 构建，运行时不需要 Python。全部配置与运行缓存落在本地，不向系统目录写入无用残留，绿色便携。

> **还在用 2.6.0 或更早的版本？请升级到 3.0.0。** 旧版的本机接口允许任意网页读取，其中包括已保存的 Antigravity 登录令牌；3.0.0 起接口不再返回登录令牌，并拒绝外部网页访问。

---

## 目录

- [功能全景与截图](#功能全景与截图)
  - [1. 仪表盘与 Token 监控](#1-仪表盘与-token-监控)
  - [2. 划词翻译与离线 OCR](#2-划词翻译与离线-ocr)
  - [3. 网络与 Clash 节点检测](#3-网络与-clash-节点检测)
  - [4. 智能磁盘清理与空间透视](#4-智能磁盘清理与空间透视)
  - [5. AI Coding Agent 账号管家](#5-ai-coding-agent-账号管家)
  - [6. AI 资讯与权威模型天梯](#6-ai-资讯与权威模型天梯)
  - [7. 剪贴板历史与 Epic 喜加一](#7-剪贴板历史与-epic-喜加一)
  - [8. 外观主题](#8-外观主题)
- [软件架构](#软件架构)
- [全局默认快捷键](#全局默认快捷键)
- [运行环境要求](#运行环境要求)
- [快速上手](#快速上手)
  - [直接下载（推荐）](#直接下载推荐)
  - [从源码运行](#从源码运行)
  - [打包单文件 Exe](#打包单文件-exe)
  - [源码结构](#源码结构)
- [运行数据与便携性规范](#运行数据与便携性规范)
- [节点检测使用说明](#节点检测使用说明)
- [开源依赖与致谢](#开源依赖与致谢)
- [许可证](#许可证)

---

## 功能全景与截图

> 截图来自原生窗口，账号、用量、磁盘等均为演示数据，路径等信息已打码；模型天梯为公开榜单。

### 1. 仪表盘与 Token 监控

![仪表盘全景](assets/screenshots/dashboard.png)

![使用概览与用量排行](assets/screenshots/usage_insight.png)

- **本地 Agent 记账全景**：统计本地 Codex Desktop、Antigravity 等开发工具的会话消耗，展示输入、输出、缓存读取 Token 量与成本核算。
- **更多 Agent**：装了就自动出现，包括 Gemini CLI、Qoder、CodeBuddy、Grok Build、Kimi Code、MiniMax Code、Devin、Droid、Cline、StepCode、Raft、Cindy、LiveAgent、Alma、CatPaw、Dim、OpenMausBot。装在 WSL 里的 Claude Code、Codex 等也会计入（只读正在运行的发行版）。
- **使用概览与排行**：会话数、提问、工具调用、活跃时长、连续天数、活跃时段，以及会话、项目、工具、技能、推理强度的排行。
- **额度监控条**：自动读取本机 Codex、Claude、Antigravity 客户端的 5 小时与周额度，以及 GitHub Copilot、Kiro、ZCode GLM 套餐的额度，剩余百分比与重置时间一屏可见；支持手动刷新与开机自动抓取。
- **数据目录自动识别**：遵循各工具自己的环境变量（`CODEX_HOME`、`CLAUDE_CONFIG_DIR`、`HERMES_HOME`、`XDG_DATA_HOME` 等），并合并 `~/.codex-work` 这类多账号目录；识别不到时可在额度条的齿轮里手填。
- **实时生成速率**：近 10 分钟生成速率图表，支持 `tok/s` 与 `tok/min` 切换。
- **系统状态监视**：实时掌握本机 CPU、内存占用与网络 IO 流量。

---

### 2. 划词翻译与离线 OCR

![划词翻译](assets/screenshots/translate.png)

- **全局热键划词即译**：任意软件中选中文本，按下快捷键即唤起贴边自适应结果弹窗，支持自动语种识别、语音朗读与一键复制。
- **多引擎分流与故障接力**：
  - **云端免密极速**：Google、百度、MyMemory 多通道自动接力。
  - **自定义 AI 接口**：可配置任意兼容 OpenAI 规范的 API 端点（OpenAI、DeepSeek、SiliconFlow 等），自由填入 API Key 与目标模型。
  - **本地模型**：按需下载 llama.cpp 与翻译模型，在本机离线翻译。
- **离线原生 OCR**：基于 Windows 原生运行时 `Windows.Media.Ocr`，纯本地图片文字提取，不上传任何图像至云端，隐私无忧。

---

### 3. 网络与 Clash 节点检测

![节点检测与 IP 诊断](assets/screenshots/clash_nodes.png)

- **专为 Clash Verge Rev 深度适配**：自动嗅探正在运行的内核进程及安装配置目录，免去手动查找配置路径的繁琐。
- **隔离实例安全测速**：在沙盒临时端口启动独立内核实例逐节点探测，不干扰主代理的日常网络连接。
- **出口 IP 纯净度与质量透视**：
  - 多源情报（IPQS、Ping0、ipapi.is、Cloudflare）多维度交叉审计。
  - 实时评估欺诈度评分（Fraud Score）、机房/原生住宅属性画像、人机流量比与流媒体解锁状态。
- **分级安全写回**：支持将优质节点分级写回 `Merge.yaml`，写回前强制执行时间戳备份与 `mihomo -t` 内核语法校验。

---

### 4. 智能磁盘清理与空间透视

![智能磁盘清理](assets/screenshots/diskcleaner.png)

- **社区规则驱动**：基于 Winapp2 社区 3000+ 条清理规则，靶向扫描系统临时文件、各软件应用缓存与无用残留。
- **空间占用排行**：按盘符或指定目录扫描，直观查看目录空间占用分布。
- **安全防误删保障**：扫描结果按风险分级（安全 / 需注意 / 谨慎），默认全不勾选；文件清理送入 Windows 回收站，可还原。

---

### 5. AI Coding Agent 账号管家

#### OpenAI 专区（Codex Desktop）

![OpenAI 专区](assets/screenshots/codex_switcher.png)

- **多账号独立会话隔离**：解决官方客户端无法多账号快速切换的痛点，会话与登录凭据独立保管。
- **一键极速冷切换**：安全终止进程后写入目标凭据并静默拉起，内置崩溃与冷重启保护。
- **整卡账号组**：每个账号一张完整的卡片，叠放时露出套餐和剩余额度，点击展开看额度、重置时间和操作按钮。
- **官方配额直连透视**：实时读取 5 小时高频并发窗口与 7 天周额度消耗进度；内置换号断点轻装接力提示词，一键复制发送给模型。

#### Antigravity 专区（Google Antigravity）

![Antigravity 专区](assets/screenshots/antigravity_switcher.png)

- **多 Google 账号/RT 快速导入**：集中管理多个 Google 账号的登录态与 Refresh Token，支持免登录冷切。
- **语言服务器配额监控**：直连本地语言服务器端点，实时监控 Gemini 系列与 Claude/GPT 模型的 5 小时突发并发与周重置进度。

#### 实时监控

![实时监控](assets/screenshots/agent_monitor.png)

- **本机会话一览**：按项目分组查看 Codex、Antigravity、Claude 正在进行的会话，包括执行的命令、改动的文件和 Token 用量。

---

### 6. AI 资讯与权威模型天梯

![AI 权威模型天梯](assets/screenshots/ai_rankings.png)

- **全球权威天梯榜单**：聚合 Artificial Analysis 智能指数榜、LMSYS Chatbot Arena 人类偏好榜、LiveBench 客观基准等权威榜单，涵盖代码、开源、性价比等多维度筛选。
- **多模型对比**：最多并排 5 个模型，按同一基准比较能力、速度和价格。
- **每日要闻与快讯聚合**：自动追踪多源 RSS 资讯，并按天汇总成每日要闻。

![模型对比](assets/screenshots/model_compare.png)

---

### 7. 剪贴板历史与 Epic 喜加一

| 剪贴板历史 | Epic 每周喜加一 |
| :---: | :---: |
| ![剪贴板历史](assets/screenshots/clipboard.png) | ![Epic 喜加一](assets/screenshots/epic_games.png) |

- **剪贴板历史**：轻量后台记录最近 100 条复制文本，支持全局热键唤起、搜索过滤与一键快速写回。
- **Epic 每周喜加一**：自动探测 Epic 官方每周限免游戏促销，借助 WebView2 窗口半自动快速安全领取。

---

### 8. 外观主题

![外观设置](assets/screenshots/settings_theme.png)

- **8 套主题**：深色、亮色、深海蓝、紫罗兰、森林绿、暖纸、雾灰、暖炭终端，点击即应用。
- **字体与密度**：字体、字号、布局密度和卡片透明度都可以调。

---

## 软件架构

![软件架构](assets/screenshots/architecture.png)

桌面界面和本机服务打包在同一个 exe 里，运行时是一个进程：

- **桌面界面**（`native_desktop/`）：用 Slint 写的原生窗口，负责主界面、托盘、热键、翻译浮窗和截图 OCR。
- **本机服务**（`rust_backend/`）：负责统计用量、查询额度、切换账号、抓取榜单和清理磁盘，通过 `127.0.0.1:8790` 提供接口。

用量直接读取各个 Agent 存在本机的会话记录，不需要改 Agent 的配置，请求也不经过工具箱。额度向各家官方接口查询。

---

## 全局默认快捷键

可在主界面「设置」或「翻译引擎」页面中按个人习惯自由修改：

| 功能 | 默认快捷键 | 说明 |
|---|---|---|
| **划词中译** | `Ctrl + Shift + T` | 选中文本后按下，即刻翻译为中文 |
| **划词英译** | `Ctrl + Shift + E` | 选中文本后按下，即刻翻译为英文 |
| **截屏 OCR 翻译** | `Ctrl + Alt + S` | 自由拉框截取屏幕区域文字并翻译 |
| **唤起剪贴板历史** | `Ctrl + Alt + V` | 快速弹出历史剪贴板悬浮窗 |

---

## 运行环境要求

- **操作系统**：Windows 10 19045+ / Windows 11
- **WebView2 运行时**：只有 Epic 领取窗口用到，系统通常已内置
- **Rust**（仅从源码编译时需要）：stable 工具链

---

## 快速上手

### 直接下载（推荐）

前往 [GitHub Releases 页面](https://github.com/TerryYu12/XY-Toolbox-OSS/releases/latest) 下载最新发布的绿色免安装压缩包：

- 下载 `XiaoyuToolbox-OSS-v*-win-x64.zip`；
- 解压到任意你喜欢的目录（如 `D:\Program\XiaoyuToolbox`）；
- 双击运行 `XiaoyuToolbox-OSS.exe` 即可（不需要安装其他运行库）；
- 从旧版升级时，先从托盘退出旧版，再解压覆盖原目录，配置和缓存会保留。程序没有代码签名，Windows 可能弹出 SmartScreen 提示。

### 从源码运行

```bat
git clone https://github.com/TerryYu12/XY-Toolbox-OSS.git
cd XY-Toolbox-OSS\native_desktop
cargo run --release -- --standalone --data "%LOCALAPPDATA%\XiaoyuToolbox\data"
```

启动后托盘常驻，本地 API 在 `http://127.0.0.1:8790`。只想看界面可以加 `--demo`，全部使用示例数据。

### 打包单文件 Exe

```bat
cd native_desktop
cargo build --release
cd ..
mkdir dist
copy native_desktop\target\release\xiaoyu-native-preview.exe dist\XiaoyuToolbox-OSS.exe
cargo run --release --manifest-path rust_backend\Cargo.toml --bin package_oss_zip --locked
```

最后一步生成压缩包和校验文件，可以跳过。

### 源码结构

| 目录 | 内容 |
|---|---|
| `native_desktop/` | Slint 桌面窗口、托盘、热键、翻译浮窗、OCR |
| `rust_backend/` | 本机服务：用量统计、额度、账号切换、资讯榜单、清理、节点检测 |
| `totem_kernels/` | 纯 Rust 图片转矢量、DCT-Net 人像漫改与风格化海报核心库 |

2.6.0 及更早的 Python 版在 git 历史里。

---

## 运行数据与便携性规范

- **单目录便携**：所有本地数据库、缓存与运行配置文件均保存在 exe 同目录下，解压即用，随身携带不丢失。
- **外观个性化**：主题与卡片布局保存在 `%LOCALAPPDATA%\XiaoyuToolbox\appearance.json`。
- **数据保密**：用户配置的 API Key（如翻译服务密钥）存于本机 `config.json`，只发送给你自己配置的服务。
- **接口访问限制**：本机服务只监听 `127.0.0.1`，只接受工具箱自己的页面和本机程序，其他网页的请求一律拒绝；接口不返回 Agent 账号的登录令牌。

---

## 节点检测使用说明

- **内核寻径机制**：依次探测「正在运行的 `verge-mihomo.exe` 进程 → Verge UI 安装目录内核副本 → 常见默认安装路径」。
- **权限与兜底**：使用服务模式（clash-verge-service）时，其内核目录受 Windows ACL 保护不可读，程序会自动跳过；若未能自动检测到，可在界面设置中手动指定内核路径。
- **安全写回**：写回配置前会自动生成带时间戳的配置备份，并通过 `mihomo -t` 命令进行内核配置语法有效性校验，杜绝导致代理客户端崩溃的非法配置。

---

## 开源依赖与致谢

| 开源项目 / 库 | 用途与集成形态 |
|---|---|
| [Slint](https://github.com/slint-ui/slint)（GPL-3.0 / 免版税 / 商业三选一，本项目按其[免版税许可](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)使用） | 桌面窗口界面 |
| [webview2-com 0.39.1](https://github.com/wravery/webview2-rs)（MIT） / [Microsoft WebView2 SDK](https://www.nuget.org/packages/Microsoft.Web.WebView2/)（`WebView2Loader.dll`） | Epic 领取窗口通过 COM 接入 WebView2，随程序嵌入微软加载器，运行时由系统提供 |
| [windows-rs](https://github.com/microsoft/windows-rs) | Windows API 绑定，含系统 OCR（`Windows.Media.Ocr`） |
| [rusqlite](https://github.com/rusqlite/rusqlite) / [SQLite](https://sqlite.org) | 读取各 Agent 的本机数据库 |
| [serde](https://serde.rs/) / [regex](https://github.com/rust-lang/regex) / [chrono](https://github.com/chronotope/chrono) / [roxmltree](https://github.com/RazrFalcon/roxmltree) / [zstd-rs](https://github.com/gyscos/zstd-rs) / [flate2](https://github.com/rust-lang/flate2-rs) / [base64](https://github.com/marshallpierce/rust-base64) / [image](https://github.com/image-rs/image) / [ureq](https://github.com/algesten/ureq) | 数据解析、压缩、图片与 HTTP |
| [yetone/magpie](https://github.com/yetone/magpie)（MIT） | `rust_backend/src/homes.rs` 参考其 `internal/appdir` 的目录查找规则；`insight.rs` 的统计口径参照其 `internal/sessions`；`agents.rs`、`quota_more.rs` 的会话格式与额度接口由其 `internal/sessions`、`internal/provider` 移植（MIT，Copyright (c) 2026 yetone） |
| [winapp2](https://github.com/Mosca1337/Winapp2) | 社区驱动的垃圾清理规则库（按需下载） |
| [Clash Verge Rev](https://github.com/clash-verge-rev/clash-verge-rev) | 节点检测模块的适配目标 |
| [LiveBench](https://github.com/LiveBench/new-livebench) | 权威客观评测基准榜单数据源 |
| [STranslate](https://github.com/STranslate/STranslate) | 划词翻译弹窗交互形态与设计借鉴 |
| [CopyTranslator](https://github.com/CopyTranslator/CopyTranslator) | 剪贴板监听翻译设计模式借鉴 |
| [NaHSIT/Antigravity-Usage](https://github.com/NaHSIT/Antigravity-Usage) | Antigravity 配额查询方法参照（见 `rust_backend/src/antigravity_switcher.rs`） |
| [change-42-yhmm/quota-float](https://github.com/change-42-yhmm/quota-float) | Codex/Claude 额度查询协议参照（wham/usage、oauth/usage 端点与凭据解析，见 `rust_backend/src/quota.rs`） |
| [spin311/epic-free-games-claim](https://github.com/spin311/epic-free-games-claim)（GPL-3.0） / [siajdfvty/EpicAutoClaim](https://github.com/siajdfvty/EpicAutoClaim)（AGPL-3.0） / [vogler/free-games-claimer](https://github.com/vogler/free-games-claimer)（AGPL-3.0） | 仅在公开信息层面参考 Epic 公开接口用法、0 元结算校验、CTA 拥有状态隔离与换页 slug 对齐思路，未采用其代码（纯 Rust 洁净重实现于 `rust_backend/src/epic.rs`、`native_desktop/src/claim.rs`） |
| [TerryYu12/totem-glyph](https://github.com/TerryYu12/totem-glyph)（MIT） / [DCT-Net](https://github.com/menyifang/DCT-Net)（Apache-2.0） / [Bodoni Moda](https://github.com/indestructible-type/Bodoni)（SIL OFL 1.1） | 纯本地图片转 SVG 矢量图与海报引擎（`totem_kernels/`）；人像漫画化量化权重按需下载至用户目录 |
| [resvg](https://github.com/linebender/resvg) / [fontdb](https://github.com/RazrFalcon/fontdb)（Apache-2.0 / MIT） | 原生端 SVG 预览与全分辨率 PNG 导出栅格化 |

完整依赖版本见 `native_desktop/Cargo.lock` 与 `rust_backend/Cargo.lock`。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

---

## 许可证

本项目基于 [MIT 许可证](LICENSE) 开源。

© 2026 TerryYu12
