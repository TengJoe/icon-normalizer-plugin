# 发布验收清单

## 1.3.11 / 3.1.23 原生 Rust 后端、光学平衡与性能/UI 验收（2026-12-02）

当前组件版本为 **1.3.11 / 3.1.23**（渲染核心 **5**）；基准记录见 [Rust 后端基准报告](PERF-RUST-2026-12-01.md) 与 [性能优化分批记录](PERF-2026-12-01.md)。

- **原生 Rust 后端（已完成）**：`backend-rs/` 全量实现协议 v1、纯 Rust XDG 解析、`resvg` + `fast_image_resize` + `rayon` 9 档并发渲染、事务与 `fast-stamp.json`；88 组现网图标冷扫描逐字段 0 差异对拍，Wall 提速 3.7×–9.2×、RSS 降低 55%–76%，`systemd` 空跑峰值 `3.0 MB / 17 ms`。
- **光学面积平衡与 UI 打磨（已完成）**：凸包光学面积补偿（`CORE_VERSION = 5`）与 `83% / ±2% / 70%` 统一默认参数，修复 `plate-rounded` 管线，完善 Libadwaita 三页/预览弹窗/顶栏样式与中英文双语。
- **Python 后端与前端 Batch 1–3（已完成）**：
  - **Batch 1**：渲染 1D 广播向量化与遮罩缓存、空事务/已检验目标去重、轻量 `.desktop` 主段解析、移除 `manifest.json` 死字段 `renders` 并改用紧凑 JSON。
  - **Batch 2**：`op_status` 去除 `gi` 依赖并合并 `systemctl show`、`scan` 增加 `effective_policy` 免去设置页 `preview` 子进程、`NamedProfiles` 复用首轮 `status`、`appsPage` 改 `48×48` 缩略图与搜索防抖、`uiCommon` 去除每帧 `add_tick_callback`。
  - **Batch 3**：`--scheduled` 新增 `fast-stamp.json` 零 `gi`/`PIL`/`NumPy` 快路径、`control.py` 延迟导入、`_apply_current` 去重构建、`engine.py` 缓存源码指纹、`indicator.js` 停用纯心跳唤醒。
- **全量回归**：完整 `TMPDIR=/tmp bash tools/verify.sh` **21/21 PASS**（0 失败、0 跳过；含 272 项 Python 单测、36 项 Rust 单测、`cargo clippy -D warnings` 零警告、16 组 Rust 黑盒 CLI 回归、`Q8`、`Q10`、`Q13`、`Q19`）。

## 1.3.10 / 3.1.22 发布验收（2026-11-23）

当前组件版本为 **1.3.10 / 3.1.22**（渲染核心 3）；本版修复「已排除」图标组缺少排除原因、并把系统有意隐藏的入口误标为「残留入口」的问题。

- **21 道质量门**全部通过（`bash tools/verify.sh` 21/21）。
- 实机 `scan`：`ibus-setup` → `not_show_in_current_desktop`，`input-keyboard`（im-config）→ `only_show_in_other_desktop`。

## 1.3.9 / 3.1.21 发布验收（2026-11-17）

该版本组件为 **1.3.9 / 3.1.21**（渲染核心 3）；本版重构并打磨了 Libadwaita 设置界面布局与预览清晰度。

- **21 道质量门**全部通过（`bash tools/verify.sh` 21/21，`--quick` 19/19）。
- 实测 960×720 / 420×560 截图验证：规则页保存与方案置顶、`重置` 按钮右对齐、应用列表图标衬底与 `原占比 → 目标%`、维护页首屏完整露出主操作与开关、预览弹窗 1:1 像素展示与底部固定栏。

## 1.3.8 / 3.1.21 本地验收（2026-11-17）

当前组件版本为 **1.3.8 / 3.1.21**（渲染核心 3）；本版为本地 Python 后台切换与日志审计后的修复/优化批次。

- **21 道质量门**全部通过（`bash tools/verify.sh` 21/21，`--quick` 19/19）。
- 实测设置页 `rulesPage.js` 4 条逐图标规则正常挂载显示、0 条 `Adwaita-CRITICAL` 告警；`DeepSeek Harness` 旧路径用户规则在 `scan` 中正确显示为 `user` 且可重置。
- `tests/gjs/control.test.js` 18 项（~2.6s）与 `uicontract.test.js` 9 项（~0.4s）均通过；`npx eslint extension --max-warnings 0` 与 `python3 -m mypy` 零告警。

## 1.3.0 / 3.1.20 发布验收（2026-11-07）

当前组件版本为 **1.3.0 / 3.1.20**（渲染核心 3）；GitHub 发行和 GNOME 送审状态独立记录，不由本清单推定。

- 后端全量 **253 项**、前端 **5 组套件**（逻辑 13/13 ×2、指示器 15/15、维护页 11/11、状态模型 17/17、i18n 5/5）全部通过。
- `npm run lint` 零告警；`glib-compile-schemas --strict` 通过。
- 发布审计 `tools/release_audit.py --submission`：**14/14 检查通过、0 警告**。
- 隐私审计 `tools/privacy_audit.py`：**0 findings**（当前 183 个文件与成员）。
- 产出质量审计见 [AUDIT-2026-11-06.md](AUDIT-2026-11-06.md)：625 个 PNG，0 个偏心，2 个最小尺寸 1px 取整。
- 一键验证脚本 `bash tools/verify.sh` 实测 **19/19 通过**（`--quick` 跳过需要显示服务的 Q8/Q10，为 **17/17**）。
- 隔离 Shell 验收（Q10）实测通过：`{"ok":true,"shell":"51.0","state":"ACTIVE","menu_items":7,"bilingual":true,"automation_guard":true,"scan":true,"apply":true,"disable_reenable":true,"theme_cycles":2,"custom_gtk_preserved":true}`，证据含中英文顶栏截图。
- 运行时验收（Q8）实测通过 15 项；`responsive-smoke`、`health-smoke`、`about-smoke`、`profiles-smoke` 亦通过（调用方式见 [MAINTENANCE.md](MAINTENANCE.md)）。
- 送审材料：`dist/icon-normalizer@joeydeng.local.zip` + [REVIEWER-NOTE.md](REVIEWER-NOTE.md)；上传需人工在浏览器完成，且**会驳回当前待审版本**。
- 交接与已知限制见 [HANDOVER.md](HANDOVER.md)。

## 1.1.8 / 3.1.6 发布验收（2026-11-03）

当前组件版本为 1.1.8 / 3.1.6；GitHub 发行和 GNOME 送审状态独立记录，不由本清单推定。
前端分为 shell / prefs / shared；捐赠入口与支付素材已移除。

- `npm ci --ignore-scripts` 后运行 `npm run lint`，要求零告警。
- `npm run test:logic` 与 `node tests/frontend/syntax-check.mjs`。
- `python3 tests/frontend/test_runtime.py`：包含真实 GTK 预览取消、尺寸竞态、写入中关闭与重开窗口。
- 跳过和取消跳过须保留手动分类与素材指纹，32/48 px 预览同步刷新；旧后台须安全提示升级。
- `python3 tests/frontend/headless_shell.py`：隔离 Shell 51 顶栏和生命周期。
- 后台、安装回归与构建命令见下方质量门；每次执行结果以交付回执为准。
- 维护与资源所有权见 [MAINTENANCE.md](MAINTENANCE.md)。

## 1.1.4 / 3.1.3 变体配对联动验收（2026-10-16）

- 后端全量测试 184 项（包含 6 项新增启发式变体探测单元测试与集成沙箱回归）。
- 通用变体启发式解析：无硬编码主题名，覆盖 Yaru、Humanity、Papirus、Tela、Colloid、Breeze、WhiteSur 及单体主题 Adwaita/HighContrast。
- 深浅色偏好自动感知：检测 `color-scheme`，平滑联动底层 `Inherits`，保持 `DockNormalized` 持续激活。
- 安装/卸载/回滚测试与静态类型检查通过。

## 1.1.3 / 3.1.2 可靠性验收（2026-10-15）

- Python 严格类型检查 27 文件；后端 178 项（含 18 项新增可靠性回归）。
- 安装/卸载/回滚 19 项；前端语法 17 文件；状态逻辑 14 项、顶栏 13 项、客户端 10 项、双语 5 项。
- 真实 GTK 设置窗口 10 项：含中英文健康详情、冲突收据、恢复显示和原有自适应矩阵。
- 自适应矩阵等待 GTK 完成绘制后再读取尺寸，保留大小窗列表高度和横向溢出断言，避免后台 Wayland 窗口节流导致读取旧分配。
- 独立 GNOME Shell 51：图标、双语、检查/应用、开关守卫及 disable/re-enable；会话总线激活服务也使用私有 HOME。
- 旧后端 3.1.1 生成的九档夹具升级后 stale=false、首次 apply 0 文件操作、PNG/manifest 字节不变。
- 本轮未替换维护者真实安装，未向 GNOME 网站提交 1.1.3。真实锁屏/解锁与日常使用验收仍待安装新版后执行。

## 1. 质量门（自动）

| # | 项目 | 命令 | 通过标准 |
| --- | --- | --- | --- |
| Q1 | 后端类型严格检查 | `python3 -m mypy` | `Success: no issues found in 27 source files` |
| Q2 | 后端全量单测 | `python3 -m unittest discover -s tests/backend -p 'test_*.py'` | 当前全部测试 OK |
| Q3 | 前端语法及相对导入 | `node tests/frontend/syntax-check.mjs` | 全部 JavaScript 文件通过，依赖存在 |
| Q4 | 前端纯逻辑单测 | `npm run test:logic` | 当前全部测试通过 |
| Q5 | 安装/卸载与故障回归 | `python3 -m unittest discover -s tests/installation -p 'test_*.py'` | 当前全部测试 OK，独立假 manager |
| Q6 | 构建产物 | `python3 tools/build.py` | `glib-compile-schemas --strict` 无告警；`dist/` 中 ZIP、完整发行包和 manifest 均生成 |
| Q7 | 协议契约一致性 | `contracts/*.schema.json` vs `PROTOCOL.md` | v1 原 9 操作兼容，新增 5 操作；17 错误码与退出码保持兼容 |
| Q8 | St 样式及 GJS/GTK4 设置与预览 | `python3 tests/frontend/test_runtime.py` | 当前全部测试 OK；中英文各六种窗口尺寸 × 三页、预览、参数回显/保存/冲突、切换语言保留草稿、方案管理、旧后台升级提示与关于页面 |
| Q9 | 顶栏入口行为回归 | `node --experimental-vm-modules tests/frontend/indicator.test.mjs` | 15/15，图标、双语、状态/错误、路由、规则通知（含开关与去重）、销毁与重启、主题监听与旧后台守卫 |
| Q10 | 独立 GNOME Shell 51 验收 | `python3 tests/frontend/headless_shell.py` | ok=true；真实顶栏 API、检查/应用和生命周期 |
| Q11 | 中英文目录与错误码 | `node tests/frontend/i18n.test.mjs` | 5/5；全部当前翻译、占位符、自动检测、17 错误码与回切 |
| Q12 | 后端客户端与请求生命周期 | `node --experimental-vm-modules tests/frontend/backendClient.test.mjs` | 10/10；协议校验、缺失后台、信号退出、读取取消与写操作安全收尾 |
| Q13 | 发布与隐私审计 | `python3 tools/release_audit.py --submission` + `python3 tools/privacy_audit.py` | 检查全通过、0 警告、0 findings |
| Q14 | 已安装后台与仓库一致 | `cmp` 逐文件比较（`tools/verify.sh`） | 全部一致；版本号相同但代码不同也算失败 |
| Q15 | 已安装扩展与仓库一致 | `diff -r -x metadata.json -x gschemas.compiled`（`tools/verify.sh`） | 无差异；忽略版本号与编译后 schema |
| Q16 | 文档头部版本一致 | `tools/verify.sh` | HANDOVER / CHECKLIST / REVIEWER-NOTE 前 6 行含当前版本号 |
| Q17 | patch 递增纪律 | `tools/verify.sh` | 无代码变更不得单纯递增 patch 版本号 |
| Q18 | GJS 内嵌引擎单测 | `gjs -m tests/gjs/*.test.js` | 8 个测试模块 61 项单测全部通过 |
| Q19 | GJS 与 Python 渲染等价性 | `python3 tools/parity.py` | 144 组对比占比偏差 0.00 px，平均像素差 ≤ 8/255 |

Q2/Q5 的 CLI 使用 tests/isolation.py：私有 runtime、不可达 session bus、
GSettings memory 后端、只记录 fixture 状态的 systemctl；临时 HOME 本身不提供会话隔离。
Q8 需要图形会话，但使用独立后端 fixture，不修改真实图标或自动维护。
需要保存当前系统的真实 GTK 渲染截图时，执行
`gjs -m tests/frontend/responsive-smoke.mjs "$PWD/extension" /tmp/icon-normalizer-ui readonly zh`。
将最后一个参数改为 `en` 可验证英文；只覆盖该测试窗口的语言读取，不写真实语言偏好。
该模式仅调用 status/`scan`、`preview`、`profiles.list`，保存与冲突测试只在 Q8 的隔离 fixture 中执行。
Q10 使用独立 headless Wayland Shell、HOME、keyfile GSettings、会话总线和假
systemctl，接受可选输出目录参数保存证据；不替换正在使用的桌面 Shell。
Q9 仅将 Shell/GI/后端边界换成测试替身，直接加载生产入口和顶栏模块；
真实 Shell API 兼容性由 Q10 验证。

## 2. 核心行为回归（Q2 覆盖的场景清单）

- [x] dry-run 零副作用；重复图标与 Hidden 覆盖处理正确
- [x] 首次 apply：命名+绝对路径图标、九档尺寸、缓存有效、死区回退、桌面 Action 字段原样
- [x] 重复 apply 幂等：零操作、字节与 mtime 不变、原文件仍是源
- [x] 源素材更新被检测；一次重建后稳定
- [x] 新装应用下一轮扫描即纳管
- [x] 卸载仅清理失效托管产物
- [x] 包更新暂时移除源素材时隔离（warning×2、保留上一代、其他应用继续可用）
- [x] 供应商系统启动器（绝对路径图标）的用户层覆盖随供应商更新/卸载
- [x] 回滚保留用户元数据编辑、字节级恢复 Icon= 与源素材
- [x] 缓存写入失败整体回滚事务、无 pending 残留
- [x] 中断的 apply 从磁盘日志恢复
- [x] 拒绝覆盖非托管文件（unowned collision）
- [x] 用户规则：skip 移除/恢复、SHA 绑定手工分类、素材变更后规则自动失效回退自动分类
- [x] REVISION_CONFLICT：错误信封携带 current_revision；no-op configure 零写入
- [x] pending 日志阻断 scan（RECOVERY_REQUIRED），apply 入口自愈
- [x] 超限请求/垃圾 stdin 返回结构化错误信封（exit 2）

## 3. 安装与生命周期 [手动 + Q5]

- [ ] `python3 tools/install.py` 在真实桌面通过（`status` 探活 `ok=true`）
- [ ] 升级路径：前端 1.1.7 / 后端 3.1.5 安装态被 1.1.8 / 3.1.6 接管（manifest 兼容），
      保留视觉参数、用户规则与自动维护状态；必要重建后 `status.stale == false`
- [ ] `systemctl --user status icon-normalizer.{timer,path}` 均 enabled+active；
      在验收账户中新增测试启动器，观察 `path` 触发与 `timer` 兜底，记录实际完成时间
- [ ] 新装一个应用（或复制 .desktop 到 ~/.local/share/applications），
      path 触发在数秒内完成归一化
- [ ] 维护页“还原桌面图标 → 还原”确认对话框 → 桌面图标主题回到原主题、
      `~/.local/share/icons/DockNormalized` 无残留 PNG、
      被覆盖的 .desktop 与原始字节一致（`sha256sum` 对照）
- [ ] `python3 tools/uninstall.py` 后 libexec/扩展/单元全部移除，
      backups 目录保留；`--keep-backend` 仅移除面板

## 4. UI 体验 [手动，需 GNOME 51 会话]

- [ ] 偏好窗口打开：规则/应用图标/维护 三页渲染正常，样式表生效（徽章胶囊）
- [ ] 应用图标页数百图标平滑滚动（ListView 虚拟化）；搜索即时过滤；
      六态胶囊与 GSettings `list-filter` 持久化
- [ ] 点击行打开对比预览：32/48/64/128/256 切换、深浅底切换、
      `preview-size`/`preview-background` 持久化；跳过规则即时生效并刷新列表
- [ ] 规则页预设一键填入；保存并应用后 SpinRow 与服务端 effective_policy 一致
- [ ] 新开窗口读取实际已保存参数；中文最小 380×420、英文最小 420×420，
      至 1100×850 三页无横向溢出，
      窄窗口操作按钮纵排、筛选换行、列表随高度缩放；预览双栏切换为单栏
- [ ] 维护页仪表盘数字与 `status` 一致；自动维护开关程序性刷新不触发
      `automation.set`（信号守卫）；顶栏开关即时生效
- [ ] 顶栏指示器（开启后）：状态摘要、立即检查/立即应用、自动维护开关、设置入口；
      锁屏/解锁不残留 UI、不触碰后台
- [ ] 快速连点“立即应用”无死锁、无重复并发 apply（去重 + 单一流编排）
- [ ] 关于显示作者 TengJoe、版本、许可证及项目链接；不包含捐赠入口或支付素材
      在中英文宽窄窗口下可扫描，关闭弹窗/父窗口后无残留。

## 5. 发布产物

- [ ] `dist/icon-normalizer@joeydeng.local.zip`（zip 根即 metadata.json）
- [ ] `dist/icon-normalizer-plugin-<version>.tar.gz`
- [ ] `dist/DIST_MANIFEST.json` 双 SHA-256 校验通过
- [ ] 升级快照位于 `~/.local/state/icon-normalizer/backups/install-snapshot-*`
  - `snapshot.json` 的 `saved_backend_version` 表示备份中的后台版本；
    `installer_backend_version` 表示创建快照的安装器版本。旧字段
    `backend_version` 保留安装器版本以兼容已有快照。
  - 旧快照可能没有上述新字段；确认哈希后，可查看备份内的
    `libexec/icon_normalizer/version.py`，不要执行该文件。

## 6. 回滚预案

1. 设置窗口 → 维护 → 还原桌面图标 → 还原（含确认）。
2. `python3 tools/uninstall.py`（先 revert 再移除）。
3. 后台无法启动时，先恢复匹配版本的完整发行包，再使用“还原桌面图标”或卸载器。
   保留状态文件与托管目录，恢复操作需要日志和原始字节；直接删除主题目录
   会让使用绝对图标路径的用户启动器失去图标，不能作为完整回滚步骤。
4. 升级失败自动回滚：快照 `install-snapshot-*` 经 `snapshot.json` 的 SHA-256
   校验后恢复 libexec/units/config 与触发器状态。

## 7. 发布前检查

以下审计应与质量门一起执行；源码变更后重新构建，审计对应的新 ZIP。

```bash
python3 tools/privacy_audit.py
python3 tools/release_audit.py --archive dist/icon-normalizer@joeydeng.local.zip
python3 tools/release_audit.py --submission --archive dist/icon-normalizer@joeydeng.local.zip
```

提交检查还需要真实可访问的公开项目 URL。URL 格式检查不等于仓库可访问性验证；审核边界与最终手动项目见 [SUBMISSION.md](SUBMISSION.md)。

测试依赖包括 `mypy` 和 `jsonschema`，运行依赖见 [README](../README.md)。仅修改文档时，核对链接、Markdown、命令与版本；写作规范见[贡献指南](../CONTRIBUTING.md)。
