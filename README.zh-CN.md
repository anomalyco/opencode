# Freebuff

[English](./README.md) | 简体中文

**全球用户规模最大的免费 AI 编程智能体，已有超过 100 万名开发者使用。** 由广告资助，免费无限量使用强大编程模型，无需订阅、信用卡或 API 密钥。

[Freebuff](https://freebuff.com) 将专业化编程智能体与前沿水准模型（包括基准测试达到 Claude Opus 5 水平的 DeepSeek V4.1 Flash）带到你的桌面、浏览器、终端和手机端。由 [Codebuff](https://codebuff.com) 团队打造，获 Y Combinator 支持。

## 选择适合你的 Freebuff

| 产品 | 功能 | 开始使用 |
| --- | --- | --- |
| **Freebuff Desktop** | 在 macOS、Windows 和 Linux 上本地并行运行多个编程智能体 | [下载 Freebuff Desktop](https://freebuff.com) |
| **Freebuff 浏览器工作区** | 在浏览器中编写代码、构建并部署应用、与 AI 对话 | [在浏览器中打开](https://freebuff.com/app) |
| **Freebuff CLI** | 在任意终端中配合你喜欢的编辑器编程 | [安装 CLI](https://freebuff.com/cli) |
| **Freebuff 网站与应用构建器** | 免费构建并托管全栈应用和网站 | [构建应用](https://freebuff.com/app-builder) |
| **Freebuff Chat** | 免费使用 AI 进行研究、规划和对话 | [开始对话](https://freebuff.com/chat) |

Freebuff 的 iOS 和 Android 应用让你在手机上查看并继续对话，包括 Freebuff Desktop 打开时在你电脑上运行的对话：[获取移动应用](https://freebuff.com/mobile)。

## 快速开始

在任意项目中从终端运行 Freebuff：

```bash
npm install -g freebuff
cd ~/my-project
freebuff
```

然后描述你想完成的任务。Freebuff 会找到相关文件、进行修改，并运行适合该项目的检查。

## 模型

Freebuff 提供经过筛选的领先编程模型目录。常规模型选择器目前包括：

| 模型 | 访问范围 | 适用场景 |
| --- | --- | --- |
| **DeepSeek V4.1 Flash Fast** | 免费（完整和受限访问） | DeepSeek V4.1 Flash 全速版，100 万上下文；基准测试达到 Claude Opus 5 水平；完整访问下的默认模型 |
| **DeepSeek V4.1 Flash** | 免费（完整和受限访问） | 同一 DeepSeek 模型，稳定速度运行，100 万上下文 |
| **DeepSeek V4.1 Flash Efficient** | 免费（完整和受限访问） | 同一 DeepSeek 模型的高效模式；无付费套餐时受限访问及 Chat 模式下的默认模型 |
| **Solar Pro 4** | 免费（完整和受限访问） | Upstage 更大、更强的模型；50 万上下文，仅支持文本 |
| **Solar Mini 4.5** | 免费（完整和受限访问） | Upstage 的快速轻量模型；50 万上下文，仅支持文本 |
| **Beam 1.0**、**Glyph Cluster** 和 **Nemotron 3.5 Lightning** | 免费（完整和受限访问） | 免费实验性模型；25.6 万上下文 |
| **GPT-6 Luna** | 完整访问；较新账户可选付费套餐 | 综合能力强，原生支持图像；100 万上下文 |
| **Muse Spark 1.3** | 可选付费套餐 | Meta 的智能体编码模型；100 万上下文。繁忙或不可用时改由 DeepSeek V4.1 Flash 作答，不会让你一直等 |
| **Muse Ember** | 可选付费套餐 | Meta 的快速编码模型；37.5 万上下文 |
| **Claude Haiku 5.5 · 100k context** | 可选付费套餐 | Anthropic 的快速模型，上下文窗口为 10 万 |
| **GPT-6.1 Terra** | 可选付费套餐 | OpenAI 的模型；100 万上下文，支持图片 |

**Gemini 3.1 Flash Lite** 在后台用于查找文件和研究等专业任务，不会出现在主模型选择器中。模型可能由量化（`Q8_0`）版本提供服务。

Freebuff Desktop 还可以在标签页中通过你现有的提供商账户运行本地安装的 Claude Code 和 Codex 智能体，或连接你的 ChatGPT 订阅或自有 API 密钥；这些连接的模型与 Freebuff 内置的免费目录分开计费。

## Freebuff 的工作原理

Freebuff 使用 9 个专业化子智能体，而不是把所有任务都交给同一个模型和同一条提示词。根据任务需要，智能体会收集上下文、制定计划、编辑或研究、运行工具并审查结果。

- **代码库上下文** —— 文件查找智能体会在编辑前定位项目中的相关部分。
- **实现与审查** —— 智能体拆分工作、修改文件、运行命令，并支持逐轮 diff 审查与撤销。
- **研究与浏览器操作** —— 智能体查阅文档，并在真实浏览器中测试应用。
- **本地并行工作** —— Desktop 将并发智能体隔离在各自的 git worktree 工作区中。
- **内置托管** —— 浏览器工作区与网站构建器提供沙箱、实时预览与一键发布。

## 免费无限量访问

Freebuff 在全球所有国家和地区均免费提供，由应用内广告资助，无需订阅、信用卡、API 密钥，也没有月度上限。受支持的地区提供完整访问，其他地区或使用 VPN 时也可在受限模式下免费使用。可选[付费套餐](https://freebuff.com/plans)仅适用于希望使用特定额外第三方模型或更高并行容量的用户。

开始前，Freebuff 会在模型选择器中显示模型特定的数据使用提示。

## 数据使用与隐私

**我的数据会用于训练 AI 吗？** 部分模型和功能会收集有限数据，用于广告、AI 训练以及与第三方共享或出售。

**我的数据会如何使用和存储？** Freebuff 使用你的消息、智能体轨迹和文件来运行服务并响应请求。我们可能会分析这些数据以及你的应用使用情况，用于个性化广告和训练广告模型。我们不会将单独上传的文件、项目文件或已连接的仓库提供给广告服务商。完整详情请参阅[隐私政策](https://freebuff.com/privacy-policy)。

**Freebuff 会读取我项目之外的文件吗？** 不会，但存在少数例外，例如智能体在对话中读取的文件、你主动分享的文件，以及智能体指令和技能等设置。完整详情请参阅[隐私政策](https://freebuff.com/privacy-policy)。

## 参与贡献

Freebuff 是一个使用 Bun 构建的 TypeScript monorepo。欢迎为产品、智能体、工具、文档和底层运行时贡献代码。

```bash
git clone https://github.com/CodebuffAI/freebuff.git
cd freebuff
bun install
bun up
```

单独启动 CLI：

```bash
bun dev
```

环境配置及提交拉取请求前应运行的检查，请参阅[贡献指南](./CONTRIBUTING.md)、[开发指南](./docs/development.md)和[测试指南](./docs/testing.md)。

## 智能体框架

Freebuff 运行在本仓库中的开放多智能体框架之上。该框架负责编排、工具和 SDK。若要创建自定义智能体或将其嵌入其他应用，请参阅[智能体与工具指南](./docs/agents-and-tools.md)和 [`@codebuff/sdk`](https://www.npmjs.com/package/@codebuff/sdk)。

## 链接

- [官网](https://freebuff.com)
- [信任与安全](https://freebuff.com/trust)
- [GitHub](https://github.com/CodebuffAI/freebuff)
- [Discord](https://discord.gg/yXG3w7wxfs)
- [隐私政策](https://freebuff.com/privacy-policy)
- [许可证](./LICENSE)
