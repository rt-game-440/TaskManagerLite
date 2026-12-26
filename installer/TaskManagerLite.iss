; TaskManagerLite 安装包（Inno Setup 6）。用 scripts/build-installer.ps1 编译，不要直接调用 ISCC。
; 默认按机器安装到 Program Files：只有管理员可写，满足接管任务管理器的位置检查（ADR 0003、0005）。
; 命令行加 /CURRENTUSER 可改为按用户安装（%LOCALAPPDATA%\Programs），自动化测试用它免提权。

#ifndef AppVersion
  #error 需要 /DAppVersion=<版本号>
#endif
#ifndef SourceExe
  #error 需要 /DSourceExe=<TaskManagerLite.exe 路径>
#endif

#define AppName "TaskManagerLite"
#define ExeName "TaskManagerLite.exe"
; 测试构建（scripts/test-installer.ps1）：互斥量名追加 TML_INSTANCE_ID 后缀，AppId、显示名与输出文件名另起，
; 不会被真实实例挡住，也不会覆盖真实安装的卸载登记与快捷方式。
#ifdef TestId
  #define AppIdGuid "{F7DFE2D2-EB9C-41F1-8A19-DEE27FD47DC5}-test"
  #define DisplayName AppName + " (test " + TestId + ")"
  #define MutexName "Local\TaskManagerLite.SingleInstance." + TestId
  #define OutputName AppName + "-" + AppVersion + "-setup-test"
#else
  #define AppIdGuid "{F7DFE2D2-EB9C-41F1-8A19-DEE27FD47DC5}"
  #define DisplayName AppName
  #define MutexName "Local\TaskManagerLite.SingleInstance"
  #define OutputName AppName + "-" + AppVersion + "-setup"
#endif
; VersionInfoVersion 只接受数字，预发布后缀（如 0.3.0-beta.1 的 -beta.1）去掉。
#define DashPos Pos("-", AppVersion)
#if DashPos > 0
  #define NumericVersion Copy(AppVersion, 1, DashPos - 1)
#else
  #define NumericVersion AppVersion
#endif

[Setup]
; AppId 决定升级与卸载登记（注册表 ..\Uninstall\{AppId}_is1，winget 清单的 ProductCode），发布后不能再改。
AppId={{#AppIdGuid}
AppName={#DisplayName}
AppVersion={#AppVersion}
AppVerName={#DisplayName} {#AppVersion}
AppPublisher=djp440
AppPublisherURL=https://github.com/rt-game-440/TaskManagerLite
AppSupportURL=https://github.com/rt-game-440/TaskManagerLite/issues
AppUpdatesURL=https://github.com/rt-game-440/TaskManagerLite/releases
VersionInfoVersion={#NumericVersion}
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; 主实例持有的单实例互斥量：安装、升级、卸载前提示用户先退出正在运行的实例（含托盘常驻）。
AppMutex={#MutexName}
UninstallDisplayIcon={app}\{#ExeName}
UninstallDisplayName={#DisplayName}
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\target\installer
OutputBaseFilename={#OutputName}

[Languages]
Name: "chs"; MessagesFile: "ChineseSimplified.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
chs.ReplaceTaskmgr=替换系统任务管理器（Ctrl+Shift+Esc 打开本程序，可随时在设置页关闭）
en.ReplaceTaskmgr=Replace Windows Task Manager (Ctrl+Shift+Esc opens this app; can be turned off in Settings)
chs.TaskmgrOccupied=系统任务管理器已被其他程序接管：%n%1%n%n是否改为由 TaskManagerLite 接管？卸载 TaskManagerLite 时不会还原原来的程序。
en.TaskmgrOccupied=Task Manager is already replaced by another program:%n%1%n%nReplace it with TaskManagerLite instead? Uninstalling TaskManagerLite will not restore the previous program.
chs.TaskmgrFailed=未能替换系统任务管理器（退出码 %1）。安装已完成，可以稍后在设置页重试。
en.TaskmgrFailed=Could not replace Task Manager (exit code %1). Installation finished; you can retry later in Settings.
chs.LaunchApp=启动 TaskManagerLite
en.LaunchApp=Launch TaskManagerLite

[Tasks]
Name: "replacetaskmgr"; Description: "{cm:ReplaceTaskmgr}"; Flags: unchecked
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#ExeName}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#DisplayName}"; Filename: "{app}\{#ExeName}"
Name: "{autodesktop}\{#DisplayName}"; Filename: "{app}\{#ExeName}"; Tasks: desktopicon

[Run]
; 安装程序是提权的，启动应用时退回原用户令牌，免得界面进程意外以管理员身份运行。
Filename: "{app}\{#ExeName}"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; 应用内更新（ADR 0011）以 /SILENT 运行，上一条不生效；装完由这一条以原用户身份重新打开。
Filename: "{app}\{#ExeName}"; Flags: nowait runasoriginaluser; Check: IsAppUpdate

[Code]
const
  { 与 crates/core/src/taskmgr.rs 的退出码一致。 }
  ExitOccupied = 3;
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  ApprovedKey = 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run';
  TestKeyPrefix = 'software\taskmanagerlite-test\';
  GENERIC_READ = $80000000;
  FILE_SHARE_READ = 1;
  OPEN_EXISTING = 3;
  INVALID_HANDLE = $FFFFFFFF;
  EVENT_MODIFY_STATE = 2;
  { 等待旧实例退出：120 次 × 100 毫秒，与 crates/core/src/instance.rs 的 RELAUNCH_TIMEOUT 一致。 }
  ExitPolls = 120;

function CreateFileW(Name: String; Access, Share: Cardinal; Security: Integer; Disposition, Flags: Cardinal; Template: Integer): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function OpenEventW(Access: Cardinal; Inherit: BOOL; Name: String): THandle;
  external 'OpenEventW@kernel32.dll stdcall';
function SetEvent(Handle: THandle): BOOL;
  external 'SetEvent@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

{ 由应用内更新启动时，参数 /TMLREADY 给出“安装包已就绪”事件的名称（crates/core/src/update/install.rs）。 }
function ReadyEventName: String;
begin
  Result := ExpandConstant('{param:TMLREADY|}');
end;

function IsAppUpdate: Boolean;
begin
  Result := ReadyEventName <> '';
end;

{ 应用内更新的衔接（ADR 0011）。运行到这里时已取得所需权限。先锁住安装包自身再通知旧实例退出，
  两边的保护因此首尾相接：句柄不关闭，随安装进程结束释放，期间其他进程不能改写、删除或重命名安装包。
  锁不住，或旧实例已经不在（事件打不开，安装包在此之前可能没有保护），都中止安装。 }
function InitializeSetup: Boolean;
var
  Handle: THandle;
  I: Integer;
begin
  Result := True;
  if not IsAppUpdate then
    exit;
  Result := False;
  if CreateFileW(ExpandConstant('{srcexe}'), GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, 0, 0) = INVALID_HANDLE then
  begin
    Log('应用内更新：无法锁定安装包，中止');
    exit;
  end;
  Handle := OpenEventW(EVENT_MODIFY_STATE, False, ReadyEventName);
  if Handle = 0 then
  begin
    Log('应用内更新：旧实例已不在，中止');
    exit;
  end;
  Result := SetEvent(Handle);
  CloseHandle(Handle);
  if not Result then
  begin
    Log('应用内更新：无法通知旧实例，中止');
    exit;
  end;
  { 等旧实例保存设置并退出；超时后由随后的 AppMutex 检查提示用户关闭。 }
  for I := 1 to ExitPolls do
  begin
    if not CheckForMutexes('{#MutexName}') then
      break;
    Sleep(100);
  end;
end;

function AppExe: String;
begin
  Result := ExpandConstant('{app}\{#ExeName}');
end;

{ 运行本程序的命令行开关，返回退出码；进程没能启动时返回 -1。 }
function RunApp(Params: String): Integer;
begin
  if not Exec(AppExe, Params, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
  Log(Format('%s %s -> %d', [AppExe, Params, Result]));
end;

{ 安装程序已提权，--register-taskmgr 直接写 HKLM，不会再弹 UAC。被其他程序占用时征得同意才 --force。 }
procedure RegisterTaskmgr;
var
  Code: Integer;
  Current: String;
begin
  Code := RunApp('--register-taskmgr');
  if Code = ExitOccupied then
  begin
    if not RegQueryStringValue(HKLM64, 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\Taskmgr.exe', 'Debugger', Current) then
      Current := '?';
    if SuppressibleMsgBox(FmtMessage(CustomMessage('TaskmgrOccupied'), [Current]), mbConfirmation, MB_YESNO, IDNO) = IDYES then
      Code := RunApp('--register-taskmgr --force')
    else
      exit;
  end;
  if Code <> 0 then
    SuppressibleMsgBox(FmtMessage(CustomMessage('TaskmgrFailed'), [IntToStr(Code)]), mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('replacetaskmgr') then
    RegisterTaskmgr;
end;

{ 开机启动登记在 HKCU，只删指向本次安装位置的那一项；与应用一样认 TML_AUTOSTART_TEST_KEY 测试键。 }
procedure RemoveAutostart;
var
  Base, Run, Approved, Value: String;
begin
  Base := GetEnv('TML_AUTOSTART_TEST_KEY');
  if Base <> '' then
  begin
    if Pos(TestKeyPrefix, Lowercase(Base)) <> 1 then
      exit;
    Run := Base + '\Run';
    Approved := Base + '\Approved';
  end else begin
    Run := RunKey;
    Approved := ApprovedKey;
  end;
  if RegQueryStringValue(HKCU, Run, '{#AppName}', Value) and (Pos(Lowercase(AppExe), Lowercase(Value)) > 0) then
  begin
    RegDeleteValue(HKCU, Run, '{#AppName}');
    RegDeleteValue(HKCU, Approved, '{#AppName}');
    Log('已删除开机启动登记：' + Value);
  end;
end;

{ 删除文件之前撤销接管：exe 不存在时 Ctrl+Shift+Esc 连系统任务管理器都打不开。
  --unregister-taskmgr 不带 --force，只删指向本程序或已失效的登记，不动其他程序的。 }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    RunApp('--unregister-taskmgr');
    RemoveAutostart;
  end;
end;
