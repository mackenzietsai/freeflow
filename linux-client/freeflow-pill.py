#!/usr/bin/env python3
"""macOS-style bottom floating pill overlay for FreeFlow Linux."""
import math
import os
import socket
import threading
import gi

os.environ["GDK_BACKEND"] = "x11"
gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

RUNTIME_DIR = os.environ.get("XDG_RUNTIME_DIR", "/tmp")
UI_SOCK = os.path.join(RUNTIME_DIR, "freeflow-pill-ui.sock")
CMD_SOCK = os.path.join(RUNTIME_DIR, "freeflow-linux.sock")

PILL_W = 168
PILL_H = 42


def send_cmd(cmd: str) -> None:
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(0.5)
            s.connect(CMD_SOCK)
            s.sendall((cmd + "\n").encode("utf-8"))
    except OSError:
        pass


class FreeFlowPill(Gtk.Window):
    def __init__(self) -> None:
        super().__init__(type=Gtk.WindowType.POPUP)
        self.set_app_paintable(True)
        self.set_decorated(False)
        self.set_accept_focus(False)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_skip_pager_hint(True)
        self.set_default_size(PILL_W, PILL_H)

        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        if visual is not None:
            self.set_visual(visual)

        self.state = "idle"
        self.phase = 0.0
        self.anim_id = 0

        self.area = Gtk.DrawingArea()
        self.area.set_size_request(PILL_W, PILL_H)
        self.area.add_events(Gdk.EventMask.BUTTON_PRESS_MASK)
        self.area.connect("draw", self.on_draw)
        self.area.connect("button-press-event", self.on_click)
        self.add(self.area)

    def position_bottom_center(self) -> None:
        display = Gdk.Display.get_default()
        if display is None:
            return
        seat = display.get_default_seat()
        mon = display.get_primary_monitor()
        if seat is not None and seat.get_pointer() is not None:
            _, px, py = seat.get_pointer().get_position()
            m = display.get_monitor_at_point(px, py)
            if m is not None:
                mon = m
        if mon is None:
            return
        geo = mon.get_geometry()
        x = geo.x + (geo.width - PILL_W) // 2
        y = geo.y + geo.height - PILL_H - 28
        self.move(x, y)

    def set_state(self, new_state: str) -> bool:
        self.state = new_state
        if self.anim_id:
            GLib.source_remove(self.anim_id)
            self.anim_id = 0

        if new_state == "recording":
            self.position_bottom_center()
            self.show_all()
            self.anim_id = GLib.timeout_add(60, self.on_tick)
        elif new_state == "transcribing":
            self.position_bottom_center()
            self.show_all()
            self.area.queue_draw()
        else:
            self.hide()
        return False

    def on_tick(self) -> bool:
        if self.state != "recording":
            self.anim_id = 0
            return False
        self.phase += 0.45
        self.area.queue_draw()
        return True

    def on_click(self, _widget, event) -> bool:
        if self.state != "recording":
            return False
        if event.x <= 40:
            send_cmd("cancel")
        elif event.x >= PILL_W - 40:
            send_cmd("finish")
        return True

    def on_draw(self, _widget, cr) -> bool:
        cr.set_operator(1)  # CLEAR
        cr.paint()
        cr.set_operator(2)  # OVER

        r = PILL_H / 2.0
        w, h = float(PILL_W), float(PILL_H)

        # Rounded pill background
        cr.new_sub_path()
        cr.arc(w - r, r, r - 1, -math.pi / 2, math.pi / 2)
        cr.arc(r, r, r - 1, math.pi / 2, 3 * math.pi / 2)
        cr.close_path()
        cr.set_source_rgba(0.06, 0.06, 0.07, 0.94)
        cr.fill_preserve()
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.16)
        cr.set_line_width(1.0)
        cr.stroke()

        if self.state == "transcribing":
            cr.set_source_rgba(0.96, 0.96, 0.98, 0.95)
            cr.select_font_face("Sans", 0, 1)
            cr.set_font_size(12.5)
            ext = cr.text_extents("Transcribing...")
            cr.move_to((w - ext.width) / 2.0, (h + ext.height) / 2.0 - 1.0)
            cr.show_text("Transcribing...")
            return True

        # Left cancel circle (X)
        cx_l, cy = 21.0, h / 2.0
        cr.arc(cx_l, cy, 13.0, 0, 2 * math.pi)
        cr.set_source_rgba(0.35, 0.34, 0.31, 0.88)
        cr.fill()
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95)
        cr.set_line_width(2.0)
        cr.move_to(cx_l - 4, cy - 4)
        cr.line_to(cx_l + 4, cy + 4)
        cr.move_to(cx_l + 4, cy - 4)
        cr.line_to(cx_l - 4, cy + 4)
        cr.stroke()

        # Center waveform bars (10 bars)
        n_bars = 10
        bar_w = 3.0
        gap = 4.0
        total_w = n_bars * bar_w + (n_bars - 1) * gap
        start_x = (w - total_w) / 2.0
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.96)
        for i in range(n_bars):
            wave = math.sin(self.phase + i * 0.65) * 0.5 + 0.5
            center_bias = 1.0 - abs(i - 4.5) / 5.5
            bh = 5.0 + wave * (14.0 * center_bias + 5.0)
            bx = start_x + i * (bar_w + gap)
            by = (h - bh) / 2.0
            cr.rectangle(bx, by, bar_w, bh)
            cr.fill()

        # Right finish circle (checkmark)
        cx_r = w - 21.0
        cr.arc(cx_r, cy, 13.0, 0, 2 * math.pi)
        cr.set_source_rgba(0.96, 0.96, 0.97, 0.98)
        cr.fill()
        cr.set_source_rgba(0.07, 0.07, 0.09, 1.0)
        cr.set_line_width(2.2)
        cr.move_to(cx_r - 5, cy + 0.5)
        cr.line_to(cx_r - 1.5, cy + 4.0)
        cr.line_to(cx_r + 5.0, cy - 3.5)
        cr.stroke()
        return True


def socket_thread(pill: FreeFlowPill) -> None:
    try:
        os.unlink(UI_SOCK)
    except OSError:
        pass
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(UI_SOCK)
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            data = conn.recv(128).decode("utf-8", errors="ignore").strip()
            if data:
                GLib.idle_add(pill.set_state, data)


if __name__ == "__main__":
    pill = FreeFlowPill()
    t = threading.Thread(target=socket_thread, args=(pill,), daemon=True)
    t.start()
    Gtk.main()
