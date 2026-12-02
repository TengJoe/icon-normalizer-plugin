// SPDX-License-Identifier: GPL-3.0-or-later
// Shared UI primitives: signal-safe switch binding, filter pills, texture
// cache and CSS loading for the preferences process.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk';
import Gtk from 'gi://Gtk';
import Adw from 'gi://Adw';
import {t, translateText} from '../shared/i18n.js';

export function translateWidgetTree(widget, protectedText = new Set()) {
    if (!widget._normalizerUserText) {
        for (const property of ['title', 'subtitle', 'description', 'label', 'placeholder_text', 'tooltip_text']) {
            if (widget._normalizerDataProperties?.includes(property)) continue;
            const value = widget[property];
            if (typeof value !== 'string' || !value || protectedText.has(value)) continue;
            const translated = translateText(value);
            if (translated !== value) widget[property] = translated;
        }
    }
    const children = [];
    for (let child = widget.get_first_child(); child; child = child.get_next_sibling()) children.push(child);
    const data = new Set([...protectedText, ...(widget._normalizerDataProperties ?? [])
        .map(property => widget[property]).filter(value => typeof value === 'string')]);
    for (const child of children) translateWidgetTree(child, data);
}

export const PREVIEW_SIZES = [32, 48, 64, 128, 256];

export function configurePage(page) {
    page.add_css_class('normalizer-page');
    // PreferencesPage owns the scrolling shell. Configure its public Clamp
    // widget without replacing the page's native accessibility/navigation.
    const visit = widget => {
        if (widget instanceof Adw.Clamp) {
            widget.set_maximum_size(660);
            widget.set_tightening_threshold(520);
            widget.set_margin_start(6);
            widget.set_margin_end(6);
            widget.set_margin_top(10);
            widget.set_margin_bottom(14);
        }
        for (let child = widget.get_first_child(); child; child = child.get_next_sibling())
            visit(child);
    };
    visit(page);
    return page;
}

export function actionButton(label, callback, {primary = false, destructive = false, subtle = false} = {}) {
    const button = new Gtk.Button({label, hexpand: !subtle, valign: Gtk.Align.CENTER,
        css_classes: [subtle ? 'normalizer-action-subtle' : 'normalizer-action',
            ...(subtle ? ['flat'] : []),
            ...(primary ? ['suggested-action'] : []),
            ...(destructive ? ['destructive-action'] : [])]});
    button.connect('clicked', callback);
    return button;
}

export function statusBadge(text, tone = 'badge-keep') {
    return new Gtk.Label({label: text, valign: Gtk.Align.CENTER, halign: Gtk.Align.END,
        css_classes: ['badge-pill', tone]});
}

export function adaptiveBox(children, {spacing = 8, below = 560, homogeneous = true, window, scope} = {}) {
    // Let GTK measure wrapped rows itself. A fixed-height BreakpointBin can
    // retain the previous row height during a resize or language change.
    const box = new Gtk.FlowBox({selection_mode: Gtk.SelectionMode.NONE,
        column_spacing: spacing, row_spacing: spacing,
        min_children_per_line: 1, max_children_per_line: children.length,
        homogeneous, hexpand: true, css_classes: ['normalizer-adaptive']});
    for (const child of children) {
        child.set_hexpand(true);
        box.insert(child, -1);
    }
    const updateLayout = () => {
        const width = Math.min(window.get_width(), box.get_width() || Infinity);
        if (!width) return;
        const columns = width <= below ? 1 : children.length;
        if (box.get_max_children_per_line() !== columns)
            box.set_max_children_per_line(columns);
    };
    const stop = observeWindowSize(window, updateLayout, () => box.get_width());
    scope.cleanup(stop);
    return {widget: box, box, children, updateLayout};
}

export function actionGroup(title, buttons, description = '', owner) {
    const group = new Adw.PreferencesGroup({title, description});
    const layout = adaptiveBox(buttons, {spacing: 10, ...owner});
    layout.widget.set_margin_top(12);
    layout.widget.set_margin_bottom(12);
    layout.widget.set_margin_start(14);
    layout.widget.set_margin_end(14);
    group.add(new Adw.PreferencesRow({child: layout.widget,
        activatable: false, selectable: false}));
    return {group, ...layout};
}

export function noticeRow() {
    const row = new Adw.ActionRow({visible: false, title_lines: 2,
        css_classes: ['normalizer-notice']});
    const icon = new Gtk.Image({icon_name: 'dialog-information-symbolic'});
    row.add_prefix(icon);
    const button = actionButton('', () => callback?.());
    button.set_hexpand(false);
    button.set_visible(false);
    row.add_suffix(button);
    let callback = null;
    return {
        row,
        hide() { row.set_visible(false); },
        show(text, {error = false, success = false, buttonLabel = '', onClick = null} = {}) {
            row.set_title(text);
            row.set_visible(true);
            icon.set_from_icon_name(error ? 'dialog-warning-symbolic'
                : success ? 'emblem-ok-symbolic' : 'dialog-information-symbolic');
            row.remove_css_class('notice-error');
            row.remove_css_class('notice-success');
            if (error) row.add_css_class('notice-error');
            if (success) row.add_css_class('notice-success');
            button.set_label(buttonLabel);
            button.set_visible(Boolean(buttonLabel && onClick));
            callback = onClick;
        },
    };
}

export function observeWindowSize(window, callback, extraSize = () => '') {
    let previous = '';
    const check = () => {
        const width = window.get_width();
        const height = window.get_height();
        const state = `${width}:${height}:${extraSize()}`;
        if (state !== previous) {
            previous = state;
            callback(width, height);
        }
    };
    const winIds = [
        window.connect('notify::default-width', check),
        window.connect('notify::default-height', check),
        window.connect('notify::maximized', check),
        window.connect('map', check),
    ];
    let surface = null;
    let surfaceLayoutId = 0;
    const attachSurface = () => {
        const current = window.get_surface();
        if (!current || current === surface) return;
        if (surface && surfaceLayoutId) {
            surface.disconnect(surfaceLayoutId);
            surfaceLayoutId = 0;
        }
        surface = current;
        surfaceLayoutId = surface.connect('layout', check);
        check();
    };
    winIds.push(window.connect('realize', attachSurface));
    winIds.push(window.connect('map', attachSurface));
    if (window.get_realized()) attachSurface();
    let activeIdle = 0;
    activeIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
        activeIdle = 0;
        check();
        return GLib.SOURCE_REMOVE;
    });
    return () => {
        if (activeIdle) { GLib.source_remove(activeIdle); activeIdle = 0; }
        for (const id of winIds) window.disconnect(id);
        winIds.length = 0;
        if (surface && surfaceLayoutId) {
            surface.disconnect(surfaceLayoutId);
            surfaceLayoutId = 0;
        }
        surface = null;
    };
}

/**
 * Bind a switch row to a change handler with programmatic-update protection.
 * Returns a setter used to refresh the widget without re-triggering `onChange`
 * (kills the classic set_active → notify::active feedback loop).
 */
export function bindSwitch(row, onChange) {
    let syncing = false;
    row.connect('notify::active', () => {
        if (syncing) return;
        onChange(row.active);
    });
    return value => {
        syncing = true;
        try {
            row.set_active(value);
        } finally {
            syncing = false;
        }
    };
}

/**
 * A row of pill toggle buttons behaving as a radio group.
 * Returns {widget, setSelection}.
 */
export function makePills(options, initialId, onSelect) {
    const useWrap = typeof Adw.WrapBox === 'function';
    const box = useWrap
        ? new Adw.WrapBox({child_spacing: 6, line_spacing: 6, css_classes: ['normalizer-filters']})
        : new Gtk.FlowBox({selection_mode: Gtk.SelectionMode.NONE,
            column_spacing: 6, row_spacing: 6, min_children_per_line: 1,
            max_children_per_line: options.length, homogeneous: false,
            css_classes: ['normalizer-filters']});
    const buttons = new Map();
    let selection = initialId;
    let syncing = false;

    const setSelection = (id, notify = true) => {
        selection = id;
        syncing = true;
        try {
            for (const [key, button] of buttons) {
                button.set_active(key === id);
            }
        } finally {
            syncing = false;
        }
        if (notify) onSelect(id);
    };

    for (const option of options) {
        const button = new Gtk.ToggleButton({label: t(option.label),
            css_classes: ['normalizer-filter']});
        button.connect('toggled', () => {
            if (syncing) return;
            if (!button.active && selection === option.id) {
                syncing = true;
                button.set_active(true);
                syncing = false;
                return;
            }
            if (!button.active) return;
            setSelection(option.id);
        });
        buttons.set(option.id, button);
        if (useWrap) box.append(button);
        else box.insert(button, -1);
    }
    setSelection(initialId, false);
    return {widget: box, setSelection, buttons};
}

// ---------------------------------------------------------------- textures
const textureCache = new Map();

export function textureFromBase64(b64) {
    const bytes = GLib.base64_decode(b64);
    return Gdk.Texture.new_from_bytes(new GLib.Bytes(bytes));
}

export function cachedTexture(key, factory) {
    if (textureCache.has(key)) {
        const value = textureCache.get(key);
        textureCache.delete(key);
        textureCache.set(key, value);
        return value;
    }
    const texture = factory();
    if (textureCache.size >= 128) {
        const oldest = textureCache.keys().next().value;
        if (oldest !== undefined) textureCache.delete(oldest);
    }
    textureCache.set(key, texture);
    return texture;
}

export function pictureFromBase64(b64, pixelSize = 112) {
    try {
        const picture = new Gtk.Picture({
            paintable: textureFromBase64(b64),
            can_shrink: true,
        });
        picture.set_size_request(pixelSize, pixelSize);
        return picture;
    } catch (err) {
        logError(err, 'icon-normalizer: preview decode failed');
        return new Gtk.Image({icon_name: 'image-missing-symbolic', pixel_size: pixelSize});
    }
}

// ---------------------------------------------------------------- CSS
let cssApplied = false;

export function ensureCss(moduleUrl, relativePath = '../stylesheet.css') {
    if (cssApplied) return;
    try {
        const file = Gio.File.new_for_uri(moduleUrl).get_parent().resolve_relative_path(relativePath);
        const [, contents] = file.load_contents(null);
        const provider = new Gtk.CssProvider();
        const errors = [];
        provider.connect('parsing-error', (_provider, _section, error) => errors.push(error.message));
        provider.load_from_string(new TextDecoder().decode(contents));
        if (errors.length) throw new Error(errors.join('; '));
        Gtk.StyleContext.add_provider_for_display(
            Gdk.Display.get_default(),
            provider,
            Gtk.StyleContext.STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        cssApplied = true;
    } catch (err) {
        logError(err, 'icon-normalizer: stylesheet load failed');
    }
}

// ---------------------------------------------------------------- dialogs
export function presentDialog(parent, title, content, {width = 760, height = 680} = {}) {
    const dialog = new Adw.Dialog({title, child: content, content_width: width, content_height: height});
    dialog.present(parent);
    return {close: () => dialog.close(), widget: dialog};
}

export function toast(window, message) {
    window.add_toast(Adw.Toast.new(message));
}
