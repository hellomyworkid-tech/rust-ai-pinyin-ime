; RustAI 拼音输入法 — Inno Setup 安装脚本
;
; 编译：
;   1. 安装 Inno Setup 6：winget install JRSoftware.InnoSetup
;   2. 在仓库根目录运行 scripts\build_installer.ps1（会自动调用 ISCC）
;   或直接：ISCC.exe /DMyAppVersion=0.2.52 scripts\installer.iss
;
; 与旧的「拷贝文件 + .cmd 卸载脚本」方式的区别：
;   - 装到 Program Files（{autopf}），需要管理员权限
;   - TSF 组件放进 %SystemRoot%\System32\IME\RustAIPinyin，而不是用户目录 ——
;     TSF DLL 要被加载进别人的进程（含管理员进程与 AppContainer/UWP），
;     用户可写路径上的 DLL 很多宿主根本加载不了
;   - 由 Inno 写 HKLM\...\Uninstall 键，于是「设置 → 应用 / 程序和功能」里能看到、能卸载

#define MyAppName "RustAI 拼音输入法"
#define MyAppPublisher "Rust AI Pinyin IME Contributors"
#define MyAppExeName "RustAI拼音输入法.exe"
#define MyAppUrl "https://github.com/DreamAfar/rust-ai-pinyin-ime"

; 与 TIP 的 CLSID 无关，只用于标识「同一个产品」，升级时靠它认出旧版本
#define MyAppId "{{A3F1C9D4-6B2E-4E7A-9C15-7D3B8E2F4A61}"

; TSF 组件的安装子目录（System32\IME\ 下）
#define MyTipDir "RustAIPinyin"

#ifndef MyAppVersion
  #define MyAppVersion "0.2.52"
#endif

; build_installer.ps1 会把组装好的目录绝对路径传进来
#ifndef MySourceDir
  #define MySourceDir "..\release\RustAI-Pinyin-IME-v" + MyAppVersion + "-windows-x64"
#endif

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppUrl}
AppSupportURL={#MyAppUrl}
AppUpdatesURL={#MyAppUrl}
; 让 Explorer 的「详细信息」里能看到版本号，否则是空的
; 必须是四段 major.minor.rev.build；只写三段时第四段会填进一个非数字字符，
; Windows 属性页与「程序和功能」的版本列就会显示成 0.2.6X 这种怪样子
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoDescription={#MyAppName} 安装程序
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
; 就绪页默认不显示目标目录，这里显式打开，让用户能确认装到哪
AlwaysShowDirOnReadyPage=yes
OutputDir=..\release
OutputBaseFilename=RustAI-Pinyin-IME-v{#MyAppVersion}-setup
SetupIconFile=..\crates\ime-tsf-win\assets\rust_ai_ime.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/max
SolidCompression=yes
; 不用 `modern dynamic`：dynamic（跟随系统深色模式）要求 Inno 6.6+，这里只要 modern 就能编
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; 关掉 Restart Manager：它发现 explorer.exe 映射着 TSF DLL 时会弹「请关闭 Windows 资源管理器」，
; 用户点忽略后仍然覆盖失败（就是那个 DeleteFile failed; code 5）。
; 我们改用「先把旧 DLL 改名挪开、再写新文件」的办法，不需要关 explorer。
CloseApplications=no
RestartApplications=no
AllowNoIcons=yes

; 安装向导界面语言。
;
; Inno Setup 6 自带的 Languages\ 里**没有**简体中文（中文是官网第三方翻译包，不随安装器分发），
; 写 `compiler:Languages\ChineseSimplified.isl` 会直接编译失败，所以这里用内置英文。
; 想要中文向导：从 https://jrsoftware.org/files/istrans/ 下载 ChineseSimplified.isl 放进
;   C:\Program Files (x86)\Inno Setup 6\Languages\
; 再把下面这行换成：
;   Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "附加任务:"
Name: "autostart"; Description: "开机自动启动输入法服务"; GroupDescription: "附加任务:"

[Files]
Source: "{#MySourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
; 进程内 Nova 垫片：随主程序放一份，llama 运行时目录再放一份兜底
Source: "{#MySourceDir}\ime_llm_shim.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#MySourceDir}\local_llm\ime_llm_shim.dll"; DestDir: "{localappdata}\RustAiPinyinIME\local_llm"; Flags: ignoreversion skipifsourcedoesntexist
; tree_lm 垫片（Nova GPT 完整 156 张量模型直读）：主程序同目录 + local_llm 兜底
Source: "{#MySourceDir}\nova_tree_shim.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#MySourceDir}\local_llm\nova_tree_shim.dll"; DestDir: "{localappdata}\RustAiPinyinIME\local_llm"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#MySourceDir}\AI拼音输入法桌面体验台.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#MySourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\data\compiled\merged_lexicon.bin"; DestDir: "{app}\data\compiled"; Flags: ignoreversion

; 64 位 TSF 组件 → System32\IME\<目录>
Source: "{#MySourceDir}\ime_tsf_win.dll"; DestDir: "{sys}\IME\{#MyTipDir}"; Flags: ignoreversion 64bit
; 32 位 TSF 组件 → SysWOW64\IME\<目录>（WPS Office 等 32 位程序只能加载 32 位 TSF）
Source: "{#MySourceDir}\ime_tsf_win_x86.dll"; DestDir: "{sys}\IME\{#MyTipDir}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

; 清掉旧版「应用内安装器」留下的重复快捷方式（指向 %LOCALAPPDATA%\RustAiPinyinIME\ 的那一份）。
; 新安装包只保留上面由 Inno 管理的、指向 {app} 的快捷方式。
[InstallDelete]
Type: files; Name: "{userdesktop}\Rust AI 拼音输入法 (全局版).lnk"
Type: files; Name: "{userdesktop}\RustAI拼音输入法.lnk"
Type: files; Name: "{userstartup}\Rust AI 拼音输入法.lnk"
Type: files; Name: "{userstartup}\RustAI拼音输入法.lnk"
Type: files; Name: "{commondesktop}\Rust AI 拼音输入法 (全局版).lnk"
Type: files; Name: "{commonstartup}\Rust AI 拼音输入法.lnk"
; 旧版应用内安装器留在 %LOCALAPPDATA% 的服务 exe 本体；只删 exe，保留 user_dict / ime_config。
Type: files; Name: "{localappdata}\RustAiPinyinIME\RustAI拼音输入法_全局版.exe"

[Registry]
; 开机自启改用 HKLM Run 键：安装到 Program Files 之后不该再往用户「启动」文件夹塞快捷方式
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
  ValueName: "RustAIPinyinIME"; ValueData: """{app}\{#MyAppExeName}"""; \
  Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "立即启动 {#MyAppName}"; \
  Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: filesandordirs; Name: "{app}\data"
; 被占用而没能删掉的旧 DLL（改名成 *.old-<时间戳>）在这里再试一次
Type: files; Name: "{sys}\IME\{#MyTipDir}\*.old-*"
Type: files; Name: "{syswow64}\IME\{#MyTipDir}\*.old-*"
Type: dirifempty; Name: "{sys}\IME\{#MyTipDir}"
Type: dirifempty; Name: "{syswow64}\IME\{#MyTipDir}"

[Code]
const
  IME_CLSID = '{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}';

var
  // 旧 DLL 是否曾被占用（决定装完要不要重启资源管理器）
  DllWasLocked: Boolean;

function System32Dir(): String;
begin
  Result := ExpandConstant('{win}') + '\System32';
end;

function SysWow64Dir(): String;
begin
  Result := ExpandConstant('{win}') + '\SysWOW64';
end;

function TipDll64(): String;
begin
  Result := System32Dir() + '\IME\{#MyTipDir}\ime_tsf_win.dll';
end;

function TipDll32(): String;
begin
  Result := SysWow64Dir() + '\IME\{#MyTipDir}\ime_tsf_win_x86.dll';
end;

// TSF 组件被 explorer.exe 等进程常驻加载，直接覆盖会报
// 「DeleteFile failed; code 5 拒绝访问」—— 安装程序没法关闭资源管理器。
// NTFS 允许**重命名**一个已经被映射成 image section 的 DLL（文件对象还在，只是换了名字），
// 所以标准做法是先把旧的改名挪开，再往原路径写新的；注册表里的 CLSID 路径不变。
procedure MoveLockedDllAside(const DllPath: String; const ForUninstall: Boolean);
var
  Bak: String;
begin
  if not FileExists(DllPath) then
    Exit;
  // 没被占用：直接删掉，让 [Files] 正常写新文件
  DeleteFile(DllPath);
  if not FileExists(DllPath) then
    Exit;
  // 还被映射着（explorer.exe 之类常驻加载）：改名挪开，原路径就腾出来了
  Bak := DllPath + '.old-' + GetDateTimeString('yyyymmdd-hhnnss', #0, #0);
  if not RenameFile(DllPath, Bak) then
    Exit;
  DllWasLocked := True;
  if ForUninstall then
    // 卸载时改名后立即再试删一次；还被映射着就删不掉，留到下次安装的清理里处理
    DeleteFile(Bak);
end;

// 清掉以前安装留下的 .old-* 残留（上一轮还被占用删不掉的，这一轮多半已经松手）
procedure CleanupOldDlls(const Dir: String);
var
  FindRec: TFindRec;
  Pattern: String;
begin
  Pattern := Dir + '\ime_tsf_win*.old-*';
  if FindFirst(Pattern, FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          DeleteFile(Dir + '\' + FindRec.Name);
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure MoveLockedTipDllsAside(const ForUninstall: Boolean);
begin
  CleanupOldDlls(System32Dir() + '\IME\{#MyTipDir}');
  CleanupOldDlls(SysWow64Dir() + '\IME\{#MyTipDir}');
  MoveLockedDllAside(TipDll64(), ForUninstall);
  MoveLockedDllAside(TipDll32(), ForUninstall);
end;

// regsvr32 写 HKLM\SOFTWARE\Classes\CLSID 与 CTF\TIP，必须管理员身份运行；安装程序本身已是 admin
procedure RunRegsvr32(const Regsvr: String; const DllPath: String; const Unregister: Boolean);
var
  Params: String;
  ResultCode: Integer;
begin
  if not FileExists(DllPath) then
    Exit;
  if Unregister then
    Params := '/u /s "' + DllPath + '"'
  else
    Params := '/s "' + DllPath + '"';
  Exec(Regsvr, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure RegisterTip();
begin
  RunRegsvr32(System32Dir() + '\regsvr32.exe', TipDll64(), False);
  RunRegsvr32(SysWow64Dir() + '\regsvr32.exe', TipDll32(), False);
end;

procedure UnregisterTip();
begin
  RunRegsvr32(System32Dir() + '\regsvr32.exe', TipDll64(), True);
  RunRegsvr32(SysWow64Dir() + '\regsvr32.exe', TipDll32(), True);
end;

// 服务进程会一直开着并映射词库，不先停掉，覆盖文件会失败
procedure KillImeService();
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'),
       '/F /IM "{#MyAppExeName}"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  // 旧版 exe 名：升级安装时必须一起停掉，否则两个实例争抢单实例互斥量与词库文件
  Exec(ExpandConstant('{sys}\taskkill.exe'),
       '/F /IM "RustAI拼音输入法_全局版.exe"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'),
       '/F /IM "ime-global-service.exe"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'),
       '/F /IM "AI拼音输入法桌面体验台.exe"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  // 开始菜单 / 搜索宿主常驻运行并映射着旧版 TSF DLL：不结束它，安装后开始菜单
  // 仍会用旧 DLL（协议版本不匹配会被服务判为过期），候选栏无法显示在开始菜单之上。
  // 结束它之后下次打开开始菜单会自动拉起并加载新 DLL。
  Exec(ExpandConstant('{sys}\taskkill.exe'),
       '/F /IM "SearchHost.exe"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  KillImeService();
  // 必须发生在 [Files] 复制之前：把被 explorer.exe 映射住的旧 DLL 改名腾出原路径
  MoveLockedTipDllsAside(False);
  Result := '';
end;

// 文件虽然换成新的了，但 explorer.exe 内存里还是旧 DLL 的映射，
// 开始菜单 / 任务栏搜索这些宿主里的修复不会生效，必须重启一次资源管理器。
procedure RestartExplorerIfNeeded();
var
  ResultCode: Integer;
begin
  if not DllWasLocked then
    Exit;
  // 静默安装（/SILENT、CI）里不擅自动用户的资源管理器，交给重启电脑生效
  if WizardSilent then
    Exit;
  if MsgBox('输入法组件当时正被资源管理器占用，已用「改名替换」的方式更新。' + #13#10#13#10 +
            '要让新版本在开始菜单、任务栏搜索里生效，需要重启资源管理器（屏幕会闪一下）。' + #13#10 +
            '现在就重启吗？（选「否」可稍后重启电脑）',
            mbConfirmation, MB_YESNO) = IDNO then
    Exit;
  Exec(ExpandConstant('{win}\taskkill.exe'), '/F /IM explorer.exe', '',
       SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{win}\explorer.exe'), '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    RegisterTip();
    RestartExplorerIfNeeded();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  // 顺序很重要：usUninstall 是「真正删文件之前」的唯一时机，
  // 必须在这里先注销 CLSID，再改名挪开；等到 usPostUninstall 时 DLL 已经不在了。
  if CurUninstallStep = usUninstall then
  begin
    KillImeService();
    UnregisterTip();
    MoveLockedTipDllsAside(True);
  end;
end;
