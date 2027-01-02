import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import IBus from 'gi://IBus';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {getIBusManager} from 'resource:///org/gnome/shell/misc/ibusManager.js';
import {getStyleVariant, layoutManager} from 'resource:///org/gnome/shell/ui/main.js';
import {getInputSourceManager} from 'resource:///org/gnome/shell/ui/status/keyboard.js';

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
        this._badge = new St.Label({style_class: 'quills-mode', visible: false});
        layoutManager.addTopChrome(this._badge);
        const reset = () => {
            this._mode = null;
            this._hideMode();
        };
        // The extension may be enabled in the middle of a composition.
        const source = getInputSourceManager().currentSource;
        const initial = source?.id === 'quills' && source.properties?.get(0);
        this._mode = initial && initial.get_key() === 'InputMode' && initial.get_sensitive()
            ? initial.get_state() : null;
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
                if (!prop.get_sensitive()) {
                    reset();
                    return;
                }
                const mode = prop.get_state();
                if (this._mode !== null && mode !== this._mode && !settings.high_contrast)
                    this._showMode(mode === IBus.PropState.CHECKED ? '中文' : 'English');
                this._mode = mode;
            }, this);
        popup.connectObject('notify::visible', sync, this);
        settings.connectObject(
            'notify::high-contrast', sync,
            'notify::color-scheme', sync,
            'notify::shell-color-scheme', sync, this);
        sync();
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
        getIBusManager().disconnectObject(this);
        this._panel?.disconnectObject(this);
        this._panel = null;
        this._hideMode();
        this._badge.destroy();
        this._badge = null;
        this._mode = null;
        this._popup.disconnectObject(this);
        St.Settings.get().disconnectObject(this);
        this._clear();
        this._page.destroy();
        this._page = null;
        this._popup = null;
    }
}
