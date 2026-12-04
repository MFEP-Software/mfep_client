import sys
import os
import json
import socket
import threading
import subprocess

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
)
from PyQt6.QtCore import Qt, QTimer, QObject, QRunnable, QThreadPool, pyqtSignal


DARK_STYLE = """
QMainWindow, QWidget {
    background-color: #12151c;
    color: #e2e8f0;
    font-family: 'Segoe UI', sans-serif;
    font-size: 13px;
}
QTabWidget::pane {
    border: 1px solid #2d3748;
    background-color: #1a202c;
    border-radius: 4px;
}
QTabBar::tab {
    background-color: #12151c;
    color: #a0aec0;
    padding: 8px 16px;
    border: 1px solid #2d3748;
    border-bottom: none;
    border-top-left-radius: 4px;
    border-top-right-radius: 4px;
}
QTabBar::tab:selected {
    background-color: #1a202c;
    color: #38bdf8;
    font-weight: bold;
}
QGroupBox {
    border: 1px solid #2d3748;
    border-radius: 6px;
    margin-top: 10px;
    padding: 12px 8px 8px 8px;
    font-weight: bold;
    color: #38bdf8;
}
QGroupBox::title {
    subcontrol-origin: margin;
    left: 10px;
    padding: 0 5px;
}
QPushButton {
    background-color: #2563eb;
    color: white;
    border: none;
    padding: 6px 14px;
    border-radius: 4px;
    font-weight: bold;
}
QPushButton:hover {
    background-color: #1d4ed8;
}
QPushButton#danger {
    background-color: #dc2626;
}
QPushButton#danger:hover {
    background-color: #b91c1c;
}
QLineEdit, QTextEdit, QSpinBox, QDoubleSpinBox, QComboBox {
    background-color: #0f172a;
    color: #f8fafc;
    border: 1px solid #334155;
    border-radius: 4px;
    padding: 5px;
}
QTableWidget {
    background-color: #0f172a;
    alternate-background-color: #111827;
    gridline-color: #1e293b;
    border: 1px solid #334155;
}
QHeaderView::section {
    background-color: #1e293b;
    color: #94a3b8;
    padding: 6px;
    border: none;
    font-weight: bold;
}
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


class KernelRequest(QRunnable):
    def __init__(self, bridge, action, payload=None):
        super().__init__()
        self.bridge = bridge
        self.action = action
        self.payload = payload
        self.signals = RequestSignals()

    def run(self):
        self.signals.finished.emit(
            self.bridge.send(self.action, self.payload)
        )


class MfepMainWindow(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle("MFEP_SYS // Kernel & Hardware Control Center")
        self.setMinimumSize(980, 620)
        self.resize(1180, 760)
        self.kernel = KernelBridge()
        self.kernel.ensure_backend_running()
        self.request_pool = QThreadPool.globalInstance()
        self.telemetry_inflight = False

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
        self.lbl_sys_metrics = QLabel("CPU: --% | RAM: -- / -- MB | NET RX/TX: -- / --")
        self.lbl_sys_metrics.setAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)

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
        top_bar.addWidget(btn_reconnect)
        top_bar.addWidget(btn_reload_all)
        top_bar.addWidget(btn_shutdown)
        main_layout.addLayout(top_bar)

        self.tabs = QTabWidget()
        main_layout.addWidget(self.tabs, 1)

        self.init_dashboard_tab()
        self.init_wifi_tab()
        self.init_usb_tab()
        self.init_serial_tab()
        self.init_files_tab()
        self.init_config_tab()

        self.timer = QTimer(self)
        self.timer.timeout.connect(self.refresh_telemetry)
        self.timer.start(3000)
        self.refresh_telemetry()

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
        self.lbl_sys_metrics.setText(
            f"OS: {sys_info.get('os', '?').upper()} | "
            f"CPU: {sys_info.get('global_cpu_percent', 0):.1f}% | "
            f"RAM: {sys_info.get('used_ram_mb', 0)} / "
            f"{sys_info.get('total_ram_mb', 0)} MB | "
            f"NET RX/TX: {sys_info.get('network_rx_bytes', 0)} / "
            f"{sys_info.get('network_tx_bytes', 0)} B"
        )

        mods = data.get("modules", {})
        self.mod_table.setRowCount(len(mods))
        for row, (name, mod) in enumerate(sorted(mods.items())):
            self.mod_table.setItem(row, 0, QTableWidgetItem(name))
            self.mod_table.setItem(row, 1, QTableWidgetItem(str(mod.get("pid", "-"))))
            self.mod_table.setItem(row, 2, QTableWidgetItem(str(mod.get("local_port", "-"))))
            self.mod_table.setItem(row, 3, QTableWidgetItem(f"{mod.get('cpu_percent', 0):.1f}%"))
            self.mod_table.setItem(row, 4, QTableWidgetItem(f"{mod.get('ram_mb', 0):.2f}"))
            self.mod_table.setItem(row, 5, QTableWidgetItem(str(mod.get("threads_limit", "-"))))
            self.mod_table.setItem(
                row,
                6,
                QTableWidgetItem(str(mod.get("bandwidth_limit_kbps", "-"))),
            )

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

    def run_mod_out(self, mod_name: str, payload: dict, target_widget: QTextEdit):
        request = KernelRequest(self.kernel, mod_name, payload)
        request.signals.finished.connect(
            lambda res: target_widget.setPlainText(json.dumps(res, indent=2))
        )
        self.request_pool.start(request)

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
        request = KernelRequest(self.kernel, "kernel_get_config")
        request.signals.finished.connect(
            lambda res: self.cfg_output.setPlainText(json.dumps(res, indent=2))
        )
        self.request_pool.start(request)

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
