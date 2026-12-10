import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE_XML = `
<node>
  <interface name="org.praxis.FreeFlowPill">
    <method name="SetState">
      <arg type="s" direction="in" name="state"/>
      <arg type="s" direction="in" name="detail"/>
    </method>
  </interface>
</node>`;

export default class FreeFlowPillExtension extends Extension {
    enable() {
        this._state = 'idle';
        this._animId = 0;
        this._phase = 0;

        this._pill = new St.BoxLayout({
            style_class: 'freeflow-pill',
            vertical: false,
            x_align: Clutter.ActorAlign.CENTER,
            y_align: Clutter.ActorAlign.CENTER,
            reactive: true,
        });

        this._cancelBtn = new St.Button({
            style_class: 'freeflow-btn-cancel',
            label: '✕',
            can_focus: false,
        });
        this._cancelBtn.connect('clicked', () => this._sendAction('cancel'));

        this._waveBox = new St.BoxLayout({
            style_class: 'freeflow-wave-box',
            vertical: false,
            y_align: Clutter.ActorAlign.CENTER,
        });
        this._bars = [];
        for (let i = 0; i < 10; i++) {
            const bar = new St.Widget({
                style_class: 'freeflow-bar',
                width: 3,
                height: 6,
                y_align: Clutter.ActorAlign.CENTER,
            });
            this._bars.push(bar);
            this._waveBox.add_child(bar);
        }

        this._statusLabel = new St.Label({
            style_class: 'freeflow-status-label',
            text: 'Transcribing...',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });

        this._finishBtn = new St.Button({
            style_class: 'freeflow-btn-finish',
            label: '✓',
            can_focus: false,
        });
        this._finishBtn.connect('clicked', () => this._sendAction('finish'));

        this._pill.add_child(this._cancelBtn);
        this._pill.add_child(this._waveBox);
        this._pill.add_child(this._statusLabel);
        this._pill.add_child(this._finishBtn);
        this._pill.hide();

        Main.layoutManager.addChrome(this._pill, {
            affectsInputRegion: true,
            trackFullscreen: true,
        });

        this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE_XML, this);
        this._dbus.export(Gio.DBus.session, '/org/praxis/FreeFlowPill');
    }

    disable() {
        this._stopAnim();
        if (this._dbus) {
            this._dbus.unexport();
            this._dbus = null;
        }
        if (this._pill) {
            Main.layoutManager.removeChrome(this._pill);
            this._pill.destroy();
            this._pill = null;
        }
    }

    _sendAction(cmd) {
        try {
            const runtimeDir = GLib.get_user_runtime_dir();
            const addr = Gio.UnixSocketAddress.new(`${runtimeDir}/freeflow-linux.sock`);
            const client = new Gio.SocketClient();
            const conn = client.connect(addr, null);
            const out = conn.get_output_stream();
            out.write_all(`${cmd}\n`, null);
            conn.close(null);
        } catch (e) {
            log(`[freeflow-pill] socket send failed: ${e}`);
        }
    }

    _stopAnim() {
        if (this._animId) {
            GLib.source_remove(this._animId);
            this._animId = 0;
        }
    }

    _positionPill() {
        if (!this._pill)
            return;
        const [px, py] = global.get_pointer();
        const monitors = Main.layoutManager.monitors;
        let mon = Main.layoutManager.primaryMonitor;
        for (const m of monitors) {
            if (px >= m.x && px < m.x + m.width && py >= m.y && py < m.y + m.height) {
                mon = m;
                break;
            }
        }
        const [, natW] = this._pill.get_preferred_width(-1);
        const [, natH] = this._pill.get_preferred_height(-1);
        const w = Math.max(natW, 160);
        const h = Math.max(natH, 40);
        const x = Math.round(mon.x + (mon.width - w) / 2);
        const y = Math.round(mon.y + mon.height - h - 28);
        this._pill.set_position(x, y);
    }

    SetState(state, _detail) {
        this._state = state;
        this._stopAnim();

        if (state === 'recording') {
            this._cancelBtn.show();
            this._finishBtn.show();
            this._waveBox.show();
            this._statusLabel.hide();
            this._pill.show();
            this._positionPill();
            this._animId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 70, () => {
                if (this._state !== 'recording' || !this._pill)
                    return GLib.SOURCE_REMOVE;
                this._phase += 0.45;
                for (let i = 0; i < this._bars.length; i++) {
                    const wave = Math.sin(this._phase + i * 0.65) * 0.5 + 0.5;
                    const centerBias = 1.0 - Math.abs(i - 4.5) / 5.5;
                    const h = Math.round(5 + wave * (14 * centerBias + 5));
                    this._bars[i].set_height(h);
                }
                return GLib.SOURCE_CONTINUE;
            });
        } else if (state === 'transcribing') {
            this._cancelBtn.hide();
            this._finishBtn.hide();
            this._waveBox.hide();
            this._statusLabel.set_text('Transcribing...');
            this._statusLabel.show();
            this._pill.show();
            this._positionPill();
        } else {
            this._pill.hide();
        }
    }
}
