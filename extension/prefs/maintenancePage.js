// SPDX-License-Identifier: GPL-3.0-or-later
// Maintenance page: dashboard of background health, one-tap apply/revert
// channels and the automation/panel switches (signal-guarded).
import {t, getLanguage, formatAppliedTime, LANGUAGE_CHOICES} from '../shared/i18n.js';
import Gtk from 'gi://Gtk';
import Adw from 'gi://Adw';

import {call} from '../shared/backendClient.js';
import {WindowScope} from './requestScope.js';
import {runApplyFlow} from '../shared/applyFlow.js';
import {actionLabel, supportsProfilesAndThemes, automaticLabel, maintenanceHealth,
    actionsSummary} from '../shared/stateModel.js';
import {actionButton, actionGroup, bindSwitch, configurePage, noticeRow, presentDialog,
    statusBadge, toast} from './uiCommon.js';
import {About} from './about.js';

export class MaintenancePage {
    constructor(controlPath, win, settings) {
        this._controlPath = controlPath;
        this._scope = new WindowScope(win);
        this._win = win;
        this._settings = settings;
        this._refreshGeneration = 0;
        this._build();
    }

    _build() {
        this.page = configurePage(new Adw.PreferencesPage({
            title: t('维护'),
            icon_name: 'system-software-update-symbolic',
        }));

        // ---- dashboard -------------------------------------------------
        const dashboard = new Adw.PreferencesGroup({title: t('当前状态')});
        // Persistent (not transient) notice: an inactive overlay means every
        // "applied" run is invisible on the desktop.
        this._themeNotice = noticeRow();
        dashboard.add(this._themeNotice.row);
        // Persistent notice when the last run had to drop manual rules.
        this._ruleNotice = noticeRow();
        dashboard.add(this._ruleNotice.row);
        this._rowVersion = new Adw.ActionRow({title: t('后端版本')});
        this._badgeVersion = new Gtk.Label({label: '—', valign: Gtk.Align.CENTER,
            css_classes: ['dimmed']});
        this._badgeVersion._normalizerUserText = true;
        this._rowVersion.add_suffix(this._badgeVersion);
        this._rowTheme = this._dashboardRow(t('图标主题'), '', 'badge-keep', '_badgeTheme');
        this._rowTheme._normalizerDataProperties = ['subtitle'];
        this._rowManaged = this._dashboardRow(t('已管理图标'), '—', 'badge-keep', '_badgeManaged');
        this._rowAuto = this._dashboardRow(t('自动维护'), t('未知'), 'badge-keep', '_badgeAuto');
        this._rowRev = new Adw.ActionRow({title: t('策略版本')});
        this._lblRev = new Gtk.Label({label: '—', valign: Gtk.Align.CENTER,
            ellipsize: 3, max_width_chars: 16, css_classes: ['mono-stat', 'dimmed']});
        this._lblRev._normalizerUserText = true;
        this._rowRev.add_suffix(this._lblRev);
        dashboard.add(this._rowTheme);
        dashboard.add(this._rowManaged);
        dashboard.add(this._rowAuto);
        this._rowHealth = this._dashboardRow(t('后台健康'), t('状态未知'), 'badge-keep', '_badgeHealth');
        this._rowHealth._normalizerDataProperties = ['subtitle'];
        this._healthDetails = actionButton(t('查看详情'), () => this._showHealthDetails(), {subtle: true});
        dashboard.add(this._rowHealth);
        this._rowHealthDetails = new Adw.ActionRow({title: t('故障详情'),
            subtitle: t('查看冲突文件与首次发生时间')});
        this._rowHealthDetails.add_suffix(this._healthDetails);
        dashboard.add(this._rowHealthDetails);
        this._rowActions = new Adw.ActionRow({title: t('处理分布')});
        this._rowActions._normalizerDataProperties = ['subtitle'];
        dashboard.add(this._rowActions);
        this._rowChecked = new Adw.ActionRow({title: t('最近检查成功')});
        this._lblChecked = new Gtk.Label({label: '—', valign: Gtk.Align.CENTER,
            css_classes: ['dimmed']});
        this._lblChecked._normalizerUserText = true;
        this._rowChecked.add_suffix(this._lblChecked);
        this._rowUpdated = new Adw.ActionRow({title: t('最近更新')});
        this._lblUpdated = new Gtk.Label({label: '—', valign: Gtk.Align.CENTER,
            css_classes: ['dimmed']});
        this._lblUpdated._normalizerUserText = true;
        this._rowUpdated.add_suffix(this._lblUpdated);
        this.page.add(dashboard);

        // ---- actions ---------------------------------------------------
        this._btnScan = actionButton(t('立即检查'), () => this._scan());
        this._btnApply = actionButton(t('重新生成'), () => this._apply(false));
        this._btnActivate = actionButton(t('应用并生效'), () => this._apply(true), {primary: true});
        const actions = actionGroup(t('常用操作'), [this._btnScan, this._btnApply, this._btnActivate],
            '', {window: this._win, scope: this._scope});
        this._actionLayout = actions;
        this._opNotice = noticeRow();
        actions.group.add(this._opNotice.row);
        this.page.add(actions.group);

        // ---- integration switches --------------------------------------
        const integration = new Adw.PreferencesGroup({title: t('自动化与界面')});
        this._autoRow = new Adw.SwitchRow({title: t('自动维护图标'),
            subtitle: t('安装或更新应用后自动统一图标')});
        this._setAuto = bindSwitch(this._autoRow, active => this._setAutomation(active));
        integration.add(this._autoRow);
        this._followRow = new Adw.SwitchRow({title: t('跟随图标主题'),
            subtitle: t('切换系统图标主题时自动跟随（需开启自动维护）')});
        this._setFollow = bindSwitch(this._followRow, async enabled => {
            this._followRow.set_sensitive(false);
            const response = await call(this._controlPath, 'theme.follow', {enabled}, this._scope);
            if (this._scope.closed) return;
            if (!response.ok) this._showOpBanner(actionLabel(response.error));
            await this.refresh();
        });
        integration.add(this._followRow);

        this._panelRow = new Adw.SwitchRow({title: t('显示顶栏按钮'),
            subtitle: t('在系统顶栏显示快捷入口')});
        this._setPanel = bindSwitch(this._panelRow, active => {
            this._settings.set_boolean('show-panel-indicator', active);
            toast(this._win, active ? t('顶栏指示器已开启') : t('顶栏指示器已关闭'));
        });
        this._setPanel(this._settings.get_boolean('show-panel-indicator'));
        integration.add(this._panelRow);
        this._notifyRow = new Adw.SwitchRow({title: t('规则失效时通知我'),
            subtitle: t('源图标变化导致手动规则失效时提醒')});
        this._setNotify = bindSwitch(this._notifyRow, active =>
            this._settings.set_boolean('notify-rule-warnings', active));
        this._setNotify(this._settings.get_boolean('notify-rule-warnings'));
        integration.add(this._notifyRow);
        this._languageRow = new Adw.ComboRow({title: t('界面语言'),
            use_subtitle: true,
            tooltip_text: t('切换顶栏与设置界面的语言。'),
            model: Gtk.StringList.new([t('跟随系统'), '简体中文', 'English'])});
        this._languageRow.set_selected(Math.max(0, LANGUAGE_CHOICES.indexOf(
            this._settings.get_string('ui-language'))));
        this._languageRow.connect('notify::selected', () => {
            if (this._syncingLanguage) return;
            const choice = LANGUAGE_CHOICES[this._languageRow.get_selected()];
            if (choice && choice !== this._settings.get_string('ui-language'))
                this._settings.set_string('ui-language', choice);
        });
        integration.add(this._languageRow);
        this.page.add(integration);

        // ---- danger zone ------------------------------------------------
        const danger = new Adw.PreferencesGroup({title: t('还原')});
        const revertRow = new Adw.ActionRow({
            title: t('恢复原始图标'),
            subtitle: t('移除统一图标并切回原主题'),
        });
        this._btnRevert = actionButton(t('还原'), () => this._confirmRevert(), {destructive: true});
        this._btnRevert.set_hexpand(false);
        revertRow.add_suffix(this._btnRevert);
        danger.add(revertRow);
        this.page.add(danger);

        this._about = new About(this._win);
        const diagnosticsGroup = new Adw.PreferencesGroup();
        const diagnostics = new Adw.ExpanderRow({
            title: t('诊断与版本'),
            subtitle: t('查看检查时间、后端版本与策略指纹'),
        });
        diagnostics.add_row(this._rowChecked);
        diagnostics.add_row(this._rowUpdated);
        diagnostics.add_row(this._rowVersion);
        diagnostics.add_row(this._rowRev);
        diagnosticsGroup.add(diagnostics);
        this.page.add(diagnosticsGroup);
        this.page.add(this._about.group);
    }

    retranslate() {
        if (this._scope.closed) return;
        this._syncingLanguage = true;
        try {
            this._languageRow.set_model(Gtk.StringList.new([t('跟随系统'), '简体中文', 'English']));
            this._languageRow.set_selected(Math.max(0, LANGUAGE_CHOICES.indexOf(
                this._settings.get_string('ui-language'))));
        } finally { this._syncingLanguage = false; }
        this.refresh();
    }

    _showRuleWarnings() {
        const warnings = this._ruleWarnings ?? [];
        const root = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 0});
        root.append(new Adw.HeaderBar());
        const scroll = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            vexpand: true,
        });
        const box = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 14,
            margin_top: 18, margin_bottom: 18, margin_start: 20, margin_end: 20});
        if (!warnings.length) {
            box.append(new Gtk.Label({label: t('没有失效的图标规则。'), css_classes: ['dimmed']}));
        } else {
            const group = new Adw.PreferencesGroup();
            for (const warning of warnings) {
                const fallback = String(warning.icon_name ?? '').split('/').pop();
                const name = warning.names?.[0] ?? fallback ?? '—';
                const detail = warning.detail ?? {};
                const parts = [warning.error];
                if (detail.actual_sha256) parts.push(`${String(detail.actual_sha256).slice(0, 12)}…`);
                const row = new Adw.ActionRow({title: name, subtitle: parts.filter(Boolean).join(' · '),
                    subtitle_lines: 2});
                const resetBtn = actionButton(t('重置为自动'), () => this._resetRule(warning, row), {subtle: true});
                row.add_suffix(resetBtn);
                group.add(row);
            }
            box.append(group);
        }
        scroll.set_child(box);
        root.append(scroll);
        presentDialog(this._win, t('失效的图标规则'), root, {width: 600, height: 440});
    }

    async _resetRule(warning, row) {
        const statusEnvelope = await call(this._controlPath, 'status', {}, this._scope);
        if (this._scope.closed) return;
        if (!statusEnvelope.ok) {
            toast(this._win, actionLabel(statusEnvelope.error));
            return;
        }
        const iconId = warning.rule_key;
        if (!iconId) {
            toast(this._win, t('无法定位该规则。'));
            return;
        }
        const response = await call(this._controlPath, 'rules.set', {
            expected_revision: statusEnvelope.result.revision,
            icon_id: iconId,
            rule: {reset: true},
        }, this._scope);
        if (this._scope.closed) return;
        if (!response.ok) {
            toast(this._win, actionLabel(response.error));
            return;
        }
        toast(this._win, t('已重置为自动分类'));
        row.set_sensitive(false);
        await this.refresh();
    }

    _dashboardRow(title, initial, cssClass, badgeField) {
        const row = new Adw.ActionRow({title});
        const badge = statusBadge(initial, cssClass);
        row.add_suffix(badge);
        this[badgeField] = badge;
        return row;
    }

    async refresh({showError = true} = {}) {
        if (this._scope.closed) return;
        const generation = ++this._refreshGeneration;
        const envelope = await call(this._controlPath, 'status', {}, this._scope);
        if (this._scope.closed) return;
        if (generation !== this._refreshGeneration) return null;
        if (!envelope.ok) {
            this._lastHealthError = null;
            this._badgeHealth.set_text(t('未知'));
            this._badgeHealth.set_tooltip_text(actionLabel(envelope.error));
            this._badgeHealth.set_css_classes(['badge-pill', 'badge-warn']);
            this._rowHealth.set_subtitle(t('状态读取失败'));
            this._healthDetails.set_visible(false);
            this._rowHealthDetails.set_visible(false);
            this._rowTheme.set_subtitle(t('未知主题'));
            this._rowTheme.set_tooltip_text(t('状态未知'));
            this._badgeTheme.set_text(t('未知'));
            this._badgeTheme.set_css_classes(['badge-pill', 'badge-warn']);
            this._badgeAuto.set_text(t('状态未知'));
            this._badgeAuto.set_css_classes(['badge-pill', 'badge-warn']);
            this._badgeVersion.set_text('—');
            this._badgeManaged.set_text('—');
            this._lblRev.set_text('—');
            this._lblRev.set_tooltip_text('');
            this._autoRow.set_sensitive(false);
            this._followRow.set_sensitive(false);
            this._syncThemeNotice(null);
            this._ruleNotice.hide();
            if (showError) this._showOpBanner(actionLabel(envelope.error));
            return envelope;
        }
        const s = envelope.result;
        this._lastHealthError = s.last_error;
        const health = maintenanceHealth(s);
        this._badgeHealth.set_text(health.badge);
        this._badgeHealth.set_tooltip_text(health.label);
        this._badgeHealth.set_css_classes(['badge-pill', health.warning ? 'badge-warn' : 'badge-keep']);
        this._rowHealth.set_subtitle(health.detail || '');
        this._healthDetails.set_visible(Boolean(s.last_error));
        this._rowHealthDetails.set_visible(Boolean(s.last_error));
        const actions = actionsSummary(s.summary);
        const files = s.summary?.planned_file_changes;
        this._rowActions.set_subtitle(actions
            ? (Number.isFinite(files) ? `${actions} · ${t('文件改动 {count} 项', {count: files})}` : actions)
            : '—');
        const checkedText = s.last_check_at ? formatAppliedTime(s.last_check_at) : '—';
        const updatedText = s.last_apply_at ? formatAppliedTime(s.last_apply_at) : t('暂无更新记录');
        if (this._lblChecked) this._lblChecked.set_text(checkedText);
        else this._rowChecked.set_subtitle(checkedText);
        if (this._lblUpdated) this._lblUpdated.set_text(updatedText);
        else this._rowUpdated.set_subtitle(updatedText);
        // Badge widths stay uniform: short words only; details live in subtitles.
        this._rowTheme.set_subtitle(s.active_theme ?? t('未知主题'));
        this._rowTheme.set_tooltip_text(t('图标素材来源：{theme}', {theme: s.source_theme ?? t('未知主题')}));
        this._badgeVersion.set_text(String(s.backend_version ?? '—'));
        this._badgeTheme.set_text(s.overlay_in_use === true ? t('生效中')
            : s.overlay_in_use === false ? t('未生效') : t('未知'));
        this._badgeTheme.set_css_classes(['badge-pill',
            s.overlay_in_use === true ? 'badge-active' : 'badge-keep']);
        this._syncThemeNotice(s.overlay_in_use, s.restored);
        this._ruleWarnings = Array.isArray(s.rule_warnings) ? s.rule_warnings : [];
        const ruleWarnings = Number(s.summary?.rule_warnings ?? 0);
        if (Number.isFinite(ruleWarnings) && ruleWarnings > 0) {
            this._ruleNotice.show(t('检测到 {count} 条图标规则已失效：源图或分类发生变化，相关图标已退回自动分类。',
                {count: ruleWarnings}), {error: true, buttonLabel: t('查看详情'),
                onClick: () => this._showRuleWarnings()});
        } else {
            this._ruleNotice.hide();
        }
        const managed = s.summary?.managed_icons;
        this._badgeManaged.set_text(Number.isFinite(managed) ? t('{count} 个', {count: managed}) : '—');
        this._badgeAuto.set_text(automaticLabel(s));
        this._badgeAuto.set_css_classes(['badge-pill',
            s.automatic === 'on' ? 'badge-active' :
                s.automatic === 'off' ? 'badge-keep' : 'badge-warn']);
        this._lblRev.set_text(s.revision ? `${String(s.revision).slice(0, 16)}…` : '—');
        this._lblRev.set_tooltip_text(s.revision ?? '');
        // programmatic sync — the guard keeps the handler from firing writes
        this._setAuto(s.automatic === 'on');
        this._autoRow.set_sensitive(true);
        this._setFollow(s.theme_follow === true);
        this._followRow.set_sensitive(typeof s.theme_follow === 'boolean');
        this._followRow.set_tooltip_text(typeof s.theme_follow === 'boolean' ? null :
            supportsProfilesAndThemes(s) ? t('状态未知') : t('此功能需要后台 3.1.0 或更新版本，请安装完整发行包升级后台。'));
        if (s.automatic === 'partial' || s.automatic === 'unknown') {
            this._showOpBanner(
                s.automatic === 'partial' ? t('部分触发器未开启；点击自动维护开关可修复')
                    : t('触发器状态未知：systemd 用户实例不可用？'));
        }
        return envelope;
    }

    _showOpBanner(text, options = {}) {
        if (this._scope.closed) return;
        this._opNotice.show(text, options);
    }

    _syncThemeNotice(overlayInUse, restored = false) {
        if (this._scope.closed) return;
        if (restored) {
            this._themeNotice.show(t('已恢复原样。重新应用可恢复图标统一。'),
                {buttonLabel: t('立即激活'), onClick: () => this._apply(true)});
            return;
        }
        if (overlayInUse !== false) {
            this._themeNotice.hide();
            return;
        }
        this._themeNotice.show(t('图标主题未激活：桌面仍在使用原始图标。'),
            {error: true, buttonLabel: t('立即激活'), onClick: () => this._apply(true)});
    }

    _showHealthDetails() {
        if (!this._lastHealthError) return null;
        const error = this._lastHealthError;
        const lines = [actionLabel(error), `Code: ${error.code}`];
        const format = seconds => new Intl.DateTimeFormat(getLanguage() === 'zh' ? 'zh-CN' : 'en', {
            year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit',
            minute: '2-digit', second: '2-digit', hour12: false}).format(new Date(seconds * 1000));
        if (Number.isFinite(error.first_seen_unix)) lines.push(t('首次发现：{time}', {time: format(error.first_seen_unix)}));
        if (Number.isFinite(error.last_seen_unix)) lines.push(t('最近发现：{time}', {time: format(error.last_seen_unix)}));
        if (error.count) lines.push(t('连续失败 {count} 次', {count: error.count}));
        if (error.details) lines.push(JSON.stringify(error.details, null, 2));
        const text = new Gtk.TextView({editable: false, cursor_visible: false,
            monospace: true, wrap_mode: Gtk.WrapMode.WORD_CHAR});
        text.get_buffer().set_text(lines.join('\n\n'), -1);
        const scroll = new Gtk.ScrolledWindow({min_content_height: 220, hexpand: true,
            hscrollbar_policy: Gtk.PolicyType.NEVER, child: text});
        const dialog = new Adw.MessageDialog({destroy_with_parent: true, transient_for: this._win,
            heading: t('维护故障详情'), extra_child: scroll});
        dialog.add_response('close', t('关闭'));
        dialog.set_close_response('close');
        dialog.present();
        return dialog;
    }

    async _scan() {
        this._busy(true);
        try {
            const envelope = await call(this._controlPath, 'scan', {}, this._scope);
            if (this._scope.closed) return;
            if (!envelope.ok) {
                this._showOpBanner(actionLabel(envelope.error));
                return;
            }
            const summary = envelope.result.summary ?? {};
            toast(this._win,
                t('检查完成：{candidates} 候选 · {managed} 托管 · {changes} 计划变更', {
                    candidates: summary.candidate_icons ?? '?', managed: summary.managed_icons ?? '?',
                    changes: summary.planned_file_changes ?? 0}));
            await this.refresh();
        } finally {
            this._busy(false);
        }
    }

    async _apply(activate) {
        this._busy(true);
        try {
            const flow = await runApplyFlow(this._controlPath, {activate, scope: this._scope});
            if (this._scope.closed) return;
            if (!flow.apply?.ok) {
                const error = flow.apply?.error ?? flow.status?.error ?? flow.status?.result?.last_error;
                this._showOpBanner(flow.hint || actionLabel(error));
                return;
            }
            const ops = flow.apply.result.file_operations ?? 0;
            const recovered = flow.apply.result.recovered_transaction
                ? t('（已恢复中断事务）') : '';
            let message = t('应用完成：{operations} 项文件操作', {operations: ops}) + recovered;
            if (flow.activationFailed && flow.themeActive === false)
                message = t('应用完成：{operations} 项文件操作，但图标主题仍未激活', {operations: ops}) + recovered;
            else if (flow.activationFailed && flow.themeActive === true)
                message += t('，但本次激活未完成（当前主题已生效）');
            else if (flow.activationFailed)
                message += t('，但本次激活未完成（当前状态未知）');
            else if (flow.activationUnconfirmed)
                message += t('，但当前主题状态无法确认');
            else if (flow.themeActive)
                message += t('，主题已激活');
            const refreshed = await this.refresh({showError: false});
            if (this._scope.closed) return;
            const refreshFailed = refreshed?.ok === false;
            const automatic = refreshed?.ok ? refreshed.result.automatic : null;
            if (refreshFailed) message += t('；后台状态读取失败');
            else if (automatic === 'partial') message += t('；部分自动维护触发器未开启');
            else if (automatic === 'unknown') message += t('；自动维护状态未知');
            this._showOpBanner(message, {error: flow.activationFailed || flow.activationUnconfirmed ||
                refreshFailed || ['partial', 'unknown'].includes(automatic)});
        } finally {
            this._busy(false);
        }
    }

    async _setAutomation(enabled) {
        const envelope = await call(this._controlPath, 'automation.set', {enabled}, this._scope);
        if (this._scope.closed) return;
        if (!envelope.ok) {
            this._showOpBanner(actionLabel(envelope.error));
        } else {
            toast(this._win, enabled ? t('自动维护已开启') : t('自动维护已关闭'));
        }
        // Re-sync from the server on both paths (failure path restores the switch).
        await this.refresh();
    }

    _confirmRevert() {
        const confirm = new Adw.MessageDialog({destroy_with_parent: true,
            heading: t('完全还原桌面图标？'),
            body: t('将移除全部 DockNormalized 托管图标，恢复原始启动器与主题设置。此操作不依赖回收站，但可随时重新应用。'),
            modal: true,
            transient_for: this._win,
        });
        confirm.add_response('cancel', t('取消'));
        confirm.add_response('revert', t('恢复原样'));
        confirm.set_response_appearance('revert', Adw.ResponseAppearance.DESTRUCTIVE);
        confirm.connect('response', (_dialog, response) => {
            if (response === 'revert') this._revert();
        });
        confirm.present();
        return confirm;
    }

    async _revert() {
        this._busy(true);
        try {
            const envelope = await call(this._controlPath, 'revert', {}, this._scope);
            if (this._scope.closed) return;
            if (!envelope.ok) {
                this._showOpBanner(actionLabel(envelope.error));
                return;
            }
            this._showOpBanner(
                t('已还原：移除 {count} 个托管文件，主题恢复为 {theme}', {
                    count: envelope.result.removed_managed_files ?? 0,
                    theme: envelope.result.restored_theme ?? t('原主题')}));
            await this.refresh();
        } finally {
            this._busy(false);
        }
    }

    _busy(busy) {
        if (this._scope.closed) return;
        this._btnScan.set_sensitive(!busy);
        this._btnApply.set_sensitive(!busy);
        this._btnActivate.set_sensitive(!busy);
        this._btnRevert.set_sensitive(!busy);
    }
    destroy() {
        this._scope.close();
        this._about.destroy();
    }

}
