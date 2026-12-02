# Icon Normalizer v1.3.11

发布日期：2026-12-02。扩展 **1.3.11**、配套后台 **3.1.23**（渲染核心 **5**），支持范围为 **GNOME Shell 51**。

## 原生 Rust 渲染后端（自动回退 Python）

新增纯 Rust 实现的独立控制与渲染后端（`backend-rs/`，release LTO+strip 二进制约 `5.8 MB`），完整实现 14 项协议操作、纯 Rust XDG 图标查找、`resvg` 矢量光栅化、`fast_image_resize` + `rayon` 9 档多核并发渲染、`flock` 锁序、事务日志回滚与 `fast-stamp.json` 无变更快路径。安装器在检测到 `cargo` 时默认编译部署至 `~/.local/libexec/icon-normalizer/control`，无 Rust 工具链时自动无缝回退至兼容 `control.py`。

同机 `os.wait4` 端到端实测对比（详见 [Rust 后端基准报告](PERF-RUST-2026-12-01.md)）：

| 场景 | Python（优化后） | Rust 原生后端 | 提升 |
| :--- | :--- | :--- | :--- |
| `--scheduled`（fast-stamp 空跑） | `67.5 ms` / `63.6 ms` CPU | `37.5 ms` / `13.1 ms` CPU | CPU **4.9×**（`systemd` 实测 **17 ms / 3.0 MB**） |
| `--json doctor` | `151.9 ms` / `65.3 MB` | `21.8 ms` / `15.8 MB` | Wall **7.0×**，CPU **23.7×**，RSS **-75.8%** |
| `--json scan`（88 个应用） | `1751.1 ms` / `230.7 MB` | `479.3 ms` / `103.0 MB` | Wall **3.7×**，CPU **5.1×**，RSS **-55.3%** |
| `--json preview`（256 px） | `135.8 ms` / `49.4 MB` | `14.7 ms` / `16.3 MB` | Wall **9.2×**，CPU **20.4×**，RSS **-67.0%** |
| `--json apply`（86 图标 × 9 档） | `2842.3 ms` / `231.5 MB` | `576.9 ms` / `98.3 MB` | Wall **4.9×**，CPU **4.9×**，RSS **-57.5%** |

## 光学面积平衡与 83% 统一默认参数

- 引入基于凸包可见填充度的光学面积补偿算法（`CORE_VERSION = 5`），以标准超椭圆（~`92.7%`）为锚点平衡方形、超椭圆与圆形图标的视觉重量；
- 默认标准预设统一为 **83% / ±2% / 70%**（紧凑 `78% / 68%`、饱满 `88% / 72%`），修复 `plate-rounded` 渲染管线在 Python / Rust / GJS 三端的一致性。

## Python 后端与设置界面优化

- **Python 兼容后端三批优化**：1D 广播向量化与遮罩缓存、轻量 `.desktop` 主段解析、紧凑 `manifest.json`、`op_status` 去 `gi` 与合并 `systemctl show`、`fast-stamp.json` 秒级空跑路径（详见 [性能优化分批记录](PERF-2026-12-01.md)）。
- **Libadwaita 与顶栏菜单打磨**：收紧设置页与顶栏菜单视觉层次、优化窄宽窗口响应式排布与胶囊筛选样式、补全中英文双语译文与预览弹窗交互细节，`appsPage` 改用 48 px 缩略图解码、128 项 LRU 缓存与搜索防抖，`indicator.js` 停用纯心跳唤醒。

## 验证

- `TMPDIR=/tmp bash tools/verify.sh`：**21/21 PASS**（0 失败、0 跳过；含 `Q2` 272 项 Python 单测 + 36 项 Rust 单测 + `cargo clippy -D warnings` 零警告 + 16 组 Rust 黑盒 CLI 契约回归、`Q8` GTK 4 响应式运行时、`Q10` 隔离 GNOME Shell 51、`Q13` 发布与全仓隐私审计、`Q19` 跨实现逐像素对拍）。

---

### English summary

- **Native Rust backend (`backend-rs/`, ~5.8 MB release binary)**: Full protocol-v1 implementation with pure-Rust XDG icon resolution, `resvg` + `fast_image_resize` + `rayon` 9-size parallel rendering, `flock` lock ordering, transactional rollback, and `fast-stamp.json` fast path. Built and enabled automatically when `cargo` is present, with seamless fallback to `control.py`. Achieves **3.7×–9.2×** wall speedup and **55%–76%** RSS reduction on scan/preview/apply/doctor, and `17 ms / 3.0 MB` peak in live `systemd` no-op runs.
- **Optical area balancing (`CORE_VERSION = 5`)**: Balances perceived visual weight across squares, squircles, and circles via convex-hull fill compensation; unifies presets around **83% / ±2% / 70%** (Compact `78% / 68%`, Full `88% / 72%`) and fixes the `plate-rounded` pipeline across Rust, Python, and GJS.
- **Python fallback & UI polish**: Three-batch Python/prefs optimization (1D mask broadcast, zero-`gi` status/fast-stamp, 48 px thumbnail decode, 128-entry LRU, search debounce, heartbeat wakeup silenced) plus refined Libadwaita/Shell spacing, responsive pills, and complete zh/en translations.
- **Verification**: Full `TMPDIR=/tmp bash tools/verify.sh` **21/21 PASS** (0 failed, 0 skipped), including 272 Python tests, 36 Rust unit tests, zero-warning `clippy`, 16 Rust black-box CLI contract suites, GTK 4 runtime (Q8), isolated GNOME Shell 51 (Q10), and privacy/release audits (Q13).
