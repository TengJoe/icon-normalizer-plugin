# 版本记录 / Changelog

v1.1.1 是首个公开 GitHub Release；此前版本为开发历史。下载、安装与验证范围见 [v1.1.1 发布说明](docs/RELEASE-1.1.1.md)。

## 1.3.11 — 原生 Rust 后端、光学面积平衡与界面/性能全面优化（2026-12-02）

发布说明见 [v1.3.11 说明](docs/RELEASE-1.3.11.md)，实测对比见 [Rust 后端基准报告](docs/PERF-RUST-2026-12-01.md) 与 [Python 性能优化分批记录](docs/PERF-2026-12-01.md)。

- **原生 Rust 后端（`backend-rs/`，`3.1.23`）**：
  - 完整实现纯 Rust 控制与渲染后端（约 `5.8 MB` LTO+strip 二进制），内置 XDG 图标查找、`resvg`（按需懒加载 `fontdb`）、`fast_image_resize` 与 `rayon` 9 档并发渲染、`flock` 锁序、崩溃事务恢复与 `fast-stamp.json` 快路径；与 Python 88 组现网图标冷扫描逐字段 0 差异对拍。
  - `backendClient.js`、`icon-normalizer.service` 与 `tools/install.py` 优先使用原生二进制 `~/.local/libexec/icon-normalizer/control`，无 `cargo` 环境自动兼容回退 `control.py`；`scan` / `preview` / `apply` / `doctor` Wall 提速 **3.7×–9.2×**、峰值 RSS 降低 **55%–76%**，`systemd` 空跑实测 **17 ms / 3.0 MB**。
  - `tools/verify.sh` 将 Rust `cargo test`（36 项）、`cargo clippy --all-targets -- -D warnings`、16 组 Rust 黑盒 CLI 契约回归纳入 `Q2`，并将原生 `control` 二进制新鲜度与字节一致性纳入 `Q14`。
- **光学面积平衡与 83% 统一默认参数（`CORE_VERSION = 5`）**：
  - 引入基于凸包填充度的光学面积补偿（`pow(ref / fill, 0.28)` 锚定超椭圆 `~92.7%`），在方形、超椭圆与圆形间保持视觉重量一致；预设统一为标准 `83% / ±2% / 70%`（紧凑 `78% / 68%`、饱满 `88% / 72%`），修复 `plate-rounded` 渲染管线。
- **Libadwaita 设置页与顶栏视觉/双语打磨**：
  - 重排 `preferences.css`、`stylesheet.css` 与三大设置页及预览弹窗的间距、胶囊筛选与窄宽窗口适配，补齐中英文双语译文与详情标签。
- **Python 兼容后端与前端三批性能优化**：

- **Batch 1（后端渲染与事务/状态快赢）**：
  - `renderer.py` / `analyzer.py`：`superellipse_mask` 与椭圆 IoU 改为 1D 轴向广播并缓存遮罩，`make_plate` 亮度计算移出尺寸循环（`glyph` 9 档渲染 `291.5 → 32.1 ms`，`plate-rounded` 1024 px 峰值 RSS `600.6 → 149.6 MB`）。
  - `engine.py` / `transaction.py`：复用已读目标文件状态、缓存已校验目录树、`ops == []` 时跳过后续 4 遍冗余全量哈希校验，并跳过无变更时的第 2 次 `cache_valid()`。
  - `desktop.py`：新增 `[Desktop Entry]` 轻量主段扫描与单次扫描内 `shutil.which` 缓存（162 个 `.desktop` 解析 `32.7 → 8.3 ms`）。
  - `engine.py`：移除 `manifest.json` 死字段 `items[*].renders` 并改用紧凑 JSON 序列化 `manifest.json` / `last-run-apps.json`。
- **Batch 2（`status` 与设置界面瘦身）**：
  - `control.py` / `service_control.py`：`op_status()` 改用 `read_icon_theme_cli()` 彻底去掉 `gi` 导入（`93.6 → 62.5 ms`，RSS `36.1 → 23.7 MB`）；`units_status()` 合并为单次 `systemctl show`。
  - `control.py` / `extension/lib/control.js` / `prefs/`：`scan` 返回 `effective_policy` 使 `RulesPage` 免发启动 `preview` 进程；`NamedProfiles` 复用 `MaintenancePage` 的首轮 `status`；列表缩略图按 `48×48` 解码、`textureCache` 上限改为 128 项 LRU、搜索框 `120 ms` 防抖、`observeWindowSize` 去除每帧 `add_tick_callback`。
- **Batch 3（`--scheduled` 快路径与触发解耦）**：
  - `control.py` / `theme_follow.py` / `engine.py`：新增 `fast-stamp.json` 纯 Python 校验快路径（24 小时强制全量复核兜底），命中时写 `maintenance-heartbeat.json` 退出，零加载 `gi`/`PIL`/`numpy`（`--scheduled` no-op 从 `~696 ms / 73.8 MB` 降至 `67.6 ms / 23.1 MB`，systemd cgroup 峰值 `13.8 MB`）；延迟导入非必要模块，`_apply_current()` 不再重复构造 `Engine`，缓存源码指纹 `_ANALYSIS_CODE_SHA`。
  - `indicator.js`：不再因 `maintenance-heartbeat.json` 唤醒 Shell 派生 `status` 进程；新增 `tests/backend/test_fast_scheduled.py`。

## 1.3.10 — 已排除图标显示排除原因（2026-11-23）

发布说明见 [v1.3.10 说明](docs/RELEASE-1.3.10.md)。

- **修复「已排除」分组没有原因**：Python 后台（3.1.22）与 GJS 引擎在 `scan` 结果中为 `excluded` 分组写入 `reason`（取自 `.desktop` 可见性判定，如 `not_show_in_current_desktop`、`only_show_in_other_desktop`、`exec_missing`）。
- **修复误标「残留入口」**：应用图标页副标题先说明排除原因（例如「当前桌面不显示（NotShowIn）」）；只有程序缺失或 Exec 无法解析时才称为「残留入口」，系统有意隐藏的入口改称「入口」。
- **测试**：新增 `tests/backend/test_excluded_reason.py` 与 `stateModel` 原因映射单测；补 9 条英文译文。

## 1.3.9 — 设置界面重构与视觉打磨（2026-11-17）

发布说明见 [v1.3.9 说明](docs/RELEASE-1.3.9.md)。

- **规则页**：把「保存修改」提前到参数下方；修复行尾「重置」按钮被 `hexpand: true` 拉宽与下拉框错位问题。
- **维护页**：首屏状态收敛为 5 行，时间与哈希细节移入「系统与诊断」，960×720 下主操作按钮与开关完整可见。
- **应用图标页**：新增 48×48 柔和图标底衬提升暗色裸 Logo 对比度，副标题补齐 `原占比 → 目标%`，去除搜索框双层边框。
- **预览弹窗**：操作栏固定底部不随内容滚出视口，≤160 px 档位按 1:1 原生像素清晰居中展示。

## 1.3.8 — Python 3.1.21 后台与规则/性能修复（2026-11-17）

发布说明见 [v1.3.8 说明](docs/RELEASE-1.3.8.md)。

- **独立 Python 渲染进程（3.1.21）**：后台定时维护保持 2 线程省电，手动应用恢复 `min(4, cpu_count)` 线程；应用目录变化由 systemd path 触发，每小时兜底一次。
- **主题切换与解锁优化**：从「优化」换到任意可读的已安装素材主题后自动激活统一图标；锁屏解锁且外观与活跃叠加层未变时跳过冗余 `theme.sync`；安装器默认仅保留最近 2 份安装快照。
- **修复设置页「逐图标规则」丢失与 GTK 报错**：`rulesPage.js` 补齐 `this._ruleGroup.add(row)`，恢复规则展示并消除刷新时的 4 条 `Adwaita-CRITICAL: tried to remove non-child`。
- **修复旧路径/无 SHA 用户规则识别与重置**：`control.py` / `control.js` 对齐引擎 `lookup_rule_ex`，让按原始路径保存且无 `source_sha256` 的用户规则（如 Chrome Web 应用）在 `scan` 中正确标为 `user` 并可正常重置。
- **测试稳定性与提速**：`tests/gjs/control.test.js`（~2.6s）与 `uicontract.test.js`（~0.4s）隔离夹具目录，避免每轮重扫系统 85 个应用；沿用随后的 Q8 窗口尺寸等待修复（`resizeTo()` 有界等待分配生效）。

## 1.3.7 — 应用进度可见（2026-11-10）

发布说明见 [v1.3.7 说明](docs/RELEASE-1.3.7.md)。

- **修复：全量重渲时界面只有一句静止提示。** 引擎按图标上报 `{phase,done,total}`，`sync()`/`syncAsync()` 两条路径都支持；面板显示 `正在处理图标… 42/85`，离开忙碌态自动清除。实测 67 图标 → 67 次回调。
- 实测基线：`status` 3ms、`scan` 322ms、增量 `apply` 557ms、全量重渲约 23s（单图标 266ms）。
- 未做提速：换成 Pillow 式预降采样会破坏 Q19 的跨实现逐像素对拍，取舍是保 parity。
- 测试加固：`responsive-smoke.mjs` 等待 2 帧并调整预算（150s/165s），消除受限窗口下的超时假失败。

## 1.3.6 — Python 降级为 oracle、隐私全扫、发布不变量门（2026-11-10）

发布说明见 [v1.3.6 说明](docs/RELEASE-1.3.6.md)。

- **渲染所有权**：扩展 apply 后写 `renderer.json`（`owner: gjs`）；Python `apply`/`revert` 读到即拒绝（`RENDERER_OWNED`），`scan`/`status`/`preview` 不受影响；人工修复用 `ICON_NORMALIZER_ALLOW_FOREIGN_RENDER=1` 放行。Python 仍是 parity 的对照实现。
- **隐私审计改为全量扫描**：从"目录白名单"改为扫描 `git ls-files` 的全部跟踪文件 + 发行包成员，唯一例外是 `tools/privacy-allowlist.txt`（需写明理由），过期例外会列出。
- **新增 Q21「release invariants」**：文档门数必须等于 `verify.sh` 实际门数；已发布的 `v<版本>` 之后 `extension/` 与 `backend/` 不得再变（文档/测试/工具可滞后）。
- 测试加固：`responsive-smoke.mjs` 在未实际绘制时跳过陈旧几何断言（后续在 1.3.7/1.3.8 进一步改用 `resizeTo()` 有界等待）。

## 1.3.5 — 跟随深色偏好与强调色（2026-11-09）

发布说明见 [v1.3.5 说明](docs/RELEASE-1.3.5.md)。

- **新增：系统深色偏好与强调色会带动叠加层。** 移植 `theme_follow.resolve_system_variant()`：仅 Yaru 家族跟随强调色（`teal→prussiangreen`、`green→olive`、`orange→` 纯 Yaru），其它主题族只做明暗兄弟解析；未安装的变体一律拒绝；仅在叠加层为当前图标主题时介入。
- 宿主适配层新增 `colorScheme()` / `accent()` 读取器，`accent-color` 缺失时安全返回 `null`。
- 新增 `tests/gjs/variants.test.js`（5 项）与控制层端到端用例，Q18 覆盖 10 个测试文件。
## 1.3.4 — 主题跟随修复（2026-11-09）

发布说明见 [v1.3.4 说明](docs/RELEASE-1.3.4.md)。

- **修复：`维护 → 跟随图标主题` 在纯 GJS 下不生效。** `theme.sync` 只重新渲染，从不把用户新选中的源主题写回 `base_theme`，因此切换图标主题后叠加层仍按旧主题生成。现在先按后端等价规则采纳新主题（跳过叠加主题自身、未安装、名称非法、无 manifest、跟随关闭五种情形），再重新生成。
- 新增控制层测试覆盖六种采纳/拒绝路径。
## 未发布（1.3.2 之后）

- **修复双写者互踩（真机发现）**：systemd 触发器（Python worker）与 Shell 内置调度器共存时，
  两引擎对同一策略给出不同的 policy 指纹（Python 掺入核心源码哈希，GJS 哈希裸 JSON），
  每次运行都判定"全部图标已变化"并全量重渲染。**根因已修**：两引擎的 policy 指纹统一为
  同一公式——canonical JSON 策略 + 共享 `CORE_VERSION`（Python `fingerprints.py` 弃用源码
  哈希，GJS `engine.js` 弃用裸 `JSON.stringify`），`tools/parity.py fingerprint` 对拍字节级
  一致并纳入 Q19；同时安装器在扩展 ≥1.3.3 的新装/升级中退役 timer/path 触发器（调度器已
  内置，`systemctl --user enable --now icon-normalizer.timer` 可手动恢复且不再引发互踩）。

- **Q20「UI payload contract」质量门**：界面调用的每个操作都必须有一条契约用例，
  且用例按**界面真实发送的载荷**编写（而不是按实现编写）。覆盖层用 awk 整行精确匹配，
  shell 的 grep 包装无法削弱它。这道门针对的正是 1.3.0–1.3.2 反复出现的失效模式：
  实现与测试互相印证地一起错（`configure` 读 `policy` 而界面发 `patch`）。
- 按 `docs/RELEASING.md`，测试与工具改动不递增版本号，因此本项随下一个正式版本发布；
  `v1.3.2` 的发布说明仍如实写着 19 道门。
## 1.3.2 — 控制层协议接缝补齐（2026-11-07）

发布说明见 [v1.3.2 说明](docs/RELEASE-1.3.2.md)。

- **`configure` 现在真的生效**：界面发送的是 `patch`，此前实现只读 `policy`，导致规则页保存静默无效。
- **命名方案真的落盘**：`profiles.list/save/delete` 由空壳改为真实存储（`profiles.json`，含重名、50 套上限与 `REVISION_CONFLICT`）。
- **`theme.follow` / `automation.set` 持久化**，`status` 如实反映。
- **扩展自带周期维护**：启用后约 90 秒首跑、此后每 15 分钟一次，切片执行并写心跳；「维护」页可区分 on / unknown / off，失败会显示 `automatic_error`。
- 测试：Q18 新增 4 组按**界面真实载荷**编写的用例；修正了原先按实现（而非协议）编写的 `configure` 用例。
## 1.3.1 — 纯 GJS 引擎加固与并发安全（2026-11-07）

发布说明见 [v1.3.1 说明](docs/RELEASE-1.3.1.md)。独立代码审查后的修复与加固：

- **P0 并发安全**：`recover()` 落实 PROTOCOL §5 的 `∈{before, after}` 校验——崩溃回滚不再覆盖
  外部修改或误删用户新建文件；新增 `SyncLock`（flock 持有进程，与 Python worker 共用
  `sync.lock`），Shell 进程、设置窗口与后台 worker 串行化，争用时返回可重试的 `BUSY`。
- **P1 协议接缝**：纯 GJS `preview` 改为与 Python 端一致的协议形状（`original_png_base64` /
  `proposed_png_base64` / `metrics` / `action`，含 `STALE_SOURCE` 校验与 draft 参数）；
  写操作落实 `expected_revision`（不匹配 → `REVISION_CONFLICT`）；`apply {activate:true}`
  现在会切换 icon-theme 并如实报告 `theme_activation`；存在未恢复日志时 `scan` 返回
  `RECOVERY_REQUIRED`。
- **P1 主线程防卡顿**：引擎分析/渲染阶段重构为生成器，宿主经 `syncAsync()` 用
  `GLib.idle_add` 时间片驱动（Shell 与 Prefs 均已启用），批量运行不再冻结桌面；
  `Engine.sync()` 保留同步语义供测试与工具使用。
- **P1 其他**：stale 清理只删除引擎自有命名（manifest 记录/当前输出/内容寻址副本）的文件，
  用户手工放入主题目录的文件保留并报告 `UNTRACKED_THEME_FILE`；单个 .desktop 解析失败
  降级为 `DESKTOP_PARSE_ERROR` 警告而非整轮失败；in-process 后端随 disable() 清理，
  enable 周期之外不再残留。
- **修复（审查中新发现）**：`ICON_NORMALIZER_APPLICATION_DIRS` 未设置时 GJS scan/apply
  收集不到任何应用（空数组为 truthy 覆盖了 XDG 根目录）；GJS 测试 harness 此前不等待
  async 测试，断言失败被计为通过。
- **P2**：高斯模糊边界改为边缘复制（对齐 PIL）；源图解码增加 4096px 上限防御；
  `underRoot` 词法规范化 `..`；`rewriteIconLine` fatal 解码保 BOM；`rules_health` 按
  图标自身规则计数；本地后端错误码透传（`ControlError`）；`REVIEWER-NOTE` 补充 UUID
  来源与 1.3.0 架构更正。

## 1.3.0 — 纯 GJS 内嵌引擎与零外部依赖架构（2026-11-07）

发布说明见 [v1.3.0 说明](docs/RELEASE-1.3.0.md)，架构决策见 [ADR-0008](docs/adr/0008-gjs-only-engine.md)。

- **纯 GJS 内嵌引擎**：移除对独立 Python 后台、PyGObject、NumPy、Pillow 及 systemd 服务的依赖，扩展成为自包含的纯 GNOME 扩展。
- **自研 Lanczos3 重采样**：实现 alpha 预乘的 Lanczos3 离散重采样与超椭圆遮罩合成，实测与 Python 参考预言机达到 0.00 px 占比偏差等价。
- **纯 JS XDG 图标解析器**：遵循 freedesktop 规范解析图标主题继承链与备选目录，满足工具包隔离要求。
- **质量门扩充至 19 门**：新增 Q18（61 项 GJS 引擎单测）与 Q19（跨架构等价性对拍）。
## 1.2.0 — 规则可靠性（自 1.1.8 以来的第一个用户发布）

发布日期：2026-11-06。完整说明见 [v1.2.0 发布说明](docs/RELEASE-1.2.0.md)。

**版本号说明**：`1.1.9`–`1.1.51` 是开发过程中的版本号，从未公开发布，也没有单独的用户意义。本次把它们代表的工作合并为一个 MINOR 发布。原因与规则见 [RELEASING.md](docs/RELEASING.md)。

### 新增

- 规则失效可见：`rules_health` / `rule_warnings` / 维护页告警 / 可关闭的桌面通知（含去重持久化）。
- 规则可就地修：规则页逐图标改类别或重置；详情弹窗一键重置（同时清理遗留覆盖）。
- 规则跨尺寸目录按唯一文件名自动接续。
- 新增渲染类别 `plate-rounded`（圆角底板）与自动建议。
- `keep_desktop_override`：自备图标不被覆盖。
- 孤儿图标清理；健康事件 `degraded` → `recovered` 闭环。

### 工程

- `tools/verify.sh`：一条命令跑 17 道质量门（含部署漂移与文档一致性检查）。
- 构建可复现；`pyproject.toml` 版本与后台版本由 Q5 强制一致。
## 1.1.51 — 索引指向当前版本 + Q16 扩展（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/README.md` 的「最新发布」从 1.1.30 更新到当前版本，并保留 1.1.50/1.1.30 作为历史。
- **Q16** 现在同时要求索引链接 `RELEASE-<当前版本>.md` —— 否则新增版本时索引会悄悄落后。
## 1.1.50 — 门数量引用对齐（后台 3.1.20 不变）

发布日期：2026-11-06。

- 文档仍写着「13 门 / 13-13 / 14-14」，而 `tools/verify.sh` 实际已有 **Q1–Q16**：`CHECKLIST` 与 `HANDOVER` 的数量全部对齐。
- `CHECKLIST` 门表补登记 **Q16**（文档头部版本一致）。
- `verify.sh` 里 Q16 与统计块顺序理顺（Q16 现在 Q15 之后、统计之前）。实测 `--quick` **14/14 通过**（16 门 − 跳过 Q8/Q10）。
## 1.1.49 — 文档版本对齐 + Q16 门（后台 3.1.20 不变）

发布日期：2026-11-06。

- 发现 `docs/HANDOVER.md` 写着 1.1.33、`docs/CHECKLIST.md` 写着 1.1.34，而实际版本已是 1.1.48 —— 长期迭代中这类"文档头部版本"最容易漂移。
- 两者已对齐到当前版本；`docs/REVIEWER-NOTE.md` 同步。
- `tools/verify.sh` 新增 **Q16「文档头部版本与 metadata.json 一致」**：检查 HANDOVER / CHECKLIST / REVIEWER-NOTE 前 6 行是否出现当前版本号。
## 1.1.48 — 上架说明版本号对齐（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/REVIEWER-NOTE.md` 标题版本从 1.1.32 更新为 1.1.48（正文「自 1.1.1 以来的变更」仍然准确）。
- 同步到交付目录，确保上传时附的是当前版本。
## 1.1.47 — 清单登记 Q14/Q15（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/CHECKLIST.md` 的质量门表格补上 Q14（已安装后台与仓库一致）与 Q15（已安装扩展与仓库一致）。
- 说明两者的判定口径：Q14 逐文件 cmp；Q15 忽略版本号与编译后 schema。
## 1.1.46 — 扩展漂移检查（后台 3.1.20 不变）

发布日期：2026-11-06。

- `tools/verify.sh` 新增 **Q15「已安装扩展与仓库一致」**：逐文件比较 `extension/` 与已安装目录（忽略 `metadata.json` 的版本号与安装时生成的 `gschemas.compiled`）。
- 实测：当前扩展 26 个文件齐全、两个新 schema 键均已部署，唯一差异是版本号（正常）。
- 负向测试：向已安装的 `shared/stateModel.js` 追加一行 → Q15 **FAIL** 并指出具体文件与差异行；恢复后 **PASS**。
- `--quick` 现为 **13/13 通过**（跳过 Q8/Q10）。
## 1.1.45 — 部署漂移检查（后台 3.1.20 不变）

发布日期：2026-11-06。

- **发现真实问题**：本机已安装的后台 `engine.py` / `control.py` 与仓库不一致 —— 1.1.37 的类型修复只改了源码，从未重新安装；版本号同为 3.1.20，桌面实际跑的是旧代码。已重新安装并逐文件核对一致。
- `tools/verify.sh` 新增 **Q14「已安装树与仓库一致」**：逐文件 `cmp` 后端全部 `.py`（未安装时跳过）。
- 负向测试：故意改动已安装的 `version.py` → Q14 **FAIL** 并指出具体文件；恢复后 **PASS**。
- 当前状态：`--quick` **12/12 通过**（跳过 Q8/Q10）。
## 1.1.44 — 全新克隆验证记录（后台 3.1.20 不变）

发布日期：2026-11-06。

- 在**全新克隆**中执行 `npm ci --ignore-scripts && bash tools/verify.sh --quick`：**11/11 通过**（跳过需要显示服务的 Q8/Q10），证明仓库自包含、无遗漏文件。
- 结论记录到 `docs/HANDOVER.md`。
## 1.1.43 — 修正 verify.sh 的门分类（后台 3.1.20 不变）

发布日期：2026-11-06。

- `--quick` 误把 Q9（指示器回归）也跳过 —— 它只跑 Node VM，不需要显示服务。现在 Q9 始终运行，`--quick` 只跳过 Q8（GTK 运行时）与 Q10（隔离 Shell）。
- 复测：`--quick` **11/11 通过**（跳过 2 项）；完整模式仍为 13/13。
## 1.1.42 — 一键质量门脚本（后台 3.1.20 不变）

发布日期：2026-11-06。

- 新增 `tools/verify.sh`：一条命令依次跑完 Q1–Q13 全部质量门，逐项打印 PASS/FAIL 并统计；任一失败返回非零。
- 自动补齐显示环境变量（`XDG_RUNTIME_DIR` / `WAYLAND_DISPLAY` / `DISPLAY`）；`--quick` 跳过需要显示服务的 Q8/Q10。
- 实测：完整 **13/13 通过**，`--quick` **11/11 通过**。
- `docs/HANDOVER.md` 与 `docs/CHECKLIST.md` 改为引用该脚本。
## 1.1.41 — 质量门编号整理（后台 3.1.20 不变）

发布日期：2026-11-06。

- 修正上版引入的编号冲突：清单原有 Q1–Q12，新增的"发布与隐私审计"门最终定为 **Q13** 并移到表尾。
- 现状：Q1–Q13 连续、无重复。
## 1.1.40 — Q10 隔离 Shell 验收通过 + 编号修正（后台 3.1.20 不变）

发布日期：2026-11-06。

- **Q10 隔离 Shell 验收实测通过**：真实 GNOME Shell 51.0、扩展状态 ACTIVE、7 个菜单项、中英双语、自动化守卫、扫描与应用、禁用重启用、主题循环 2 次、自定义 GTK 主题保留；证据含中英文顶栏截图。
- 修正清单编号冲突：新增的审计门改为 **Q11**（原 Q10 是独立 Shell 验收）。
- 记录 Q8 与 4 个冒烟脚本的实测结果。
## 1.1.39 — 运行时与冒烟测试说明（后台 3.1.20 不变）

发布日期：2026-11-06。

- 实测 `test_runtime.py`（Q8，15 项）与 4 个冒烟脚本：`responsive-smoke`、`health-smoke`、`about-smoke`、`profiles-smoke` 均通过。
- 记录关键调用约定：**所有冒烟脚本第一个参数是扩展目录**（漏传会报 `undefined/...`）。
- `MAINTENANCE.md` 新增「运行时与冒烟测试怎么跑」：区分可直接运行的 4 个脚本与需要专用夹具的 6 个脚本。
## 1.1.38 — 接手说明补充完整质量门（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/HANDOVER.md` 的验证命令改为**完整质量门清单**（Q1 mypy、Q2 后端、Q3 语法、Q4 前端、Q5 安装层、Q6 构建、Q10 两项审计），并注明"缺一不可"——安装层测试曾抓到 `pyproject.toml` 版本不一致。
- 同时说明构建可复现：同一份源码（含全新克隆）产出的 ZIP 与 tar 哈希一致。
## 1.1.37 — 修复 4 个类型错误（后台 3.1.20 不变）

发布日期：2026-11-06。

- `mypy --strict` 抓到 4 个由近期改动引入的问题：`engine.py` 中 `current`（bytes）与 SHA 摘要（str）同名冲突、重复的 `isinstance` 分支被判不可达；`control.py` 中 `rule_warnings` 缺类型注解、`entry` 重复定义。
- 全部修复后 `mypy` 恢复 `Success: no issues found in 27 source files`。
## 1.1.36 — 构建可复现 + 项目元数据纠错（后台 3.1.20 不变）

发布日期：2026-11-06。

- **真实 bug**：`pyproject.toml` 的 `version` 停在 3.1.6（只改了 `version.py`）。安装层测试 `test_project_metadata_matches_backend_version` 抓到了它 —— 此前只跑 backend 套件所以漏过。
- **构建可复现**：ZIP 成员使用固定时间戳；tar 成员固定 mtime、清理 PAX 头中的 mtime/atime/ctime、按名字排序遍历；gzip 头去掉时间戳；成员权限按"可执行位 → 755，否则 644"规范化。
- 结果：工作区与全新克隆构建出的 ZIP / tar **SHA-256 完全一致**。
## 1.1.35 — 发布验收清单更新（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/CHECKLIST.md` 顶部新增 1.1.34 / 3.1.20 验收段：当前测试规模（后端 253、前端 5 组）、审计结论（发布 14/14、隐私 0 findings、产出 625 PNG）与送审材料说明。
- Q9 顶栏回归计数从 13/13 更正为 **15/15**（含规则通知开关与去重用例）。
- 新增 Q10 质量门：发布审计 + 隐私审计。
## 1.1.34 — 新增接手说明（后台 3.1.20 不变）

发布日期：2026-11-06。

- 新增 `docs/HANDOVER.md`：一页纸说明项目定位、一分钟上手命令、目录地图、图标规则完整生命周期、已知限制、待办（商店上传）与深入阅读索引。
- 文档索引顶部加入接手说明入口。
## 1.1.33 — 上架说明更新到当前版本（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/REVIEWER-NOTE.md` 从 1.1.1 更新到 1.1.33：新增「自 1.1.1 以来的变更」章节（中英双语），逐条说明规则模型、新 GSettings 键、`plate-rounded`、匹配回退与清理行为，并强调无新增权限、无网络访问。
- 该文件同时复制到交付目录 `outputs/icon-normalizer-github/REVIEWER-NOTE.md`，便于上传时附给审核者。
## 1.1.32 — 索引补齐 ADR-0006/0007（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/README.md` 的 ADR 表补上 0006（轻量诊断、所有权冲突与维护健康状态）与 0007（提交前置状态与持久配置故障）——此前两份 ADR 存在但未被索引引用。
- 修正 ADR-0007 的状态行：从“尚未安装或公开发布”改为“已发布（扩展 1.1.6 / 后台 3.1.5）”。
## 1.1.31 — 文档索引同步（后台 3.1.20 不变）

发布日期：2026-11-06。

- `docs/README.md` 更新：发布说明表指向最新版本（1.1.30/1.1.29/1.1.27），并说明每个版本都有对应 `RELEASE-<version>.md`。
- 开发文档表新增「规则可靠性计划」与「产出质量审计」两项；ADR 表补上 0005（图标规则模型）。
## 1.1.30 — README 补齐新能力（后台 3.1.20 不变）

发布日期：2026-11-06。

- 中英文 README 同步更新：功能表新增「规则状态可见可修」与「跟随应用更新」两格。
- 使用说明更新「规则」「应用图标」两页的描述（逐图标规则编辑、有规则筛选）。
- 新增折叠问答「应用换了图标，我之前设的规则失效了怎么办？」：告警位置、通知开关、规则页编辑、自动接续、圆角建议与命令行排查入口。
## 1.1.29 — 规则恢复写入健康事件（后台 3.1.20）

发布日期：2026-11-06。完整说明见 [v1.1.29 发布说明](docs/RELEASE-1.1.29.md)。

- 之前只在规则失效时写 `degraded` 事件；告警恢复后历史里没有对应记录，看健康历史时无法判断问题是否已解决。
- 现在若上一轮有 `rule_warnings`、本轮没有，会补写一条 `recovered` / `RULE_STALE` 事件，形成「degraded → recovered」闭环。
- `test_stale_override.py` 增加恢复事件断言。
## 1.1.28 — 产出质量审计（后台 3.1.19 不变）

发布日期：2026-11-06。

- 新增 `docs/AUDIT-2026-11-06.md`：对 625 个产出 PNG 做占比、居中度与圆角形态审计。
- 结果：占比超差 2/625（均为小尺寸 1px 取整）、中心偏差 0、圆角形态符合预期。
## 1.1.27 — 清理主题中的孤儿图标（后台 3.1.19）

发布日期：2026-11-06。完整说明见 [v1.1.27 发布说明](docs/RELEASE-1.1.27.md)。

- 真实产物审计（634 个 PNG）发现 9 个孤儿文件：`local.deb.Installer.png` 九个尺寸仍按**旧策略 88%** 渲染，且已无任何清单条目引用它们。
- 原因是插件只清理自己**记录过**的文件；应用改名或策略变更后，旧产物会一直留在主题目录里。
- 现在每轮运行会删除主题 `*/apps/` 下**未被任何条目引用**的 PNG（插件拥有该主题目录），并同样记录到事务里。
- 新增 `tests/backend/test_orphan_cleanup.py`。
## 1.1.26 — 规则页支持逐图标改类别（后台 3.1.18 不变）

发布日期：2026-11-06。

- 规则页新增「逐图标规则」分组：列出所有 `user` / `reviewed` 来源的分类，每行可直接用下拉框改类别，或点「重置」恢复自动分类。
- 列表随扫描结果刷新；没有规则时显示引导文案；改动后自动通知应用页与维护页刷新。
## 1.1.25 — 通知去重持久化（后台 3.1.18 不变）

发布日期：2026-11-06。

- 规则失效通知的去重状态改为持久化：新增设置键 `notified-rule-warnings`（int，默认 0），记录已提醒过的告警数。
- 效果：重启 Shell 后不会为同一个问题重复提醒；告警数量变化或修复后复发仍会再次提醒。
- 指示器测试补充"已写入设置"的断言（15 项）。
## 1.1.24 — 应用页新增"有规则"筛选（后台 3.1.18 不变）

发布日期：2026-11-06。

- 应用页筛选胶囊新增「有规则」：只显示具有用户规则或已复核分类的图标，便于核对哪些图标被手动干预过。
- 列表副标题显示规则来源（「· 用户规则」/「· 已复核」），不再需要打开预览才能分辨自动与手动。
- `stateModel` 新增 `ruleOriginLabel()` 并为筛选增加单测（17 项）。
## 1.1.23 — 圆角建议接入界面（后台 3.1.18）

发布日期：2026-11-06。完整说明见 [v1.1.23 发布说明](docs/RELEASE-1.1.23.md)。

- 扫描结果新增 `suggested_class`：由 `analyzer.suggest_class()` 判定"满幅直角底板"的图标并建议 `plate-rounded`（此前该函数是死代码）。
- 预览弹窗新增「建议改为圆角底板」行与「改为圆角」按钮，一键写入规则（`classification: plate-rounded` + 当前指纹），即时刷新预览。
- 新增扫描建议测试（`test_plate_rounded.py` 7 项）与中英文案。
## 1.1.22 — 规则失效通知可关闭（后台 3.1.17 不变）

发布日期：2026-11-06。

- 新增设置项 `notify-rule-warnings`（默认开启）：维护页「自动维护与显示」分组新增「规则失效时通知我」开关，关闭后顶栏指示器不再发送规则失效通知。
- 指示器读取该设置（读取失败时回退为开启，避免静默丢通知）；新增 2 项测试覆盖"关闭后不通知 / 重新开启再次通知"。
## 1.1.21 — 重置规则时同时清理失效覆盖（后台 3.1.17）

发布日期：2026-11-06。完整说明见 [v1.1.21 发布说明](docs/RELEASE-1.1.21.md)。

- 修复：`rules.set {reset: true}` 之前只删除用户规则，对 `OVERRIDE_STALE_SOURCE` 类告警无效 —— 覆盖条目留在 `overrides.json` 里，告警永远消不掉。
- 现在重置会同时清理本机 `overrides.json` 中同一图标的条目（按图标路径或其 SHA 匹配），"一键重置"对两类规则都真正生效。
- `test_stale_override.py` 增至 3 项，覆盖"重置后覆盖被清空"。
## 1.1.20 — 规则失效的桌面通知（后台 3.1.16 不变）

发布日期：2026-11-06。

- 顶栏指示器在检测到规则失效（`rules_health.warnings > 0`）时发送一次桌面通知："有 N 条规则不再匹配当前源图，可在「图标统一」设置中查看并重置。"
- 去重策略：同一告警数只提醒一次；数量变化或修复后再次出现会重新提醒，避免刷屏也避免漏报。
- 新增指示器通知测试（`indicator.test.mjs` 13 项）。

至此 [规则可靠性修复与优化方案](docs/PLAN-2026-11-06-icon-rules.md) 的 FIX-1…6 与 OPT-1…5 全部完成。
## 1.1.19 — doctor 增加规则审核（后台 3.1.16）

发布日期：2026-11-06。完整说明见 [v1.1.19 发布说明](docs/RELEASE-1.1.19.md)。

- `doctor` 输出新增 `checks.rules`：用户规则数、reviewed override 数、上次运行告警数与错误码摘要。
- 该项为**信息性检查**（`ok` 恒为 true），因此规则失效不会让 `doctor` 整体失败，只作为诊断线索呈现。
- 新增 `doctor` 规则审核测试（`test_status_rules_health.py` 增至 2 项）。
## 1.1.18 — 失效规则可在界面里查看并重置（后台 3.1.15）

发布日期：2026-11-06。完整说明见 [v1.1.18 发布说明](docs/RELEASE-1.1.18.md)。

- 维护页的规则告警新增「查看详情」按钮：弹窗逐条列出失效规则（应用名、错误码、实际指纹前 12 位），每条可**一键重置为自动分类**。
- `status` 结果新增可选字段 `rule_warnings`（上次运行的告警明细），告警条目补充 `rule_key`（协议规范的图标 ID），界面据此直接调用 `rules.set` 重置；契约同步更新。
- 告警明细与重置流程让"发现 → 定位 → 修复"闭环，无需再手工编辑 `user-rules.json`。
## 1.1.17 — 文档：规则失效应急处理（后台 3.1.14 不变）

发布日期：2026-11-06。

- `docs/MAINTENANCE.md` 新增「规则失效与源图变更的应急处理」章节：症状、诊断命令、`rule_warnings` 错误码含义、四种处理方式，并附本次 DeepSeek 事故案例。
## 1.1.16 — 运行结果可见化与规则健康度（后台 3.1.14）

发布日期：2026-11-06。完整说明见 [v1.1.16 发布说明](docs/RELEASE-1.1.16.md)。

- 维护页新增「上次运行处理」行：按图标统计上一轮动作（放大/缩小/补底板/保持/已跳过/已排除）与文件改动数，直接来自运行摘要，无需额外请求。
- `status` 结果新增可选字段 `rules_health`：按 `rule_state` 汇总的规则计数与失效告警数，供界面与外部监控读取；已同步登记到 `contracts/status-result.schema.json`（可选字段，向后兼容）。
- 新增 `stateModel.actionsSummary()` 纯函数（含单测）与维护页动作摘要测试；后端新增 `test_status_rules_health.py`。
## 1.1.15 — 规则模型定稿（后台 3.1.13）

发布日期：2026-11-06。完整说明见 [v1.1.15 发布说明](docs/RELEASE-1.1.15.md)。

- `class` 与 `classification` 同时出现且取值不同时判为 `invalid`（原因 `conflicting_alias`），不再静默择一。
- 新增 [ADR-0005 图标规则模型](docs/adr/0005-icon-rule-model.md)，记录两套机制的边界、匹配顺序、skip 语义与失效报告规则。
- 新增别名冲突测试（`test_rule_staleness.py` 增至 11 项）。
## 1.1.14 — 失效覆盖规则可被发现（后台 3.1.12）

发布日期：2026-11-06。完整说明见 [v1.1.14 发布说明](docs/RELEASE-1.1.14.md)。

- 运行记录把"源图已变更、指纹不再匹配"的 **reviewed override** 记为 `rule_warnings`（`error = OVERRIDE_STALE_SOURCE`，含期望/实际指纹），维护页会同步显示告警。
- 这是 DeepSeek 图标回归的真正源头：`overrides.json` 的条目绑定了旧指纹，应用更新图标后静默失效，插件退回自动分类。
- 只报告"源图存在但指纹不符"的情况；随包发布、图标未安装的 portable 条目不产生噪音。
- 新增 `tests/backend/test_stale_override.py`（2 项）。
## 1.1.13 — 失效规则在界面可见（后台 3.1.11）

发布日期：2026-11-06。完整说明见 [v1.1.13 发布说明](docs/RELEASE-1.1.13.md)。

- 维护页新增**规则告警**：上次运行若有规则失效（`summary.rule_warnings > 0`），页面顶部常驻提示"N 条图标规则已失效：源图或分类发生变化"，状态读取失败时自动隐藏。
- 补全该提示的中英文案（i18n 覆盖测试从 253 增至 254 条）。
- 新增前端测试：失效规则显示常驻提示、正常运行时隐藏（共 10 项维护页测试）。
## 1.1.12 — 跳过时可选保留启动器（后台 3.1.10）

发布日期：2026-11-06。完整说明见 [v1.1.12 发布说明](docs/RELEASE-1.1.12.md)。

- 跳过图标时新增 `keep_desktop_override` 选项：勾选后插件释放该图标的启动器记录但**不改写、不删除**启动器文件，适用于"自备图标、插件别管"的场景。
- 默认行为保持不变：跳过仍会把生成的启动器还原或删除，系统条目重新生效。
- 协议白名单接受 `keep_desktop_override`，并修正 `plate-rounded` 未加入 `rules.set` 分类白名单的问题（1.1.11 只能手工改配置，现已可通过协议设置）。
- 新增 `tests/backend/test_skip_keep_desktop.py`（2 项）与 `plate-rounded` 协议回归测试。
## 1.1.11 — 直角底板可改圆角（后台 3.1.9，渲染核心 3）

发布日期：2026-11-06。完整说明见 [v1.1.11 发布说明](docs/RELEASE-1.1.11.md)。

- 新增 `plate-rounded` 类别：缩放后保留图案、把轮廓替换为 squircle 蒙版，用于"满幅直角底板"的应用图标（这类图在圆角图标网格里会显得像没做归一化）。
- 新增 `corner_alpha` 度量（核心包围盒四角的不透明度）与 `suggest_class()`：对"四角不透明的满幅矩形板"给出 `plate-rounded` 建议，但不自动套用，需显式规则。
- 分析缓存键纳入 `analyzer.py` 源码指纹，避免分析逻辑变更后复用旧度量。
- 渲染核心版本升至 3，预览缓存随之失效。
- 新增 `tests/backend/test_plate_rounded.py`（5 项）。
## 1.1.10 — 规则跨目录跟随（后台 3.1.8）

发布日期：2026-11-06。完整说明见 [v1.1.10 发布说明](docs/RELEASE-1.1.10.md)。

- 应用更新图标时常把同一张图重导出到另一个尺寸目录（`256x256/apps/X.png` → `512x512/apps/X.png`），规则键随之失配。现在查找规则时增加"唯一文件名回退"：精确匹配优先，其次按上一轮清单记录的源路径比对文件名，且只在候选唯一时生效。
- 每条运行记录新增 `rule_matched_by`（`exact` / `basename` / `none`），可据此判断规则是原样命中还是经文件名接续。
- `classify_source_ex()` 与 `classify_source()` 新增可选参数 `path_by_key`，用于把规则键还原为上一轮的源路径。
- 新增 `tests/backend/test_rule_rebind.py`（7 项：查找优先级、歧义拒绝、跨目录端到端）。
## 1.1.9 — 规则失效可见化（后台 3.1.7）

发布日期：2026-11-06。完整说明见 [v1.1.9 发布说明](docs/RELEASE-1.1.9.md)。

- 新增规则状态 `rule_state`：区分 `active` / `stale_source` / `unbound` / `invalid` / `none`，不再把"规则存在但未生效"混同为"没有规则"。
- 运行记录新增 `rule_warnings`（`summary.rule_warnings` 计数 + `last-run.json` 明细），列出指纹失配、源图不可读或类别非法的规则及期望/实际指纹。
- 应用成功后写入 `degraded` / `RULE_STALE` 健康事件，供维护页与外部监控读取。
- 读取规则时接受 `class` 作为 `classification` 的别名（兼容 `overrides.json` 的字段名），消除两套 schema 的歧义。
- 新增 `tests/backend/test_rule_staleness.py`（10 项：单元级规则状态 + 引擎级运行记录断言）。
## 1.1.8 — 规则保留与状态回报（后台 3.1.6）

发布日期：2026-11-03。完整说明见 [v1.1.8 发布说明](docs/RELEASE-1.1.8.md)。GNOME 扩展网站的审核状态与 GitHub 发行独立。

- 跳过图标时在锁内单独更新跳过状态，保留已有手动分类和素材指纹；旧后台提示升级，避免覆盖规则。
- 跳过或取消跳过后刷新预览和动作说明；维护页忽略过期状态响应，并在读取失败时将状态标为未知。
- 区分主题未激活、激活失败和状态无法确认，保留应用前状态检查的具体错误。
- 修正测试对 `XDG_DATA_HOME` 的错误假设，覆盖自定义数据目录。
- 安装快照区分安装器版本与备份中的后台版本，无法识别旧版本时记录为空值；保留旧字段兼容性。
- 同步 Python 项目元数据中的后台版本，并加入版本一致性检查。

## 1.1.7 — 主题激活状态回报与前端生命周期整理（后台 3.1.5）

发布日期：2026-10-28。完整说明见 [v1.1.7 发布说明](docs/RELEASE-1.1.7.md)。

- 修复“应用后图标仍是原样”：设置页「立即应用」只渲染、不切换图标主题，与顶栏同名操作行为不一致；按钮改为「仅重新渲染」，主题未激活时维护页顶部常驻提示并提供「立即激活」。
- 应用结果新增主题激活状态（`applied` / `unavailable` / `superseded`）：文件事务成功但主题未切换时不再按成功展示。安装或升级后主题仍未激活会给出明确指引，升级前已激活的主题会被恢复。
- 设置与预览窗口使用可取消的请求作用域；关闭后停止读取和后续步骤，已开始的写入安全完成。
- 清理无用导出、参数和旧版 GNOME 回退；按 shell / prefs / shared 明确进程边界。
- 移除捐赠元数据、收款码、设置入口及 Sponsor 配置，保留作者、许可证和项目/反馈链接。
- 加入固定版本 ESLint 与真实 GTK 关闭中请求回归；维护要求和外部后台审查边界单独记录。

- 复用、清理、还原和事务提交使用检查时记录的前置哈希；晚到的外部修改返回 OWNERSHIP_CONFLICT，不自动采纳新哈希或覆盖文件。
- 提交过程重查未改动的复用文件，并只回滚本轮尝试过的写入，保留未写入目标上的外部修改。
- 损坏的 theme-follow.json 在只读状态查询中直接显示 INVALID_CONFIG；后台失败保留首次时间与次数，完整维护成功后解除，普通输入错误不进入持久健康记录。
- API v1、事务日志/manifest 格式、视觉算法与已有渲染指纹保持不变。边界与验收见 [ADR-0007](docs/adr/0007-ownership-preconditions.md)。

## 1.1.5 — 强调色、GTK 与浅色偏好同步（后台 3.1.4）

发布日期：2026-10-17。完整安装包与验证边界见 [v1.1.5 发布说明](docs/RELEASE-1.1.5.md)。

- 补齐 GNOME 强调色到标准 Yaru 图标主题的联动；仅选择已安装变体，其他图标家族保留原配色。
- 纳入 GTK 同步和 `default` → `prefer-light` 兼容处理，让支持系统颜色偏好的应用收到明确浅色；自定义 GTK 主题不被替换。
- 启用时重新对齐桌面状态；初始化失败与停用时完整清理监听和去抖任务。
- ZIP 与完整源码包构建后逐文件核验；核验失败时保留旧 dist，防止同步模块或新代码漏包。
- 验证包括 190 项后台测试、22 项安装/打包测试、隔离 GNOME Shell 51 和独立 dconf 跨进程切换；本机验证后已恢复原有颜色与视觉参数。

## 1.1.4 — 深浅色模式同族变体自动配对联动（后台 3.1.3）

发布日期：2026-10-16。完整安装包与验证边界见 [v1.1.4 发布说明](docs/RELEASE-1.1.4.md)。

- **启发式同族变体动态配对（Heuristic Variant Resolution）**：
  在 `theme_follow` 中实现通用的深浅色同族变体自动解析。无需针对特定主题硬编码，广泛支持包括 Ubuntu Yaru、Papirus、Tela、Colloid、Breeze、WhiteSur、Humanity 等海量社区主流图标家族（根据 `-dark` / `-light` / `_dark` / `-Dark` 等命名约定与物理磁盘 `index.theme` 存在性动态判定）。
- **深浅色偏好自动感知**：
  后台支持检测 `org.gnome.desktop.interface color-scheme`，当桌面在深色（`prefer-dark`）与浅色之间切换时，自动将 `DockNormalized` 的底层回退主题（`Inherits`）平滑迁移到同族对应的深/浅对等变体。
- **单体主题安全回退**：
  对于无深浅分立的单体主题（如 Adwaita、HighContrast、Nordzy 等），自动探测不到变体时安全保持原样，绝无破坏性操作。
- **事务与状态自洽**：
  变体迁移完整接入现有事务日志、baseline、config 与 manifest 校验，保持 `DockNormalized` 持续激活，UI 丝滑无感。

## 1.1.3 — 可靠性与健康状态（后台 3.1.2）

发布日期：2026-10-15。完整安装包与验证边界见 [v1.1.3 发布说明](docs/RELEASE-1.1.3.md)。

- 解除状态和诊断入口对 PIL/numpy 的启动导入依赖；图像操作缺依赖时返回结构化 DEPENDENCY_MISSING。
- 应用与还原统一返回 OWNERSHIP_CONFLICT，提供有界冲突路径和原登记/当前哈希，继续拒绝覆盖外部修改。
- 保留首次/最近发生时间和次数，维护与开关故障分开解除；保存配置、版本冲突和空主题同步不会清掉维护错误。
- 顶栏和维护页显示真实健康状态，提供中英文只读详情；分别显示最近检查和实际更新。
- 保留渲染公式、缓存指纹、CORE_VERSION、视觉参数、触发频率与现有事务格式。见 [ADR-0006](docs/adr/0006-reliability-boundaries.md)。

## 1.1.2 — 规则、预览与运行状态修复（后台 3.1.1）

发布日期：2026-10-14。最新完整安装包见 [v1.1.2 发布说明](docs/RELEASE-1.1.2.md)。

### 优化

- **后台稳态写入下降约 86 倍**：`last-run.json` 此前把「每次运行都变的时间戳」与
  「很少变化的逐应用明细（38 KB，占文件 80%）」写在同一个文件里，导致每分钟重写 48 KB
  （约 65 MB/天）。现在心跳记录只保留 summary 与时间戳（**566 B**，实测从 48 648 B 降下来），
  逐应用明细拆到 `last-run-apps.json` 并**仅在内容真正变化时写入**（安装/卸载应用时才会重写）。
  `status` 的 `last_apply_at` 与 `summary` 语义不变，调用方仍拿到完整 payload。

### 修复

- 逐图标规则按协议中的 SHA-256 图标 ID 读取，修复已保存的跳过/手动分类未被实际应用的问题；
  保留旧图标名称键的兼容读取，并使升级前受影响的分析缓存失效一次。
- 对比预览在读取缓存前校验当前素材与来源主题，素材更新、删除或主题切换后返回
  `STALE_SOURCE`；此类刷新请求不再污染持久健康状态。
- 对比预览按当前草稿参数、已保存规则重新分类与计算操作，原图使用所选来源主题的对应尺寸。
- `status.stale` 同时比较视觉参数与逐图标规则版本，避免修改规则后误报已全部应用。
  心跳继续保持紧凑，增加策略与规则版本以证明最近一次成功应用的配置。
- 完整源码发行包补齐文档已引用的 `CONTRIBUTING.md`。上述修复纳入本次 1.1.2 / 3.1.1 发行。

- **定时触发跳过被误记为服务失败**：锁被设置界面或另一个 worker 占用时，计划任务按设计以
  `EXIT_BUSY`(3) 退出，但 systemd 把非零退出码一律记为单元失败。现在 `icon-normalizer.service`
  声明 `SuccessExitStatus=3`，worker 同时向 stderr 输出跳过原因
  （"another instance holds sync.lock"）便于从日志判断；真实错误仍是非零退出并保留快照。
- **安装快照不再无限累积**：此前每次安装/升级都永久保留一份完整快照（本机实测堆积 12 份 / 7.2 MB）。
  现在成功安装后只保留最近 5 个 `install-snapshot-*`；安装失败仍保留当次快照用于回滚，
  卸载快照保持不动（它是用户手动恢复的凭据）。

### 元数据与上架准备

- 打包不再包含 `schemas/gschemas.compiled`：GNOME 审核规则 EGO-P-006 要求 45+ 扩展不要附带编译好的 schema，
  商店会在上传时自行编译。`tools/build.py` 与 `tools/release_audit.py` 共用 `tools/layout.py` 的
  `PACKAGE_EXCLUDE`，归档一致性检查随之同步；`tools/install.py` 仍为本地安装重新编译 schema。
  手动安装 ZIP 的用户需执行一次 `glib-compile-schemas`（已写入中英文 README）。
- `donations.custom` 改为单个 URL 字符串：GNOME 公告说明该字段可接受字符串或最多三个字符串的数组，
  字符串写法与商店现有扩展一致，避免不同解析器对数组的兼容差异。
  已发布的 v1.1.1 标签与安装包保持原发布内容，本次 1.1.2 发行包含此修复。

### 文档与仓库维护

- 统一中英文 README 的结构、安装要求、界面术语与支持范围。
- 增加双语贡献指南、写作规范和文档索引，修正架构与协议说明中的历史范围和示例。
- 首页增加微信、支付宝收款码折叠区；GitHub 支持按钮链接至公开支持页面。
- 首页重排为项目头部、真实 PNG 预览、功能表格、快速开始和折叠说明；中英文同步。
- 历史 v1.1.1 标签与安装包保持原发布内容。

## 前端 1.1.1 — 作者署名与中英文支持入口（后端保持 3.1.0）

- 维护页增加「关于与支持」：作者 TengJoe、版本、项目主页、反馈和许可证。
- 微信与支付宝使用维护者授权的原始收款码；弹窗按窗口空间缩放并支持滚动。
- 新增中英文支持说明与 GNOME donations.custom 链接，支付操作在对应应用完成。
- Wise 银行账户详情不进入源码或发行包，待提供公开收款链接后再接入。
- 提交审计将 URL 检查改名为 source_url_format，明确它不验证仓库公开状态。

## 前端 1.1.0 / 后端 3.1.0 — 自定义方案、主题跟随与上架加固

- 规则页加入命名方案的保存、使用、重命名和删除；保存与使用均不自动修改生效配置。
  独立 OCC 版本防止多窗口覆盖，私有存储支持中英文名称并拒绝控制字符/同名。
- 新图标主题沿用视觉参数和逐图标规则，图标与配置/还原目标同事务迁移。
  激活守卫尊重用户后续选择；Shell 去抖监听加速、systemd timer 在窗口关闭时兜底。
- 修复停用后旧回包污染新会话、请求源未清理、构造失败监听泄漏、信号终止子进程
  错误读取退出码、缺失后端提示与合并参数校验；写操作始终允许后台完成。
- 原子写与事务删除同步父目录，补齐断电场景的目录项持久化。
- ZIP 单独升级遇到旧后台时明确提示安装完整发行包，主题监听跳过不支持的操作。
- GPLv3 许可证进入工程/扩展包；兼容声明收敛至实测 GNOME 51；新增提交前审计门。

## 前端 1.0.6 — 顶栏图标与完整中英文界面（后端保持 3.0.2）

- 顶栏文字改为主题着色的 symbolic SVG；菜单重排为状态摘要、主题/最近应用、
  带图标的检查/应用操作、自动维护与设置，运行摘要保持正常文字对比度。
- 全部应用界面文案接入共用中英文目录，覆盖三页、预览、通知、确认框、
  17 个后端协议错误码、顶栏与无障碍名称。默认跟随系统，维护页可选择简体中文/English。
- 即时语言切换只更新现有控件的文案，保留当前页面、搜索条件及未保存参数与
  revision；不替换正在动画中的页面，不翻译应用名称/主题名/用户数据；关闭时断开监听。
- 操作区与预览使用原生 FlowBox 自动计算换行高度，避免缩放/语言切换期间
  固定高度容器的旧尺寸与新布局冲突；窄窗口检查实际按钮位置与横向边界。
- 检查/自动维护操作后重新读取完整 status，避免把 scan 响应当成状态仪表盘；
  检查与应用进行时暂时禁用对应菜单操作。
- 新增完整英文使用说明；加入目录覆盖/占位符回归、中英文各 18 个布局场景、
  语言切换与草稿保护、真实 GNOME Shell 双语菜单截图及图标/路由/生命周期验收。

## 前端 1.0.5 — 设置界面统一与窗口自适应（后端保持 3.0.2）

- 三页统一原生卡片、8px 圆角操作按钮、紧凑胶囊状态标签和行内提示；
  GTK 样式独立放入 preferences.css，Shell 的 St 样式保持隔离。
- 内容上限扩展至 960px；窄窗口操作按钮纵向排列、筛选自动换行，
  原生导航自动移至底部。应用列表随窗口可用高度调整，预览双栏自动改为单栏。
- 从协议 v1 的只读 preview 获取已保存策略，修复新窗口参数回显默认值，
  列表目标占比也使用同一份策略；保存绑定读取时的 revision，拒绝覆盖外部修改。
- 新增真实 GTK 自适应回归：六种窗口尺寸 × 三页、深浅主题、预览宽窄布局、
  参数回显、仅打开零配置写入、保存重读和外部配置冲突。

## 前端 1.0.3 — 顶栏启动复查修复（后端保持 3.0.2）

- 修复 Indicator 缺少 menu getter 导致的 addMenuItem TypeError；构造失败时
  销毁已创建的按钮，正常销毁可重复调用。
- 新增六项真实入口/顶栏模块行为回归：完整菜单、开关信号、检查/设置路由、
  应用去重、销毁/重启和构造失败清理。
- 增加本机 St.Theme 真实样式解析门；原有正则样式检查只作快速提示。
- 提供独立 HOME、总线与假 systemd 的 GNOME Shell 51 headless 验收，
  验证真实 PanelMenu/PopupMenu、检查/应用、开关守卫和 disable/enable。

## 3.0.2 — 真实接管验收加固（前端 version-name 1.0.2）

- 自动 worker 在提交后复核启动器目录版本，处理服务运行期间到达的新安装/卸载事件，
  最多三轮；自身 Icon= 改写后的额外扫描为 no-op。
- BUSY 与 REVISION_CONFLICT 保持响应级错误，不写入持久健康故障。
- 补充事件期间目录变更与 BUSY 健康记录回归；后端全量 120 项。

## 3.0.1 — 发布前加固（前端 version-name 1.0.1）

- 修复设置模块四个相对导入；语法门同时验证依赖文件存在。真实 GNOME 51
  设置加载器、Gtk4 三页、五档预览和还原确认取消均加入回归。
- 修复 GJS 样式路径解析、Adw.Dialog 非法 modal 属性、ActionRow 详情赋值；
  预览程序性控件同步不重复发请求，晚到响应不覆盖新选择。
- 安装/卸载持 install.lock 与 sync.lock；卸载通过继承锁描述符执行后端 revert，
  严格校验退出码与响应身份。worker 等待失败或状态未知时拒绝换装。
- 快照包括扩展/schema、后台和机器规则；仅恢复本插件三个单元。升级精确保留
  每个 enabled/active 状态；--keep-backend 仅删除面板。旧机器规则幂等迁移。
- 主题恢复必须同步读回成功才清除日志；完全还原增加主题和自动维护恢复日志，
  文件回滚时补偿主题，自动维护停止失败时禁止文件还原。排队的自动任务尊重关闭状态。
- 测试共用私有 runtime、不可达会话总线、内存 GSettings 与可记录状态的假 systemd；
  故障回归覆盖卸载失败、换装回滚、状态组合、并发锁和中断恢复。
- 后端版本由 version.py 单一来源读取，发行 tarball 排除 Python 缓存。

## 3.0.0 — 全局架构重构（前端 version-name 1.0.0）

### 后端（backend/icon_normalizer 包，BACKEND_VERSION 3.0.0）

- **包化重构**：冻结三脚本链（`icon-normalize/icon-audit/icon-normalizer`）重构为
  `core/{engine,analyzer,renderer,transaction,resolver}` 现代模块；数学逐行保真
  （阈值/死区/测量校正循环/阴影钳制不变），`mypy --strict` 全绿。
- **并发扫描**：主线程持有全部 `Gtk.IconTheme` 查询（GTK3 非线程安全），
  工作线程池执行 GdkPixbuf 装载（线程安全）与 PIL/numpy 分析渲染；结果按键收集保持确定性。
- **协议 v1 冻结**：线格式/错误码/退出码逐字节不变；修复
  `_write_json_file` 忽略 mode（状态文件现 0600）、preview 超限改报 `IO_ERROR`、
  `MAX_STDIN` 海象遮蔽；`settings-pending.json` 主题激活二阶段日志转正（原为死代码）。
- **增量对比**：`input_key` 复用未变更渲染；失效源素材保留上一代产物；manifest 格式
  （version 1）不变，旧安装零迁移接管；`policy_sha256` 基准随包结构演进，
  升级后首轮 apply 全量重渲染一次属预期。
- **可移植化**：发行 overrides 仅保留可移植条目，机器专属条目迁移至
  `~/.local/state/icon-normalizer/overrides.json`（存在则合并）；默认主题回退 `hicolor`；
  `gtk-update-icon-cache` 经 PATH 探测；审计 CLI（含损坏的 HTML 画廊）退役，
  职责由 `scan`/`preview` 协议操作覆盖。
- **修复**：`_rows_to_groups` 的 `desktop_ids` 恒空与 `auto_class` 永不生效；
  no-op configure 现真正零写入（语义比较）；卸载/还原的冲突保护语义不变。

### 前端（GNOME 45–51 ESM，version-name 1.0.0）

- `Extension`/`ExtensionPreferences` 命名导入经真实 Shell 51 gresource 验证；
  `metadata.json` 声明 45–51。
- **应用图标页**：`Gtk.ListView + NoSelection + ListStore` 虚拟化列表、即时搜索、
  五态筛选胶囊（全部/需调整/保持/已跳过/补底板）并持久化到 GSettings。
- **对比预览**：`Adw.Dialog`（46+，45 回退 `Adw.Window`）；32–256px 多尺寸、
  深浅底切换、详细指标、跳过规则；`preview-size`/`preview-background` 接线生效。
- **规则页**：`Adw.SpinRow` 三参数 + 标准/紧凑/饱满预设；保存后以服务端
  `effective_policy` 回灌显示。
- **维护页**：卡片式仪表盘（版本/主题/托管数/自动维护/revision）、立即检查/应用/
  激活通道、还原前 `Adw.MessageDialog` 确认。
- **信号安全**：`bindSwitch` 守卫原语统一防 set_active 回环；面板 `PopupSwitchMenuItem`
  保留 GNOME 51 toggled 语义守卫；`applyFlow.js` 单一实现 status→apply→status 编排
  （面板与维护页共用），写操作超时永不击杀子进程。

### 工程化

- `tools/layout.py` 成为安装布局唯一事实源；卸载单一实现（`uninstall.py` 为薄封装）。
- `tools/build.py`：`glib-compile-schemas --strict` 硬门禁；ZIP + tarball +
  `DIST_MANIFEST.json`；版本唯一取自 `metadata.json`。
- 测试矩阵：后端 102 项（协议/OCC/事务自愈/生命周期 12 场景/预览/E2E）、
  前端 12 文件语法门 + 9 项纯逻辑单测、真实安装/卸载回归（临时 HOME）。

## 0.1.x（历史，详见旧版 CHANGELOG）

- 0.1.3 可选面板指示器（ADR-0002 旧）；0.1.2 apply 路由死锁修复；
  0.1.1 扩展入口五连修；0.1.0 首个可安装版本。
