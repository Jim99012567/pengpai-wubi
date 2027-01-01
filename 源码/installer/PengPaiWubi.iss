; 鹏派五笔 Inno Setup 6 安装脚本（T4.1）
; 先运行 installer/build-installer.sh 生成 target\dist\PengPaiWubi\ 暂存目录（含 x64/x86 DLL、设置、
; 转换器、内置词库、许可证），再用 Inno Setup 6 的 ISCC.exe 编译本脚本产出
; target\dist\PengPaiWubi-Setup-<版本>.exe（支持 /S 静默安装；卸载询问是否保留用户数据，保留后提示目录并可打开备份）。

#define MyAppName "鹏派五笔"
#ifndef MyAppVersion
  ; 默认与 Cargo.toml [workspace.package].version 一致；build-installer.sh 会从 Cargo.toml 注入 /DMyAppVersion=...
  #define MyAppVersion "1.0.1"
#endif
#define MyAppPublisher "鹏派五笔"
#define MyAppExeName "PengPaiSettings.exe"
#define MyAppId "{{8E1B4F2A-7C3D-4A9E-B6F1-2D5C8E3A9B70}"

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\PengPaiWubi
; 升级/重装时沿用已记录的原安装目录（Inno 卸载信息里的 InstallLocation；支持自定义盘符）
UsePreviousAppDir=yes
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
OutputDir=..\target\dist
OutputBaseFilename=PengPaiWubi-Setup-{#MyAppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
; 品牌标识（用户自供 logo/ 派生，assets/brand 入库；不由本地化语言文件覆盖）
SetupIconFile=..\assets\brand\pengpai.ico
WizardSmallImageFile=..\assets\brand\wizard_small_110.bmp
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\pengpai.ico
SetupLogging=yes
; 升级时由 Inno 结束占用句柄/重启管理器处理；T4.2 的 *.old 占位由 pengpai-installer install 处理
; （本脚本直接覆盖文件，若 DLL 被占用需先关闭使用中的应用或由 CloseApplications 处理）。

[Files]
; 供 PrepareToInstall 中提前提取到 {tmp} 执行（注册失败要让 Setup 以退出码 7 中止）。
Source: "..\target\dist\PengPaiWubi\pengpai-installer.exe"; Flags: dontcopy noencryption
Source: "..\target\dist\PengPaiWubi\*"; DestDir: "{app}"; Flags: ignoreversion restartreplace recursesubdirs createallsubdirs

[Icons]
Name: "{group}\鹏派五笔 设置"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\鹏派五笔 词库管理"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--page=dict"
Name: "{group}\卸载 鹏派五笔"; Filename: "{uninstallexe}"
; 登录后自动启动系统托盘图标（用户自有 logo 派生的应用图标）
Name: "{userstartup}\鹏派五笔托盘"; Filename: "{app}\PengPaiTray.exe"; Comment: "鹏派五笔托盘图标"

[Run]
  ; 注册由 PrepareToInstall 调用的 RegisterInputMethod 完成：分别检查机器级/原用户级退出码，失败中止。
  ; 托盘不再放安装完成页勾选：统一由常规设置「启用托盘图标」(tray.enabled) 持久控制；
  ; 交互安装完成自动启动；静默安装不启动托盘（skipifsilent），避免残留后台进程阻塞无人值守安装/升级。
  Filename: "{app}\PengPaiTray.exe"; Flags: nowait runasoriginaluser skipifsilent

[UninstallRun]
Filename: "{app}\PengPaiTray.exe"; Parameters: "--exit"; Flags: runhidden waituntilterminated; RunOnceId: "PengPaiTrayExit"
; pengpai-installer.exe unregister 已移到 [Code] CurUninstallStepChanged(usUninstall)；M-06 由 CLI 清理所有已加载用户 Hive 的键盘列表，退出码失败则 Abort。

[Code]
var
  MovedSrc: array[0..31] of String;
  MovedDst: array[0..31] of String;
  MovedCount: Integer;
  InstallCompleted: Boolean;
  RegisterError: String;
  AppDirExistedBefore: Boolean;

procedure ExitProcess(uExitCode: UINT);
  external 'ExitProcess@kernel32.dll stdcall';

function BackupPathFor(const SrcPath: String): String;
var
  I: Integer;
  Candidate: String;
begin
  Candidate := SrcPath + '.setup-old';
  I := 1;
  while FileExists(Candidate) and (I < 100) do
  begin
    // 旧进程可能仍映射上一次的备份；能删则复用该名字，否则换下一个后缀。
    if DeleteFile(Candidate) then
      Break;
    I := I + 1;
    Candidate := SrcPath + '.setup-old' + IntToStr(I);
  end;
  Result := Candidate;
end;

function MoveAsideForUpgrade(const SrcPath: String): Boolean;
var
  Dst: String;
begin
  Result := True;
  if not FileExists(SrcPath) then
    Exit;
  if MovedCount >= 32 then
  begin
    Log('MoveAsideForUpgrade: backup list full: ' + SrcPath);
    Result := False;
    Exit;
  end;
  Dst := BackupPathFor(SrcPath);
  // Windows 允许给已加载的 DLL/正在运行的 EXE 改名；让出原路径后 Inno 即可写入新文件。
  if not RenameFile(SrcPath, Dst) then
  begin
    Log('MoveAsideForUpgrade: RenameFile failed: ' + SrcPath + ' -> ' + Dst);
    Result := False;
    Exit;
  end;
  MovedSrc[MovedCount] := SrcPath;
  MovedDst[MovedCount] := Dst;
  MovedCount := MovedCount + 1;
end;

procedure RestoreMovedFiles;
var
  I: Integer;
  SrcPath, NewPath: String;
begin
  for I := MovedCount - 1 downto 0 do
  begin
    SrcPath := MovedSrc[I];
    if FileExists(MovedDst[I]) then
    begin
      if FileExists(SrcPath) then
      begin
        NewPath := SrcPath + '.install-failed';
        if RenameFile(SrcPath, NewPath) then
        begin
          if not DeleteFile(NewPath) then
            Log('restore: new file remains: ' + NewPath);
        end
        else
          Log('restore: cannot move new file aside: ' + SrcPath);
      end;
      if FileExists(SrcPath) then
        Log('restore: target still exists, cannot restore: ' + SrcPath)
      else if not RenameFile(MovedDst[I], SrcPath) then
        Log('restore: failed to restore backup: ' + MovedDst[I] + ' -> ' + SrcPath);
    end;
  end;
  MovedCount := 0;
end;

procedure CleanupMovedBackups;
var
  I: Integer;
begin
  for I := 0 to MovedCount - 1 do
    if FileExists(MovedDst[I]) and not DeleteFile(MovedDst[I]) then
      Log('cleanup: backup still locked: ' + MovedDst[I]);
  MovedCount := 0;
end;

procedure CleanupSetupOldIn(const Dir: String);
var
  FindRec: TFindRec;
  Base: String;
begin
  if not DirExists(Dir) then
    Exit;
  Base := AddBackslash(Dir);
  if FindFirst(Base + '*.setup-old*', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          if not DeleteFile(Base + FindRec.Name) then
            Log('cleanup setup-old failed: ' + Base + FindRec.Name);
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure CleanupSetupOldAll;
begin
  CleanupSetupOldIn(ExpandConstant('{app}'));
  CleanupSetupOldIn(ExpandConstant('{app}\x64'));
  CleanupSetupOldIn(ExpandConstant('{app}\x86'));
  CleanupSetupOldIn(ExpandConstant('{app}\dict'));
end;

procedure RemoveEmptyInstallDirs;
begin
  RemoveDir(ExpandConstant('{app}\x64'));
  RemoveDir(ExpandConstant('{app}\x86'));
  RemoveDir(ExpandConstant('{app}\dict'));
  RemoveDir(ExpandConstant('{app}\licenses'));
  RemoveDir(ExpandConstant('{app}'));
end;

function MoveForInstall(const SrcPath: String): String;
begin
  Result := '';
  if not MoveAsideForUpgrade(SrcPath) then
  begin
    RestoreMovedFiles;
    Result := '准备升级失败：无法重命名旧文件 ' + SrcPath;
  end;
end;

function ExecChecked(const FileName, Params, What: String; AsOriginalUser: Boolean; var ErrorMsg: String): Boolean;
var
  ResultCode: Integer;
  Started: Boolean;
begin
  if AsOriginalUser then
    Started := ExecAsOriginalUser(FileName, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
  else
    Started := Exec(FileName, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if not Started then
  begin
    ErrorMsg := What + ' 启动失败（错误码 ' + IntToStr(ResultCode) + '：' + SysErrorMessage(ResultCode) + '）';
    Log(ErrorMsg);
    Result := False;
    Exit;
  end;
  Log(What + ' exit code=' + IntToStr(ResultCode));
  if ResultCode <> 0 then
  begin
    ErrorMsg := What + ' 失败（退出码 ' + IntToStr(ResultCode) + '）';
    Log(ErrorMsg);
    Result := False;
    Exit;
  end;
  Result := True;
end;

procedure RegisterInputMethod;
var
  Installer, Params, Err: String;
begin
  ExtractTemporaryFile('pengpai-installer.exe');
  Installer := ExpandConstant('{tmp}\pengpai-installer.exe');
  // M-06：ssPostInstall 时 [Files] 已复制完成，最终路径文件已存在；不再需要 allow-missing。
  Params := 'register-machine --dll "' + ExpandConstant('{app}\x64\PengPaiTSF.dll') + '" --dll-x86 "' + ExpandConstant('{app}\x86\PengPaiTSF.dll') + '"';
  if not ExecChecked(Installer, Params, 'register-machine', False, Err) then
  begin
    RegisterError := Err;
    Exit;
  end;
  if not ExecChecked(Installer, 'register-user', 'register-user(original user)', True, Err) then
  begin
    RegisterError := Err;
    Exit;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Result := '';
  AppDirExistedBefore := DirExists(ExpandConstant('{app}'));
  // 升级/覆盖安装前先停掉旧托盘（否则 RestartManager 可能无法关闭自绘隐藏窗口，静默安装中止）。
  if FileExists(ExpandConstant('{app}\PengPaiTray.exe')) then
    Exec(ExpandConstant('{app}\PengPaiTray.exe'), '--exit', '', SW_HIDE,
      ewWaitUntilTerminated, ResultCode);
  // 升级前把可能被宿主加载/映射的程序与词典改名让位，并记录以便失败恢复/成功清理。
  Result := MoveForInstall(ExpandConstant('{app}\x64\PengPaiTSF.dll'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\x86\PengPaiTSF.dll'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\PengPaiSettings.exe'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\PengPaiTray.exe'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\ppwb-convert.exe'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\pengpai-installer.exe'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\pengpai.ico'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\base_pinyin.pppy'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\base_wubi86.ppwb'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\base_phrases.pphr'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\pinyin_chars.pack'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\defaults.ppjb'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\dict\defaults.ppwb'));
  if Result <> '' then Exit;
  // M-06：文档/许可证也在 [Files] 覆盖，全部纳入升级失败回滚清单（共 24 个安装文件）。
  Result := MoveForInstall(ExpandConstant('{app}\README.md'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\CHANGELOG.md'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\README.md'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\pinyin-data-LICENSE.txt'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\pinyin-data.md'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\pinyin-simp-AUTHORS.txt'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\pinyin-simp-LICENSE.txt'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\pinyin-simp.md'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\rime-wubi-AUTHORS.txt'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\rime-wubi-LICENSE.txt'));
  if Result <> '' then Exit;
  Result := MoveForInstall(ExpandConstant('{app}\licenses\rime-wubi.md'));
  if Result <> '' then Exit;
  // M-06：不再在 [Files] 复制前注册；注册延后到 ssPostInstall（新文件已全部落盘），
  // 消除注册已指向最终路径但新文件尚未复制的时序窗口。
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    RegisterError := '';
    RegisterInputMethod;
    if RegisterError <> '' then
    begin
      Log('注册失败，回退旧文件并中止：' + RegisterError);
      RestoreMovedFiles;
      if not AppDirExistedBefore then
        DelTree(ExpandConstant('{app}'), True, True, True);
      ExitProcess(7);
    end;
  end;
  if CurStep = ssDone then
  begin
    InstallCompleted := True;
    CleanupMovedBackups;
    CleanupSetupOldAll;
  end;
end;

procedure DeinitializeSetup();
begin
  if not InstallCompleted then
    RestoreMovedFiles;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
  Resp: Integer;
  Err: String;
  KeepUser: Boolean;
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    // M-06：提升卸载无法在 Uninstall Code 调 ExecAsOriginalUser；由 CLI unregister 以当前
    // 管理员上下文移除机器级注册，并枚举 HKU 已加载用户 Hive 清理键盘列表（含原标准用户）。
    if not ExecChecked(ExpandConstant('{app}\pengpai-installer.exe'), 'unregister', 'unregister(all loaded users)', False, Err) then
    begin
      Log('卸载中止：' + Err);
      Abort;
    end;
    CleanupSetupOldAll;
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    CleanupSetupOldAll;
    RemoveEmptyInstallDirs;
    DataDir := ExpandConstant('{userappdata}\PengPaiWubi');
    if DirExists(DataDir) then
    begin
      KeepUser := True;
      if UninstallSilent then
        Log('保留用户词库与配置（静默卸载默认保留）: ' + DataDir)
      else
      begin
        Resp := MsgBox('是否保留用户词库与配置，供下次安装继续使用？' + #13#10 + DataDir + #13#10 +
          '选择“是”保留（推荐）；选择“否”可删除这些数据。', mbConfirmation,
          MB_YESNO or MB_DEFBUTTON1);
        if Resp = IDNO then
        begin
          Resp := MsgBox('确定同时删除用户词库与配置？此操作不可恢复。' + #13#10 + DataDir, mbConfirmation,
            MB_YESNO or MB_DEFBUTTON2);
          if Resp = IDYES then
            KeepUser := False;
        end;
      end;
      if KeepUser then
      begin
        Log('user data kept: ' + DataDir);
        if not UninstallSilent then
        begin
          Resp := MsgBox('已保留用户词库与配置。' + #13#10 + '词库目录：' + DataDir + #13#10#13#10 +
            '是否现在打开该目录，便于查看和备份？' + #13#10 +
            '下次安装鹏派五笔会自动继续使用这些数据。', mbInformation,
            MB_YESNO or MB_DEFBUTTON1);
          if Resp = IDYES then
          begin
            if not ShellExec('open', DataDir, '', '', SW_SHOW, ewNoWait, ResultCode) then
              Log('open user data dir failed: ' + DataDir);
          end;
        end;
      end
      else
      begin
        Log('user data purge: ' + DataDir);
        if not DelTree(DataDir, True, True, True) then
          Log('purge user data failed: ' + DataDir);
      end;
    end;
  end;
end;
