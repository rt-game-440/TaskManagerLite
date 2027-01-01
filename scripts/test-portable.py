"""Windows 便携包验收。用法：python scripts/test-portable.py <portable.zip>"""
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import uuid
import zipfile

user = c.windll.user32
kernel = c.windll.kernel32
user.CreateDesktopW.restype = w.HANDLE
enum_window = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)


class StartupInfo(c.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("reserved", w.LPWSTR), ("desktop", w.LPWSTR), ("title", w.LPWSTR),
        ("position_size_flags", w.DWORD * 8), ("show", w.WORD), ("reserved_size", w.WORD),
        ("reserved2", c.c_void_p), ("streams", w.HANDLE * 3),
    ]


class ProcessInfo(c.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE), ("pid", w.DWORD), ("tid", w.DWORD)]


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def launch(folder, resize=False):
    # 不切换桌面。直接启动解压出的 exe，工作目录与程序目录不同。
    desktop = "tml-" + uuid.uuid4().hex
    handle = user.CreateDesktopW(desktop, None, None, 0, 0x01FF, None)
    if not handle:
        raise c.WinError()
    info = StartupInfo(cb=c.sizeof(StartupInfo), desktop=desktop)
    proc = ProcessInfo()
    windows = []

    @enum_window
    def collect(hwnd, _):
        pid = w.DWORD()
        user.GetWindowThreadProcessId(hwnd, c.byref(pid))
        rect = w.RECT()
        if pid.value == proc.pid and user.IsWindowVisible(hwnd) and user.GetClientRect(hwnd, c.byref(rect)):
            if rect.right > 300 and rect.bottom > 200:
                windows.append(hwnd)
        return True

    try:
        exe = str(folder / "TaskManagerLite.exe")
        if not kernel.CreateProcessW(exe, None, None, None, False, 0x40, None,
                                     str(folder.parent), c.byref(info), c.byref(proc)):
            raise c.WinError()
        for _ in range(120):
            check(kernel.WaitForSingleObject(proc.process, 100) == 258, "未显示窗口就退出")
            user.EnumDesktopWindows(w.HANDLE(handle), collect, 0)
            if windows:
                break
        check(windows, "等不到主窗口")
        hwnd = windows[0]
        time.sleep(0.8)
        if resize:
            # SetWindowPos 使用物理像素，按 DPI 换算，避免低于界面最小逻辑尺寸 760 × 480。
            scale = user.GetDpiForWindow(hwnd) / 96
            check(scale > 0, "无法读取窗口 DPI")
            width, height = round(937 * scale), round(643 * scale)
            check(user.SetWindowPos(hwnd, None, 60, 50, width, height, 0x14), "调整窗口失败")
            time.sleep(0.5)
        rect = w.RECT()
        check(user.GetClientRect(hwnd, c.byref(rect)), "读取窗口大小失败")
        check(user.PostMessageW(hwnd, 0x10, 0, 0), "关闭窗口失败")
        check(kernel.WaitForSingleObject(proc.process, 10000) == 0, "退出超时")
        code = w.DWORD()
        check(kernel.GetExitCodeProcess(proc.process, c.byref(code)) and code.value == 0, "退出异常")
        return rect.right, rect.bottom
    finally:
        if proc.process:
            if kernel.WaitForSingleObject(proc.process, 0) == 258:
                kernel.TerminateProcess(proc.process, 1)
                kernel.WaitForSingleObject(proc.process, 5000)
            kernel.CloseHandle(proc.thread)
            kernel.CloseHandle(proc.process)
        user.CloseDesktop(w.HANDLE(handle))


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def verify(package, root):
    checksum = Path(str(package) + ".sha256").read_text(encoding="utf-8").split()[0]
    check(hashlib.sha256(package.read_bytes()).hexdigest() == checksum, "ZIP 校验失败")
    app = root / "便携 版"
    with zipfile.ZipFile(package) as archive:
        check(sorted(archive.namelist()) == ["LICENSE", "TaskManagerLite.exe", "TaskManagerLite.portable.txt"],
              "分发文件不符")
        archive.extractall(app)
    print("通过 ZIP 校验和文件清单")

    profile = root / "模拟系统盘"
    installed = profile / "TaskManagerLite" / "settings.json"
    installed.parent.mkdir(parents=True)
    original = b'{"theme":"light","run_history":["installed"],"future":113}'
    installed.write_bytes(original)
    for key in list(os.environ):
        if key.startswith("TML_"):
            del os.environ[key]
    token = uuid.uuid4().hex
    # 测试键只读，保持不存在，模拟 Windows 登记被还原。
    key = "Software\\TaskManagerLite-test\\" + token
    os.environ.update(APPDATA=str(profile), TEMP=str(root), TMP=str(root), TML_INSTANCE_ID=token,
                      TML_IFEO_TEST_KEY=key, TML_AUTOSTART_TEST_KEY=key)

    size = launch(app, resize=True)
    config = Path("data/settings.json")
    saved = read(app / config)
    check(not saved["run_history"] and saved["theme"] == "system", "误读安装版设置")
    check(installed.read_bytes() == original, "改动了安装版设置")
    print("通过 首次启动、调整窗口、关闭并独立写回", size)

    prefs = dict(theme="dark", language="en", interval_index=2, run_history=["portable"], replace_taskmgr=True)
    saved.update(prefs)
    (app / config).write_text(json.dumps(saved), encoding="utf-8")
    for move in (False, True):
        if move:
            installed.unlink()
            app = app.rename(root / "新位置 113")
        before = (app / config).stat().st_mtime_ns
        actual = launch(app)
        check((app / config).stat().st_mtime_ns != before, "没有写回配置")
        check(all(abs(a - b) <= 2 for a, b in zip(size, actual)), f"窗口未恢复 {size} -> {actual}")
        current = read(app / config)
        check(all(current.get(k) == v for k, v in prefs.items()), "便携设置未保留")
        logs = max((app / "logs").glob("*.log"), key=lambda p: p.stat().st_mtime_ns).read_text(encoding="utf-8")
        check("登记结果码=10" in logs and "接管任务管理器 设为=" not in logs, "未按未登记处理")
        if not move:
            check(installed.read_bytes() == original, "覆盖了安装版设置")
        else:
            check(not installed.exists(), "写入了模拟系统盘")
        print("通过", "清除模拟 AppData 并搬迁" if move else "重新打开", actual, "偏好、运行历史保留，本机未登记")

    normal = root / "无便携标记"
    normal.mkdir()
    shutil.copyfile(app / "TaskManagerLite.exe", normal / "TaskManagerLite.exe")
    installed.write_bytes(original)
    launch(normal)
    current = read(installed)
    check(current["theme"] == "light" and current["run_history"] == ["installed"]
          and current["future"] == 113 and current["window"]["width"] > 0, "安装版读写失败")
    check(not (normal / config).exists(), "安装版写入了便携目录")
    print("通过 无标记程序读取并更新 AppData，保留既有数据")


if __name__ == "__main__":
    user.SetThreadDpiAwarenessContext(c.c_void_p(-4))
    package = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=package.parent, prefix="tml-113-") as tmp:
        verify(package, Path(tmp))
