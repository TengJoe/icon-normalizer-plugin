<div align="center">

<img src="extension/icons/icon-normalizer-symbolic.svg" alt="Icon Normalizer 项目标识" width="60" height="60">

# Icon Normalizer

**统一图标视觉占比，保留原本设计质感。**

专为 GNOME 桌面打造的图标光学归一化、逐图标规则与全自动维护工具。

[![Release 1.3.11](https://img.shields.io/badge/release-1.3.11-3584e4?style=flat-square)](https://github.com/TengJoe/icon-normalizer-plugin/releases/tag/v1.3.11)
[![GNOME Shell 51](https://img.shields.io/badge/GNOME_Shell-51-4a86cf?style=flat-square)](#兼容与依赖)
[![Rust + GJS](https://img.shields.io/badge/backend-Rust%20%2F%20Python-dea584?style=flat-square)](#架构与性能)
[![中文 / English](https://img.shields.io/badge/界面-中文%20%2F%20English-813e9e?style=flat-square)](README.en.md)
[![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-77767b?style=flat-square)](LICENSE)

</div>

Dock 与应用程序网格里的图标来自不同设计体系：有的紧贴画布边缘，有的四周留白很大，还有的缺少统一底板。**Icon Normalizer** 基于凸包视觉面积补偿与按需圆角底板合成，把所有应用图标归一化到协调的视觉重量（预设 `78% / 83% / 88%`），并生成 `16–512 px` 九档清晰位图 —— **全程只读原始图标，绝不篡改系统文件，随时可一键无损还原**。

![Icon Normalizer 真实预览：ChatGPT、Cursor、Discord、Telegram、Chrome 和 Firefox 在等大画布上的原始与归一化输出，以及四项常用功能](docs/assets/icon-normalizer-overview-actual.png)

*上图为真实 PNG 输出排版，无 AI 重绘。当前版本默认标准预设为 `83% / ±2% / 70%`，采用凸包光学面积平衡算法（渲染核心 v5）。*

<details>
<summary>圆形、方形、超椭圆与裸 Logo 是如何做到视觉大小一致的？</summary>

传统按外接矩形最长边缩放会让满幅方形显得过大、圆形显得偏小。Icon Normalizer 计算图标主体的**凸包可见填充度**，以标准超椭圆（约 `92.7%` 填充率）为参考锚点，按 `target × (ref / fill)^0.28` 做温和的光学面积补偿并钳制在安全区间内：

- **满幅方形**：轻微收敛，避免压迫邻近图标；
- **超椭圆底板**：精确落在目标占比（默认 `83%`），并保留原底板内部留白；
- **圆形与异形图标**：适度放大补偿，让不同轮廓在 Dock 中拥有一致的视觉重量；
- **无底板裸 Logo**：自动识别并补充自适应底板（支持 `plate-rounded` 圆角底板覆盖）。

</details>

<details>
<summary>与 Dash to Dock 有什么区别？可以一起用吗？</summary>

两者完全互补，推荐同时启用：**Dash to Dock** 管理 Dock 容器本身（位置、自动隐藏、圆角、背景模糊），**Icon Normalizer** 负责图标画面本身（主体占比、底板、九档多分辨率输出）。

所有生成产物均隔离在用户专属主题 `~/.local/share/icons/DockNormalized/` 中，原始系统图标和供应商主题保持只读。

</details>

## 核心特性

<table>
<tr>
<td width="50%" valign="top"><strong>光学面积归一化</strong><br>基于凸包填充度平衡不同几何形状的视觉重量，按需自动补底板或转圆角底板（<code>plate-rounded</code>），输出 <code>16–512 px</code> 九档图标。</td>
<td width="50%" valign="top"><strong>原生 Rust 渲染后端</strong><br>独立进程执行纯 Rust 图标解析、<code>resvg</code> 矢量光栅化与 <code>rayon</code> 多核并发渲染；无 Rust 工具链时自动无缝回退 Python 后端。</td>
</tr>
<tr>
<td valign="top"><strong>逐图标规则与失效自检</strong><br>支持单应用搜索、对比预览、跳过或覆盖分类；规则绑定源图 SHA-256 指纹，应用换图后自动告警并支持一键重置，换尺寸目录自动接续。</td>
<td valign="top"><strong>主题与强调色自动跟随</strong><br>切换任意已安装图标主题时自动以新主题为素材重绘 <code>DockNormalized</code>，同时保留参数与逐图标规则；支持 Yaru 深浅色与强调色联动。</td>
</tr>
<tr>
<td valign="top"><strong>自定义命名方案</strong><br>自由微调目标占比、容差与底板内 Logo 大小，内置紧凑 / 标准 / 饱满三套预设，另可保存最多 50 套独立命名方案。</td>
<td valign="top"><strong>事务回滚与并发安全</strong><br>跨进程 <code>flock</code> 锁序串行化，前置恢复日志 + 原子写入；发生外部手动编辑时停止覆盖并报告冲突，避免破坏用户文件。</td>
</tr>
<tr>
<td valign="top"><strong>现代 Libadwaita 双语界面</strong><br>规则、应用图标、维护三页清晰分区，适配宽窄窗口与深浅主题；支持简体中文 / English 即时切换且保留当前页与未保存草稿。</td>
<td valign="top"><strong>零网络、零遥测、可复现</strong><br>全仓无任何联网与统计代码；全量隐私审计零告警，扩展包与完整源码包均可逐字节复现构建。</td>
</tr>
</table>

## 架构与性能

Shell 扩展（`GJS / St`）与设置窗口（`GJS / GTK 4 / Libadwaita`）均不直接承担重图像渲染，而是通过一次性子进程与单行 JSON 协议调用独立后端；后台自动维护由用户级 `systemd` 的 `path` 与 `timer` 单元按需拉起，任务完成即退出，**零常驻内存占用**。

```text
GNOME Shell (GJS / St)          设置窗口 (GJS / GTK 4 / Libadwaita)
         │                                     │
         └──────── shared/backendClient.js ────┘
                         │ 固定 argv + JSON stdin/stdout
                         ▼
   原生 Rust 后端 (~/.local/libexec/icon-normalizer/control, ~5.8 MB)
   [无 Rust 构建环境时自动回退 Python control.py]
                         │
      sync.lock → 策略/规则/revision → 并发分析与 9 档渲染 → 事务原子落盘
                         │
                         ▼
   ~/.local/share/icons/DockNormalized  +  ~/.local/state/icon-normalizer
```

自 **v1.3.11** 起，后端默认优先编译并启用纯 Rust 实现（`backend-rs/`，无运行期 Python / GTK 3 依赖），并与 Python 参考实现通过 88 组现网图标逐字段零差异对拍。以下为同机实测 A/B 对比（详见 [Rust 后端基准报告](docs/PERF-RUST-2026-12-01.md)）：

| 实测场景（同口径 `os.wait4`） | Python（优化后）Wall / CPU / RSS | Rust 原生后端 Wall / CPU / RSS | 性能提升 |
| :--- | :--- | :--- | :--- |
| `--scheduled`（fast-stamp 空跑） | `67.5 ms` / `63.6 ms` / `23.1 MB` | `37.5 ms` / `13.1 ms` / `15.8 MB`* | CPU **4.9×**（`systemd` 实测 **17 ms / 3.0 MB**） |
| `--json doctor`（完整健康诊断） | `151.9 ms` / `156.8 ms` / `65.3 MB` | `21.8 ms` / `6.6 ms` / `15.8 MB`* | Wall **7.0×**，CPU **23.7×**，RSS **-75.8%** |
| `--json scan`（88 个应用冷扫描） | `1751.1 ms` / `5758.6 ms` / `230.7 MB` | `479.3 ms` / `1138.4 ms` / `103.0 MB` | Wall **3.7×**，CPU **5.1×**，RSS **-55.3%** |
| `--json preview`（256 px 冷预览） | `135.8 ms` / `136.0 ms` / `49.4 MB` | `14.7 ms` / `6.7 ms` / `16.3 MB` | Wall **9.2×**，CPU **20.4×**，RSS **-67.0%** |
| `--json apply`（86 图标 × 9 档全量） | `2842.3 ms` / `6044.4 ms` / `231.5 MB` | `576.9 ms` / `1221.5 ms` / `98.3 MB` | Wall **4.9×**，CPU **4.9×**，RSS **-57.5%** |

*\*注：`os.wait4` 统计由 Python 基准脚本 `fork+exec` 继承约 15.8 MB 页表基数；独立运行 `/usr/bin/time` 实测 Rust 轻量命令实际峰值 RSS 为 `7.7–7.8 MB`，`systemd` 用户单元空跑峰值仅 `3.0 MB` / `17 ms`。*

## 快速开始

全程**用户级安装，无需 `root` 权限**。若本机已安装 Rust 工具链（`cargo`），安装器会自动编译部署原生 Rust 后端；否则自动启用 Python 兼容后端。

### 从源码安装或升级

```bash
git clone https://github.com/TengJoe/icon-normalizer-plugin.git
cd icon-normalizer-plugin
python3 tools/install.py
```

### 一键下载最新 Release 安装

```bash
curl -fsSL https://raw.githubusercontent.com/TengJoe/icon-normalizer-plugin/main/install.sh | bash
```

> 从旧版进程内 GJS 版本升级时，请先停用现有 Icon Normalizer 扩展再执行安装。安装完成后**注销并重新登录 GNOME 会话**，然后启用扩展即可。当前版本变更详见 [v1.3.11 发布说明](docs/RELEASE-1.3.11.md)。

## 使用指南

| 设置页 | 主要功能 |
| :--- | :--- |
| **规则** | 选择内置预设或自定义命名方案、微调视觉参数，管理所有逐图标分类覆盖与重置 |
| **应用图标** | 搜索与按处理状态筛选全部应用，打开多尺寸深浅底对比预览，为单个图标设置分类或跳过 |
| **维护** | 查看当前状态与处理分布、重新生成或应用到桌面，配置自动维护、主题跟随、界面语言、顶栏快捷入口与健康诊断 |

**推荐流程：查看预览 → 调整参数 → 保存并应用。** 默认标准预设为 **83% / ±2 个百分点 / 70%**（紧凑 `78% / 68%`、饱满 `88% / 72%`），输出尺寸固定为 `16 / 24 / 32 / 48 / 64 / 96 / 128 / 256 / 512 px`。

<details>
<summary>自定义方案如何生效？</summary>

点击「保存为自定义方案」保存当前三项视觉参数；点击「选用」只会把参数填入草稿区，不会立即重绘图标。点击「仅保存」或「保存并应用」后才会更新生效配置。命名方案独立于图标主题，可在不同素材主题间通用。

</details>

<details>
<summary>切换系统主题、新装应用或关闭窗口后会怎样？</summary>

- **主题跟随**：默认开启。首次应用后，只要自动维护和主题跟随处于开启状态，切换任意已安装图标主题都会自动用新主题重新生成并保持激活 `DockNormalized`，参数与逐图标规则完整保留；重新登录时也会自动校验同步。
- **Yaru 深浅色与强调色联动**：启用扩展期间，标准 Yaru 图标与 GTK 主题会跟随系统深浅色偏好与强调色自动匹配已安装变体，自定义 GTK 主题则保持手动选择。
- **后台自动维护**：由 `systemd` 的 `path`（监听桌面入口目录变化）与 `timer`（1 小时兜底）驱动，关闭设置窗口或顶栏按钮后仍正常按需运行。命中 `fast-stamp.json` 无变更快路径时仅需十几毫秒即退出。

</details>

<details>
<summary>应用更新图标后，手动规则失效了怎么办？</summary>

手动规则与当时源图 SHA-256 指纹绑定。应用更换图标后规则会安全退回自动分类，且**绝不静默丢弃**：

- 维护页顶部弹出「检测到 N 条图标规则已失效」提示，可逐条查看并一键重置为自动；
- 开启顶栏按钮且允许通知时，会发送一次去重桌面通知（可在维护页关闭）；
- 若应用仅把相同图案挪到另一尺寸目录，系统会按唯一文件名自动接续规则；
- 满幅直角底板图标可在预览弹窗按建议一键切换为 `plate-rounded`。

命令行排查可使用 `status` 的 `rules_health` 与 `doctor` 的 `checks.rules`，详见 [维护指南](docs/MAINTENANCE.md)。

</details>

<details>
<summary>如何切换中英文与顶栏快捷按钮？</summary>

在「维护 → 界面语言」可随时在「跟随系统」「简体中文」「English」之间切换，顶栏菜单与设置窗口即时联动。

顶栏按钮默认关闭；在「维护 → 显示顶栏按钮」开启后，可在 GNOME 顶栏直接查看状态、触发检查/应用以及打开设置。

</details>

## 兼容与依赖

当前仅声明经过完整运行时验收的 **GNOME Shell 51**；其他 GNOME 版本需单独测试验证。

| 组件 | 所需环境 |
| :--- | :--- |
| 扩展与设置界面 | GNOME Shell 51、GJS、GTK 4、Libadwaita 及对应 GI 类型库 |
| 原生 Rust 后端（推荐） | 构建期需要 Rust 工具链（`cargo`，edition 2024）；运行期**无 Python / GTK 3 依赖** |
| Python 兼容后端（自动回退） | Python 3.10+、Pillow、NumPy、PyGObject / GTK 3（无 `cargo` 时自动使用） |
| 安装与系统集成 | `systemd` 用户会话、`gtk-update-icon-cache`、`glib-compile-schemas` |

**已知边界**：

- 系统托盘 / AppIndicator 图标，以及应用直接自绘或从硬编码文件路径读取的窗口图标，可能绕过 GNOME 图标主题机制。
- 暂不支持非默认 `XDG_DATA_HOME`，安装前置检查会自动拦截并提示。
- GitHub Release 安装包与本地源码安装不代表 GNOME Extensions 商店审核结果，审核边界见 [提交说明](docs/SUBMISSION.md)。

## 质量保证与安全

- **21 道质量门全量回归**（`bash tools/verify.sh`）：涵盖 Python 严苛 `mypy`、**272 项 Python 后端测试**、**36 项 Rust 单元测试** + `cargo clippy --all-targets -- -D warnings` 零警告 + **16 组 Rust 黑盒 CLI 协议回归**、前端 5 组测试套件、GJS 参考引擎单测、UI 载荷契约测试（Q20）、144 组渲染与 69 组分析跨实现逐像素对拍、GTK 4 响应式运行时验收（Q8）与隔离 GNOME Shell 51 验收（Q10）。
- **无网络、无遥测**：全仓不含任何网络请求或上报逻辑；面向 GNOME Extensions 的扩展 ZIP 仅包含可读 GJS / SVG / CSS，无二进制、无压缩混淆。
- **全仓隐私审计**：`tools/privacy_audit.py` 以默认拒绝模式扫描全部 Git 跟踪文件与发布归档成员（密钥、个人路径、邮箱、图片 EXIF 元数据、tar 账号头），零告警通过。
- **可复现构建**：`tools/build.py` 固定时间戳与文件权限，同源码多次构建产出的 ZIP 与源码包 SHA-256 逐字节一致。

## 恢复与卸载

在「维护 → 恢复原始图标」中确认还原，即可安全移除托管生成的覆盖文件并切回原素材主题；若检测到用户手工修改过托管 `.desktop` 文件，会保留外部修改并报告冲突。

在源码目录或解压后的发行包中执行卸载：

```bash
# 先安全还原桌面图标与主题，再移除扩展、后端与 systemd 单元
python3 tools/uninstall.py

# 仅移除 GNOME 扩展界面，保留后台与自动维护
python3 tools/uninstall.py --keep-backend
```

安装与卸载快照均保存在 `~/.local/state/icon-normalizer/backups/`。如遇恢复异常，请保留状态目录并参阅 [验收与恢复清单](docs/CHECKLIST.md)。

## 开发与参考文档

| 文档 | 说明 |
| :--- | :--- |
| [架构说明](ARCHITECTURE.md) | 进程隔离、Rust/Python 双后端布局、事务与数据流 |
| [协议规范](PROTOCOL.md) | 协议 v1 的 14 项 JSON 操作、错误码与并发锁序 |
| [Rust 后端基准报告](docs/PERF-RUST-2026-12-01.md) | Rust 与 Python 后端端到端 A/B 性能与一致性实测 |
| [发布验收清单](docs/CHECKLIST.md) | 21 道质量门、桌面验收与异常恢复步骤 |
| [贡献指南](CONTRIBUTING.md) | 本地验证命令、提交流程与双语文档规范 |
| [版本记录](CHANGELOG.md) | 全部历史版本；最新见 [v1.3.11 发布说明](docs/RELEASE-1.3.11.md) |

更多设计文档与 ADR 见 [文档索引](docs/README.md)。提交 Issue 时请附上系统发行版、GNOME Shell 与组件版本、复现步骤，并先清除日志或截图中的个人信息。

## 作者与许可

由 **[TengJoe](https://github.com/TengJoe)** 开发维护，采用 [GPL-3.0-or-later](LICENSE) 开源许可，全部功能免费使用。

[反馈问题](https://github.com/TengJoe/icon-normalizer-plugin/issues) · [贡献代码](CONTRIBUTING.md) · [English README](README.en.md)
