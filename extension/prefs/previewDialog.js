// SPDX-License-Identifier: GPL-3.0-or-later
// Live before/after comparison dialog: multi-size renders (32..256), light/dark
// stage, detailed metrics and the per-icon skip rule.
import {t} from '../shared/i18n.js';
import Gtk from 'gi://Gtk';
import Adw from 'gi://Adw';

import {call, RequestScope} from '../shared/backendClient.js';
import {WindowScope} from './requestScope.js';
import {CLASSIFICATION_LABELS, actionLabel, supportsSafeSkip} from '../shared/stateModel.js';
import {
    PREVIEW_SIZES,
    actionButton,
    adaptiveBox,
    pictureFromBase64,
    presentDialog,
    toast,
} from './uiCommon.js';

export function openPreview(parent, group, {controlPath, settings, onRuleChanged}) {
    if (!group.source_sha256) {
        toast(parent, t('该图标组缺少源素材指纹，无法预览'));
        return;
    }

    const scope = new WindowScope(parent);
    let previewRequest = null;
    scope.cleanup(() => { previewRequest?.close(); previewRequest = null; });
    const dialogState = {
        size: PREVIEW_SIZES.includes(settings.get_int('preview-size'))
            ? settings.get_int('preview-size') : 48,
        background: settings.get_string('preview-background') === 'dark' ? 'dark' : 'light',
    };
    let syncingControls = false;

    // ------------------------------------------------------------- layout
    const root = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 0,
        css_classes: ['normalizer-page']});
    const header = new Adw.HeaderBar();
    root.append(header);

    const scrolled = new Gtk.ScrolledWindow({
        propagate_natural_height: false,
        hscrollbar_policy: Gtk.PolicyType.NEVER,
        vexpand: true,
    });
    root.append(scrolled);

    const content = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 14, margin_top: 16,
        margin_bottom: 16, margin_start: 20, margin_end: 20});
    scrolled.set_child(content);

    const originalCard = _makeStage(t('原图'));
    const proposedCard = _makeStage(t('调整后'));
    const stages = adaptiveBox([originalCard.box, proposedCard.box], {spacing: 14, below: 520, window: parent, scope});
    for (const card of [originalCard.box, proposedCard.box])
        card.get_parent()?.set_focusable(false);
    content.append(stages.widget);

    // size selector + background toggle
    const useWrap = typeof Adw.WrapBox === 'function';
    const controls = useWrap
        ? new Adw.WrapBox({child_spacing: 6, line_spacing: 6, halign: Gtk.Align.CENTER,
            css_classes: ['normalizer-filters']})
        : new Gtk.FlowBox({selection_mode: Gtk.SelectionMode.NONE,
            column_spacing: 6, row_spacing: 6, min_children_per_line: 1,
            max_children_per_line: 6, homogeneous: false, halign: Gtk.Align.CENTER,
            css_classes: ['normalizer-filters']});
    const sizeButtons = new Map();
    for (const size of PREVIEW_SIZES) {
        const button = new Gtk.ToggleButton({label: `${size}px`, css_classes: ['normalizer-filter']});
        button.connect('toggled', () => {
            if (syncingControls || !button.active) return;
            dialogState.size = size;
            settings.set_int('preview-size', size);
            for (const [other, otherButton] of sizeButtons) {
                if (other !== size) otherButton.set_active(false);
            }
            fetchPreview();
        });
        sizeButtons.set(size, button);
        if (useWrap) controls.append(button);
        else controls.insert(button, -1);
    }
    const backgroundButton = new Gtk.ToggleButton({
        icon_name: 'night-light-symbolic',
        tooltip_text: t('深色/浅色底切换'),
        css_classes: ['normalizer-filter'],
    });
    backgroundButton.connect('toggled', () => {
        if (syncingControls) return;
        dialogState.background = backgroundButton.active ? 'dark' : 'light';
        settings.set_string('preview-background', dialogState.background);
        _applyBackground();
    });
    if (useWrap) controls.append(backgroundButton);
    else controls.insert(backgroundButton, -1);
    content.append(controls);

    // details
    const details = new Adw.PreferencesGroup();
    const rowClass = new Adw.ActionRow({title: t('分类')});
    const rowAction = new Adw.ActionRow({title: t('处理动作')});
    const rowPath = new Adw.ActionRow({title: t('源文件'), use_markup: false});
    rowPath._normalizerDataProperties = ['subtitle'];
    rowPath.set_subtitle(group.source_path ?? '—');
    rowPath.set_tooltip_text(group.source_path ?? '—');
    rowPath.set_title_lines(1);
    rowPath.set_subtitle_lines(1);
    const rowSuggest = new Adw.ActionRow({title: t('建议使用圆角底板'),
        subtitle: t('原图为直角方形，改为圆角后更协调。')});
    const suggestButton = actionButton(t('改为圆角'), () => applyRounded(group), {subtle: true});
    rowSuggest.add_suffix(suggestButton);
    details.add(rowSuggest);
    details.add(rowClass);
    details.add(rowAction);
    details.add(rowPath);
    content.append(details);

    // Pin the action bar below the scroll region so narrow dialogs keep
    // Skip and Done visible without scrolling.
    const skipButton = actionButton(t('跳过此图标'), () => toggleSkip(group));
    const closeButton = actionButton(t('完成'), () => handle.close(), {primary: true});
    const actionBar = adaptiveBox([skipButton, closeButton], {below: 360, window: parent, scope});
    const footer = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        css_classes: ['normalizer-dialog-actions'],
    });
    footer.append(actionBar.widget);
    root.append(footer);

    function syncDetails() {
        rowClass.set_subtitle(t('{classification}（{origin}）', {
            classification: t(CLASSIFICATION_LABELS[group.classification] ?? group.classification ?? '—'),
            origin: group.classification_origin === 'user' ? t('用户指定') :
                group.classification_origin === 'reviewed' ? t('已复核') : t('自动')}));
        rowAction.set_subtitle(actionText(group));
        rowSuggest.set_visible(group.suggested_class === 'plate-rounded'
            && group.classification !== 'plate-rounded');
    }
    syncDetails();

    function actionText(g) {
        switch (g.action) {
            case 'enlarge': return t('放大至目标占比');
            case 'shrink': return t('缩小至目标占比');
            case 'add_plate': return t('补充超椭圆底板');
            case 'keep': return t('死区内，保留原素材');
            case 'skipped': return t('已按规则跳过');
            case 'unresolved':
            case 'retain_previous': return t('源素材缺失，保留上一代产物');
            default: return g.action ?? '—';
        }
    }

    function _applyBackground() {
        const light = dialogState.background === 'light';
        originalCard.box.remove_css_class('light-mode');
        proposedCard.box.remove_css_class('light-mode');
        if (light) {
            originalCard.box.add_css_class('light-mode');
            proposedCard.box.add_css_class('light-mode');
        }
    }

    function _syncControls() {
        syncingControls = true;
        try {
            for (const [size, button] of sizeButtons) {
                button.set_active(size === dialogState.size);
            }
            backgroundButton.set_active(dialogState.background === 'dark');
            skipButton.set_label(group.skipped ? t('取消跳过') : t('跳过此图标'));
        } finally {
            syncingControls = false;
        }
    }

    // ------------------------------------------------------------- data flow
    async function fetchPreview() {
        if (scope.closed) return;
        previewRequest?.close();
        const request = new RequestScope();
        previewRequest = request;
        originalCard.setLoading();
        proposedCard.setLoading();
        const envelope = await request.read(controlPath, 'preview', {
            icon_id: group.icon_id,
            source_sha256: group.source_sha256,
            size: dialogState.size,
        });
        if (scope.closed || request.closed) return envelope;
        if (!envelope.ok) {
            originalCard.setError(actionLabel(envelope.error));
            proposedCard.setError(actionLabel(envelope.error));
            return envelope;
        }
        const result = envelope.result;
        group.action = result.action;
        group.skipped = result.skipped;
        group.classification = result.classification;
        group.classification_origin = result.classification_origin;
        group.classification_stale = result.classification_stale;
        syncDetails();
        _syncControls();
        originalCard.setPicture(
            result.original_png_base64,
            t('占比 {ratio}%', {ratio: ((result.metrics.source_ratio ?? 0) * 100).toFixed(1)}),
            dialogState.size);
        proposedCard.setPicture(
            result.proposed_png_base64,
            result.metrics.measured_after_ratio !== undefined
                ? t('目标 {target}% · 实测 {measured}%', {
                    target: (result.effective_policy.target * 100).toFixed(0),
                    measured: (result.metrics.measured_after_ratio * 100).toFixed(1)})
                : t('目标 {target}%', {target: (result.effective_policy.target * 100).toFixed(0)}),
            dialogState.size);
        return envelope;
    }

    async function applyRounded(g) {
        suggestButton.set_sensitive(false);
        try {
            const statusEnvelope = await call(controlPath, 'status', {}, scope);
            if (scope.closed) return;
            if (!statusEnvelope.ok) {
                toast(parent, actionLabel(statusEnvelope.error));
                return;
            }
            const envelope = await call(controlPath, 'rules.set', {
                expected_revision: statusEnvelope.result.revision,
                icon_id: g.icon_id,
                rule: {skip: false, classification: 'plate-rounded',
                       source_sha256: g.source_sha256},
            }, scope);
            if (scope.closed) return;
            if (!envelope.ok) {
                toast(parent, actionLabel(envelope.error));
                return;
            }
            toast(parent, t('已改为圆角底板'));
            g.classification = 'plate-rounded';
            g.suggested_class = null;
            syncDetails();
            await onRuleChanged?.();
            if (!scope.closed) await fetchPreview();
        } finally {
            if (!scope.closed) suggestButton.set_sensitive(true);
        }
    }

    async function toggleSkip(g) {
        skipButton.set_sensitive(false);
        try {
            const statusEnvelope = await call(controlPath, 'status', {}, scope);
            if (scope.closed) return;
            if (!statusEnvelope.ok) {
                toast(parent, actionLabel(statusEnvelope.error));
                return;
            }
            if (!supportsSafeSkip(statusEnvelope.result)) {
                toast(parent, t('安全跳过需要后台 3.1.6 或更新版本，请先升级完整安装包。'));
                return;
            }
            const revision = statusEnvelope.result.revision;
            const rule = {skip: !g.skipped};
            const envelope = await call(controlPath, 'rules.set', {
                expected_revision: revision,
                icon_id: g.icon_id,
                rule,
            }, scope);
            if (scope.closed) return;
            if (!envelope.ok) {
                toast(parent, actionLabel(envelope.error));
                return;
            }
            toast(parent, g.skipped ? t('已取消跳过') : t('已跳过该图标'));
            g.skipped = !g.skipped;
            _syncControls();
            rowAction.set_subtitle(g.skipped ? t('已按规则跳过') : t('正在更新…'));
            await onRuleChanged?.();
            if (!scope.closed) await fetchPreview();
        } finally {
            if (!scope.closed) skipButton.set_sensitive(true);
        }
    }

    _syncControls();
    _applyBackground();
    const handle = presentDialog(parent, group.names?.[0] ?? group.icon_name,
        root, {width: 640, height: 600});
    const closedId = handle.widget.connect('closed', () => scope.close());
    scope.cleanup(() => handle.widget.disconnect(closedId));
    const close = handle.close;
    handle.close = () => {
        if (scope.closed) return;
        scope.close();
        close();
    };
    handle.ready = fetchPreview();
    return handle;
}

function _makeStage(title) {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 6,
        css_classes: ['preview-stage-card'],
        valign: Gtk.Align.START,
    });
    const label = new Gtk.Label({label: title, css_classes: ['heading']});
    const stack = new Gtk.Stack({vhomogeneous: false});
    const spinner = new Gtk.Spinner({spinning: true, width_request: 48, height_request: 48});
    const placeholder = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 8,
        valign: Gtk.Align.CENTER});
    placeholder.append(spinner);
    const errorLabel = new Gtk.Label({wrap: true, css_classes: ['dimmed']});
    const ratioLabel = new Gtk.Label({wrap: true, css_classes: ['mono-stat', 'caption']});
    stack.add_named(placeholder, 'loading');
    stack.add_named(new Gtk.Box(), 'empty');
    stack.add_named(errorLabel, 'error');
    stack.set_visible_child(placeholder);
    box.append(label);
    box.append(stack);
    box.append(ratioLabel);
    return {
        box,
        setLoading() {
            spinner.start();
            stack.set_visible_child(placeholder);
            ratioLabel.set_text('');
        },
        setError(message) {
            spinner.stop();
            errorLabel.set_text(message);
            stack.set_visible_child(errorLabel);
        },
        setPicture(b64, ratioText, displaySize = 104) {
            spinner.stop();
            const previous = stack.get_child_by_name('current-picture');
            // Render <= 104 px sizes at 1:1 native scale inside a compact fixed
            // slot so small sizes stay sharp and all info rows stay visible.
            const slot = new Gtk.Box({
                width_request: 104,
                height_request: 104,
                halign: Gtk.Align.CENTER,
                valign: Gtk.Align.CENTER,
            });
            const picture = pictureFromBase64(b64, Math.min(104, Math.max(32, displaySize)));
            picture.set_halign(Gtk.Align.CENTER);
            picture.set_valign(Gtk.Align.CENTER);
            slot.append(picture);
            if (previous) stack.remove(previous);
            stack.add_named(slot, 'current-picture');
            stack.set_visible_child(slot);
            ratioLabel.set_text(ratioText);
        },
    };
}
