// TypeWhisper GNOME Shell extension.
//
// GNOME gives apps no always-on-top overlay, no way to learn the focused app and no
// tray. This extension does all three for the TypeWhisper app and nothing else:
// - it draws the dictation indicator from the app's StateChanged and Level signals;
// - it reports focus changes to the app with FocusChangedWithId, only while the app runs;
// - it shows the app's status menu from a button in the top bar while the app runs.
//   The app sends the menu with its texts in the user's language, and shows a tray
//   icon instead while this extension does not own EXTENSION_NAME.
// - while a dictation runs, it takes Esc from the other apps when the app asks for it
//   with CancelKey, and reports each press with CancelKeyPressed. GNOME stores exactly
//   the shortcuts a portal session binds, so a second session just for Esc would make
//   it forget the app's hotkeys.
// It only talks to the current owner of com.typewhisper.TypeWhisper.

import Atk from 'gi://Atk';
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import * as Config from 'resource:///org/gnome/shell/misc/config.js';
import * as Animation from 'resource:///org/gnome/shell/ui/animation.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const APP_NAME = 'com.typewhisper.TypeWhisper';
const APP_PATH = '/com/typewhisper/TypeWhisper';
const SHELL_IFACE = 'com.typewhisper.TypeWhisper.Shell';
const PROTOCOL_VERSION = 1;
// Owned while the extension shows the status menu, so that the app shows no tray icon.
const EXTENSION_NAME = 'com.typewhisper.TypeWhisper.ShellExtension';
// What the app may ask of this extension beyond the first version of the protocol.
const FEATURES = ['cancel-key'];

// Distance from the bottom of the work area, and the pulse of the recording dot.
const EDGE_INSET = 20;
const PULSE_MS = 1000;
const STATES = ['recording', 'processing', 'inserting', 'copied', 'error', 'cancelled'];
const ICONS = {
    inserting: 'object-select-symbolic',
    copied: 'edit-copy-symbolic',
    error: 'dialog-error-symbolic',
    cancelled: 'window-close-symbolic',
};

// The waveform of the input level, ported from the macOS app's
// AudioWaveformBarModel, as the app's overlay for other desktops is.
const BAR_COUNT = 5;
const BAR_WIDTH = 3;
const BAR_SPACING = 2;
const MAX_HEIGHT = 16;
const ATTACK = 0.04;
const RELEASE = 0.16;
const BOUNCE_INTERVAL = 0.06;
const BOUNCE_HEIGHT = 0.85;
// At the start, while the level stays this low, one bar bounces instead.
const BOUNCE_SECONDS = 0.5;
const BOUNCE_LEVEL = 0.05;
const FRAME_MS = 16;

// The app that a menu entry's activation token names. GNOME 50 and later need none.
// Mutter 48.0 to 48.6 and 49.0 crash on a token without one while Xwayland runs
// (mutter!4705), so GNOME 48 and 49 get a stand-in for TypeWhisper.
function tokenApp() {
    if (parseInt(Config.PACKAGE_VERSION, 10) >= 50)
        return null;
    return Gio.AppInfo.create_from_commandline('typewhisper', 'TypeWhisper',
        Gio.AppInfoCreateFlags.NONE);
}

// Bars near the center reach higher than the outer ones.
function barShape(index) {
    const position = (index + 0.5) / BAR_COUNT;
    return 0.55 + 0.45 * Math.sin(Math.PI * position);
}

// A slow oscillation with a different rate per bar, in 0.6..1.
function barDrift(index, now) {
    const rate = 2.2 + 0.65 * index;
    return 0.8 + 0.2 * Math.sin(now * rate + index * 2.1);
}

// The IDs and types of the entries, nested like the menu. While it stays the same,
// a new state of the menu changes the entries in place, so an open menu stays as it is.
function menuShape(items) {
    return JSON.stringify(items.map(entry => [entry.id, entry.type, menuShape(entry.items ?? [])]));
}

// Heights from 0 to 1 that follow the level with attack and release smoothing,
// so that they do not jump between the 30 level updates a second.
class BarModel {
    constructor() {
        this.heights = new Array(BAR_COUNT).fill(0);
        this._lastTick = null;
    }

    advance(now, level, bounce, animate) {
        const elapsed = this._lastTick === null
            ? 1 / 60 : Math.min(0.1, Math.max(0.001, now - this._lastTick));
        this._lastTick = now;
        level = Math.min(1, Math.max(0, level));
        const bouncingBar = Math.floor(now / BOUNCE_INTERVAL) % BAR_COUNT;
        for (let index = 0; index < BAR_COUNT; index++) {
            if (!animate) {
                this.heights[index] = level * barShape(index);
                continue;
            }
            const target = bounce
                ? (index === bouncingBar ? BOUNCE_HEIGHT : 0)
                : level * barShape(index) * barDrift(index, now);
            const timeConstant = target > this.heights[index] ? ATTACK : RELEASE;
            this.heights[index] += (target - this.heights[index]) * (1 - Math.exp(-elapsed / timeConstant));
        }
    }
}

export default class TypeWhisperExtension extends Extension {
    enable() {
        this._appOwner = null;
        this._timerId = 0;
        this._frameId = 0;
        this._recordingSince = 0;
        this._level = 0;
        this._bars = new BarModel();
        this._state = 'idle';
        this._text = '';
        this._warning = '';
        this._cancelAction = Meta.KeyBindingAction.NONE;
        this._announcedTo = null;

        // Left: what is happening (dot, spinner or icon) and, while recording,
        // the elapsed time. Right: the step the app names while it works.
        this._indicator = new St.BoxLayout({
            style_class: 'tw-indicator',
            visible: false,
            accessible_role: Atk.Role.NOTIFICATION,
        });
        this._dot = new St.Widget({style_class: 'tw-dot', y_align: Clutter.ActorAlign.CENTER});
        this._spinner = new Animation.Spinner(16);
        this._spinner.y_align = Clutter.ActorAlign.CENTER;
        this._spinner.play();
        this._icon = new St.Icon({style_class: 'tw-icon', y_align: Clutter.ActorAlign.CENTER});
        this._timer = new St.Label({style_class: 'tw-timer', y_align: Clutter.ActorAlign.CENTER});
        this._message = new St.Label({
            style_class: 'tw-message',
            y_align: Clutter.ActorAlign.CENTER,
            x_expand: true,
        });
        this._spacer = new St.Widget({x_expand: true});
        this._phase = new St.Label({style_class: 'tw-phase', y_align: Clutter.ActorAlign.CENTER});
        // Decoration: the pill's name already says that it records.
        this._waveform = new St.DrawingArea({
            style_class: 'tw-waveform',
            y_align: Clutter.ActorAlign.CENTER,
            accessible_role: Atk.Role.INVALID,
        });
        this._waveform.connect('repaint', area => this._drawBars(area));
        for (const child of [this._dot, this._spinner, this._icon, this._timer, this._message,
            this._spacer, this._phase, this._waveform])
            this._indicator.add_child(child);
        // Top chrome stays above normal windows, like the shell's own OSDs.
        Main.layoutManager.addTopChrome(this._indicator);

        this._menuButton = null;
        this._menuIcon = null;
        this._menuEntries = new Map();
        this._menuShape = '';
        this._pendingMenu = null;
        this._nameId = Gio.bus_own_name(Gio.BusType.SESSION, EXTENSION_NAME,
            Gio.BusNameOwnerFlags.NONE, null, null, null);

        this._watchId = Gio.bus_watch_name(Gio.BusType.SESSION, APP_NAME,
            Gio.BusNameWatcherFlags.NONE,
            (_c, _name, owner) => {
                this._appOwner = owner;
                this._reportFocus();
                this._fetchMenu();
                this._announceFeatures();
            },
            () => {
                this._appOwner = null;
                this._announcedTo = null;
                this._setCancelKey(false);
                this._setState('idle', '');
                this._removeMenu();
            });

        this._menuSub = Gio.DBus.session.signal_subscribe(APP_NAME, SHELL_IFACE, 'MenuChanged',
            APP_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => {
                const [version, menu] = params.deep_unpack();
                if (version !== PROTOCOL_VERSION)
                    return;
                this._showMenu(menu);
                // An app that was still starting missed the first announcement and focus
                // report; it sends the menu once it is ready.
                this._announceFeatures();
                this._reportFocus();
            });

        this._cancelKeySub = Gio.DBus.session.signal_subscribe(APP_NAME, SHELL_IFACE, 'CancelKey',
            APP_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => {
                const [version, taken] = params.deep_unpack();
                if (version === PROTOCOL_VERSION)
                    this._setCancelKey(taken);
            });

        this._warningSub = Gio.DBus.session.signal_subscribe(APP_NAME, SHELL_IFACE, 'Warning',
            APP_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => {
                const [version, text] = params.deep_unpack();
                if (version === PROTOCOL_VERSION)
                    this._setWarning(text);
            });

        // Passing the well-known name as sender makes GDBus accept only signals
        // from its current owner.
        this._stateSub = Gio.DBus.session.signal_subscribe(APP_NAME, SHELL_IFACE, 'StateChanged',
            APP_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => {
                const [version, state, text] = params.deep_unpack();
                if (version === PROTOCOL_VERSION)
                    this._setState(state, text);
            });

        this._levelSub = Gio.DBus.session.signal_subscribe(APP_NAME, SHELL_IFACE, 'Level',
            APP_PATH, null, Gio.DBusSignalFlags.NONE,
            (_c, _sender, _path, _iface, _signal, params) => {
                const [version, level] = params.deep_unpack();
                if (version !== PROTOCOL_VERSION)
                    return;
                this._level = level;
                // Without the frame timer, each update moves the bars; it also
                // starts the timer when animations were switched back on.
                if (!this._frameId && this._waveform.visible)
                    this._tickBars();
            });

        this._focusId = global.display.connect('notify::focus-window', () => this._reportFocus());
        this._acceleratorId = global.display.connect('accelerator-activated', (_d, action) => {
            if (action !== Meta.KeyBindingAction.NONE && action === this._cancelAction)
                this._reportCancelKey();
        });
    }

    disable() {
        this._setCancelKey(false);
        global.display.disconnect(this._acceleratorId);
        global.display.disconnect(this._focusId);
        Gio.DBus.session.signal_unsubscribe(this._stateSub);
        Gio.DBus.session.signal_unsubscribe(this._levelSub);
        Gio.DBus.session.signal_unsubscribe(this._menuSub);
        Gio.DBus.session.signal_unsubscribe(this._cancelKeySub);
        Gio.DBus.session.signal_unsubscribe(this._warningSub);
        Gio.bus_unwatch_name(this._watchId);
        Gio.bus_unown_name(this._nameId);
        this._removeMenu();
        this._menuEntries = null;
        this._stopTimer();
        this._indicator.destroy();
        this._indicator = null;
        this._dot = null;
        this._spinner = null;
        this._icon = null;
        this._timer = null;
        this._message = null;
        this._spacer = null;
        this._phase = null;
        this._waveform = null;
        this._bars = null;
        this._appOwner = null;
    }

    _setState(state, text) {
        this._stopTimer();
        this._dot.remove_all_transitions();
        // A new state ends a warning; the app sends it again if it lasts.
        this._warning = '';
        this._state = state;
        this._text = text;
        if (state === 'idle') {
            this._indicator.hide();
            return;
        }
        this._timer.text = '0:00';
        this._layout();
        this._indicator.show();
        this._place();

        // The pulse only runs on a mapped actor, so it starts after show().
        if (state === 'recording') {
            this._startTimer();
            this._startBars();
        }
    }

    // A text in place of the waveform or the step, such as the one after the first of
    // two Esc presses. Empty text shows them again.
    _setWarning(text) {
        this._warning = text;
        if (!this._indicator.visible)
            return;
        this._layout();
        this._place();
    }

    _layout() {
        // A state from a newer app shows its text, like a step of processing.
        const state = STATES.includes(this._state) ? this._state : 'processing';
        const recording = state === 'recording';
        const working = state === 'processing';
        const warned = this._warning !== '' && (recording || working);
        const text = warned ? this._warning : this._text;
        const message = state === 'copied' || state === 'error' || state === 'cancelled' ||
            (warned && recording);

        this._indicator.style_class = `tw-indicator tw-state-${state}`;
        this._indicator.accessible_name = text;
        this._dot.visible = recording;
        this._spinner.visible = working;
        this._icon.visible = state in ICONS;
        this._icon.icon_name = ICONS[state] ?? '';
        this._icon.style_class = `tw-icon tw-${state}`;
        this._timer.visible = recording;
        this._message.visible = message;
        this._message.text = text;
        this._spacer.visible = !message;
        this._phase.visible = working;
        this._phase.text = text;
        this._waveform.visible = recording && !warned;
    }

    _place() {
        const monitor = Main.layoutManager.primaryMonitor;
        const area = Main.layoutManager.getWorkAreaForMonitor(monitor.index);
        const [, natWidth] = this._indicator.get_preferred_width(-1);
        const [, natHeight] = this._indicator.get_preferred_height(natWidth);
        this._indicator.set_position(
            area.x + Math.floor((area.width - natWidth) / 2),
            area.y + area.height - natHeight - EDGE_INSET);
    }

    // Takes Esc from the other apps, or gives it back. Only in normal use: in the
    // overview, in menus and on the lock screen, Esc keeps its meaning.
    _setCancelKey(taken) {
        const none = Meta.KeyBindingAction.NONE;
        if (taken && this._cancelAction === none) {
            // A held key repeats, which would count as a second press.
            const action = global.display.grab_accelerator('Escape',
                Meta.KeyBindingFlags.IGNORE_AUTOREPEAT);
            if (action === none)
                return;
            Main.wm.allowKeybinding(Meta.external_binding_name_for_action(action),
                Shell.ActionMode.NORMAL);
            this._cancelAction = action;
        } else if (!taken && this._cancelAction !== none) {
            const action = this._cancelAction;
            this._cancelAction = none;
            global.display.ungrab_accelerator(action);
            Main.wm.allowKeybinding(Meta.external_binding_name_for_action(action),
                Shell.ActionMode.NONE);
        }
    }

    _reportCancelKey() {
        if (!this._appOwner)
            return;
        Gio.DBus.session.call(this._appOwner, APP_PATH, SHELL_IFACE, 'CancelKeyPressed',
            new GLib.Variant('(u)', [PROTOCOL_VERSION]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
            (connection, result) => {
                try {
                    connection.call_finish(result);
                } catch {
                    // The app may have quit meanwhile.
                }
            });
    }

    // Tells the app once what this extension can do. An app that does not know the
    // method yet, or is still starting, answers with an error.
    _announceFeatures() {
        const owner = this._appOwner;
        if (!owner || this._announcedTo === owner)
            return;
        this._announcedTo = owner;
        Gio.DBus.session.call(owner, APP_PATH, SHELL_IFACE, 'Features',
            new GLib.Variant('(uas)', [PROTOCOL_VERSION, FEATURES]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
            (connection, result) => {
                try {
                    connection.call_finish(result);
                } catch {
                    // Tried again with the app's next menu.
                    if (this._announcedTo === owner)
                        this._announcedTo = null;
                }
            });
    }

    _startTimer() {
        this._recordingSince = GLib.get_monotonic_time();
        this._updateTimer();
        this._timerId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
            this._updateTimer();
            return GLib.SOURCE_CONTINUE;
        });

        this._dot.opacity = 255;
        if (St.Settings.get().enable_animations) {
            this._dot.ease({
                opacity: 140,
                duration: PULSE_MS,
                mode: Clutter.AnimationMode.EASE_IN_OUT_QUAD,
                repeatCount: -1,
                autoReverse: true,
            });
        }
    }

    _stopTimer() {
        if (this._timerId) {
            GLib.source_remove(this._timerId);
            this._timerId = 0;
        }
        if (this._frameId) {
            GLib.source_remove(this._frameId);
            this._frameId = 0;
        }
    }

    _startBars() {
        this._level = 0;
        this._bars = new BarModel();
        this._tickBars();
    }

    // Moves and redraws the bars. With animations on, a frame timer keeps them
    // moving; it stops as soon as animations are switched off, and the bars
    // then follow each level update directly.
    _tickBars() {
        const animate = St.Settings.get().enable_animations;
        this._advanceBars(animate);
        this._waveform.queue_repaint();
        if (!animate || this._frameId)
            return;
        this._frameId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, FRAME_MS, () => {
            const stillAnimated = St.Settings.get().enable_animations;
            this._advanceBars(stillAnimated);
            this._waveform.queue_repaint();
            if (stillAnimated)
                return GLib.SOURCE_CONTINUE;
            this._frameId = 0;
            return GLib.SOURCE_REMOVE;
        });
    }

    _advanceBars(animate) {
        const now = GLib.get_monotonic_time() / 1000000;
        const recordingFor = now - this._recordingSince / 1000000;
        const bounce = recordingFor < BOUNCE_SECONDS && this._level < BOUNCE_LEVEL;
        this._bars.advance(now, this._level, bounce, animate);
    }

    // Rounded white bars, centered vertically, as in the macOS app.
    _drawBars(area) {
        const cr = area.get_context();
        const [, height] = area.get_surface_size();
        const radius = BAR_WIDTH / 2;
        cr.setSourceRGBA(1, 1, 1, 0.9);
        this._bars.heights.forEach((bar, index) => {
            const barHeight = BAR_WIDTH + (MAX_HEIGHT - BAR_WIDTH) * Math.min(1, Math.max(0, bar));
            const x = index * (BAR_WIDTH + BAR_SPACING);
            const y = (height - barHeight) / 2;
            cr.newSubPath();
            cr.arc(x + radius, y + radius, radius, Math.PI, 0);
            cr.arc(x + radius, y + barHeight - radius, radius, 0, Math.PI);
            cr.closePath();
        });
        cr.fill();
        cr.$dispose();
    }

    _updateTimer() {
        const seconds = Math.floor((GLib.get_monotonic_time() - this._recordingSince) / 1000000);
        const text = `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
        if (this._timer.text !== text)
            this._timer.text = text;
    }

    _fetchMenu() {
        const owner = this._appOwner;
        Gio.DBus.session.call(owner, APP_PATH, SHELL_IFACE, 'GetMenu',
            new GLib.Variant('(u)', [PROTOCOL_VERSION]), new GLib.VariantType('(s)'),
            Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
            (connection, result) => {
                let menu;
                try {
                    [menu] = connection.call_finish(result).deep_unpack();
                } catch {
                    // An older app has no menu. One that is just starting sends
                    // MenuChanged once it is ready.
                    return;
                }
                if (owner === this._appOwner)
                    this._showMenu(menu);
            });
    }

    // Adds the button on the first menu and shows the menu's new state.
    //
    // A closed menu takes the new state only when it opens again. Changing an entry
    // of a hidden menu, such as locking the one just clicked, makes it take the
    // keyboard focus from the window, and typing and pasting there stop working.
    _showMenu(json) {
        let menu;
        try {
            menu = JSON.parse(json);
        } catch {
            return;
        }
        if (!this._menuEntries || !Array.isArray(menu.items))
            return;
        if (!this._menuButton) {
            this._menuButton = new PanelMenu.Button(0.0, 'TypeWhisper');
            this._menuIcon = new St.Icon({
                gicon: Gio.icon_new_for_string(`${this.path}/icons/typewhisper-symbolic.svg`),
                style_class: 'system-status-icon',
            });
            this._menuButton.add_child(this._menuIcon);
            this._menuButton.menu.connect('open-state-changed', (_menu, open) => {
                if (open && this._pendingMenu) {
                    this._applyMenu(this._pendingMenu);
                    this._pendingMenu = null;
                }
            });
            Main.panel.addToStatusArea(this.uuid, this._menuButton);
        }
        // Red while a dictation records, as the tray icon on other desktops.
        if (menu.recording)
            this._menuIcon.add_style_class_name('tw-recording');
        else
            this._menuIcon.remove_style_class_name('tw-recording');

        // An empty menu does not open, so the first state goes in at once.
        if (this._menuButton.menu.isOpen || this._menuEntries.size === 0) {
            this._pendingMenu = null;
            this._applyMenu(menu);
        } else {
            this._pendingMenu = menu;
        }
    }

    _applyMenu(menu) {
        const shape = menuShape(menu.items);
        if (shape !== this._menuShape) {
            this._menuShape = shape;
            this._menuEntries.clear();
            this._menuButton.menu.removeAll();
            this._addMenuItems(this._menuButton.menu, menu.items);
        } else {
            this._updateMenuItems(menu.items);
        }
    }

    _addMenuItems(menu, entries) {
        for (const entry of entries) {
            let item;
            if (entry.type === 'separator') {
                item = new PopupMenu.PopupSeparatorMenuItem();
            } else if (entry.type === 'info') {
                item = new PopupMenu.PopupMenuItem(entry.label ?? '', {reactive: false});
            } else if (entry.type === 'submenu') {
                item = new PopupMenu.PopupSubMenuMenuItem(entry.label ?? '');
                this._addMenuItems(item.menu, entry.items ?? []);
            } else {
                // An action or a choice; a newer app's types count as actions.
                item = new PopupMenu.PopupMenuItem(entry.label ?? '');
                item.connect('activate', () => this._activateMenuItem(entry.id));
            }
            this._menuEntries.set(entry.id, {item, entry});
            this._updateMenuItem(item, entry);
            menu.addMenuItem(item);
        }
    }

    _updateMenuItems(entries) {
        for (const entry of entries) {
            const known = this._menuEntries.get(entry.id);
            if (!known)
                continue;
            known.entry = entry;
            this._updateMenuItem(known.item, entry);
            this._updateMenuItems(entry.items ?? []);
        }
    }

    _updateMenuItem(item, entry) {
        if (entry.type === 'separator')
            return;
        item.label.text = entry.label ?? '';
        if (entry.type === 'info')
            return;
        item.setSensitive(entry.enabled !== false);
        if (entry.type === 'submenu' && entry.enabled === false)
            item.menu.close();
        if (entry.type === 'choice')
            item.setOrnament(entry.selected ? PopupMenu.Ornament.DOT : PopupMenu.Ornament.NO_DOT);
    }

    _activateMenuItem(id) {
        const entry = this._menuEntries?.get(id)?.entry;
        const platformData = {};
        // On Wayland, a window takes the focus only with a token from the shell.
        if (entry?.window) {
            const context = global.create_app_launch_context(global.get_current_time(), -1);
            platformData['activation-token'] =
                new GLib.Variant('s', context.get_startup_notify_id(tokenApp(), []));
        }
        Gio.DBus.session.call(APP_NAME, APP_PATH, SHELL_IFACE, 'ActivateMenuItem',
            new GLib.Variant('(usa{sv})', [PROTOCOL_VERSION, id, platformData]), null,
            Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
            (connection, result) => {
                try {
                    connection.call_finish(result);
                } catch {
                    // The app may have quit meanwhile.
                }
            });
    }

    _removeMenu() {
        this._menuButton?.destroy();
        this._menuButton = null;
        this._menuIcon = null;
        this._menuEntries?.clear();
        this._menuShape = '';
        this._pendingMenu = null;
    }

    // The window's stable sequence number tells apart two windows of one app with
    // the same title, and no other window gets it while the shell runs. An app that
    // does not know FocusChangedWithId gets FocusChanged instead.
    _reportFocus() {
        const owner = this._appOwner;
        if (!owner)
            return;
        const window = global.display.focus_window;
        const app = window ? Shell.WindowTracker.get_default().get_window_app(window) : null;
        const appId = app?.get_id() ?? window?.get_wm_class() ?? '';
        const title = window?.get_title() ?? '';
        const windowId = window ? String(window.get_stable_sequence()) : '';
        const report = (method, params, failed) => {
            Gio.DBus.session.call(owner, APP_PATH, SHELL_IFACE, method, params, null,
                Gio.DBusCallFlags.NO_AUTO_START, 1000, null,
                (connection, result) => {
                    try {
                        connection.call_finish(result);
                    } catch {
                        // The app may have quit meanwhile, or not know the method.
                        failed?.();
                    }
                });
        };
        report('FocusChangedWithId',
            new GLib.Variant('(usss)', [PROTOCOL_VERSION, appId, title, windowId]),
            () => report('FocusChanged', new GLib.Variant('(uss)', [PROTOCOL_VERSION, appId, title])));
    }
}
