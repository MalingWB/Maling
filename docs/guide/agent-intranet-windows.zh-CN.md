# 公司内网 Windows 版码灵 Agent 接入手册

适用于 **Windows x64、码灵（Gold Band）0.22.0**。请用平时打开码灵的 Windows 账号安装和配置。下表列出固定版本，供 IT 制作内网安装包。ZCode 的纯 npm 路线已用本机模拟网关验证，官方桌面端内置 CLI 的组合已有真实 GLM 验收记录。核对日期为 2026 年 11 月 30 日。

| 码灵里的名称 | 这台电脑要装什么 | 凭据和服务 | 码灵自动启动的命令 |
| --- | --- | --- | --- |
| DeepSeek Harness | `@deepseek-ai/dsh@0.2.1-rc.2` | DeepSeek API Key 或公司模型网关的 Key，配置取决于网关协议 | `dsh --profile acp` |
| ZCode | ZCode CLI 和 ACP 桥接器。纯 npm 组合为 `zcode-community-cli@0.17.1-2` + `zcode-acp-server@0.84.1`，两者均由社区分发。已安装官方桌面端的电脑可复用其 CLI | 公司模型网关的地址、模型 ID 和 Key，或对应地区的智谱账号／个人 Coding Plan Key | `npx -y --ignore-scripts zcode-acp-server@0.84.1`，已预装时优先运行 `zcode-acp-server` |
| Qoder | `@qoder-ai/qodercli@1.1.86` | Qoder 账号登录或该账号的个人访问令牌（PAT），并有可用模型和额度 | `qodercli --acp` |

码灵负责通过本机标准输入输出与 Agent 通信（ACP）。模型请求由 Agent 发起。因此，安装后请分别验证**能启动、能回复、能调用工具**。码灵内置 Qoder 模板会在 Windows ARM64 上隐藏。三个 Agent 的项目验收均在 Windows x64 完成。[码灵版本记录](../../CHANGELOG.md) · [内置 Agent 目录](../../resources/agent-catalog.json)

## 1. 先确认公司提供哪种网络

| 公司允许的访问 | 怎么接 |
| --- | --- |
| 内网电脑可经批准的出口访问厂商服务 | 软件从公司软件中心或 npm 镜像安装。使用厂商账号的电脑还要能完成登录、令牌刷新，并连接对应地区的模型服务。 |
| 只允许访问内网模型网关 | 向 IT 确认**接口协议、完整 Base URL、模型 ID**，并领取对应 Key。DeepSeek 按第 3 节接，ZCode 按第 4B 节配置。Qoder 还需要可达的账号服务和模型权益。若公司购买 Qoder 国内版 VPC，按第 5 节设置组织专属域名。 |
| 电脑与公网完全隔离 | 让 IT 在内网分发 Node 和完整 npm 依赖。ZCode 可分发第 4A 节的两个固定包及其依赖，或第 4C 节的 CLI 运行文件和桥接器。使用 DeepSeek 或 ZCode 时，员工电脑还要能连通公司模型网关。 |

如果要求源码留在内网，应让 IT 同时核对外部登录、更新和联网工具的出口策略。改 npm 镜像只影响软件下载。Qoder 国际版的域名可能随租户和区域变化，以厂商公布的核心服务清单及企业配置为准。[Qoder 网络配置](https://docs.qoder.com/cli/network) · [Qoder 域名清单](https://docs.qoder.com/zh/troubleshooting/common-issue)

## 2. 在使用码灵的 Windows 电脑上安装

从公司软件中心安装 Node.js x64。项目验收用的是 **Node 22.22.3**，ZCode 桥接器还会用到 Node 自带的 SQLite。在 PowerShell 执行下列检查，前三行应分别得到 Node 版本、`x64` 和 npm 版本，最后一行应输出 `SQLite OK`。

```powershell
node --version
node -p "process.arch"
npm.cmd --version
node -e "require('node:sqlite'); console.log('SQLite OK')"
```

在同一个 PowerShell 窗口粘贴下面的命令。按提示输入 IT 给的 npm 镜像完整地址，只运行需要的 Agent 对应的安装行。**只接 ZCode 可直接去第 4A 节**。使用 `.cmd` 入口可以在 Windows PowerShell 中直接执行，无需改脚本执行策略。

```powershell
$registry = Read-Host '公司 npm 镜像完整地址'
npm.cmd install --global --registry $registry '@deepseek-ai/dsh@0.2.1-rc.2'
npm.cmd install --global --registry $registry '@qoder-ai/qodercli@1.1.86'
```

IT 配镜像时要覆盖传递依赖及 Windows x64 平台包。例如 Qoder 的文件搜索依赖 `@qoder-ai/qodercli-ripgrep-win32-x64@1.1.86` 或 PATH 上已有的 `rg`。仅复制顶层压缩包可能缺依赖。若内网通过企业 CA 做 HTTPS 检查，应下发可信证书，并按 npm 和各 CLI 的要求配置证书。[npm 安装说明](https://docs.npmjs.com/cli/v10/commands/npm-install/) · [Qoder 固定版本的包信息](https://registry.npmjs.org/@qoder-ai/qodercli/1.1.86)

各 Agent 全局安装完成后，重新打开 PowerShell，检查已安装项。以下顺序的预期版本为 `0.2.1-rc.2`、`0.84.1`（ZCode 桥接器）、`1.1.86`。ZCode 只准备了 npx 缓存时，桥接器版本用第 4A 节的离线命令检查。

```powershell
dsh.cmd --version
zcode-acp-server.cmd --version
qodercli.cmd --version
```

**凭据放在哪里。** 优先使用公司下发的凭据或供应商登录。需要环境变量时，在 Windows 搜索「编辑帐户的环境变量」→「用户变量」→「新建」，分别填写变量名与值，然后完全退出并重开码灵。也可在码灵该 Agent 的「环境变量」中每行填一个 `KEY=VALUE`，其中的值会保存在本机 Agent 配置中。仅在某个 PowerShell 窗口设置 `$env:变量名`，从开始菜单打开的码灵通常读取不到。请把真实 Key 留在凭据输入处，避免写入仓库或聊天内容。

## 3. DeepSeek Harness

按 IT 给的接口协议选以下一种。

### A. DeepSeek 官方 API 或兼容 Anthropic Messages 的内网网关

1. 新建变量 `DEEPSEEK_API_KEY`，值填 DeepSeek 开放平台或该内网网关签发的原始 Key。[DeepSeek 开放平台 API Key 入口](https://platform.deepseek.com/api_keys)
2. 使用官方 API 时保留默认地址 `https://api.deepseek.com/anthropic`。使用内网网关时，再设 `DEEPSEEK_BASE_URL`，值填 **Messages 根地址**。例如根地址为 `https://llm.company.example/anthropic` 时，实际请求为 `POST /anthropic/v1/messages`。填写根地址即可，客户端会追加消息路径。
3. 此版本的 ACP 默认请求 `deepseek-v4-flash`。请确认网关提供这个模型 ID 或同名映射，并支持流式输出和工具调用。若公司给的是 `/v1/chat/completions`，走下面的 B。

在码灵的「环境变量」中配置内网 Messages 网关时，填写格式如下。两行都要替换为公司的值，值前后不加引号。

```text
DEEPSEEK_API_KEY=替换为公司网关签发的密钥
DEEPSEEK_BASE_URL=https://llm.company.example/anthropic
```

[DeepSeek 固定版本的 API Key 配置](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.2.1-rc.2/packages/llm/llm-deepseek-api-key/README.zh.md) · [Messages 端点规则](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.2.1-rc.2/packages/llm/llm-deepseek/README.zh.md)

### B. 内网网关只提供 OpenAI Chat Completions

1. 新建变量 `CORP_MODEL_API_KEY`，值填公司网关的 Key。
2. 打开 `%USERPROFILE%\.dsh\profiles\acp\cordis.patch.yml`。如果公司设置了 `DSH_HOME`，使用该目录下的 `profiles\acp\cordis.patch.yml`。目录或文件缺失时可新建。空文件或只有 `[]` 的文件可使用以下完整内容。已有配置时按 `id` 合并相应条目，保留其余配置。
3. 把示例地址及两处 `corp-model` 换成 IT 给的真实值。网关请求如果是 `https://主机/v1/chat/completions`，这里应填到 `/v1`。第二个配置项会让新开的 ACP 会话默认选中公司模型。

```yaml
- id: llm-pi-ai
  config:
    providers:
      corp-gateway:
        displayName: Company Gateway
        api: openai-completions
        baseURL: https://llm.company.example/v1
        apiKeyEnv: CORP_MODEL_API_KEY
        models:
          - id: corp-model
- id: acp
  config:
    provider: corp-gateway
    model: corp-model
```

重开码灵，在新建的 Direct 会话里确认模型为公司的模型 ID。以上两种配置均已用固定版本的真实 `dsh` 连接本机模拟网关，分别收到 Messages 和 Chat Completions 的流式回复。公司的证书、模型权限和工具兼容性按第 6 节实测。[DeepSeek profile 配置位置](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.2.1-rc.2/apps/cli/README.zh.md) · [自定义网关配置字段](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.2.1-rc.2/packages/llm/llm-pi-ai/README.zh.md)

## 4. ZCode（智谱）

**员工电脑可以只装命令行组件。** 码灵优先运行本机的 `zcode-acp-server`，找不到时使用模板中的固定版本 npx 包。桥接器再启动智谱 CLI 的 `app-server --stdio`。前者负责和码灵通信，后者访问模型并执行工具。桥接器优先读取 `ZCODE_BIN`，其次查 PATH 中的 `zcode`，再查桌面端的安装目录。[码灵内置 ZCode 定义](../../resources/agent-catalog.json) · [桥接器 0.84.1 的启动逻辑](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/backend/resolve.ts)

### A. 从内网 npm 镜像安装 CLI 和桥接器

适用于公司允许镜像社区包的 Windows x64 电脑。用支持 `node:sqlite` 的 Node，以下组合实测为 **Node 22.22.3**。`zcode-community-cli@0.17.1-2` 是智谱开源 CLI 的社区打包，包内标注上游 `v3.18.2`、CLI `0.17.1`。`zcode-acp-server@0.84.1` 也是社区项目。智谱源码中的包名 `@zcode/cli` 标记为 private。[社区包的固定版本](https://registry.npmjs.org/zcode-community-cli/0.17.1-2) · [社区构建来源](https://github.com/meteorhq/zcode-community-cli/tree/v0.17.1-2) · [智谱 CLI 包定义](https://github.com/zai-org/ZCode/blob/v4.0.0/apps/zcode-cli/packages/cli/package.json)

```powershell
$registry = Read-Host '公司 npm 镜像完整地址'
npm.cmd install --global --registry $registry --ignore-scripts zcode-community-cli@0.17.1-2 zcode-acp-server@0.84.1
$cli = Join-Path (npm.cmd root --global).Trim() 'zcode-community-cli\dist\zcode.cjs'
node $cli --version
zcode-acp-server.cmd --version
"ZCODE_BIN=$cli"
```

两行版本应依次显示 `0.17.1`、`0.84.1`。复制最后输出的整行 `ZCODE_BIN=...`。在码灵进入 **Agent → 新增 Agent → ZCode**（已有则点「修改」），把这行粘贴到 **环境变量**。新版内置模板的只读「命令」是 `npx`，三个参数依次为 `-y`、`--ignore-scripts`、`zcode-acp-server@0.84.1`。升级后已有的内置 ZCode 会自动采用新模板。按上面步骤全局预装的电脑直接启动本机桥接器，会话启动无需访问 npm 镜像。在第 4B 节配好凭据后保存，按第 6 节验收。

**桥接器目录只配在码灵 Agent 环境变量中时**，将变量名 `Path` 改成大写 `PATH`，目录值照旧。例如，把 `Path=C:\CorpTools\ZCode\bin` 改成 `PATH=C:\CorpTools\ZCode\bin`。这是当前版本优先找到内网预装桥接器的临时规避方式。

**用 npx 缓存代替全局安装桥接器。** 上面全局安装命令只保留 `zcode-community-cli@0.17.1-2`。用运行码灵的同一账号、同一套 npm 及缓存，在能连接内网镜像时执行以下两行，分别验证首次取包和离线启动。两次都应显示 `0.84.1`。需要由码灵首次取包时，在 Agent 的「环境变量」填 `npm_config_registry=公司镜像完整地址`，或使用 IT 已配置的 npm 镜像。

```powershell
npx.cmd --registry $registry -y --ignore-scripts zcode-acp-server@0.84.1 --version
npx.cmd --registry $registry --offline -y --ignore-scripts zcode-acp-server@0.84.1 --version
```

此处的 `--ignore-scripts` 仅用于这两个固定版本的组合。本次在 Windows 默认 npm 脚本执行环境复现了桥接器的安装后脚本使用 `/dev/null`、`true` 导致安装失败。跳过安装脚本后，ACP 回复和读取文件均通过。[桥接器固定版本的安装脚本](https://registry.npmjs.org/zcode-acp-server/0.84.1)

### B. 按公司发给你的凭据配置模型

**首次安装后找不到 `provider_config.json` 是正常的。** 在空白 Windows 用户目录下，4A 的 CLI 能返回版本 `0.17.1`，也能执行 `doctor --json`，这两步都不会生成个人供应商配置。使用智谱个人 Coding Plan Key 时，可直接跳到本节下方的套餐设置。使用公司网关时，按下面的步骤创建文件。[智谱 CLI 个人模型配置](https://github.com/zai-org/ZCode/blob/v3.18.2/apps/zcode-cli/docs/usage/03-config.md) · [桥接器套餐设置](https://github.com/william0wang/zcode-acp/blob/v0.84.1/README.md#manual-coding-plan-account-setup)

**公司网关使用 OpenAI Chat Completions 时**，用平时打开码灵的 Windows 账号在 PowerShell 创建并打开配置文件夹。资源管理器地址栏可直接使用 `%USERPROFILE%\.zcode\v2`，PowerShell 里使用 `$env:USERPROFILE`。如果给桥接器指定了 `ZCODE_HOME`，使用该目录下的 `v2`。[桥接器配置路径](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/utils.ts)

```powershell
$dir = Join-Path $env:USERPROFILE '.zcode\v2'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
explorer.exe $dir
```

把下面的模板复制到打开的文件夹，保留文件名 `provider_config.json`。也可以用记事本按 UTF-8（无 BOM）保存下方的 JSON。用编辑器打开目标文件，把 `baseUrl`、`apiKey` 和三处 `corp-model` 换成 IT 提供的值。如果接口为 `https://主机/v1/chat/completions`，这里填到 `/v1`。真实 Key 只填在员工自己的配置副本中。保存后，在同一个 PowerShell 中运行 `Test-Path -LiteralPath (Join-Path $dir 'provider_config.json')`，应返回 `True`。[可直接复制的 provider_config.json](zcode/provider_config.json) · [智谱 CLI 的模型配置格式](https://github.com/zai-org/ZCode/blob/v3.18.2/apps/zcode-cli/docs/usage/03-config.md)

```json
{
  "schemaVersion": 1,
  "config": {
    "providerConfigRules": {
      "providerRules": [{
        "providerId": "corp-gateway",
        "providerName": "公司网关",
        "enabled": true,
        "config": {
          "group": "standard-personal",
          "access": { "type": "api-key", "apiKey": "替换为本人网关密钥" },
          "api": { "type": "openai-chat-completions", "baseUrl": "https://llm.company.example/v1" },
          "personalModelIds": ["corp-model"]
        }
      }]
    },
    "modelConfigRules": {
      "providerModelRules": [{ "providerId": "corp-gateway", "modelId": "corp-model", "config": {} }],
      "manualProviderModelRules": []
    },
    "defaultModelSelection": { "providerId": "corp-gateway", "modelId": "corp-model" }
  }
}
```

已有个人配置时，先备份，再按 `providerId` 和 `modelId` 合并上述条目。只有希望改变默认模型时才改 `defaultModelSelection`。若网关提供其他协议，智谱文档还列出 `openai-responses` 和 `anthropic-messages`，请按 IT 给的协议和根地址填写并实测。此次实测使用 `openai-chat-completions`。码灵的模型下拉应能选到「公司网关 › 实际模型名」。[模型配置](https://github.com/zai-org/ZCode/blob/v4.0.0/apps/zcode-cli/docs/usage/03-config.md) · [固定版桥接器读取模型列表的逻辑](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/config/options.ts)

**智谱个人 Coding Plan Key。** 国内 BigModel 用户运行 `zcode-acp.cmd setup --provider bigmodel`，国际 Z.ai 用户运行 `zcode-acp.cmd setup --provider zai`，按隐藏输入提示填本人套餐 Key。这条路线要求能访问相应地区的模型服务。普通开放平台按量 Key 按供应商给的 API 地址、协议和模型 ID 配成上面的 API Key 供应商。使用账号 OAuth 时，CLI 命令为 `node $cli login bigmodel` 或 `node $cli login zai`，会启动浏览器授权。项目的真实 OAuth 验收使用了 4C 中的官方 `3.17.2` 组合，纯 npm 组合使用账号或套餐时请用本人凭据验证首条回复。[桥接器的个人套餐认证](https://github.com/william0wang/zcode-acp/blob/v0.84.1/README.md#manual-coding-plan-account-setup) · [社区包提供的 CLI 命令](https://github.com/meteorhq/zcode-community-cli/tree/v0.17.1-2#usage)

使用 npx 缓存的电脑，把上文套餐设置命令中的 `zcode-acp.cmd` 替换为 `npx.cmd -y --ignore-scripts zcode-acp-server@0.84.1`，后面的 `setup --provider bigmodel` 或 `setup --provider zai` 保持相同。

### C. IT 分发官方来源的 CLI，或复用已装的桌面端

- **分发已验收版本的运行文件。** IT 可从官方签名的 Windows x64 `3.17.2` 安装包准备完整 `resources\glm\` 目录，保留其中的 `packages`、`node-runtime` 等相邻资源，并把同版本的 `resources\config\provider\zcode-builtin.json` 放到 `glm\provider\zcode-builtin.json`。例如将整个 `glm` 放在员工电脑的 `C:\Tools\ZCode\glm`，码灵环境变量填 `ZCODE_BIN=C:\Tools\ZCode\glm\zcode.cjs`。员工机用第 4A 节命令只安装 `zcode-acp-server@0.84.1`，保留 `--ignore-scripts`，再按 4B 配模型。[官方签名包及 SHA256 验收记录](../gold-band/开发计划/acp接入/ZCode-验收记录-2026-11-12.md) · [官方 3.17.2 安装包](https://cdn-zcode.z.ai/zcode/electron/releases/3.17.2/windows-x64/ZCode-3.17.2-win-x64.exe)
- **从智谱源码构建独立 CLI。** 若 IT 自行构建，智谱 `v4.0.0` 指南给出了 Node 和 pnpm 版本，以及 Windows x64 独立可执行文件的构建命令。将 `ZCODE_BIN` 指向实际的 `zcode-windows-x64.exe`，配同一桥接器，再做第 6 节目标机验收。本手册的实测版本见下方。[智谱 CLI 构建与 Windows 使用说明](https://github.com/zai-org/ZCode/blob/v4.0.0/apps/zcode-cli/docs/usage/01-quickstart.md)
- **员工机已装官方桌面端。** 安装同一桥接器后，默认安装位置的 CLI 会被自动发现。也可在桌面端进入 **设置 → 模型设置 → 添加供应商**，配置公司网关或智谱 API，并用「测试模型」验证。[官方安装说明](https://zcode.z.ai/cn/docs/install) · [智谱模型设置](https://zcode.z.ai/cn/docs/configuration)

**验证范围。** 在 Windows x64、Node 22.22.3 上，分别用 4A 的两个 npm 包和 4C 的 `3.17.2` 运行文件测试。两次都使用独立的空白用户目录和本地模拟网关，未借用桌面登录态。均完成 ACP 初始化、创建会话、使用指定模型和 Key 取得流式回复，并用真实 `Read` 工具读回测试文件中的随机内容。项目另有 `3.17.2` 桌面内置 CLI 连接真实 BigModel OAuth 的完整验收记录。公司网关的地址、证书、权限和模型能力请在目标机按第 6 节验收。[真实 GLM 验收记录](../gold-band/开发计划/acp接入/ZCode-验收记录-2026-11-12.md)

## 5. Qoder

1. **使用项目验收过的内置 Qoder 时**，确保已安装第 2 节的国际版包 `@qoder-ai/qodercli@1.1.86`。在 PowerShell 运行以下命令，完成浏览器登录后再运行后两行。

```powershell
qodercli.cmd login
qodercli.cmd status
qodercli.cmd --list-models
```

2. **确认登录身份和模型权益。** `status` 应显示正确账号，最后一条命令应至少列出一个可用模型。列表为空或首条消息报 `main model "auto" is unavailable` 时，检查该账号的企业席位、套餐或 Credits，以及访问模型服务的网络。项目曾在登录成功、码灵也能创建空会话时遇到这个错误，取得 Credits 后真实调用才成功。[项目 Qoder 验收记录](../gold-band/开发计划/acp接入/Qoder-验收记录-2026-11-11.md)
3. **无法使用浏览器时**，如果账号支持 CLI 使用 PAT，可在 Qoder 账户的集成页面创建个人访问令牌，并设置 `QODER_PERSONAL_ACCESS_TOKEN` 后重开码灵。使用普通登录时可留空。公司发的模型 API Key 不能完成 Qoder 登录。登录后，已开通自带密钥（BYOK）的账号可在 CLI 的 `/model → Custom` 中选已支持的供应商并填写模型 Key。[创建 Qoder PAT](https://qoder.com/account/integrations) · [Qoder 认证说明](https://docs.qoder.com/zh/cli/authentication) · [Qoder CLI 的 BYOK 范围](https://docs.qoder.com/zh/cli/custom-models)
4. 码灵优先调用本机 `qodercli --acp`。找不到它时，内置模板可尝试 `npx -y @qoder-ai/qodercli@1.1.86 --acp`。预装本机 CLI 可以避免首次使用时临时拉包。首次引导只探测已经准备好的 Agent，安装了 npx 本身不会让 Qoder 出现在可用列表中。

### 公司使用 Qoder 国内版或专属 VPC 时

用第 2 节的内网镜像和 IT 批准的国内版版本号安装。国内版提供自己的登录、令牌和 ACP 命令。[国内版安装说明](https://docs.qoder.cn/cli/installation) · [国内版 ACP 说明](https://docs.qoder.cn/cli/acp)

```powershell
$registry = Read-Host '公司 npm 镜像完整地址'
$cnVersion = Read-Host 'IT 批准的 Qoder 国内版 CLI 版本号'
npm.cmd install --global --registry $registry "@qodercn-ai/qoderclicn@$cnVersion"
```

如果 IT 分配了 **Qoder VPC**，先配专属域名，形如 `实例名.vpc.qoder.com.cn`。设置或更换该域名会清除该 CLI 的原有登录态。请确认 `config get` 输出的域名与 IT 给出的一致，然后再登录。普通国内版用户直接执行登录步骤。[Qoder 国内版 VPC 配置](https://docs.qoder.cn/cli/vpc)

```powershell
$vpcDomain = Read-Host 'IT 分配的 Qoder VPC 完整域名（不含 https://）'
qodercn.cmd config set vpc_endpoint $vpcDomain
qodercn.cmd config get vpc_endpoint
```

运行 `qodercn.cmd login`。如使用国内版个人访问令牌，变量名是 `QODERCN_PERSONAL_ACCESS_TOKEN`。在码灵 **新增 Agent → 自定义 Agent** 创建 `qoder-cn`，命令填 `qodercn`、参数填 `--acp`。码灵内置模板使用国际版命令。国内版和企业 VPC 请在目标机执行第 6 节验收。[国内版认证和 ACP 命令](https://docs.qoder.cn/cli/acp)

## 6. 在码灵里验收

1. 完全退出并重开码灵。打开侧栏 **Agent**（工作台中为 **Agent 管理**）→ **新增 Agent**，选择 **DeepSeek Harness**、**ZCode** 或 **Qoder**。已有卡片就点「修改」。使用内置项时保留预填的命令和参数，保存配置。
2. 保存后会自动做环境诊断。也可点 Agent 卡片的 **环境诊断**，等到状态为 **正常**。这一步检查了本机程序、ACP 初始化和创建空会话。
3. 添加一个只含测试文件的工作空间。在其中新建 `agent-check.txt`，用记事本写入一串自己选的随机字符。在码灵主页选 **Direct → 对应 Agent → 对应模型**，先发送「只回复 OK」，再发送「请用工具读取工作区根目录的 agent-check.txt，只回复里面的内容」。测试消息里不要写入那串字符。
4. **通过标准**是第一条收到模型回复，第二条出现读文件的工具记录且返回字符与文件完全一致。对每个需要接入的 Agent 各做一次。纯内网部署还可让 IT 核对相同时段的网关日志，确认访问了预期内部模型。

以后接入其他 Agent，优先选码灵内置项。只有普通聊天 API 时，需要本地 Agent 或适配器把模型接入 ACP。如果厂商已有对应 ACP 入口，可在「新增 Agent → 自定义 Agent」中分别填写启动命令、参数和环境变量，用上面的同一组步骤验收。[码灵快速上手](../knowledge-base/02-practice/01-快速上手.md)

## 7. 常见故障

| 看到的现象 | 优先处理 |
| --- | --- |
| 内网安装报 `E404`、找不到某个包或无法连接公网 | 让 IT 用报错中的具体包名和版本检查私库镜像，确认 `@deepseek-ai`、`@qoder-ai` 等依赖的 scope 也指向该镜像。ZCode 的纯 npm 路线需要第 4A 节的两个包及其 Windows x64 依赖。 |
| PowerShell 能执行，码灵找不到命令 | 运行 `where.exe dsh`、`where.exe zcode-acp-server` 或 `where.exe qodercli`，找到 Windows 的 `.cmd` 或 `.exe`。ZCode 只准备了 npx 缓存时，检查 `where.exe npx` 并用第 4A 节的离线命令验证。将对应目录加入当前用户的 PATH，重开码灵。 |
| TLS 证书错误、超时，或登录完成后一直无回复 | 让 IT 核对模型主机、企业 CA 及所用认证方式需要的网络。ZCode CLI 的代理、例外和企业 CA 分别见 `ZCODE_HTTP_PROXY`、`ZCODE_NO_PROXY`、`ZCODE_AGENT_CA_CERT`。Qoder CLI 可用 `HTTPS_PROXY`、`NO_PROXY` 和指向企业 PEM 证书的 `NODE_EXTRA_CA_CERTS`。[智谱网络配置](https://github.com/zai-org/ZCode/blob/v4.0.0/apps/zcode-cli/docs/usage/03-config.md) |
| DeepSeek 返回 401/403、404 或模型不存在 | 先核对 Key 归属、协议、实际请求路径和模型 ID。Messages 默认会追加 `/v1/messages`。Chat Completions 检查第 3B 节的两处模型 ID，重开新会话验证。如果 DSH 以前存过同名凭据，检查其自带模型设置中的旧值。 |
| ZCode 桥接器有版本号，但码灵提示无法启动后端、找不到内置供应商表 | 在第 4A 节的窗口检查 `Test-Path $cli` 和相邻的 `provider\zcode-builtin.json`，确认码灵「环境变量」中填的是实际完整路径。若提示 `no sqlite-capable node found`，按第 2 节检查 Node，并可将 `ZCODE_NODE` 设为通过检查的 `node.exe` 完整路径。 |
| ZCode 命令行可用，码灵在 `session/set_config_option` 报 `zcode create failed: zcode backend reader exited (backend dead)` | 按下方「ZCode 会话准备失败」核对码灵实际启动的 CLI 和 Node。两条路径都正确时，直接测试 `app-server --stdio`，查看退出前的第一条错误。 |
| 在命令行输入 `zcode` 后满屏符号，或只有中文乱码 | 直接输入 `zcode` 会打开全屏终端界面。先在 Windows Terminal 的 PowerShell 标签页运行 `zcode.cmd --version`（预期 `0.17.1`）和 `zcode.cmd doctor --json` 检查普通文本输出。若看见成串的 `[?25l`、`[2J`，请在交互式终端直接运行；若只有中文乱码，可先执行 `chcp 65001` 再运行 `zcode.cmd --locale zh-CN`。只用码灵时，保存 Agent 配置后直接做「环境诊断」和 Direct 对话验收。若版本命令本身也输出异常，运行 `where.exe zcode` 和 `node --version` 核对实际入口和 Node 版本。[智谱 CLI 命令](https://github.com/zai-org/ZCode/blob/v3.18.2/apps/zcode-cli/docs/usage/02-cli-reference.md) · [Windows 终端控制序列](https://learn.microsoft.com/windows/console/console-virtual-terminal-sequences) · [Windows 控制台编码](https://learn.microsoft.com/windows/console/console-code-pages) |
| ZCode 返回「Provider Registry 中不存在 Model」或模型下拉缺少公司模型 | 按 4B 核对配置文件所属账号、`providerId` 和三处模型 ID，尤其是 `providerModelRules`；重新诊断并在新 Direct 会话选择返回的模型。直接写 `ZCODE_MODEL=GLM-5.3` 曾在项目验收中失败。 |
| Qoder 登录成功，第一条消息失败 | 先看 `qodercli.cmd --list-models`。检查账户地区、企业席位和可用额度，之后在 Direct 中选一个列出的模型重测。 |

**若 `npm.cmd --version` 本身报 `Display is not a constructor`**，可先绕过 PATH 中损坏的 npm 启动器，直接验证随当前 Node 安装的 npm。以下方式在编写手册的 Windows 环境返回了 `10.9.8`。确认版本后，把本手册命令中的 `npm.cmd` 替换为 `& $nodeExe $npmCli`，包括第 4A 节查询全局包目录的 `root --global`。若指定文件不存在，由 IT 修复公司分发的 Node/npm 安装。

```powershell
$nodeExe = (Get-Command node.exe).Source
$npmCli = Join-Path (Split-Path -Parent $nodeExe) 'node_modules\npm\bin\npm-cli.js'
& $nodeExe $npmCli --version
```

### ZCode 会话准备失败

`zcode-acp-server@0.84.1` 可以先返回一个 ACP 会话编号，等到设置模型、模式或首次发送消息时才请求 ZCode 后端创建会话。`zcode create failed: zcode backend reader exited (backend dead)` 表示创建期间桥接器已经读不到后端的输出。Windows 上已复现两种情况。一种是桥接器在 PATH 上选中了 npm 的无扩展名 `zcode` 启动脚本，另一种是 `ZCODE_BIN` 指向一个不存在的 `.cjs` 文件。两次 ACP 初始化和 `session/new` 都成功。使用有效的 `.cjs` 绝对路径后，同一版本的 `session/set_config_option` 成功。这项测试无需调用模型。[桥接器的会话创建顺序](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/handlers/session.ts) · [Windows 后端入口查找](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/backend/resolve.ts)

**1. 找到能启动的后端。** 如果按第 4A 节全局安装了社区 CLI，在刚才能够运行 ZCode 的 PowerShell 中执行。若 IT 按第 4C 节分发了 `zcode.cjs`，把第一行换成该文件的实际路径赋值。只准备了 npx 缓存时，将下面的 `zcode-acp-server.cmd --version` 换成第 4A 节的离线版本检查。

```powershell
$cli = Join-Path (npm.cmd root -g).Trim() 'zcode-community-cli\dist\zcode.cjs'
$nodeExe = (node.exe -p "process.execPath").Trim()
Test-Path -LiteralPath $cli -PathType Leaf
& $nodeExe $cli --version
& $nodeExe -e "new (require('node:sqlite').DatabaseSync)(':memory:').close(); console.log('SQLite OK')"
zcode-acp-server.cmd --version
"ZCODE_BIN=$cli"
"ZCODE_NODE=$nodeExe"
```

固定版本的预期结果依次为 `True`、`0.17.1`、`SQLite OK` 和 `0.84.1`。第一项若为 `False`，执行 `where.exe zcode.cmd` 和 `npm.cmd root -g`，核对能运行的命令与全局包是否来自同一套 Node/npm 安装。若 SQLite 报错，选择能执行上述内存数据库检查的 `node.exe`，再生成两行路径。

**2. 在码灵绑定这两个文件。** 打开 **Agent → ZCode → 修改**，新版内置模板的「启动命令」为 `npx`，参数见第 4A 节。点击下方可编辑的 **环境变量**，每行填一项，将已有的同名项替换成刚才打印的 `ZCODE_BIN=…` 和 `ZCODE_NODE=…`。空框里灰色的 `ANTHROPIC_API_KEY=...` 和 `NODE_OPTIONS=...` 会在输入时消失。路径有空格也可直接粘贴，值两侧不加引号。如果命令行调通时显式指定了 `ZCODE_HOME`，将同一个以 `.zcode` 结尾的完整目录也填到这里。保存，完全退出并重开码灵，在同一工作空间新建 **Direct → ZCode** 会话，选已调通的模型并发送「只回复 OK」。

**3. 如果仍报同一个错，直接看 ZCode 的响应。** 在相同账号和工作空间下，用步骤 1 的 PowerShell 执行以下一行。若 Agent 指定了自定义 `ZCODE_HOME`，在这个 PowerShell 中把 `$env:ZCODE_DATA_BASE_DIR` 设为该 `.zcode` 目录的父目录，使手动启动的后端使用同一份数据。桥接器会忽略后端的标准错误输出，手动启动可以看到原始错误。[桥接器的子进程输出处理](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/backend/jsonrpc-child.ts) · [自定义数据目录映射](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/backend/resolve.ts)

```powershell
& $nodeExe $cli app-server --stdio
```

程序保持运行时，在这个窗口单独粘贴下面一行并按回车。等收到带 `"id":1` 和 `"result"` 的回复后，按 `Ctrl+C` 退出。这次查询只读取本机后端能力。若程序直接退回 PowerShell，记录退出前的第一条错误。

```json
{"id":1,"method":"runtime/capabilities","params":{}}
```

| 此时看到的结果 | 下一步 |
| --- | --- |
| `Cannot find module` | 看报错点名的文件。若是 `zcode.cjs`，修正 `ZCODE_BIN`。若是包内依赖，请 IT 补齐同版本安装包及依赖。 |
| `node:sqlite` 错误，或缺少 `zcode-builtin.json` | 前者核对 `ZCODE_NODE`。后者核对 CLI 相邻的 `provider\zcode-builtin.json`，这是随包分发的内置供应商表。 |
| 收到 `"id":1` 的能力回复，但码灵仍报 `backend dead` | 在该 Agent 环境变量临时加入 `ZCODE_ACP_DEBUG=1`，在 **设置 → 高级 → 记录详细日志** 中启用详细日志，保存、重开码灵并复现一次。对照失败时间，在码灵内网版默认 `%USERPROFILE%\.maling\logs\runtime.log` 查找 `resolve: launching`、`spawn failed`、`reader exited`。若配置了 `MALING_HOME`，查看该目录的 `logs\runtime.log`。同时查看 `%USERPROFILE%\.zcode\cli\log` 里的 `zcode-acp-*.log` 和 `zcode-*.jsonl`。指定 `ZCODE_HOME` 时使用该目录下的 `cli\log`。未指定且单独设置了 `HOME` 时，桥接器日志位于 `HOME` 下的 `.zcode\cli\log`。 |

排查时只需提供版本、能力查询是否成功、失败时间和该时间附近的首条具体错误。分享前遮掉 Key、Token 和公司地址，结束后恢复原先的日志设置。[桥接器调试开关](https://github.com/william0wang/zcode-acp/blob/v0.84.1/docs/TROUBLESHOOTING.md) · [桥接器日志位置](https://github.com/william0wang/zcode-acp/blob/v0.84.1/src/crash-guards.ts)
