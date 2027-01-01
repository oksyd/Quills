import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {getIBusManager} from 'resource:///org/gnome/shell/misc/ibusManager.js';
import {getStyleVariant} from 'resource:///org/gnome/shell/ui/main.js';

export default class QuillsCandidates extends Extension {
    enable() {
        // Shell 50 shares one popup across engines and closes it on each
        // engine change, including switches made outside the desktop menu.
        const manager = getIBusManager();
        const popup = manager._candidatePopup;
        const settings = St.Settings.get();
        const sync = () => {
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
        popup.connectObject('notify::visible', sync, this);
        settings.connectObject(
            'notify::high-contrast', sync,
            'notify::color-scheme', sync,
            'notify::shell-color-scheme', sync, this);
        sync();
    }

    _clear() {
        this._popup.remove_style_pseudo_class('quills-dark');
        this._popup.remove_style_class_name('quills-candidates');
    }

    disable() {
        this._popup.disconnectObject(this);
        St.Settings.get().disconnectObject(this);
        this._clear();
        this._popup = null;
    }
}
