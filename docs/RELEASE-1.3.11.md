# Icon Normalizer v1.3.11

发布日期：2026-12-01。扩展 **1.3.11**、配套后台 **3.1.23**（渲染核心 3，渲染结果不变），支持范围为 **GNOME Shell 51**。

## 内存压缩与性能优化

详情与各批实测对照见 [性能优化分批记录](PERF-2026-12-01.md)。

- **Batch 1**：渲染与分析 1D 广播向量化、`superellipse_mask` 缓存、去重 `TransactionStore` 空事务与目标文件校验、轻量 `.desktop` 扫描、清理 `manifest.json` 死字段 `renders` 并改用紧凑 JSON。
- **Batch 2**：`op_status` 去除 `gi` 依赖并合并 `systemctl show`、`scan` 提供 `effective_policy` 免除设置页启动时的冗余 `preview` 进程、列表 `48×48` 缩略图与 `128` 项 LRU、去除 `add_tick_callback` 每帧回调。
- **Batch 3**：`--scheduled` 新增 `fast-stamp.json` 零 `gi`/`PIL`/`NumPy` 快速通道（24h 全量复核兜底），延迟导入与去重 `Engine` 构造，`indicator.js` 停用纯心跳唤醒。

## 验证

- `bash tools/verify.sh --quick`：**19/19 PASS**（含 `Q1`–`Q7`、`Q9`、`Q11`–`Q21`，`Q19` 对拍 0 回归）；`Q10` 隔离 GNOME Shell（`TMPDIR=/tmp`）与 GTK4 加载测试均通过；`Q8` 完整窗口矩阵待桌面空出时复核。

---

### English summary

- **Batch 1**: 1D broadcasted `superellipse_mask` and ellipse IoU with mask caching, single luminance pass per glyph, deduplicated `TransactionStore` and target verification, fast `[Desktop Entry]` scanner, and compact `manifest.json` without unused `renders`.
- **Batch 2**: Removed `gi` from `op_status` and merged `systemctl show` calls; added `effective_policy` to `scan` so preferences avoid a startup `preview` process; added 48px thumbnail decode, 128-item LRU cache, search debounce, and replaced per-frame tick callbacks with surface layout signals.
- **Batch 3**: Added a zero-`gi`/PIL/NumPy `fast-stamp.json` fast path for `--scheduled` (with 24h full verification fallback), lazy imports, single-engine `_apply_current`, and stopped waking GNOME Shell on heartbeat-only writes.
- **Verification**: `verify.sh --quick` (**19/19 PASS**), `Q10` headless GNOME Shell, and `tools/parity.py` (0 regressions).
