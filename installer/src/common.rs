#![allow(dead_code)]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL, LUID};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetSecurityDescriptorDacl, LookupPrivilegeValueW, ACL,
    DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
    OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
};

pub const APP_EXE_NAME: &str = "SnippingT.exe";
pub const UNINSTALLER_EXE_NAME: &str = "SnippingT-Uninstall.exe";
pub const ICO_NAME: &str = "SnippingT.ico";
pub const TASK_NAME: &str = "SnippingT";
pub const OLD_TASK_NAME: &str = "RustSnippingTool";
pub const ARP_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\SnippingT";

pub const CREATE_NO_WINDOW: u32 = 0x08000000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn msg(text: &str, error: bool) {
    let text_w = wide(text);
    let title = wide("Snipping.T");
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION },
        );
    }
}

pub fn confirm(text: &str) -> bool {
    let text_w = wide(text);
    let title = wide("Snipping.T");
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

pub fn run(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Run a PowerShell script elevated (inherits process token), UTF-16LE EncodedCommand so
/// quoting, multiline blocks and Cyrillic never get mangled by cmd/powershell argument parsing.
pub fn run_ps(script: &str) -> bool {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let b64 = base64_encode(&bytes);
    run(
        "powershell.exe",
        &["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-EncodedCommand", &b64],
    )
}

pub fn install_dir() -> PathBuf {
    let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(program_files).join("SnippingT")
}

pub fn uninstaller_path() -> PathBuf {
    install_dir().join(UNINSTALLER_EXE_NAME)
}

pub fn icon_path() -> PathBuf {
    install_dir().join(ICO_NAME)
}

pub fn start_menu_shortcut() -> PathBuf {
    let pd = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
    PathBuf::from(pd).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Snipping.T.lnk")
}

pub fn is_installed() -> bool {
    install_dir().join(APP_EXE_NAME).exists()
}

fn old_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    dirs.push(PathBuf::from(program_files).join("RustSnippingTool"));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let local = PathBuf::from(local).join("Programs");
        dirs.push(local.join("RustSnippingTool"));
        dirs.push(local.join("SnippingT"));
    }
    dirs
}

pub fn kill_app_processes() {
    // Exact image base names (never matches SnippingT-Uninstall or SnippingT-Setup).
    let script = r#"
$names = @('SnippingT', 'RustSnippingTool', 'rust-snipping-tool')
for ($i = 0; $i -lt 5; $i++) {
    $procs = Get-Process -Name $names -ErrorAction SilentlyContinue
    if (-not $procs) { break }
    $procs | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
}
Start-Sleep -Milliseconds 300
"#;
    run_ps(script);
}

// ---------------------------------------------------------------------------
// Repair changes made by previous versions of this installer
// ---------------------------------------------------------------------------

const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const SCREEN_CLIPPING_HOST_REL: &str =
    r"SystemApps\MicrosoftWindows.Client.Core_cw5n1h2txyewy\ScreenClippingHost.exe";

unsafe fn enable_privilege(name: &str) {
    let mut tok = HANDLE::default();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_err() {
        return;
    }
    let wname = wide(name);
    let mut luid = LUID::default();
    if LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wname.as_ptr()), &mut luid).is_ok() {
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
    }
    let _ = CloseHandle(tok);
}

const SDDL_INFO: OBJECT_SECURITY_INFORMATION = OBJECT_SECURITY_INFORMATION(
    OWNER_SECURITY_INFORMATION.0 | GROUP_SECURITY_INFORMATION.0 | DACL_SECURITY_INFORMATION.0,
);

unsafe fn read_sddl(path: &[u16]) -> Option<String> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let rc = GetNamedSecurityInfoW(
        PCWSTR(path.as_ptr()),
        SE_FILE_OBJECT,
        SDDL_INFO,
        None,
        None,
        None,
        None,
        &mut sd,
    );
    if rc != ERROR_SUCCESS {
        return None;
    }
    let mut out = PWSTR::null();
    let res = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, SDDL_INFO, &mut out, None);
    let s = if res.is_ok() && !out.is_null() { out.to_string().ok() } else { None };
    if !out.is_null() {
        LocalFree(Some(HLOCAL(out.0 as _)));
    }
    LocalFree(Some(HLOCAL(sd.0)));
    s
}

unsafe fn apply_dacl_sddl(path: &[u16], sddl: &str) -> bool {
    let w = wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None).is_err() {
        return false;
    }
    let mut present = BOOL::default();
    let mut defaulted = BOOL::default();
    let mut pacl: *mut ACL = std::ptr::null_mut();
    let parsed = GetSecurityDescriptorDacl(sd, &mut present, &mut pacl, &mut defaulted).is_ok() && present.as_bool();
    let rc = if parsed && !pacl.is_null() {
        SetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(pacl as *const ACL),
            None,
        )
    } else {
        ERROR_SUCCESS
    };
    LocalFree(Some(HLOCAL(sd.0)));
    parsed && rc == ERROR_SUCCESS
}

/// Strip Deny ACEs that our old installer added for Everyone (`WD`) in the DACL only.
pub fn strip_old_deny_aces(sddl: &str) -> String {
    let mut out = String::with_capacity(sddl.len());
    let bytes = sddl.as_bytes();
    let mut i = 0usize;
    let mut in_dacl = false;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i + 1] == b':' && bytes[i].is_ascii_uppercase() {
            in_dacl = bytes[i] == b'D';
            out.push(bytes[i] as char);
            out.push(':');
            i += 2;
            continue;
        }
        if in_dacl && bytes[i] == b'(' {
            let start = i;
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'(' { depth += 1; }
                if bytes[i] == b')' { depth = depth.saturating_sub(1); }
                i += 1;
                if depth == 0 { break; }
            }
            let ace = &sddl[start..i];
            let is_our_deny = ace.starts_with("(D;") && ace.ends_with(";;;WD)");
            if !is_our_deny {
                out.push_str(ace);
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

pub fn unblock_screen_clipping_host() {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
    let path = PathBuf::from(windir).join(SCREEN_CLIPPING_HOST_REL);
    if !path.exists() {
        return;
    }
    unsafe {
        enable_privilege("SeTakeOwnershipPrivilege");
        enable_privilege("SeRestorePrivilege");
        enable_privilege("SeBackupPrivilege");
    }
    let w = wide(&path.to_string_lossy());
    if let Some(sddl) = unsafe { read_sddl(&w) } {
        let clean = strip_old_deny_aces(&sddl);
        if clean != sddl {
            unsafe { apply_dacl_sddl(&w, &clean); }
        }
    }
    // Restore owner to TrustedInstaller (old installer used takeown /f and left user as owner).
    unsafe {
        let mut sid = PSID::default();
        let wsid = wide(TRUSTED_INSTALLER_SID);
        if ConvertStringSidToSidW(PCWSTR(wsid.as_ptr()), &mut sid).is_ok() {
            let _ = SetNamedSecurityInfoW(
                PCWSTR(w.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(sid),
                None,
                None,
                None,
            );
            LocalFree(Some(HLOCAL(sid.0)));
        }
    }
}

pub fn restore_builtin_snipping_packages() -> bool {
    // Re-register Snipping Tool / ScreenSketch from packages still on disk and clear
    // Deprovisioned markers written by the old installer's Remove-AppxProvisionedPackage.
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$dep = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Deprovisioned'
if (Test-Path $dep) {
    Get-ChildItem $dep | Where-Object { $_.PSChildName -like '*ScreenSketch*' -or $_.PSChildName -like '*SnippingTool*' } | Remove-Item -Recurse -Force
}

$manifests = New-Object System.Collections.Generic.List[string]
foreach ($root in @("$env:ProgramFiles\WindowsApps", "$env:WINDIR\SystemApps")) {
    if (-not (Test-Path $root)) { continue }
    foreach ($pat in @('Microsoft.ScreenSketch_*_8wekyb3d8bbwe', 'Microsoft.SnippingTool_*_8wekyb3d8bbwe')) {
        Get-ChildItem -Path $root -Directory -Filter $pat -ErrorAction SilentlyContinue | ForEach-Object {
            Get-ChildItem -Path $_.FullName -Filter '*AppxManifest.xml' -File -ErrorAction SilentlyContinue | ForEach-Object {
                $manifests.Add($_.FullName)
            }
        }
    }
}

foreach ($rk in @('InboxApplications', 'Staged')) {
    $base = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\$rk"
    if (Test-Path $base) {
        Get-ChildItem $base -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like '*ScreenSketch*' -or $_.PSChildName -like '*SnippingTool*' } | ForEach-Object {
            $vals = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
            foreach ($prop in $vals.PSObject.Properties) {
                $v = [string]$prop.Value
                if ([string]::IsNullOrWhiteSpace($v)) { continue }
                if ($v -match '(?i)manifest\.xml$' -and (Test-Path $v)) { $manifests.Add($v) }
                elseif (Test-Path $v -PathType Container) {
                    Get-ChildItem $v -Filter '*AppxManifest.xml' -File -ErrorAction SilentlyContinue | ForEach-Object { $manifests.Add($_.FullName) }
                }
            }
        }
    }
}

foreach ($n in @('Microsoft.ScreenSketch', 'SnippingTool')) {
    Get-AppxPackage -AllUsers -Name $n -ErrorAction SilentlyContinue | ForEach-Object {
        if ($_.InstallLocation) {
            $m = Get-ChildItem $_.InstallLocation -Filter '*AppxManifest.xml' -File -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($m) { $manifests.Add($m.FullName) }
        }
    }
}

$unique = $manifests | Where-Object { Test-Path $_ } | Select-Object -Unique
foreach ($m in $unique) {
    Add-AppxPackage -Register $m -DisableDevelopmentMode -ErrorAction SilentlyContinue
}
$now = Get-AppxPackage -Name 'Microsoft.ScreenSketch' -ErrorAction SilentlyContinue
if (-not $now) { $now = Get-AppxPackage -Name 'Microsoft.SnippingTool' -ErrorAction SilentlyContinue }
if ($now) { exit 0 } else { exit 3 }
"#;
    run_ps(script)
}

/// Undo all OS-level side effects of previous versions of Snipping.T's installer.
/// Returns true if built-in Snipping Tool package is present/registered afterwards.
pub fn repair_system_traces() -> bool {
    unblock_screen_clipping_host();
    restore_builtin_snipping_packages()
}

// ---------------------------------------------------------------------------
// Scheduled task / registry helpers
// ---------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn current_user() -> String {
    if let Ok(o) = Command::new("whoami").creation_flags(CREATE_NO_WINDOW).output() {
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    if domain.is_empty() { user } else { format!("{domain}\\{user}") }
}

pub fn write_task_xml(user: &str, exe: &Path) -> Option<PathBuf> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Snipping.T (background capture)</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        exe = xml_escape(&exe.to_string_lossy()),
        workdir = xml_escape(&exe.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default())
    );
    let path = std::env::temp_dir().join(format!("snippingt_task_{}.xml", std::process::id()));
    let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(&path, bytes).ok()?;
    Some(path)
}

pub fn delete_scheduled_tasks() {
    run("schtasks.exe", &["/Delete", "/TN", TASK_NAME, "/F"]);
    run("schtasks.exe", &["/Delete", "/TN", OLD_TASK_NAME, "/F"]);
}

pub fn delete_run_keys() {
    for val in ["SnippingT", "RustSnippingTool"] {
        run("reg.exe", &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", val, "/f"]);
        run("reg.exe", &["delete", r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "/v", val, "/f"]);
    }
}

pub fn delete_uninstall_reg_key() {
    run("reg.exe", &["delete", ARP_KEY, "/f"]);
    run("reg.exe", &["delete", r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\SnippingT", "/f"]);
}

pub fn reg_add_sz(key: &str, name: &str, val: &str) -> bool {
    run("reg.exe", &["add", key, "/v", name, "/t", "REG_SZ", "/d", val, "/f"])
}

pub fn reg_add_dword(key: &str, name: &str, val: u32) -> bool {
    let s = val.to_string();
    run("reg.exe", &["add", key, "/v", name, "/t", "REG_DWORD", "/d", &s, "/f"])
}

pub fn write_ico_from_png(png: &[u8], path: &Path) -> std::io::Result<()> {
    // Wrap a single PNG image into a .ico container (supported since Windows Vista).
    // PNG IHDR width/height big-endian u32 starts at byte 16; MSB at byte 16/20 gives size
    // directly for 1..=255 and 0 (256) for 256x256.
    let w = png.get(16).copied().unwrap_or(0);
    let h = png.get(20).copied().unwrap_or(0);
    let mut ico = Vec::with_capacity(22 + png.len());
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    ico.extend_from_slice(&1u16.to_le_bytes()); // image count
    ico.push(w);
    ico.push(h);
    ico.push(0); // color count
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes()); // size
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset
    ico.extend_from_slice(png);
    fs::write(path, ico)
}

fn remove_dir_if_exists(p: &Path) {
    if p.exists() {
        let _ = fs::remove_dir_all(p);
    }
}

fn remove_file_if_exists(p: &Path) {
    if p.exists() {
        let _ = fs::remove_file(p);
    }
}

/// Clean per-user app data folders (current user and other local profiles' SnippingT folder only).
fn clean_app_data() {
    if let Ok(appdata) = std::env::var("APPDATA") {
        remove_dir_if_exists(&PathBuf::from(appdata).join("SnippingT"));
    }
    if let Ok(users_root) = std::env::var("SystemDrive") {
        let users = PathBuf::from(users_root).join("Users");
        if let Ok(entries) = fs::read_dir(users) {
            for e in entries.flatten() {
                let cfg_dir = e.path().join("AppData").join("Roaming").join("SnippingT");
                remove_dir_if_exists(&cfg_dir);
            }
        }
    }
}

fn clean_temp_traces() {
    let mut temps = vec![std::env::temp_dir()];
    if let Ok(windir) = std::env::var("WINDIR") {
        temps.push(PathBuf::from(windir).join("Temp"));
    }
    for t in temps {
        remove_file_if_exists(&t.join("snippingt_task.xml"));
        remove_dir_if_exists(&t.join("SnippingT"));
        // Self-update downloads (downloaded setup + .part files) live in a sibling folder.
        remove_dir_if_exists(&t.join("SnippingT-Update"));
        if let Ok(entries) = fs::read_dir(&t) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("snippingt_task") && name.ends_with(".xml") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }
    // Legacy debug log written by old versions into %TEMP%\opencode (leave OpenCode's folder itself intact).
    remove_file_if_exists(&std::env::temp_dir().join("opencode").join("rst-debug.log"));
    for e in old_install_dirs() {
        remove_dir_if_exists(&e);
    }
}

pub fn clean_shortcuts() {
    remove_file_if_exists(&start_menu_shortcut());
    if let Ok(appdata) = std::env::var("APPDATA") {
        remove_file_if_exists(&PathBuf::from(appdata).join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Snipping.T.lnk"));
    }
}

pub fn create_start_menu_shortcut() {
    let exe = install_dir().join(APP_EXE_NAME);
    let ico = icon_path();
    let lnk = start_menu_shortcut();
    if let Some(parent) = lnk.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$ws = New-Object -ComObject WScript.Shell
$s = $ws.CreateShortcut('{}')
$s.TargetPath = '{}'
$s.WorkingDirectory = '{}'
$s.IconLocation = '{},0'
$s.Description = 'Snipping.T'
$s.Save()
"#,
        lnk.to_string_lossy().replace('\'', "''"),
        exe.to_string_lossy().replace('\'', "''"),
        install_dir().to_string_lossy().replace('\'', "''"),
        ico.to_string_lossy().replace('\'', "''")
    );
    let _ = run_ps(&script);
}

/// Remove scheduled tasks, Run entries, ARP entry, shortcuts, settings, temp files, ACL fixes.
/// Does not touch the install directory itself (caller decides how to delete it).
pub fn uninstall_common_steps() -> bool {
    kill_app_processes();
    delete_scheduled_tasks();
    delete_run_keys();
    delete_uninstall_reg_key();
    clean_shortcuts();
    clean_app_data();
    clean_temp_traces();
    repair_system_traces()
}

/// Spawn a hidden, detached cmd.exe that waits for this process to exit, removes the install
/// directory (including Uninstall.exe itself), and leaves no console window or temp helper.
pub fn schedule_self_delete_dir(dir: &Path) {
    let dir_str = dir.to_string_lossy().replace('/', "\\");
    // Loop a few times to tolerate AV/OneDrive lock releasing right after process exit.
    // Only retry (and sleep via ping) while the folder still exists, so the helper exits
    // right after a successful removal. CREATE_NO_WINDOW alone (never combined with
    // DETACHED_PROCESS, which makes Windows ignore it) keeps the helper and its ping child
    // completely invisible.
    let script = format!(
        "for /L %i in (1,1,25) do @(if exist \"{d}\" (rd /s /q \"{d}\" 2>nul & if exist \"{d}\" ping 127.0.0.1 -n 2 >nul)) & del /f /q \"{d}\" 2>nul",
        d = dir_str
    );
    let _ = Command::new("cmd.exe")
        .arg("/D")
        .arg("/C")
        .raw_arg(format!("\"{script}\""))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_deny_everyone_ace_from_dacl() {
        let real = "O:S-1-5-21-1557580815-442256173-1617367469-1001G:S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464D:PAI(D;;0x1200a9;;;WD)(A;;0x1200a9;;;SY)(A;;0x1200a9;;;BA)(XA;;0x1200a9;;;BU;(WIN://SYSAPPID Contains \"MicrosoftWindows.Client.Core_cw5n1h2txyewy\"))(A;;0x1200a9;;;BU)(A;;FA;;;S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464)";
        let clean = strip_old_deny_aces(real);
        assert!(!clean.contains("(D;;0x1200a9;;;WD)"));
        assert!(clean.contains("D:PAI(A;;0x1200a9;;;SY)(A;;0x1200a9;;;BA)(XA;;0x1200a9;;;BU;(WIN://SYSAPPID Contains \"MicrosoftWindows.Client.Core_cw5n1h2txyewy\"))"));
        // Idempotent
        assert_eq!(strip_old_deny_aces(&clean), clean);
    }

    #[test]
    fn base64_known_vector() {
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"M"), "TQ==");
    }

    #[test]
    fn deferred_self_delete_removes_temp_dir_cleanly() {
        let dir = std::env::temp_dir().join(format!("snippingt_selfdel_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dummy.txt"), b"test").unwrap();
        schedule_self_delete_dir(&dir);
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if !dir.exists() {
                break;
            }
        }
        assert!(!dir.exists(), "temporary directory was not removed by self-delete helper");
    }
}
