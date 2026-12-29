#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod common;

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{
    confirm, create_start_menu_shortcut, current_user, delete_run_keys, delete_scheduled_tasks,
    install_dir, msg, reg_add_dword, reg_add_sz, schedule_self_delete_dir, uninstall_common_steps,
    write_ico_from_png, write_task_xml, ARP_KEY, CREATE_NO_WINDOW, TASK_NAME, UNINSTALLER_EXE_NAME,
};

const APP_EXE: &[u8] = include_bytes!("../app/SnippingT.exe");
const UNINSTALL_EXE: &[u8] = include_bytes!("../app/SnippingT-Uninstall.exe");
const ICON_PNG: &[u8] = include_bytes!("../../ui/icon.png");

const SETUP_W: f32 = 520.0;
const SETUP_H: f32 = 480.0;

fn write_file_retry(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match fs::write(path, bytes) {
        Ok(()) => Ok(()),
        Err(first) => {
            common::kill_app_processes();
            std::thread::sleep(std::time::Duration::from_millis(600));
            fs::write(path, bytes).map_err(|e| {
                format!(
                    "Не удалось записать {}: {e} (первая попытка: {first})",
                    path.display()
                )
            })
        }
    }
}

fn register_uninstall_entry(exe_bytes_len: u64) {
    let u_path = common::uninstaller_path();
    let ico = common::icon_path();
    let dir = install_dir();

    let _ = reg_add_sz(ARP_KEY, "DisplayName", "Snipping.T");
    let _ = reg_add_sz(ARP_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"));
    let _ = reg_add_sz(ARP_KEY, "Publisher", "Snipping.T");
    let _ = reg_add_sz(ARP_KEY, "DisplayIcon", &format!("{},0", ico.to_string_lossy()));
    let _ = reg_add_sz(ARP_KEY, "InstallLocation", &dir.to_string_lossy());
    let _ = reg_add_sz(ARP_KEY, "UninstallString", &format!("\"{}\"", u_path.to_string_lossy()));
    let _ = reg_add_sz(
        ARP_KEY,
        "QuietUninstallString",
        &format!("\"{}\" /S", u_path.to_string_lossy()),
    );
    let _ = reg_add_dword(ARP_KEY, "NoModify", 1);
    let _ = reg_add_dword(ARP_KEY, "NoRepair", 1);
    let total_kb = (exe_bytes_len + UNINSTALL_EXE.len() as u64) / 1024;
    let _ = reg_add_dword(ARP_KEY, "EstimatedSize", total_kb as u32);
}

fn install(autostart: bool) -> Result<(), String> {
    let dir = install_dir();
    let exe_path = dir.join("SnippingT.exe");

    common::kill_app_processes();
    fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать папку установки: {e}"))?;

    write_file_retry(&exe_path, APP_EXE)?;
    write_file_retry(&dir.join(UNINSTALLER_EXE_NAME), UNINSTALL_EXE)
        .map_err(|e| format!("Не удалось записать деинсталлятор: {e}"))?;
    write_ico_from_png(ICON_PNG, &common::icon_path())
        .map_err(|e| format!("Не удалось записать иконку: {e}"))?;

    // Clean legacy registry/task autostart leftovers.
    delete_run_keys();
    delete_scheduled_tasks();

    // Heal OS-level modifications left by older installers (deny ACL on ScreenClippingHost,
    // changed owner, removed/deprovisioned Snipping Tool packages). Never removes system apps.
    common::repair_system_traces();

    // Remove legacy install folders (outside the current one).
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    for old in [
        PathBuf::from(&program_files).join("RustSnippingTool"),
        dir.parent().unwrap_or(Path::new("C:\\")).join("RustSnippingTool"),
    ] {
        if old.exists() && old != dir {
            let _ = fs::remove_dir_all(&old);
        }
    }

    if autostart {
        let user = current_user();
        let xml_path = write_task_xml(&user, &exe_path)
            .ok_or_else(|| "Не удалось подготовить файл задачи планировщика".to_string())?;
        let xml_str = xml_path.to_string_lossy().to_string();
        let ok = common::run("schtasks.exe", &["/Create", "/TN", TASK_NAME, "/XML", &xml_str, "/F"]);
        let _ = fs::remove_file(&xml_path);
        if !ok {
            return Err("Не удалось создать задачу планировщика (schtasks /Create).".to_string());
        }
    }

    register_uninstall_entry(APP_EXE.len() as u64);
    create_start_menu_shortcut();

    // Start the app in background (elevated without UAC through the task if it exists).
    let mut started = false;
    if autostart {
        started = common::run("schtasks.exe", &["/Run", "/TN", TASK_NAME]);
        if started {
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
    }
    if !started {
        Command::new(&exe_path)
            .current_dir(&dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Не удалось запустить программу: {e}"))?;
    }

    Ok(())
}

fn uninstall_interactive_from_setup() {
    let _ = uninstall_common_steps();
    let dir = install_dir();
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    if dir.exists() {
        // Fallback if something still locks a file: remove right after process exit.
        schedule_self_delete_dir(&dir);
    }
}

fn center_setup_window(ui: &InstallerWindow) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let sf = ui.window().scale_factor();
                let pw = (SETUP_W * sf).round() as i32;
                let ph = (SETUP_H * sf).round() as i32;
                let r = mi.rcWork;
                let x = r.left + ((r.right - r.left - pw).max(0) / 2);
                let y = r.top + ((r.bottom - r.top - ph).max(0) / 2);
                ui.window().set_position(slint::PhysicalPosition::new(x, y));
            }
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().map(|a| a.to_ascii_lowercase()).collect();
    let has = |names: &[&str]| args.iter().any(|a| names.iter().any(|n| a == n));

    let uninstall_flag = has(&["/uninstall", "--uninstall"]);
    let silent = has(&["/s", "--silent", "-s", "/q", "--quiet"]);
    let no_autostart = has(&["--no-autostart", "/no-autostart"]);

    if uninstall_flag {
        if silent {
            uninstall_interactive_from_setup();
        } else if confirm("Удалить Snipping.T полностью?\n\nПрограмма, автозагрузка, задача планировщика, настройки и временные файлы будут удалены, системные параметры восстановлены.") {
            uninstall_interactive_from_setup();
            msg("Snipping.T полностью удалён без следов.", false);
        }
        return Ok(());
    }

    if silent {
        if let Err(e) = install(!no_autostart) {
            msg(&format!("Ошибка установки:\n{e}"), true);
            std::process::exit(1);
        }
        return Ok(());
    }

    let _ = slint::BackendSelector::new().renderer_name("software".into()).select();
    let ui = InstallerWindow::new()?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_already_installed(common::is_installed());

    {
        let ui_weak = ui.as_weak();
        ui.on_cancel(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_uninstall(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            if !confirm("Удалить Snipping.T полностью?\n\nБудут удалены файлы, задача автозапуска, запись в реестре, настройки и временные файлы.") {
                return;
            }
            ui.set_busy(true);
            ui.set_status("Удаление…".into());
            let ui_weak2 = ui.as_weak();
            std::thread::spawn(move || {
                uninstall_interactive_from_setup();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui_weak2.upgrade() {
                        ui.set_busy(false);
                        ui.set_already_installed(false);
                        ui.set_status("Программа удалена".into());
                        msg("Snipping.T полностью удалён — файлы, задачи, реестр и настройки очищены.", false);
                        let _ = ui.hide();
                    }
                    let _ = slint::quit_event_loop();
                });
            });
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_install(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            let autostart = ui.get_autostart();
            ui.set_busy(true);
            ui.set_status("Установка…".into());
            let ui_weak2 = ui.as_weak();
            std::thread::spawn(move || {
                let result = install(autostart);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak2.upgrade() else { return };
                    ui.set_busy(false);
                    match result {
                        Ok(()) => {
                            ui.set_status("Готово! Snipping.T установлен и запущен.".into());
                            ui.set_already_installed(true);
                            let _ = ui.hide();
                            msg(
                                "Snipping.T установлен и запущен.\n\n• Редактор: Win+Shift+S\n• Быстрая копия в буфер: PrintScreen\n• Настройки: Win+Shift+O\n\nУдалить программу без следов можно в «Параметры → Приложения → Установленные приложения» или файлом SnippingT-Uninstall.exe в папке установки.",
                                false,
                            );
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => {
                            ui.set_status(format!("Ошибка: {e}").into());
                            msg(&format!("Ошибка установки:\n{e}"), true);
                        }
                    }
                });
            });
        });
    }

    ui.show()?;
    center_setup_window(&ui);
    slint::run_event_loop()
}
