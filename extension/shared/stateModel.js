// SPDX-License-Identifier: GPL-3.0-or-later
// Status→copy mapping; the translator is GI-free and unit-testable in node.
// The backend is the single source of truth — this module only renders its output.
import {t} from './i18n.js';

/**
 * Parse the backend identity for capability gates. The in-process GJS backend
 * reports "gjs-<n>" and ships every capability the version gates exist for —
 * the gates only ever distinguished old Python companions. Returning Infinity
 * makes every ">= x.y.z" comparison pass for it.
 *
 * @param {object} status payload
 * @returns {number[]|null} [major, minor, patch] or null when unknown
 */
function capabilityVersion(status) {
    const raw = typeof status?.backend_version === 'string' ? status.backend_version : '';
    if (raw.startsWith('gjs-')) return [Infinity, Infinity, Infinity];
    const match = raw.match(/^(\d+)\.(\d+)\.(\d+)$/);
    return match ? match.slice(1).map(Number) : null;
}

export function supportsProfilesAndThemes(status) {
    const [major, minor] = capabilityVersion(status) || [];
    return Boolean(major !== undefined && (major > 3 ||
        major === 3 && minor >= 1));
}

export function supportsSafeSkip(status) {
    const [major, minor, patch] = capabilityVersion(status) || [];
    if (major === undefined) return false;
    return major > 3 || major === 3 && (minor > 1 || minor === 1 && patch >= 6);
}

export const AUTOMATIC_LABELS = {
    on: '已开启',
    off: '已关闭',
    partial: '部分开启',
    unknown: '状态未知',
};

export const CLASSIFICATION_LABELS = {
    'plate-rect': '圆角底板',
    'plate-rounded': '直角转圆角',
    'plate-circle': '圆形底板',
    glyph: '单体Logo',
    artwork: '不规则插画',
};

export const FILTERS = [
    { id: 'all', label: '全部' },
    { id: 'changed', label: '需调整' },
    { id: 'keep', label: '保持' },
    { id: 'skipped', label: '已跳过' },
    { id: 'plate', label: '补底板' },
    { id: 'rules', label: '有规则' },
    { id: 'excluded', label: '已排除' },
];

export function automaticLabel(status) {
    if (!status) return t(AUTOMATIC_LABELS.unknown);
    return t(AUTOMATIC_LABELS[status.automatic] ?? AUTOMATIC_LABELS.unknown);
}

function actionText(group, targetRatio) {
    const target = Number.isFinite(targetRatio) ? Math.round(targetRatio * 100) : null;
    const source = Number.isFinite(group?.source_ratio) ? Math.round(group.source_ratio * 100) : null;
    switch (group?.action) {
        case 'enlarge':
            if (target === null) return t('放大');
            return source === null ? t('→ {target}%（放大）', {target})
                : t('{source}% → {target}%（放大）', {source, target});
        case 'shrink':
            if (target === null) return t('缩小');
            return source === null ? t('→ {target}%（缩小）', {target})
                : t('{source}% → {target}%（缩小）', {source, target});
        case 'add_plate':
            return target === null || !Number.isFinite(group.inner_target_ratio) ? t('补充底板')
                : t('底板 {target}% · Logo {inner}%', {target, inner: Math.round(group.inner_target_ratio * 100)});
        case 'keep':
            return t('死区内 · 保留原素材');
        case 'skipped':
            return t('已跳过');
        case 'excluded':
            return t('本轮排除');
        case 'unresolved':
        case 'retain_previous':
            return t('源素材缺失');
        default:
            return '';
    }
}

export function groupSubtitle(group) {
    const cls = t(CLASSIFICATION_LABELS[group?.classification] ?? group?.classification ?? '');
    const action = actionText(group, group?.target_ratio);
    return action ? `${cls} · ${action}` : cls;
}

export function badgeFor(group) {
    switch (group?.action) {
        case 'enlarge':
        case 'shrink':
            return { label: t(group.action === 'enlarge' ? '放大' : '缩小'), css: 'badge-enlarge' };
        case 'add_plate':
            return { label: t('补底板'), css: 'badge-add-plate' };
        case 'keep':
            return { label: t('保持'), css: 'badge-keep' };
        case 'skipped':
            return { label: t('已跳过'), css: 'badge-skipped' };
        case 'excluded':
            return { label: t('已排除'), css: 'badge-skipped' };
        case 'unresolved':
        case 'retain_previous':
            return { label: t('待处理'), css: 'badge-warn' };
        default:
            return { label: '—', css: 'badge-keep' };
    }
}

export function actionsSummary(summary) {
    const actions = summary?.actions;
    if (!actions || typeof actions !== 'object') return '';
    const order = ['enlarge', 'shrink', 'add_plate', 'keep', 'skipped', 'excluded',
        'unresolved', 'retain_previous'];
    const parts = [];
    for (const key of order) {
        const count = actions[key];
        if (!Number.isFinite(count) || count <= 0) continue;
        parts.push(`${badgeFor({action: key}).label} ${count}`);
    }
    return parts.join(' · ');
}

// Why a launcher group was excluded (desktop.py entry_visibility). Labels are
// message ids: callers translate them via t().
const EXCLUDED_REASON_LABELS = {
    hidden: '入口已隐藏（Hidden）',
    no_display: '入口不在菜单显示（NoDisplay）',
    only_show_in_other_desktop: '仅用于其他桌面（OnlyShowIn）',
    not_show_in_current_desktop: '当前桌面不显示（NotShowIn）',
    tryexec_missing: '程序未安装（TryExec）',
    exec_missing: '程序未安装',
    invalid_exec: 'Exec 无法解析',
};
const LEFTOVER_REASONS = new Set(['tryexec_missing', 'exec_missing', 'invalid_exec']);

export function excludedReasonText(reason) {
    const label = EXCLUDED_REASON_LABELS[reason];
    return label ? t(label) : '';
}

export function isLeftoverReason(reason) {
    // Unknown/absent reasons keep the historical "leftover" wording.
    return !reason || !(reason in EXCLUDED_REASON_LABELS) || LEFTOVER_REASONS.has(reason);
}

export function ruleOriginLabel(group) {
    if (group?.classification_origin === 'user') return '用户规则';
    if (group?.classification_origin === 'reviewed') return '已复核';
    return '';
}

export function groupMatchesFilter(group, filterId) {
    switch (filterId) {
        case 'rules':
            return ['user', 'reviewed'].includes(group?.classification_origin);
        case 'changed':
            return ['enlarge', 'shrink'].includes(group?.action);
        case 'keep':
            return group?.action === 'keep';
        case 'skipped':
            return group?.action === 'skipped' || group?.skipped === true;
        case 'plate':
            return group?.action === 'add_plate';
        case 'excluded':
            // Leftover launchers from uninstalled software (exec_missing /
            // Hidden masks): inventory only, never normalized.
            return group?.action === 'excluded';
        case 'all':
        default:
            // Default view hides the excluded leftovers — they are noise
            // unless the user is hunting stale desktop entries.
            return group?.action !== 'excluded';
    }
}

export function groupMatchesSearch(group, needle) {
    if (!needle) return true;
    const haystack = `${group?.names?.join(' ') ?? ''} ${group?.icon_name ?? ''}`.toLowerCase();
    return haystack.includes(needle);
}

export function maintenanceHealth(status) {
    if (!status) return {label: t('状态未知'), badge: t('未知'), detail: '', warning: false};
    if (status.last_error) {
        const error = status.last_error;
        const parts = [actionLabel(error)];
        const count = error.details?.conflict_count;
        if (Number.isInteger(count)) parts.push(t('{count} 个冲突文件', {count}));
        const missing = error.details?.missing ?? (error.details?.module ? [error.details.module] : []);
        if (missing.length) parts.push(t('缺少依赖：{modules}', {modules: missing.join(', ')}));
        if (error.count > 1) parts.push(t('连续失败 {count} 次', {count: error.count}));
        return {label: error.operation === 'automation.set' ? t('自动维护设置失败') : t('维护受阻'),
            badge: error.operation === 'automation.set' ? t('操作失败') : t('受阻'),
            detail: parts.join(' · '), warning: true};
    }
    if (status.recovery_pending) return {label: t('有待恢复事务'), badge: t('待处理'), detail: '', warning: true};
    if (status.summary?.unresolved?.length)
        return {label: t('部分图标待处理'), badge: t('待处理'), detail: t('源素材不可用；请重新检查'), warning: true};
    if (status.stale) return {label: t('有待处理的图标'), badge: t('待处理'), detail: '', warning: true};
    return {label: status.last_check_at || status.last_apply_at ? t('最近维护成功') : t('尚无维护记录'),
        badge: status.last_check_at || status.last_apply_at ? t('成功') : t('未知'),
        detail: '', warning: false};
}

export function actionLabel(error) {
    if (!error) return t('操作失败');
    const map = {
        BUSY: '后台正在处理图标，请稍后重试',
        REVISION_CONFLICT: '策略已被其他窗口修改；请刷新后重试',
        STALE_SOURCE: '源素材已更新；请刷新扫描',
        RECOVERY_REQUIRED: '存在未完成事务；请执行一次“立即应用”以恢复',
        NOT_INSTALLED: '后台未安装',
        DEPENDENCY_MISSING: '后端依赖缺失；请查看 doctor 输出',
        INVALID_CONFIG: '配置超出允许范围',
        AUTOMATION_FAILED: 'systemd 触发器操作失败',
        TIMEOUT: '操作超时；写操作结果未确认',
        OWNERSHIP_CONFLICT: '检测到外部修改；请先复核冲突文件',
        SPAWN_FAILED: '无法启动后端进程',
        IO_ERROR: '后端通信失败',
        INTERNAL_ERROR: '后端内部错误',
        INVALID_REQUEST: '请求无效',
        UNSUPPORTED_VERSION: '协议版本不兼容',
        UNSUPPORTED_ENVIRONMENT: '当前环境不受支持',
        NOT_FOUND: '图标未找到；请重新检查',
        SOURCE_UNAVAILABLE: '源素材不可用；请重新检查',
    };
    return t(map[error.code] ?? error.message ?? '操作失败');
}

export function operationExitHint(envelope) {
    if (envelope === null || envelope === undefined) return t('结果尚未确认');
    if (envelope.ok) return '';
    return actionLabel(envelope.error);
}
