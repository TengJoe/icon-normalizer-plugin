# Icon Normalizer v1.3.11

发布日期：2026-12-01（分批推进中）。扩展 **1.3.11**、配套后台 **3.1.23**（渲染核心 3，渲染结果不变），支持范围为 **GNOME Shell 51**。

## 内存压缩与性能优化

详情与各批实测对照见 [性能优化分批记录](PERF-2026-12-01.md)。

- **Batch 1**：渲染与分析 1D 广播向量化、`superellipse_mask` 缓存、去重 `TransactionStore` 空事务与目标文件校验、轻量 `.desktop` 扫描、清理 `manifest.json` 死字段 `renders` 并改用紧凑 JSON。

## 验证

- `bash tools/verify.sh --quick`：**19/19 PASS**（Batch 1 验收；完整 21 道门待全部批次完成后统一复核）。

---

### English summary

- **Batch 1**: 1D broadcasted `superellipse_mask` and ellipse IoU with mask caching, single luminance pass per glyph, deduplicated `TransactionStore` and target verification, fast `[Desktop Entry]` scanner, and compact `manifest.json` without unused `renders`.
- **Verification**: Batch 1 validated via `bash tools/verify.sh --quick` and `tools/parity.py` (0 pixel/metric regressions).
