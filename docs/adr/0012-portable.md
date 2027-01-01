# 0012 便携 ZIP 的设置位置与系统登记

已采纳，关联 [#113](https://github.com/rt-game-440/TaskManagerLite/issues/113)。

## 背景

有些电脑会在重启时还原系统盘。仅把安装位置改到 D 盘，仍会丢失 AppData 中的偏好和运行历史。

## 决定

在 [ADR 0005](0005-installer.md) 的安装包之外增加便携 ZIP，继续保留安装包、卸载清理和 winget 流程。两种包使用同一次构建的主程序。参考 [VS Code Windows 便携模式](https://code.visualstudio.com/docs/setup/portable)，采用 ZIP 分发和程序旁的 `data` 目录，手动更新时沿用数据。

- ZIP 中的 `TaskManagerLite.portable.txt` 兼作说明和标记。用专属文件名避免把已有同名 `data` 目录当作便携版，也避免解压工具漏掉空目录。不要把 ZIP 解压到安装目录。
- `TML_SETTINGS_DIR` 仍优先用于测试。其余情况按当前可执行文件旁的标记选择 `data\settings.json` 或原来的 `%APPDATA%\TaskManagerLite\settings.json`，与工作目录无关。两份设置不自动互拷。沿用 [ADR 0009](0009-safe-file-replacement.md) 的原子保存和读取失败恢复，选定便携目录后写入失败不改写 AppData。日志仍在程序旁的 `logs`。
- 继续使用单实例机制，切换版本前须退出已有实例。沿用 [ADR 0011](0011-signed-in-app-update.md) 的更新判断，独立解压的程序只打开发布页。
- [ADR 0003](0003-replace-taskmgr-via-ifeo.md) 的系统登记、权限检查、撤销逻辑保持不变。便携配置中的 `replace_taskmgr` 仅记录意愿。只有读到本机登记确实指向当前程序时，便携版才显示已开启。先前的意愿不会触发写入或提权。
- 开机启动和替换任务管理器都依赖本机路径。移动或删除程序前须先关闭，否则失效的系统登记可能导致任务管理器无法打开。系统还原后，用户须在单位策略允许时主动重新开启。

## 验证

`pwsh scripts/build-portable.ps1 -Build` 生成便携 ZIP 及校验文件。用 `python scripts/test-portable.py <ZIP路径>` 在独立 Windows 桌面验证解压启动、保存、清除模拟 AppData 后搬迁、无标记程序读写。只读查询随机命名的空测试键，不启用或撤销系统替换。登记丢失、旧路径、读取失败由定向单元测试覆盖。
