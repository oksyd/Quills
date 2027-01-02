import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {getIBusManager} from 'resource:///org/gnome/shell/misc/ibusManager.js';
import {getStyleVariant, layoutManager, panel} from 'resource:///org/gnome/shell/ui/main.js';
import {getInputSourceManager} from 'resource:///org/gnome/shell/ui/status/keyboard.js';

const MODES = new Map([
    ['翎简', '简体中文'],
    ['翎繁', '繁體中文'],
    ['翎英', 'English'],
]);

function modeSymbol(prop) {
    if (prop?.get_key() !== 'InputMode')
        return null;
    const symbol = prop.get_symbol().get_text();
    return MODES.has(symbol) ? symbol : null;
}

export default class QuillsCandidates extends Extension {
    enable() {
        // Shell 50 shares one popup across engines and closes it on each
        // engine change, including switches made outside the desktop menu.
        const manager = getIBusManager();
        const popup = manager._candidatePopup;
        const settings = St.Settings.get();
        const sync = () => {
            if (popup.visible || settings.high_contrast)
                this._hideMode();
            if (!popup.visible || manager._currentEngineName !== 'quills' ||
                settings.high_contrast) {
                this._clear();
                return;
            }

            popup.add_style_class_name('quills-candidates');
            if (getStyleVariant() === 'dark')
                popup.add_style_pseudo_class('quills-dark');
            else
                popup.remove_style_pseudo_class('quills-dark');
        };

        this._popup = popup;
        // Keep the page count between Shell's own buttons. An auxiliary
        // line would move a popup placed above the caret on a page turn.
        this._page = new St.Label({
            style_class: 'quills-page',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });
        popup._candidateArea._buttonBox.insert_child_at_index(this._page, 1);
        const watchPanel = () => {
            this._panel?.disconnectObject(this);
            this._panel = manager._panelService;
            this._page.hide();
            this._panel?.connectObject('update-lookup-table', (_service, table, visible) => {
                const size = table.get_page_size();
                if (!visible || !size || manager._currentEngineName !== 'quills' ||
                    settings.high_contrast || table.get_number_of_candidates() <= size) {
                    this._page.hide();
                    return;
                }
                const page = Math.floor(table.get_cursor_pos() / size) + 1;
                this._page.text = `${page}/${Math.ceil(table.get_number_of_candidates() / size)}`;
                this._page.show();
            }, this);
        };
        watchPanel();
        this._addIndicator(settings);
        this._badge = new St.Label({style_class: 'quills-mode', visible: false});
        layoutManager.addTopChrome(this._badge);
        const reset = () => {
            this._mode = null;
            this._hideMode();
        };
        // The extension may be enabled in the middle of a composition.
        const source = getInputSourceManager().currentSource;
        const initial = source?.id === 'quills' && source.properties?.get(0);
        this._mode = initial && initial.get_sensitive() ? modeSymbol(initial) : null;
        // A focus change can restore an application preference. Use the
        // first update as a baseline and only announce subsequent switches.
        manager.connectObject(
            'ready', watchPanel,
            'focus-in', reset,
            'focus-out', reset,
            'properties-registered', reset,
            'property-updated', (_manager, engine, prop) => {
                if (engine !== 'quills' || prop.get_key() !== 'InputMode')
                    return;
                const mode = modeSymbol(prop);
                if (!mode || !prop.get_sensitive()) {
                    reset();
                    return;
                }
                if (this._mode !== null && mode !== this._mode &&
                    !settings.high_contrast && !popup.visible)
                    this._showMode(MODES.get(mode));
                this._mode = mode;
            }, this);
        popup.connectObject('notify::visible', sync, this);
        settings.connectObject(
            'notify::high-contrast', sync,
            'notify::color-scheme', sync,
            'notify::shell-color-scheme', sync, this);
        sync();
    }

    _addIndicator(settings) {
        this._indicator = new St.BoxLayout({style_class: 'quills-indicator'});
        this._indicator.add_child(new St.Icon({
            gicon: new Gio.FileIcon({file: this.dir.get_child('quill-symbolic.svg')}),
            icon_size: 16,
            y_align: Clutter.ActorAlign.CENTER,
        }));
        this._script = new St.Label({y_align: Clutter.ActorAlign.CENTER});
        this._indicator.add_child(this._script);

        // Shell rebuilds its labels on keymap changes and shows the current
        // one on every IBus property update. Keep its text and menu intact.
        const sync = () => this._syncIndicator(!settings.high_contrast);
        getInputSourceManager().connectObject(
            'current-source-changed', sync,
            'sources-changed', sync,
            'keymap-changed', sync, this);
        settings.connectObject('notify::high-contrast', sync, this);
        sync();
    }

    _syncIndicator(enabled) {
        const keyboard = panel.statusArea.keyboard;
        const source = keyboard._getCurrentSource();
        const native = source?.id === 'quills'
            ? keyboard._indicatorLabels[keyboard._calculateSourceIndicatorIndex(source)] : null;
        const mode = enabled && native && modeSymbol(source.properties?.get(0));
        const parent = this._indicator.get_parent();
        if (mode) {
            this._script.text = mode.slice(1);
            native.hide();
            if (!parent)
                keyboard._container.add_child(this._indicator);
        } else if (parent) {
            // Shell includes hidden children when sizing other input sources.
            parent.remove_child(this._indicator);
            native?.show();
        }
    }

    _showMode(text) {
        const monitor = layoutManager.focusMonitor ?? layoutManager.primaryMonitor;
        this._hideMode();
        this._badge.text = text;
        const [, width] = this._badge.get_preferred_width(-1);
        const [, height] = this._badge.get_preferred_height(width);
        this._badge.set_position(
            monitor.x + Math.round((monitor.width - width) / 2),
            monitor.y + Math.round(monitor.height * 0.83 - height / 2));
        this._badge.show();
        this._timeout = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 600, () => {
            this._timeout = 0;
            this._badge.hide();
            return GLib.SOURCE_REMOVE;
        });
    }

    _hideMode() {
        if (this._timeout) {
            GLib.Source.remove(this._timeout);
            this._timeout = 0;
        }
        this._badge.hide();
    }

    _clear() {
        this._page.hide();
        this._popup.remove_style_pseudo_class('quills-dark');
        this._popup.remove_style_class_name('quills-candidates');
    }

    disable() {
        getInputSourceManager().disconnectObject(this);
        St.Settings.get().disconnectObject(this);
        this._syncIndicator(false);
        this._indicator.destroy();
        this._indicator = null;
        this._script = null;
        getIBusManager().disconnectObject(this);
        this._panel?.disconnectObject(this);
        this._panel = null;
        this._hideMode();
        this._badge.destroy();
        this._badge = null;
        this._mode = null;
        this._popup.disconnectObject(this);
        this._clear();
        this._page.destroy();
        this._page = null;
        this._popup = null;
    }
}
