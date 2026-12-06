import sys
import os
import json
import socket
import threading
import subprocess
import webbrowser

from PyQt6.QtWidgets import (
    QApplication,
    QMainWindow,
    QWidget,
    QVBoxLayout,
    QHBoxLayout,
    QGridLayout,
    QTabWidget,
    QLabel,
    QPushButton,
    QLineEdit,
    QTextEdit,
    QTableWidget,
    QTableWidgetItem,
    QHeaderView,
    QGroupBox,
    QFormLayout,
    QSpinBox,
    QDoubleSpinBox,
    QComboBox,
    QCheckBox,
    QMessageBox,
)
from PyQt6.QtCore import Qt, QTimer, QObject, QRunnable, QThreadPool, pyqtSignal


DARK_STYLE = """
QMainWindow, QWidget {
    background-color: #0b1120;
    color: #dbe5f4;
    font-family: 'Segoe UI', sans-serif;
    font-size: 13px;
}
QLabel { color: #dbe5f4; }
QTabWidget::pane {
    border: 1px solid #26344a;
    background-color: #101827;
    border-radius: 9px;
}
QTabBar::tab {
    background-color: #0b1120;
    color: #8292aa;
    padding: 10px 17px;
    border: 1px solid #26344a;
    border-bottom: none;
    border-top-left-radius: 8px;
    border-top-right-radius: 8px;
}
QTabBar::tab:selected {
    background-color: #101827;
    color: #67e8f9;
    font-weight: bold;
}
QGroupBox {
    border: 1px solid #26344a;
    border-radius: 10px;
    margin-top: 10px;
    padding: 14px 10px 10px 10px;
    font-weight: bold;
    color: #67e8f9;
}
QGroupBox::title {
    subcontrol-origin: margin;
    left: 10px;
    padding: 0 5px;
}
QPushButton {
    background-color: #0e7490;
    color: white;
    border: 1px solid #0891b2;
    padding: 8px 15px;
    border-radius: 7px;
    font-weight: bold;
}
QPushButton:hover {
    background-color: #155e75;
}
QPushButton:disabled { background-color: #26344a; color: #8292aa; border-color: #26344a; }
QPushButton#danger {
    background-color: #991b1b;
    border-color: #b91c1c;
}
QPushButton#danger:hover {
    background-color: #b91c1c;
}
QLineEdit, QTextEdit, QSpinBox, QDoubleSpinBox, QComboBox {
    background-color: #0a1220;
    color: #edf4ff;
    border: 1px solid #30415b;
    border-radius: 7px;
    padding: 7px;
}
QTableWidget {
    background-color: #0a1220;
    alternate-background-color: #101a2b;
    gridline-color: #1d2b40;
    border: 1px solid #26344a;
    border-radius: 8px;
    selection-background-color: #164e63;
    selection-color: #ecfeff;
}
QHeaderView::section {
    background-color: #172338;
    color: #9fb3cc;
    padding: 9px 7px;
    border: none;
    font-weight: bold;
}
QScrollBar:vertical { background: #101827; width: 10px; margin: 2px; }
QScrollBar::handle:vertical { background: #30415b; min-height: 24px; border-radius: 5px; }
QScrollBar::add-line:vertical, QScrollBar::sub-line:vertical { height: 0px; }
"""


class KernelBridge:
    def __init__(self, host="127.0.0.1", port=19090):
        self.host = os.environ.get("KERNEL_TCP_HOST", host)
        self.port = int(os.environ.get("KERNEL_TCP_PORT", str(port)))
        self.lock = threading.Lock()
        self.sock = None
        self.file = None
        self._backend_process = None
        self.connect()

    def connect(self):
        try:
            if self.sock:
                self.sock.close()
            self.sock = socket.create_connection((self.host, self.port), timeout=0.75)
            self.sock.settimeout(2.0)
            self.file = self.sock.makefile("rw", encoding="utf-8", buffering=1)
            return True
        except Exception:
            self.sock = None
            self.file = None
            return False

    def ensure_backend_running(self):
        if self.connect():
            return True

        candidates = [
            os.path.join(os.getcwd(), "target", "release", "mfep_sys.exe"),
            os.path.join(os.getcwd(), "target", "debug", "mfep_sys.exe"),
            os.path.join(os.getcwd(), "mfep_sys.exe"),
            os.path.join(os.path.dirname(sys.executable), "mfep_sys.exe"),
        ]
        for candidate in candidates:
            if not os.path.isfile(candidate):
                continue
            try:
                kwargs = {}
                if os.name == "nt":
                    kwargs["creationflags"] = getattr(
                        subprocess,
                        "CREATE_NO_WINDOW",
                        0x08000000,
                    )
                self._backend_process = subprocess.Popen(
                    [candidate, "--headless"],
                    cwd=os.getcwd(),
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    **kwargs,
                )
                return False
            except Exception:
                continue
        return False

    def send(self, action: str, payload: dict = None) -> dict:
        with self.lock:
            if not self.file and not self.connect():
                return {
                    "status": "error",
                    "data": {"error": f"Kernel offline ({self.host}:{self.port})"},
                }
            try:
                req = json.dumps({"action": action, "payload": payload or {}})
                self.file.write(req + "\n")
                self.file.flush()
                line = self.file.readline()
                if not line:
                    self.file = None
                    return {"status": "error", "data": {"error": "Connection closed"}}
                return json.loads(line)
            except Exception as exc:
                self.file = None
                return {"status": "error", "data": {"error": str(exc)}}


class RequestSignals(QObject):
    finished = pyqtSignal(object)
    display_result = pyqtSignal(object, object, object)


class KernelRequest(QRunnable):
    def __init__(self, bridge, action, payload=None, target_widget=None, on_result=None):
        super().__init__()
        self.bridge = bridge
        self.action = action
        self.payload = payload
        self.target_widget = target_widget
        self.on_result = on_result
        self.signals = RequestSignals()

    def run(self):
        response = self.bridge.send(self.action, self.payload)
        if self.target_widget is None:
            self.signals.finished.emit(response)
        else:
            self.signals.display_result.emit(
                response,
                self.target_widget,
                self.on_result,
            )


class MfepMainWindow(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle("MFEP")
        self.setMinimumSize(980, 620)
        self.resize(1180, 760)
        self.kernel = KernelBridge()
        self.kernel.ensure_backend_running()
        self.request_pool = QThreadPool.globalInstance()
        self.telemetry_inflight = False
        self.update_toast_shown_version = None
        self.update_toast = None
        self.mod_catalog_inflight = False

        central = QWidget()
        self.setCentralWidget(central)
        main_layout = QVBoxLayout(central)
        main_layout.setContentsMargins(10, 8, 10, 10)
        main_layout.setSpacing(8)

        top_bar = QHBoxLayout()
        top_bar.setSpacing(8)
        self.lbl_status = QLabel("STATUS: CONNECTING...")
        self.lbl_status.setStyleSheet("font-weight: bold; color: #f59e0b; font-size: 14px;")
        self.lbl_status.setMinimumWidth(180)
        self.lbl_sys_metrics = QLabel("APP CPU: --% | APP RAM: -- MB | PROCESSES: --")
        self.lbl_sys_metrics.setAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)

        self.btn_update_available = QPushButton("Update Available")
        self.btn_update_available.setVisible(False)
        self.btn_update_available.clicked.connect(self.show_update_prompt)
        btn_reconnect = QPushButton("Reconnect")
        btn_reconnect.clicked.connect(self.reconnect_kernel)
        btn_reload_all = QPushButton("Reload All Mods")
        btn_reload_all.clicked.connect(lambda: self.exec_cmd("kernel_reload"))
        btn_shutdown = QPushButton("Shutdown Kernel")
        btn_shutdown.setObjectName("danger")
        btn_shutdown.clicked.connect(self.shutdown_kernel)

        top_bar.addWidget(self.lbl_status)
        top_bar.addStretch()
        top_bar.addWidget(self.lbl_sys_metrics)
        top_bar.addWidget(self.btn_update_available)
        top_bar.addWidget(btn_reconnect)
        top_bar.addWidget(btn_reload_all)
        top_bar.addWidget(btn_shutdown)
        main_layout.addLayout(top_bar)

        self.tabs = QTabWidget()
        main_layout.addWidget(self.tabs, 1)

        self.init_dashboard_tab()
        self.init_mods_tab()
        self.init_wifi_tab()
        self.init_usb_tab()
        self.init_serial_tab()
        self.init_files_tab()
        self.init_config_tab()
        self.init_plugins_tab()
        self.init_logs_tab()
        self.init_updates_tab()

        self.timer = QTimer(self)
        self.timer.timeout.connect(self.refresh_telemetry)
        self.timer.start(3000)
        self.refresh_telemetry()
        QTimer.singleShot(1800, self.check_for_updates)

    def init_dashboard_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        self.mod_table = QTableWidget(0, 7)
        self.mod_table.setHorizontalHeaderLabels([
            "Module",
            "PID",
            "Local Port",
            "CPU %",
            "RAM (MB)",
            "Threads Limit",
            "BW Limit (KB/s)",
        ])
        self.mod_table.setAlternatingRowColors(True)
        header = self.mod_table.horizontalHeader()
        header.setSectionResizeMode(0, QHeaderView.ResizeMode.ResizeToContents)
        for column in range(1, 7):
            header.setSectionResizeMode(column, QHeaderView.ResizeMode.Stretch)
        layout.addWidget(self.mod_table, 1)

        ctrl_group = QGroupBox("Module Resource Limits & Reboot Control")
        ctrl_layout = QGridLayout(ctrl_group)
        ctrl_layout.setHorizontalSpacing(8)
        ctrl_layout.setVerticalSpacing(8)

        self.cb_target_mod = QComboBox()
        self.cb_target_mod.addItems(["wifi", "usb", "serial", "files", "connector", "net_diag"])
        self.sp_ram = QDoubleSpinBox()
        self.sp_ram.setRange(4.0, 4096.0)
        self.sp_ram.setValue(24.0)
        self.sp_ram.setSuffix(" MB")
        self.sp_cpu = QDoubleSpinBox()
        self.sp_cpu.setRange(1.0, 100.0)
        self.sp_cpu.setValue(15.0)
        self.sp_cpu.setSuffix(" %")
        self.sp_threads = QSpinBox()
        self.sp_threads.setRange(1, 32)
        self.sp_threads.setValue(1)
        self.sp_bw = QSpinBox()
        self.sp_bw.setRange(16, 100000)
        self.sp_bw.setValue(1024)
        self.sp_bw.setSuffix(" KB/s")
        self.sp_port = QSpinBox()
        self.sp_port.setRange(1, 65535)
        self.sp_port.setValue(502)

        btn_apply_limits = QPushButton("Apply Limits & Reboot Mod")
        btn_apply_limits.clicked.connect(self.apply_mod_limits)
        btn_reboot_mod = QPushButton("Reboot Selected Mod")
        btn_reboot_mod.clicked.connect(
            lambda: self.exec_cmd(
                "kernel_reboot_mod",
                {"module": self.cb_target_mod.currentText()},
            )
        )

        fields = [
            ("Mod:", self.cb_target_mod),
            ("RAM:", self.sp_ram),
            ("CPU:", self.sp_cpu),
            ("Threads:", self.sp_threads),
            ("BW:", self.sp_bw),
            ("Port:", self.sp_port),
        ]
        for index, (label, widget) in enumerate(fields):
            row = 0 if index < 3 else 1
            column = (index % 3) * 2
            ctrl_layout.addWidget(QLabel(label), row, column)
            ctrl_layout.addWidget(widget, row, column + 1)
        ctrl_layout.addWidget(btn_apply_limits, 2, 0, 1, 3)
        ctrl_layout.addWidget(btn_reboot_mod, 2, 3, 1, 3)
        layout.addWidget(ctrl_group)

        self.dash_console = QTextEdit()
        self.dash_console.setReadOnly(True)
        self.dash_console.setMaximumHeight(180)
        layout.addWidget(self.dash_console)

        self.tabs.addTab(tab, "Dashboard & Monitor")

    def init_mods_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(14, 14, 14, 14)
        layout.setSpacing(10)

        title = QLabel("Mod Library")
        title.setStyleSheet("font-size: 21px; font-weight: 700; color: #ecfeff;")
        subtitle = QLabel("Inspect module metadata and dependencies, then enable or disable a mod.")
        subtitle.setStyleSheet("color: #8fa3bd;")
        layout.addWidget(title)
        layout.addWidget(subtitle)

        split = QHBoxLayout()
        split.setSpacing(12)
        self.mod_catalog_table = QTableWidget(0, 7)
        self.mod_catalog_table.setHorizontalHeaderLabels(
            ["Module", "Language", "Layout", "Version", "Size", "Toolchain", "State"]
        )
        self.mod_catalog_table.setAlternatingRowColors(True)
        self.mod_catalog_table.setSelectionBehavior(
            QTableWidget.SelectionBehavior.SelectRows
        )
        self.mod_catalog_table.setSelectionMode(
            QTableWidget.SelectionMode.SingleSelection
        )
        self.mod_catalog_table.verticalHeader().setVisible(False)
        self.mod_catalog_table.horizontalHeader().setSectionResizeMode(
            QHeaderView.ResizeMode.Stretch
        )
        self.mod_catalog_table.itemSelectionChanged.connect(self.show_mod_details)
        split.addWidget(self.mod_catalog_table, 3)

        inspector = QWidget()
        inspector_layout = QVBoxLayout(inspector)
        inspector_layout.setContentsMargins(0, 0, 0, 0)
        inspector_layout.setSpacing(8)
        inspector_title = QLabel("Module details")
        inspector_title.setStyleSheet("font-size: 16px; font-weight: 700; color: #67e8f9;")
        inspector_layout.addWidget(inspector_title)
        self.mod_detail = QTextEdit()
        self.mod_detail.setReadOnly(True)
        self.mod_detail.setPlaceholderText("Select a mod to inspect its metadata and dependencies.")
        inspector_layout.addWidget(self.mod_detail, 1)

        actions = QHBoxLayout()
        self.mod_toggle_btn = QPushButton("Disable mod")
        self.mod_toggle_btn.setEnabled(False)
        self.mod_toggle_btn.clicked.connect(self.toggle_selected_mod)
        self.mod_refresh_btn = QPushButton("Refresh")
        self.mod_refresh_btn.clicked.connect(self.refresh_mod_catalog)
        actions.addWidget(self.mod_toggle_btn)
        actions.addWidget(self.mod_refresh_btn)
        inspector_layout.addLayout(actions)
        split.addWidget(inspector, 2)
        layout.addLayout(split, 1)

        self.mod_catalog = {}
        self.tabs.addTab(tab, "Mod Library")
        self.refresh_mod_catalog()

    def refresh_mod_catalog(self):
        if self.mod_catalog_inflight:
            return
        self.mod_catalog_inflight = True
        request = KernelRequest(self.kernel, "kernel_mod_catalog")
        request.signals.finished.connect(self.apply_mod_catalog)
        self.request_pool.start(request)

    def apply_mod_catalog(self, response):
        self.mod_catalog_inflight = False
        if response.get("status") != "ok":
            self.mod_detail.setPlainText(
                response.get("data", {}).get("error", "Kernel is offline.")
            )
            return

        old_name = None
        selected = self.mod_catalog_table.selectedItems()
        if selected:
            old_name = selected[0].data(Qt.ItemDataRole.UserRole)
        mods = response.get("data", {}).get("modules", [])
        self.mod_catalog = {item.get("name", ""): item for item in mods}
        self.mod_catalog_table.setRowCount(len(mods))
        selected_row = None
        for row, mod in enumerate(mods):
            name = mod.get("name", "?")
            version = mod.get("metadata", {}).get("version", "") or "—"
            size = mod.get("size_bytes", 0)
            size_text = "—" if mod.get("builtin") else (
                f"{size / 1024:.1f} KB" if size >= 1024 else f"{size} B"
            )
            if mod.get("running"):
                state = "Running"
            elif mod.get("enabled"):
                state = "Enabled"
            else:
                state = "Disabled"
            toolchain = "Ready" if mod.get("toolchain_available") else "Missing"
            values = [
                name,
                mod.get("language", "Unknown"),
                mod.get("kind", "simple").title(),
                str(version),
                size_text,
                toolchain,
                state,
            ]
            for column, value in enumerate(values):
                cell = QTableWidgetItem(value)
                if column == 0:
                    cell.setData(Qt.ItemDataRole.UserRole, name)
                self.mod_catalog_table.setItem(row, column, cell)
            if name == old_name:
                selected_row = row
        if selected_row is not None:
            self.mod_catalog_table.selectRow(selected_row)
        elif mods:
            self.mod_catalog_table.selectRow(0)
        else:
            self.mod_detail.setPlainText("No simple or advanced mods were found.")

    def show_mod_details(self):
        selected = self.mod_catalog_table.selectedItems()
        if not selected:
            self.mod_toggle_btn.setEnabled(False)
            return
        name = selected[0].data(Qt.ItemDataRole.UserRole)
        mod = self.mod_catalog.get(name, {})
        is_builtin = mod.get("builtin", False)
        self.mod_toggle_btn.setEnabled(not is_builtin)
        if is_builtin:
            self.mod_toggle_btn.setText("Built-in module")
        else:
            self.mod_toggle_btn.setText("Disable mod" if mod.get("enabled") else "Enable mod")
        metadata = mod.get("metadata", {})
        deps = mod.get("deps", {})
        info = {
            "name": name,
            "language": mod.get("language"),
            "layout": mod.get("kind"),
            "state": "running" if mod.get("running") else (
                "enabled" if mod.get("enabled") else "disabled"
            ),
            "toolchain_available": mod.get("toolchain_available", False),
            "size_bytes": mod.get("size_bytes"),
            "metadata": metadata,
            "dependencies": deps,
        }
        if mod.get("error"):
            info["inspection_error"] = mod["error"]
        self.mod_detail.setPlainText(json.dumps(info, indent=2, ensure_ascii=False))

    def toggle_selected_mod(self):
        selected = self.mod_catalog_table.selectedItems()
        if not selected:
            return
        name = selected[0].data(Qt.ItemDataRole.UserRole)
        mod = self.mod_catalog.get(name)
        if not mod:
            return
        self.mod_toggle_btn.setEnabled(False)
        request = KernelRequest(
            self.kernel,
            "kernel_mod_toggle",
            {"module": name, "enabled": not mod.get("enabled", False)},
        )
        request.signals.finished.connect(self.apply_mod_toggle)
        self.request_pool.start(request)

    def apply_mod_toggle(self, response):
        self.dash_console.setPlainText(json.dumps(response, indent=2, ensure_ascii=False))
        if response.get("status") != "ok":
            self.mod_detail.setPlainText(
                response.get("data", {}).get("error", "Could not change mod state.")
            )
        self.refresh_mod_catalog()
        self.refresh_telemetry()

    def init_wifi_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        target_box = QHBoxLayout()
        self.wifi_ip = QLineEdit("example.com")
        self.wifi_port = QSpinBox()
        self.wifi_port.setRange(1, 65535)
        self.wifi_port.setValue(80)
        self.wifi_proto = QComboBox()
        self.wifi_proto.addItems(["tcp", "udp"])
        target_box.addWidget(QLabel("Target IP / Host:"))
        target_box.addWidget(self.wifi_ip, 2)
        target_box.addWidget(QLabel("Port:"))
        target_box.addWidget(self.wifi_port)
        target_box.addWidget(QLabel("Protocol:"))
        target_box.addWidget(self.wifi_proto)
        layout.addLayout(target_box)

        actions_row = QHBoxLayout()
        actions_row.setSpacing(8)

        grp_ping_fetch = QGroupBox("Ping & Fetch (-> backend/cache)")
        pf_layout = QFormLayout(grp_ping_fetch)
        pf_layout.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)
        self.wifi_path = QLineEdit("/")
        self.wifi_outfile = QLineEdit("fetched_page.html")
        btn_ping = QPushButton("Ping Host")
        btn_ping.clicked.connect(self.wifi_ping)
        btn_fetch = QPushButton("Fetch to Cache")
        btn_fetch.clicked.connect(self.wifi_fetch)
        pf_layout.addRow("HTTP Path:", self.wifi_path)
        pf_layout.addRow("Cache File:", self.wifi_outfile)
        btn_row1 = QHBoxLayout()
        btn_row1.addWidget(btn_ping)
        btn_row1.addWidget(btn_fetch)
        pf_layout.addRow(btn_row1)
        actions_row.addWidget(grp_ping_fetch, 1)

        grp_send = QGroupBox("Send Packets (Bytes / Text / Cache-File)")
        send_layout = QFormLayout(grp_send)
        send_layout.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)
        self.wifi_send_data = QLineEdit("DE AD BE EF")
        self.wifi_send_mode = QComboBox()
        self.wifi_send_mode.addItems(["Hex Bytes", "ASCII Text", "File Path"])
        self.wifi_pkt_count = QSpinBox()
        self.wifi_pkt_count.setRange(1, 1000)
        self.wifi_pkt_count.setValue(1)
        btn_send = QPushButton("Send Packets")
        btn_send.clicked.connect(self.wifi_send)
        send_layout.addRow("Mode:", self.wifi_send_mode)
        send_layout.addRow("Payload:", self.wifi_send_data)
        send_layout.addRow("Count:", self.wifi_pkt_count)
        send_layout.addRow(btn_send)
        actions_row.addWidget(grp_send, 1)

        grp_recv = QGroupBox("Packet Listener (Recv)")
        recv_layout = QFormLayout(grp_recv)
        recv_layout.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)
        self.wifi_listen_ip = QLineEdit("127.0.0.1")
        self.wifi_listen_port = QSpinBox()
        self.wifi_listen_port.setRange(1, 65535)
        self.wifi_listen_port.setValue(9999)
        self.wifi_dump_file = QLineEdit("captured_packets.bin")
        btn_start_recv = QPushButton("Start Listener")
        btn_start_recv.clicked.connect(self.wifi_start_recv)
        btn_poll_recv = QPushButton("Poll Packets")
        btn_poll_recv.clicked.connect(self.wifi_poll_recv)
        btn_stop_recv = QPushButton("Stop")
        btn_stop_recv.setObjectName("danger")
        btn_stop_recv.clicked.connect(self.wifi_stop_recv)
        recv_layout.addRow("Bind IP:", self.wifi_listen_ip)
        recv_layout.addRow("Bind Port:", self.wifi_listen_port)
        recv_layout.addRow("Dump File:", self.wifi_dump_file)
        r_btns = QHBoxLayout()
        r_btns.addWidget(btn_start_recv)
        r_btns.addWidget(btn_poll_recv)
        r_btns.addWidget(btn_stop_recv)
        recv_layout.addRow(r_btns)
        actions_row.addWidget(grp_recv, 1)
        layout.addLayout(actions_row)

        log_bar = QHBoxLayout()
        btn_wifi_logs = QPushButton("Load WiFi Request Logs (requests.jsonl)")
        btn_wifi_logs.clicked.connect(self.wifi_load_logs)
        log_bar.addWidget(btn_wifi_logs)
        log_bar.addStretch()
        layout.addLayout(log_bar)

        self.wifi_output = QTextEdit()
        self.wifi_output.setReadOnly(True)
        layout.addWidget(self.wifi_output, 1)
        self.tabs.addTab(tab, "WiFi & Packets")

    def init_usb_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        top = QHBoxLayout()
        btn_scan_usb = QPushButton("Scan USB Bus (VID/PID)")
        btn_scan_usb.clicked.connect(
            lambda: self.run_mod_out("usb", {"cmd": "list"}, self.usb_output)
        )
        top.addWidget(btn_scan_usb)
        top.addStretch()
        layout.addLayout(top)

        swd_group = QGroupBox("SWDIO / SWCLK Target Flashing")
        swd_form = QFormLayout(swd_group)
        swd_form.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)
        self.usb_chip = QLineEdit("STM32F401RE")
        self.usb_fw = QLineEdit("firmware.bin")
        self.usb_proto = QComboBox()
        self.usb_proto.addItems(["SWD", "JTAG"])
        btn_flash = QPushButton("Prepare / Start SWD Flash")
        btn_flash.clicked.connect(
            lambda: self.run_mod_out(
                "usb",
                {
                    "cmd": "swd_flash",
                    "chip": self.usb_chip.text(),
                    "firmware": self.usb_fw.text(),
                    "protocol": self.usb_proto.currentText(),
                },
                self.usb_output,
            )
        )
        swd_form.addRow("Target Chip:", self.usb_chip)
        swd_form.addRow("Firmware Binary:", self.usb_fw)
        swd_form.addRow("Debug Protocol:", self.usb_proto)
        swd_form.addRow(btn_flash)
        layout.addWidget(swd_group)

        self.usb_output = QTextEdit()
        self.usb_output.setReadOnly(True)
        layout.addWidget(self.usb_output, 1)
        self.tabs.addTab(tab, "USB & SWD Flasher")

    def init_serial_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        bar = QHBoxLayout()
        self.ser_port = QLineEdit("COM3")
        self.ser_port.setMinimumWidth(100)
        self.ser_baud = QSpinBox()
        self.ser_baud.setRange(300, 4000000)
        self.ser_baud.setValue(115200)
        self.ser_tx = QLineEdit("AT\\r\\n")
        self.ser_tx.setMinimumWidth(220)
        btn_ports = QPushButton("Scan COM Ports")
        btn_ports.clicked.connect(
            lambda: self.run_mod_out("serial", {"cmd": "ports"}, self.ser_output)
        )
        btn_tx = QPushButton("Send & Read")
        btn_tx.clicked.connect(
            lambda: self.run_mod_out(
                "serial",
                {
                    "cmd": "send_read",
                    "port": self.ser_port.text(),
                    "baud": self.ser_baud.value(),
                    "data": self.ser_tx.text(),
                },
                self.ser_output,
            )
        )
        bar.addWidget(btn_ports)
        bar.addWidget(QLabel("Port:"))
        bar.addWidget(self.ser_port)
        bar.addWidget(QLabel("Baud:"))
        bar.addWidget(self.ser_baud)
        bar.addWidget(QLabel("TX Data:"))
        bar.addWidget(self.ser_tx, 1)
        bar.addWidget(btn_tx)
        layout.addLayout(bar)

        self.ser_output = QTextEdit()
        self.ser_output.setReadOnly(True)
        layout.addWidget(self.ser_output, 1)
        self.tabs.addTab(tab, "Serial Monitor")

    def init_files_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        bar = QHBoxLayout()
        self.file_path = QLineEdit(".")
        self.file_path.setMinimumWidth(220)
        self.file_in_cache = QCheckBox("Use backend/cache")
        self.file_in_cache.setChecked(True)
        btn_list = QPushButton("List Directory")
        btn_list.clicked.connect(
            lambda: self.run_mod_out(
                "files",
                {
                    "cmd": "list",
                    "path": self.file_path.text(),
                    "in_cache": self.file_in_cache.isChecked(),
                },
                self.files_output,
            )
        )
        btn_read = QPushButton("Read Bytes")
        btn_read.clicked.connect(
            lambda: self.run_mod_out(
                "files",
                {
                    "cmd": "read_bytes",
                    "path": self.file_path.text(),
                    "in_cache": self.file_in_cache.isChecked(),
                },
                self.files_output,
            )
        )
        btn_del = QPushButton("Delete File")
        btn_del.setObjectName("danger")
        btn_del.clicked.connect(
            lambda: self.run_mod_out(
                "files",
                {
                    "cmd": "delete",
                    "path": self.file_path.text(),
                    "in_cache": self.file_in_cache.isChecked(),
                },
                self.files_output,
            )
        )
        bar.addWidget(QLabel("Path / Filename:"))
        bar.addWidget(self.file_path, 1)
        bar.addWidget(self.file_in_cache)
        bar.addWidget(btn_list)
        bar.addWidget(btn_read)
        bar.addWidget(btn_del)
        layout.addLayout(bar)

        self.files_output = QTextEdit()
        self.files_output.setReadOnly(True)
        layout.addWidget(self.files_output, 1)
        self.tabs.addTab(tab, "Cache & Files")

    def init_config_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        bar = QHBoxLayout()
        btn_get_cfg = QPushButton("Load config.json")
        btn_get_cfg.clicked.connect(self.load_config_view)
        btn_net_diag = QPushButton("Scan Local Mod Ports (502-507)")
        btn_net_diag.clicked.connect(
            lambda: self.run_mod_out(
                "net_diag",
                {"host": "127.0.0.1"},
                self.cfg_output,
            )
        )
        bar.addWidget(btn_get_cfg)
        bar.addWidget(btn_net_diag)
        bar.addStretch()
        layout.addLayout(bar)

        self.cfg_output = QTextEdit()
        layout.addWidget(self.cfg_output, 1)
        self.tabs.addTab(tab, "Config & Diagnostics")

    def init_plugins_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        controls = QHBoxLayout()
        self.plugin_selector = QComboBox()
        self.plugin_selector.addItems(
            ["wifi", "usb", "serial", "files", "connector", "net_diag", "log", "update"]
        )
        self.plugin_payload = QTextEdit()
        self.plugin_payload.setPlainText("{}")
        self.plugin_payload.setMaximumHeight(120)
        btn_send = QPushButton("Send JSON Request")
        btn_send.clicked.connect(self.send_plugin_request)
        controls.addWidget(QLabel("Module:"))
        controls.addWidget(self.plugin_selector, 1)
        controls.addWidget(btn_send)
        layout.addLayout(controls)
        layout.addWidget(QLabel("Request payload (JSON):"))
        layout.addWidget(self.plugin_payload)
        layout.addWidget(QLabel("Response:"))
        self.plugin_output = QTextEdit()
        self.plugin_output.setReadOnly(True)
        layout.addWidget(self.plugin_output, 1)
        self.tabs.addTab(tab, "Plugins")

    def init_logs_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        form = QFormLayout()
        self.log_level = QComboBox()
        self.log_level.addItems(["INFO", "DEBUG", "WARN", "ERROR"])
        self.log_message = QLineEdit()
        self.log_message.setPlaceholderText("Enter a message to add to the application log")
        self.log_limit = QSpinBox()
        self.log_limit.setRange(1, 1000)
        self.log_limit.setValue(100)
        form.addRow("Level:", self.log_level)
        form.addRow("Message:", self.log_message)
        form.addRow("Entries to load:", self.log_limit)
        layout.addLayout(form)

        buttons = QHBoxLayout()
        btn_write = QPushButton("Write Entry")
        btn_write.clicked.connect(self.write_log_entry)
        btn_read = QPushButton("Load Recent Logs")
        btn_read.clicked.connect(self.read_logs)
        btn_clear = QPushButton("Clear Log")
        btn_clear.setObjectName("danger")
        btn_clear.clicked.connect(self.clear_logs)
        buttons.addWidget(btn_write)
        buttons.addWidget(btn_read)
        buttons.addWidget(btn_clear)
        buttons.addStretch()
        layout.addLayout(buttons)
        self.log_output = QTextEdit()
        self.log_output.setReadOnly(True)
        layout.addWidget(self.log_output, 1)
        self.tabs.addTab(tab, "Logs")

    def init_updates_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        layout.setContentsMargins(10, 10, 10, 10)
        layout.setSpacing(8)

        self.update_status = QLabel("Checking GitHub for a newer release is safe and does not restart the app.")
        self.update_status.setWordWrap(True)
        controls = QHBoxLayout()
        btn_check = QPushButton("Check for Updates")
        btn_check.clicked.connect(self.check_for_updates)
        self.btn_install_update = QPushButton("Download Update")
        self.btn_install_update.setEnabled(False)
        self.btn_install_update.clicked.connect(self.install_update)
        controls.addWidget(btn_check)
        controls.addWidget(self.btn_install_update)
        controls.addStretch()
        layout.addWidget(self.update_status)
        layout.addLayout(controls)
        self.update_output = QTextEdit()
        self.update_output.setReadOnly(True)
        layout.addWidget(self.update_output, 1)
        self.tabs.addTab(tab, "Updates")

    def send_plugin_request(self):
        try:
            payload = json.loads(self.plugin_payload.toPlainText() or "{}")
        except json.JSONDecodeError as error:
            QMessageBox.warning(self, "Invalid JSON", str(error))
            return
        if not isinstance(payload, dict):
            QMessageBox.warning(self, "Invalid JSON", "The request payload must be a JSON object.")
            return
        self.run_mod_out(
            self.plugin_selector.currentText(),
            payload,
            self.plugin_output,
        )

    def write_log_entry(self):
        message = self.log_message.text().strip()
        if not message:
            QMessageBox.information(self, "Log message required", "Enter a message to write.")
            return
        self.run_mod_out(
            "log",
            {"cmd": "write", "level": self.log_level.currentText(), "message": message},
            self.log_output,
            lambda response: self.log_message.clear()
            if response.get("status") == "ok"
            else None,
        )

    def read_logs(self):
        self.run_mod_out(
            "log",
            {"cmd": "read", "limit": self.log_limit.value()},
            self.log_output,
        )

    def clear_logs(self):
        answer = QMessageBox.question(
            self,
            "Clear application log",
            "Delete all entries from the application log?",
            QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No,
            QMessageBox.StandardButton.No,
        )
        if answer == QMessageBox.StandardButton.Yes:
            self.run_mod_out("log", {"cmd": "clear"}, self.log_output)

    def check_for_updates(self):
        self.run_mod_out(
            "update",
            {"cmd": "check"},
            self.update_output,
            self.apply_update_check,
        )

    def apply_update_check(self, response):
        if response.get("status") != "ok":
            error = response.get("data", {}).get("error", "Update check failed.")
            self.update_status.setText(error)
            self.btn_install_update.setEnabled(False)
            return
        data = response.get("data", {})
        self.update_info = data
        self.update_status.setText(data.get("message", "Update status is unavailable."))
        installable = bool(data.get("installable"))
        self.btn_install_update.setEnabled(installable)
        update_available = bool(data.get("update_available"))
        self.btn_update_available.setVisible(update_available)
        self.btn_update_available.setText(
            "Update Available" if installable else "View Update"
        )
        if update_available:
            self.statusBar().showMessage(data.get("message", "A newer version is available."), 12000)
            version = data.get("latest_version")
            if version != self.update_toast_shown_version:
                self.update_toast_shown_version = version
                self.show_update_toast(data.get("message", "A newer version is available."))

    def show_update_toast(self, message):
        toast = QMessageBox(self)
        toast.setWindowTitle("MFEP update available")
        toast.setText(message)
        toast.setIcon(QMessageBox.Icon.Information)
        toast.setModal(False)
        action_label = "Download and Install" if self.update_info.get("installable") else "View Release"
        toast.addButton(action_label, QMessageBox.ButtonRole.AcceptRole)
        toast.addButton("Later", QMessageBox.ButtonRole.RejectRole)
        toast.buttonClicked.connect(self.handle_update_toast_action)
        self.update_toast = toast
        toast.show()

    def handle_update_toast_action(self, button):
        if self.update_toast is None:
            return
        action_button = self.update_toast.buttons()[0]
        if button == action_button:
            if self.update_info.get("installable"):
                self.install_update()
            else:
                release_url = self.update_info.get(
                    "release_url",
                    "https://github.com/MFEP-Software/mfep_client/releases/latest",
                )
                webbrowser.open(release_url)
        self.update_toast.close()
        self.update_toast = None

    def show_update_prompt(self):
        info = getattr(self, "update_info", {})
        version = info.get("latest_version", "a newer version")
        if info.get("installable"):
            answer = QMessageBox.question(
                self,
                "MFEP update available",
                f"Version {version} is ready. Download it and restart MFEP to install?",
                QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No,
                QMessageBox.StandardButton.Yes,
            )
            if answer == QMessageBox.StandardButton.Yes:
                self.install_update()
        else:
            release_url = info.get(
                "release_url",
                "https://github.com/MFEP-Software/mfep_client/releases/latest",
            )
            webbrowser.open(release_url)

    def install_update(self):
        self.update_status.setText("Downloading the update to a staging file...")
        self.run_mod_out(
            "update",
            {"cmd": "install"},
            self.update_output,
            self.apply_update_download,
        )

    def apply_update_download(self, response):
        data = response.get("data", {})
        if response.get("status") != "ok" or not data.get("staged"):
            self.update_status.setText(
                data.get("error", data.get("message", "The update could not be staged."))
            )
            return
        self.update_status.setText(data.get("message", "Update downloaded and ready."))
        answer = QMessageBox.question(
            self,
            "Restart to install",
            "The update is downloaded. Restart MFEP now to install it?",
            QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No,
            QMessageBox.StandardButton.Yes,
        )
        if answer == QMessageBox.StandardButton.Yes:
            self.run_mod_out(
                "update",
                {"cmd": "restart"},
                self.update_output,
                self.restart_for_update,
            )

    def restart_for_update(self, response):
        if response.get("status") != "ok" or not response.get("data", {}).get("scheduled"):
            self.update_status.setText(
                response.get("data", {}).get("error", "Could not schedule the update restart.")
            )
            return
        request = KernelRequest(self.kernel, "kernel_shutdown")
        request.signals.finished.connect(self.finish_update_shutdown)
        self.request_pool.start(request)

    def finish_update_shutdown(self, response):
        if response.get("status") == "ok":
            QTimer.singleShot(500, QApplication.quit)
        else:
            self.update_status.setText(
                response.get("data", {}).get("error", "Could not shut down MFEP safely.")
            )

    def refresh_telemetry(self):
        if self.telemetry_inflight:
            return
        self.telemetry_inflight = True
        request = KernelRequest(self.kernel, "kernel_stats")
        request.signals.finished.connect(self.apply_telemetry)
        self.request_pool.start(request)

    def apply_telemetry(self, res):
        self.telemetry_inflight = False
        if res.get("status") != "ok":
            self.lbl_status.setText("STATUS: KERNEL OFFLINE")
            self.lbl_status.setStyleSheet(
                "font-weight: bold; color: #ef4444; font-size: 14px;"
            )
            return

        self.lbl_status.setText("STATUS: KERNEL ONLINE")
        self.lbl_status.setStyleSheet(
            "font-weight: bold; color: #10b981; font-size: 14px;"
        )
        data = res.get("data", {})
        sys_info = data.get("system", {})
        client_info = data.get("client", {})
        self.lbl_sys_metrics.setText(
            f"OS: {sys_info.get('os', '?').upper()} | "
            f"APP CPU: {client_info.get('cpu_percent', 0):.1f}% | "
            f"APP RAM: {client_info.get('ram_mb', 0):.1f} MB | "
            f"PROCESSES: {client_info.get('processes', 0)}"
        )

        mods = data.get("modules", {})
        plugin_names = sorted(set(mods) | {"cache", "log", "update"})
        selected_plugin = self.plugin_selector.currentText()
        self.plugin_selector.clear()
        self.plugin_selector.addItems(plugin_names)
        if selected_plugin in plugin_names:
            self.plugin_selector.setCurrentText(selected_plugin)

        def display_value(value):
            return "-" if value is None else str(value)

        self.mod_table.setRowCount(len(mods))
        for row, (name, mod) in enumerate(sorted(mods.items())):
            cpu_percent = mod.get("cpu_percent")
            ram_mb = mod.get("ram_mb")
            self.mod_table.setItem(row, 0, QTableWidgetItem(name))
            self.mod_table.setItem(row, 1, QTableWidgetItem(display_value(mod.get("pid"))))
            self.mod_table.setItem(
                row,
                2,
                QTableWidgetItem(display_value(mod.get("local_port"))),
            )
            self.mod_table.setItem(
                row,
                3,
                QTableWidgetItem(f"{cpu_percent:.1f}%" if cpu_percent is not None else "-"),
            )
            self.mod_table.setItem(
                row,
                4,
                QTableWidgetItem(f"{ram_mb:.2f}" if ram_mb is not None else "-"),
            )
            self.mod_table.setItem(
                row,
                5,
                QTableWidgetItem(display_value(mod.get("threads_limit"))),
            )
            self.mod_table.setItem(
                row,
                6,
                QTableWidgetItem(display_value(mod.get("bandwidth_limit_kbps"))),
            )
        self.refresh_mod_catalog()

    def apply_mod_limits(self):
        payload = {
            "module": self.cb_target_mod.currentText(),
            "max_ram_mb": self.sp_ram.value(),
            "max_cpu_percent": self.sp_cpu.value(),
            "max_threads": self.sp_threads.value(),
            "max_bandwidth_kbps": self.sp_bw.value(),
            "local_port": self.sp_port.value(),
        }
        self.exec_cmd("kernel_set_limits", payload)

    def exec_cmd(self, action: str, payload: dict = None):
        request = KernelRequest(self.kernel, action, payload)
        request.signals.finished.connect(self.apply_exec_result)
        self.request_pool.start(request)

    def apply_exec_result(self, res):
        self.dash_console.setPlainText(json.dumps(res, indent=2))
        self.refresh_telemetry()

    def run_mod_out(
        self,
        mod_name: str,
        payload: dict,
        target_widget: QTextEdit,
        on_result=None,
    ):
        request = KernelRequest(
            self.kernel,
            mod_name,
            payload,
            target_widget,
            on_result,
        )
        request.signals.display_result.connect(self.display_mod_result)
        self.request_pool.start(request)

    def display_mod_result(self, response, target_widget, on_result):
        target_widget.setPlainText(json.dumps(response, indent=2))
        if on_result:
            on_result(response)

    def wifi_ping(self):
        self.run_mod_out(
            "wifi",
            {
                "cmd": "ping",
                "ip": self.wifi_ip.text(),
                "port": self.wifi_port.value(),
            },
            self.wifi_output,
        )

    def wifi_fetch(self):
        self.run_mod_out(
            "wifi",
            {
                "cmd": "fetch",
                "ip": self.wifi_ip.text(),
                "port": self.wifi_port.value(),
                "path": self.wifi_path.text(),
                "out_file": self.wifi_outfile.text(),
                "http": True,
            },
            self.wifi_output,
        )

    def wifi_send(self):
        mode = self.wifi_send_mode.currentText()
        raw = self.wifi_send_data.text().strip()
        payload = {
            "cmd": "send_packets",
            "ip": self.wifi_ip.text(),
            "port": self.wifi_port.value(),
            "protocol": self.wifi_proto.currentText(),
            "count": self.wifi_pkt_count.value(),
        }
        if mode == "Hex Bytes":
            try:
                payload["bytes"] = [int(value, 16) for value in raw.split()]
            except ValueError:
                self.wifi_output.setPlainText(
                    "Invalid Hex format. Example: DE AD BE EF"
                )
                return
        elif mode == "ASCII Text":
            payload["data"] = raw
        else:
            payload["file"] = raw
        self.run_mod_out("wifi", payload, self.wifi_output)

    def wifi_start_recv(self):
        self.run_mod_out(
            "wifi",
            {
                "cmd": "start_recv",
                "ip": self.wifi_listen_ip.text(),
                "port": self.wifi_listen_port.value(),
                "protocol": self.wifi_proto.currentText(),
                "out_file": self.wifi_dump_file.text(),
            },
            self.wifi_output,
        )

    def wifi_poll_recv(self):
        self.run_mod_out("wifi", {"cmd": "poll_recv"}, self.wifi_output)

    def wifi_stop_recv(self):
        self.run_mod_out("wifi", {"cmd": "stop_recv"}, self.wifi_output)

    def wifi_load_logs(self):
        self.run_mod_out(
            "wifi",
            {"cmd": "wifi_logs", "limit": 50},
            self.wifi_output,
        )

    def load_config_view(self):
        self.run_mod_out("kernel_get_config", {}, self.cfg_output)

    def reconnect_kernel(self):
        request = KernelRequest(self.kernel, "kernel_stats")
        request.signals.finished.connect(self.apply_telemetry)
        self.request_pool.start(request)

    def shutdown_kernel(self):
        self.exec_cmd("kernel_shutdown")

    def closeEvent(self, event):
        self.timer.stop()
        super().closeEvent(event)


if __name__ == "__main__":
    app = QApplication(sys.argv)
    app.setStyleSheet(DARK_STYLE)
    win = MfepMainWindow()
    win.show()
    sys.exit(app.exec())
